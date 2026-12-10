# lusid-plan

Load a `.lusid` file, run its `setup(params, system)` function, and recursively produce a tree of typed resource params.

Entry point: `plan()` in `src/lib.rs`.

## Pipeline

For each `.lusid` source:

1. **Read** bytes from the [`Store`](../store).
2. **Load** - parse + evaluate Rimu, project into a [`Plan`](src/model.rs) (name, version, params schema, setup function, keys to forget). Any other key of the file is a plan error that names it, at its value.
3. **Validate** user params against the plan's schema (via [`lusid-params`](../params)).
4. **Evaluate** `setup(params, system)` to get a list of [`PlanItem`](src/model.rs)s.
5. **Convert** each item:
   - `module: "@resource/<id>"` → leaf with typed [`ResourceParams`](../resource).
   - Otherwise → sibling `.lusid` path, recurse into a branch.

`plan()` returns a `Described`: the tree, and the keys the plan names to forget ([`ForgetKey`](src/forget.rs)), those of the plan file and of each plan file it calls, each with its place. `check_forget` holds that no atom of the merged tree has one of them.

The returned [`PlanTree<ResourceParams>`] preserves `id` / `requires` / `required_by` in [`PlanMeta`](src/tree.rs) (a `CausalityMeta<PlanNodeId>`) so downstream epoch scheduling can honour ordering.

## Identifier scopes

Four kinds of [`PlanNodeId`]:

- **`Plan`** - the root of a plan.
- **`PlanItem { path, plan_id }`** - a plan item, by its path and its plan file. The path ([`PlanPath`](src/path.rs)) is the ids of the plan calls above the item, from the root, then the `id:` the item declares. Written as one string it is those ids joined by `/`, as `web/nginx/conf`.
- **`SubItem { scope, item_id }`** - an id a resource gives one of its own parts (e.g. ordering `chmod` after the initial write). The caller of `map_plan_subitems` hands it the scope ([`SubItemScope`](src/id.rs)): the item's path for the item's atoms, and the atom's key for one atom's operations. So inner ids never collide, and none is random: two runs of one plan give the same tree.
- **`Key(key)`** - the atom of this key, wherever in the tree it is declared. It is no node's own `id`: an entry of `requires` names an atom by it.

An `id` is an [`ItemId`](src/path.rs): the letters `a` to `z`, digits and `-`, the first a letter or a digit. It holds no capital and no `_`. An `id` the rule refuses is a plan error at the `id`'s place, and so is such an entry of `requires` or `required_by`.

An entry of `requires` is a [`Requirement`](src/model.rs): one that holds a `:` is read as a key, and names that key's atom, and any other is read as an `id`, and names the item beside this one that has it. An entry that is neither is a plan error at the entry's place. An entry of `required_by` is an `id` alone.

`merge_atoms` (`src/merge.rs`) gives each atom of a tree of atoms its names, as an [`Atom`](src/atom.rs): its key, the path of each item that declares it, and its resource. It is the tree the worker sends and runs.

- **A key names one atom.** The atoms of one key become one, which stands where the first stood and lists every item's path. The others are dropped, and their items' branches stay. Where no two atoms have one key the tree keeps its shape.
- **A write is told its file's mode, user and group.** An atom that writes a file is told what that file's atoms `file.mode:<path>`, `file.user:<path>` and `file.group:<path>` ask, where the tree holds them (`Resource::told`), whichever of its items declared each. It is told after `check_keys`, so two items agree on a file's content whether or not each names a mode, a user or a group.
- **The atom keeps each place's order.** Its meta takes the `requires` and `required_by` that held at each dropped place, and under `answers_to` the ids that named that place: the dropped atom's own, and that of each branch above it. So it waits on what any of its items requires, and what requires any of them waits on it.
- **An atom answers to its key where a `requires` names it so.** Its meta holds `PlanNodeId::Key` under `answers_to`, so the item that holds the entry waits on it. A key that no atom has gets no answer.
- **Two errors.** Atoms of one key that differ are a `KeyConflict`, by `check_keys`. An order that has a cycle only once the atoms are one is a `MergeCycle`, which names each merged atom on the cycle. A cycle the plan has as declared is left for the epochs to refuse.
- **An entry that names nothing.** `check_entries` (`src/entry.rs`) reads the merged tree, before the epochs, and refuses an entry of an item's `requires` or `required_by` that names no `id`, no id a node answers to and no atom's key. Its error names the entry as written and the item that holds it, which the epochs cannot: they know a leaf alone.

## Resource modules

`src/resource.rs` is the dispatch table - adding a resource means an arm here plus the pieces in [`lusid-resource`](../resource).
