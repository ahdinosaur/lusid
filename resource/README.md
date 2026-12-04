# lusid-resource

User-facing resource types - the "thing I want on my machine" layer.

Each resource implements [`ResourceType`], a five-step pipeline:

1. **Params** - user-facing struct, parsed from the plan's Rimu value.
2. **Resource** - one or more atoms produced from Params. A single `apt { packages: [a, b] }` expands to two atoms. Atoms sit in a [`CausalityTree`] so intra-resource ordering (e.g. `chmod` after `write`) can be declared.
3. **State** - observed state for an atom (e.g. `Installed` / `NotInstalled`).
4. **Change** - delta from State to Resource. `None` means already correct.
5. **Operations** - concrete actions derived from Change. Defined in [`lusid-operation`](../operation).

`ResourceParams`, `Resource`, `ResourceState`, `ResourceChange` are dispatch enums; each variant delegates to the per-type trait impl.

## Keys

Every atom has a key, an [`AtomKey`](./src/key.rs): its resource type, what names the thing on the machine, the scope where one name can be two things there, and the aspect where one item makes several atoms. `ResourceType::key` gives it for one type, and `Resource::key` for any atom.

- A key is a pure function of the atom. It reads nothing of the machine, so it is the same in two runs and on two machines.
- A type whose atoms nothing on the machine names, as `command`, keys them by the path of the item that declared them. That path is the second argument, and every other type leaves it unread.
- The [resources reference](../docs/reference/resources.md#keys) has the written form, every type's keys and what a key leaves out.

## Adding a new resource

1. New module under `src/resources/`.
2. Implement `ResourceType` for a zero-sized marker (`struct MyResource;`).
3. Give its atoms a key in `ResourceType::key`, with a test beside it that holds the key of each kind of atom the type makes:
   - The name is what names the thing on the machine, and nothing the item only asks of it.
   - A name that can be two things on one machine takes a `Scope`.
   - Each atom beyond the thing itself takes an aspect.
   - A location comes from a `target-path` field, which is spelled one way.
4. Derive `PartialEq` and `Eq` on its atom, with a test beside the key's that holds when two atoms of one key agree. Two atoms of one key that are not equal are a key conflict, so an atom holds only what its item asks and how the thing is reached.
5. Say when its atom cannot be probed yet, in `ResourceType::cannot_probe_yet`, with a test beside it for each case in which it says so:
   - It is true of a probe's error that says something the atom rests on is not on the machine, such as the program the probe starts: `CommandError::program_not_found`.
   - It reads the error's variants and never a message's text. Where only a message could tell, it says no, and the probe has failed.
   - A probe that can answer for a machine without the thing answers, with a state, and returns no error.
   - It decides nothing more. The run makes the atom unknown only in a preview, and only where something the atom requires is still to be applied.
6. Add a variant to each of: `ResourceParams`, `Resource`, `ResourceState`, `ResourceStateError`, `ResourceChange`.
7. Thread it through the match arms in `src/lib.rs`, `Resource::key` and `ResourceStateError::cannot_probe_yet` among them.
8. Register the module in [`lusid-plan`](../plan) so plans can reference `@resource/<id>`.

## Notes

- Resource types implement `Display` for human-facing text. [`lusid-render`](../render) attaches a `Render` impl per type via its `display_render!` macro so the TUI can lower the structured wire to ratatui output.
- Params types use `#[serde(tag = "...")]` or `#[serde(untagged)]` to match the union arms in `param_types()`. Keep the two in sync.
