# Multi-machine setups

One project can manage many machines. Each entry in `lusid.toml` is one target; each can use a different plan, or the same plan with different params.

## Two machines, one plan

```toml
# lusid.toml

[machines.web-a]
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./web-server.lusid"
set = "nginx-cluster"
params = { greeting = "Hello from web-a!" }

[machines.web-b]
hostname = "web-b"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./web-server.lusid"
set = "nginx-cluster"
params = { greeting = "Hello from web-b!" }
```

The shared plan reads `params.greeting`; each machine gets a different value through `lusid.toml`. Both entries name one [`set`](../reference/lusid-toml.md#set), the project's own name: each machine keeps its own set under that name. See [`examples/nginx-cluster/web-server.lusid`](../../examples/nginx-cluster/web-server.lusid) for the complete plan.

Apply to each, here in its dev VM:

```sh
lusid --config ./lusid.toml apply web-a --dev
lusid --config ./lusid.toml apply web-b --dev
```

You can run these in two terminals in parallel - they're independent VMs.

See the [`nginx-cluster` example](../../examples/nginx-cluster/) for a complete working version.

## Different plans per machine

Just point each machine entry at its own plan file:

```toml
[machines.web]
hostname = "web"
plan = "./plans/web.lusid"
set = "my-project"

[machines.db]
hostname = "db"
plan = "./plans/db.lusid"
set = "my-project"
```

You can still share components - `web.lusid` and `db.lusid` can both `module: "./shared/common.lusid"` to pull in monitoring, base packages, whatever's common.

## Listing machines

```sh
lusid --config ./lusid.toml machines list
```

Prints a table of every configured machine. Add `--json` for a JSON array a program can read, as the [CLI reference](../reference/cli.md#machines-list) shows.

## ⚠️ Don't put secrets in `params`

The `params` block in `lusid.toml` is forwarded to `lusid-apply --params <json>`. That puts the values into the process's `argv[]` - visible via `ps` and `/proc/<pid>/cmdline` to any UID on the target.

For actual secrets, use [`@resource/secret`](./secrets.md). The `params` block is fine for things like hostnames, ports, group names, packages - anything that isn't sensitive.
