# Guides

Task-oriented walkthroughs. Each guide assumes you've done the [quickstart](../quickstart.md).

- **[Apply modes](./apply-modes.md)** - applying locally, to a dev VM, or to a remote SSH target.
- **[Building an image](./building-an-image.md)** - applying a plan into an image's root, what lusid takes out, and what you seal.
- **[A locked machine](./locked-machine.md)** - writing a machine's lock, building from it, and what a refusal means.
- **[A listed machine](./listed-machine.md)** - writing a machine's list into its image, saying a machine is listed, what a refusal names, and the strict box, whose sshd starts the box's own worker and nothing else.
- **[Updating a machine](./updating-a-machine.md)** - upgrading every package to versions you approved, from an entry of its own, and what differs by package manager.
- **[Multi-machine setups](./multi-machine.md)** - managing several machines from one project.
- **[Files and directories](./files-and-directories.md)** - `sourced` vs `linked`, when to use each.
- **[Secrets](./secrets.md)** - age-encrypted secrets and the `@resource/secret` flow.
- **[`on_change` hooks](./hooks.md)** - reloading services after a config edit.
