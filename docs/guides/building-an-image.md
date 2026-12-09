# Building an image

Build a machine's image from the plan that changes the live machine: mount the image's root, apply the plan into it, seal it, and close it. lusid does the second step. [The reference](../reference/cli.md#--root-dir) has every rule of it.

## The steps

```sh
# 1. Open the base image and mount its root. This step is yours.
sudo mount /dev/loop0p1 /mnt/image

# 2. See what the plan would change, then apply it.
sudo lusid --config ./lusid.toml preview my-server --root /mnt/image
sudo lusid --config ./lusid.toml apply my-server --root /mnt/image --yes

# 3. Seal the root (below), unmount it and close the image. Yours too.
sudo umount /mnt/image
```

`my-server` is the machine's id in `lusid.toml`. Its `remote` and `hostname` are not read, so the entry of the live machine builds its image too.

## The flag

- `--root <dir>` runs the plan inside the root at `<dir>`, in place of the machine. `preview` and `apply` take it.
- It needs root's privileges, and lusid raises none: run it under `sudo`.
- Nothing is started in the root. A unit is enabled and not started, and a package cannot start its service.
- `--yes` beside `--root` is free: what it changes is the root you handed it. Releasing the image is the decision that matters.
- A build ends with lusid. Ctrl-C ends it where it stands.

## The base root

lusid applies into a root you made. It makes none.

- Use a root of the OS the entry declares. lusid reads the root's `/etc/os-release`, and refuses another OS by name.
- It has to hold `/run`, `/proc`, `/sys` and `/dev`, an `/etc/passwd` with root in it, and `/usr/sbin`.
- It has to run on this machine: nothing emulates another architecture.
- A root is no sandbox. The plan's operations run as root in it, with this machine's `/dev` and `/sys` in reach. Build into a root you trust.

## What lusid takes out

After a build the root holds what the plan's items made and the entry's managed set, and nothing lusid brought:

- The worker, the staged plan, lusid's `policy-rc.d` and resolver file, the mounts and every process of the run.
- `/etc/machine-id`, `/var/lib/systemd/random-seed` and `/var/lib/systemd/credential.secret`, where a script of the run made one. Each has to differ on every machine. One the base root already held stays, whatever the run did to it, and is yours to deal with.

Two things are never in the root at all:

- The run's record: see [Where the record is](#where-the-record-is).
- The worker's cache. On a machine reached over SSH it is under root's home. In a build it is in memory.

One thing of lusid's stays, and is meant to: the entry's [managed set](#the-set-stays-in-the-image).

A preview leaves nothing of lusid's in the root.

lusid takes out nothing else: but for those three files, it deletes nothing it did not bring. What a package or a command of the plan left stays, as it does on a live machine.

## The set stays in the image

An apply into a root leaves one file of lusid's there, with the two directories above it:

```
/var/lib/lusid/sets/my-project.json
```

- It is the managed set the entry names, by its [`set`](../reference/lusid-toml.md#set): which set this is, the plan file that wrote it, and each thing the build applied, with [what lusid did first](../reference/resources.md#what-lusid-did-first) to it. A unit has no reading of its starting there, since nothing is started in a root: the first live apply adds it.
- Leave it in the image. The first live `lusid apply` on a machine made from the image reads it, where that machine's entry writes the same `set`.
- A machine made with a fresh `/var` holds no set, and its first live run starts one.
- A build that is refused, or ends as a plan error, makes none of the three, and neither does a preview.
- A build that is killed while it writes the set may leave `my-project.json.new` beside it. Nothing reads that file, and the entry's next apply into the root replaces it.

## What you seal

Before you close the image, take out what no two machines should share and what an image need not carry. Check at least:

| What | Where | Why |
| --- | --- | --- |
| SSH host keys | `/etc/ssh/ssh_host_*` | A package's script may have made them. Every machine from the image would have one key. |
| The machine id | `/etc/machine-id` | Where the base root held one. An empty file or none lets a boot make a new id: `machine-id(5)` says which suits your image. |
| apt's lists | `/var/lib/apt/lists/*` | One `apt-get update` leaves over 100 MB. |
| apt's archives | `/var/cache/apt/archives/*.deb` | Each install leaves its package files. |
| Logs | `/var/log/*` | The installs wrote lines there. |

- Something that should be gone on the live machine too belongs in the plan: `state: "absent"`, or a directory's `keep_only`.

## What a build leaves to the live machine

A plan that holds a secret, a container or a flatpak is refused in a root, by a message that names the item. A secret is decrypted with the machine's own host key, which an image has none of.

- Build the rest with `--select`, which covers the part of the plan you name:

  ```sh
  sudo lusid --config ./lusid.toml apply my-server --root /mnt/image --yes --select web/nginx
  ```

- The machine is at its whole plan only after its first live `lusid apply my-server`.
- [The resources reference](../reference/resources.md#offline) says what each type does in a root.

## Where the record is

The record of a build is kept on the machine that ran lusid, under the entry's id, and never in the root. For a lusid run as root:

```
/var/lib/lusid/builds/my-server/lusid/runs/20261208-021500-000-apply.jsonl
```

- It is a file you read. No lusid command lists a build's record.
- To keep a record with its image, copy the file.
- [The reference](../reference/cli.md#the-record-of-a-build) has the rest: how many are kept, a build that was killed, and two builds of one entry at once.
