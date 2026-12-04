# lusid-causality

Dependency ordering for tree-structured workloads.

Wraps [`lusid_tree::Tree`] with [`CausalityMeta`]: each node gets an optional `id` plus `requires` and `required_by` lists. [`compute_epochs`] flattens the tree into topologically-sorted layers ("epochs") using Kahn's algorithm - each epoch holds nodes with no remaining dependencies, safe to run in parallel.

Algorithm lives in `src/epoch.rs`; `CausalityMeta` in `src/tree.rs`.

## Semantics

- **Branch-inherited constraints.** A branch's `requires` / `required_by` apply to every descendant leaf.
- **Group ids.** A branch's `id` refers to the set of all descendant leaves - depending on a branch id means depending on every leaf under it.
- **Answering to an id.** A node's `answers_to` lists ids that name it beside its own `id`. Requiring one of them requires this node too, along with whatever else the id names. Such an id need not be any node's `id`. It lets one leaf stand in two groups, which nesting cannot.
- **Marker leaves.** Leaves with a `None` node are kept in the dependency graph (so their ids still resolve) but excluded from the epoch output.
- **Unique ids.** A duplicate `id` is a hard error. An id in `answers_to` is not held unique.
- **A cycle names its leaves.** `EpochError::CycleDetected` holds the leaves on a cycle or between two, each by its place among the tree's leaves, and leaves out those that only wait on one.
