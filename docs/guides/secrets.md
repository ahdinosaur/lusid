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
- **Staged on a dev or a remote target:** as ciphertext, for one run. lusid puts the re-encrypted bundles in a directory of that run's own ([the CLI reference](../reference/cli.md#what-a-run-in-a-dev-vm-or-over-ssh-is-staged) says where), and in a dev VM the VM's own key beside them, which reads them.
  - The run's worker removes that directory at the run's end, however the run ended, with lusid there or not. lusid removes nothing of a run's.
  - A run that was killed removes nothing, and the next run to start on the machine removes what was staged for it.
  - A start that failed before its worker began removes its own directory. Where lusid was ended in the middle of a start, by a signal too, the directory is removed once lusid's connection to the machine has closed, the ciphertext with it. Where what held the directory on the machine was killed too, the next run to start there removes it.
  - What an earlier lusid staged was not for one run, and no run removes it: its `secrets`, and in the home of a dev VM's user the VM's private key, `identity`, beside them, which reads them. It stays until a person removes it ([lusid's README](../../lusid/README.md#reaching-a-machine) says where).
- **On the target:** at the `path` you declared, with the mode you set (default `0o600`).
- **In RAM during apply:** wrapped in a zeroising container, lifespan = one atomic write.
- **In the record of a run:** only where the run's stream holds it. The worker keeps every run's stream in a file on the machine it runs on, which only the user it ran as can read ([the CLI reference](../reference/cli.md#the-record-of-a-run) says where). A record is no more redacted than the stream:
  - A `@resource/secret` never puts its plaintext on the stream, so none of it is in a record.
  - What the stream holds of a secret file's content is its length, and nothing worked out from its bytes: no hash of it. So nobody who reads a stream, a record or a change set can check a guess at a short secret against it. The same holds for the file as the machine has it before a write.
    - A diff shows such a file's content as `<redacted: 7 bytes>`, on each side that holds one: a file that is not there yet is `(no file)`. A secret that changed is shown as a change, and one that did not as none: the worker tells them apart by the bytes themselves, on the machine.
    - A secret that changed to another of its length reads the same on both sides. So the change set of a preview says the same of both. An apply held to it writes a secret that was sealed again at that length since the preview, as approved. Where the preview found the file on the machine to differ from the secret, the apply also replaces a file that has changed since to other bytes of that length.
    - The length is given away. A `stat` of the file gives it too.
  - A file a plan sources from under the secrets directory is on the stream as its length alone too, by every way in: on this machine, in a dev VM, over SSH and inside a root. A run in a dev VM or over SSH stages a copy of that file in the run's own directory, as it is in the project, which the worker removes with the directory. A run inside a root stages it on the run's own `/run`, which is gone with the run.
  - The env file of a [`@resource/podman-compose`](../reference/resources.md#resourcepodman-compose) project is on the stream as its length alone too, wherever the project keeps it, and its compose files as a hash of them. The project's marker, a hash of the compose files and the env file together, is the data of a podman secret on the machine and nowhere else, which only that podman's user reads: a run says only whether the marker is the one its files give. An apply held to a change set brings the project up from an env file that changed since the preview to other bytes of the same length, as approved.
    - The stream holds nothing of what `podman-compose` prints, on its stdout or its stderr: of an up or a pull, a resource's or a handler's. An older podman-compose prints each `podman` command it runs, with the value of every variable a service is given, and an env file is no secret the run decrypts, so nothing would replace a value there. The same covers a `.env` beside the project, which `podman-compose` reads with no word of the plan's, and a password written in a compose file. The worker reads what is printed and keeps none of it, and the stream says of the operation that its output is withheld. So an up that fails gives no reason on the stream, and a pull that is slow shows nothing as it runs. The error of one that failed names the `podman-compose` command to run by hand on the machine, with the project's files, to read why. A handler's pull asks `podman` afterwards for the pulls that failed while it ran, and what that prints is withheld too, since an image's name may hold a value of the env file: a pull that fails there names that `podman events` command in its error. A resource's up installs the project's marker with `podman` once the up has succeeded and each service lusid looks for has a container that started, and what that prints is withheld with the rest: its error names that step too, as the one that failed where the command succeeds by hand.
    - That covers what `podman-compose` prints, and no more. A command of the plan's own that prints a container's environment, as `podman inspect` or `podman exec <container> env` does, is an operation's output as the next point has it, and a value of an env file is no secret the run replaces there.
    - A compose file is held as a hash wherever the project keeps it, under the secrets directory too. A password written in a compose file can be checked against that hash by whoever holds the rest of the file.
  - The output of an operation, such as a command a plan runs, is on the stream with every secret of the run replaced by `<redacted>`: every secret sealed in `secrets/` that the run decrypts.
    - A secret is replaced however short, so a secret of one byte blanks that byte wherever a command prints it.
    - A secret is looked for without the line ends it starts and ends with. An editor ends a file with a newline, and a command prints the secret without it, as in `password=<secret>;`.
    - No cut of the output hides a secret. A secret of two lines or more is replaced whole, and so is one that lies across the place a long line is cut by length. Secrets that overlap or stand side by side are replaced together.
    - A line whose last bytes may be the start of a secret of two lines or more reaches the stream late, and whole: once what the command prints next says whether it was one, or at the output's end. For a run that decrypts a JSON credential written over several lines, that is every line a command ends in `{`, which waits for the line after it.
    - What is still not replaced: a secret printed in another form than its own, as base64, URL-encoded, escaped in JSON, indented, or with `\r\n` where it has `\n`; a secret printed half on stdout and half on stderr; a file kept as it is under the secrets directory, which is no secret the run decrypts; and a credential lusid does not manage.
  - The stream holds a bounded part of what an operation prints: its start, and its end where it printed more ([the CLI reference](../reference/cli.md#the-record-of-a-run)). What it leaves out is in no record.
  - An error's message is on the stream with every secret of the run replaced by `<redacted>` too: the final event's, a failed operation's and a failed atom's. A message can hold what a command lusid itself ran wrote on its stderr, as a probe's `stat` or `git` does. It is redacted as an operation's output is, and what that leaves in the clear it leaves here. The worker's log on its stderr holds a failed run's error with the same message, and is not redacted otherwise.
  - The stream's version says which redaction wrote a record. A stream of version 30 or later is redacted as above. An older one holds a secret under 8 bytes, a secret a line end cut and a secret printed without its own last newline as they were printed, and lusid refuses to read it, by its version. A stream of version 34 or older holds the SHA-256 of a secret file's content beside its length, which checks a guess at a short secret, and is refused the same way: remove such a record where the secret is short and still in use. A stream of version 35 or older holds a compose project's marker, which checks a guess at a short secret in its env file for whoever holds the compose files: remove such a record too. A stream of version 36 or older holds what `podman-compose` printed, which can be a value of an env file in the clear: remove such a record of an apply that brought a compose project up.
  - Anything else a plan holds is on the stream as it is: a file's content, a command's text, the params. So a secret you put there is in the record.
- **In what an agent reads of a run:** none of an operation's output, in a result of an MCP tool. [`run_events`](../reference/cli.md#tools) returns a run's events from its record, and counts what an operation printed without returning a byte of it, so a secret the stream's redaction missed there is in no result.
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
