# lusid-plan

Load a `.lusid` file, run its `setup(params, system)` function, and recursively produce a tree of typed resource params.

Entry point: `plan()` in `src/lib.rs`.

## Pipeline

For each `.lusid` source:

1. **Read** bytes from the [`Store`](../store).
2. **Load** - parse + evaluate Rimu, project into a [`Plan`](src/model.rs) (name, version, params schema, setup function).
3. **Validate** user params against the plan's schema (via [`lusid-params`](../params)).
4. **Evaluate** `setup(params, system)` to get a list of [`PlanItem`](src/model.rs)s.
5. **Convert** each item:
   - `module: "@resource/<id>"` → leaf with typed [`ResourceParams`](../resource).
   - Otherwise → sibling `.lusid` path, recurse into a branch.

The returned [`PlanTree<ResourceParams>`] preserves `id` / `requires` / `required_by` in [`PlanMeta`](src/tree.rs) (a `CausalityMeta<PlanNodeId>`) so downstream epoch scheduling can honour ordering.

## Identifier scopes

Three kinds of [`PlanNodeId`]:

- **`Plan`** - the root of a plan.
- **`PlanItem { path, plan_id }`** - a plan item, by its path and its plan file. The path ([`PlanPath`](src/path.rs)) is the ids of the plan calls above the item, from the root, then the `id:` the item declares. Written as one string it is those ids joined by `/`, as `web/nginx/conf`.
- **`SubItem { scope, item_id }`** - an id a resource gives one of its own parts (e.g. ordering `chmod` after the initial write). The caller of `map_plan_subitems` hands it the scope ([`SubItemScope`](src/id.rs)): the item's path for the item's atoms, and that path with the atom's place among the item's atoms for one atom's operations. So inner ids never collide, and none is random: two runs of one plan give the same tree.

An `id` is an [`ItemId`](src/path.rs): the letters `a` to `z` and `A` to `Z`, digits, `-` and `_`, the first a letter or a digit. An `id` the rule refuses is a plan error at the `id`'s place, and so is such an entry of `requires` or `required_by`.

The atoms of one item share its path. `item_atoms` says of each leaf of a planned tree which atom of which item it is: the item's path, and the atom's place among the item's atoms.

`name_atoms` gives each atom of a tree of atoms its names, as an [`Atom`](src/atom.rs): its key, the path of each item that declares it, and its resource. The tree keeps its shape. It is the tree the worker sends.

## Resource modules

`src/resource.rs` is the dispatch table - adding a resource means an arm here plus the pieces in [`lusid-resource`](../resource).
