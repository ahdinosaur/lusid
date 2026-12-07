use std::{
    collections::{BTreeSet, HashMap, HashSet, VecDeque},
    fmt::Debug,
    hash::Hash,
};
use thiserror::Error;

use crate::{CausalityMeta, tree::CausalityTree};

#[derive(Debug, Error)]
pub enum EpochError<NodeId> {
    #[error("Duplicate id: {0}")]
    DuplicateId(NodeId),

    #[error("An entry of 'requires' names nothing: {0}")]
    UnknownRequiresRef(NodeId),

    #[error("An entry of 'required_by' names nothing: {0}")]
    UnknownRequiredByRef(NodeId),

    /// `remaining` counts the leaves that got no epoch: those on a cycle, and
    /// those that wait on one. `on_cycle` holds the leaves that stand on a
    /// cycle or between two, each by its place among the tree's leaves, counted
    /// from 0 in the tree's order.
    #[error("Cycle detected in dependency graph (remaining nodes: {remaining})")]
    CycleDetected {
        remaining: usize,
        on_cycle: Vec<usize>,
    },
}

/// The dependency graph of a tree's leaves. A leaf is named by its place among
/// the tree's leaves, counted from 0 in the tree's order.
struct Graph<Leaf> {
    leaves: Vec<Leaf>,
    /// For each leaf, the leaves that wait on it, an edge listed once each time
    /// it is declared.
    outgoing: Vec<Vec<usize>>,
    /// For each leaf, how many edges it waits on.
    indegree: Vec<usize>,
}

/// Read the dependency graph off `tree`: resolve every `requires` and
/// `required_by` to the leaves its id names.
fn build_graph<Leaf, NodeId>(
    tree: CausalityTree<Leaf, NodeId>,
) -> Result<Graph<Leaf>, EpochError<NodeId>>
where
    NodeId: Clone + Eq + Hash,
{
    #[derive(Debug)]
    struct CollectedLeaf<Leaf, NodeId> {
        node: Leaf,
        requires: Vec<NodeId>,
        required_by: Vec<NodeId>,
    }

    // Flatten the tree into a list of leaves, each with their *effective* requires/
    // required_by (ancestor branches' constraints merged in). A parallel map
    // `id_to_leaves` records which leaf indices a given id refers to; for branch ids
    // this is the set of all descendant leaves. A leaf that answers to an id is in
    // that id's set too.
    struct Walk<Leaf, NodeId> {
        // What holds where the walk stands, from the branches above.
        ancestor_requires: Vec<NodeId>,
        ancestor_required_by: Vec<NodeId>,
        ancestor_answers_to: Vec<NodeId>,
        active_branch_ids: Vec<NodeId>,
        // What the walk has gathered.
        seen_ids: HashSet<NodeId>,
        id_to_leaves: HashMap<NodeId, Vec<usize>>,
        leaves: Vec<CollectedLeaf<Leaf, NodeId>>,
    }

    fn collect_recursive<Leaf, NodeId>(
        tree: CausalityTree<Leaf, NodeId>,
        walk: &mut Walk<Leaf, NodeId>,
    ) -> Result<(), EpochError<NodeId>>
    where
        NodeId: Clone + Eq + Hash,
    {
        match tree {
            CausalityTree::Branch { children, meta } => {
                let CausalityMeta {
                    id,
                    requires,
                    required_by,
                    answers_to,
                } = meta;

                let requires_len = walk.ancestor_requires.len();
                walk.ancestor_requires.extend(requires);

                let required_by_len = walk.ancestor_required_by.len();
                walk.ancestor_required_by.extend(required_by);

                let answers_to_len = walk.ancestor_answers_to.len();
                walk.ancestor_answers_to.extend(answers_to);

                let pushed_branch_id = if let Some(branch_id) = id {
                    if !walk.seen_ids.insert(branch_id.clone()) {
                        return Err(EpochError::DuplicateId(branch_id));
                    }
                    walk.id_to_leaves.entry(branch_id.clone()).or_default();
                    walk.active_branch_ids.push(branch_id);
                    true
                } else {
                    false
                };

                for child in children {
                    collect_recursive(child, walk)?;
                }

                walk.ancestor_requires.truncate(requires_len);
                walk.ancestor_required_by.truncate(required_by_len);
                walk.ancestor_answers_to.truncate(answers_to_len);
                if pushed_branch_id {
                    walk.active_branch_ids.pop();
                }
                Ok(())
            }
            CausalityTree::Leaf { node, meta } => {
                let CausalityMeta {
                    id,
                    requires,
                    required_by,
                    answers_to,
                } = meta;

                let mut effective_requires: Vec<NodeId> = Vec::new();
                effective_requires.extend(walk.ancestor_requires.iter().cloned());
                effective_requires.extend(requires);

                let mut effective_required_by: Vec<NodeId> = Vec::new();
                effective_required_by.extend(walk.ancestor_required_by.iter().cloned());
                effective_required_by.extend(required_by);

                let index = walk.leaves.len();
                walk.leaves.push(CollectedLeaf {
                    node,
                    requires: effective_requires,
                    required_by: effective_required_by,
                });

                for branch_id in walk.active_branch_ids.iter() {
                    if let Some(v) = walk.id_to_leaves.get_mut(branch_id) {
                        v.push(index);
                    }
                }
                let answers_to = walk.ancestor_answers_to.iter().cloned().chain(answers_to);
                for id in answers_to {
                    walk.id_to_leaves.entry(id).or_default().push(index);
                }

                if let Some(leaf_id) = id {
                    if !walk.seen_ids.insert(leaf_id.clone()) {
                        return Err(EpochError::DuplicateId(leaf_id));
                    }
                    walk.id_to_leaves.entry(leaf_id).or_default().push(index);
                }
                Ok(())
            }
        }
    }

    let mut walk = Walk {
        ancestor_requires: Vec::new(),
        ancestor_required_by: Vec::new(),
        ancestor_answers_to: Vec::new(),
        active_branch_ids: Vec::new(),
        seen_ids: HashSet::new(),
        id_to_leaves: HashMap::new(),
        leaves: Vec::new(),
    };
    collect_recursive(tree, &mut walk)?;
    let Walk {
        id_to_leaves,
        leaves,
        ..
    } = walk;

    // Build the DAG. Each `requires` edge points from target → this leaf (so this
    // leaf's indegree goes up); each `required_by` edge points from this leaf →
    // target (so target's indegree goes up). Both directions feed Kahn's algorithm.
    let n = leaves.len();
    let mut outgoing: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut indegree: Vec<usize> = vec![0; n];

    for (i, leaf) in leaves.iter().enumerate() {
        for id in &leaf.requires {
            let Some(targets) = id_to_leaves.get(id) else {
                return Err(EpochError::UnknownRequiresRef(id.clone()));
            };
            for &j in targets {
                outgoing[j].push(i);
                indegree[i] += 1;
            }
        }
        for id in &leaf.required_by {
            let Some(targets) = id_to_leaves.get(id) else {
                return Err(EpochError::UnknownRequiredByRef(id.clone()));
            };
            for &j in targets {
                outgoing[i].push(j);
                indegree[j] += 1;
            }
        }
    }

    Ok(Graph {
        leaves: leaves.into_iter().map(|leaf| leaf.node).collect(),
        outgoing,
        indegree,
    })
}

/// Flatten a causality tree into topologically-sorted dependency layers (epochs).
///
/// Uses Kahn's algorithm. Each returned epoch is a `Vec<Node>` whose members have no
/// remaining dependencies within the graph, so they can be applied concurrently.
///
/// # Semantics
///
/// - Branch-level `requires` / `required_by` / `id` / `answers_to` flow down to every
///   descendant leaf.
/// - An id names every leaf under the branch that has it, the leaf that has it, and
///   every leaf that answers to it.
/// - Leaves wrapped in `None` are carried through the dependency graph (for their id
///   references) but dropped from the output - useful as pure "marker" nodes.
/// - Returns an empty epoch-free output if the input tree has no leaves.
///
/// # Errors
///
/// - [`EpochError::DuplicateId`] if any `id` appears twice across the tree.
/// - [`EpochError::UnknownRequiresRef`] / [`EpochError::UnknownRequiredByRef`] if a
///   `requires` / `required_by` entry references an id that no node has or answers to.
/// - [`EpochError::CycleDetected`] if the dependency graph contains a cycle.
pub fn compute_epochs<Node, NodeId>(
    tree: CausalityTree<Option<Node>, NodeId>,
) -> Result<Vec<Vec<Node>>, EpochError<NodeId>>
where
    Node: Debug + Clone,
    NodeId: Debug + Clone + Eq + Hash,
{
    let Graph {
        leaves,
        outgoing,
        indegree,
    } = build_graph(tree)?;
    let n = leaves.len();

    let mut queue: VecDeque<usize> = indegree
        .iter()
        .enumerate()
        .filter_map(|(i, &d)| (d == 0).then_some(i))
        .collect();

    let mut seen = 0usize;
    let mut epochs: Vec<Vec<Node>> = Vec::new();
    let mut indegree_mut = indegree;

    while !queue.is_empty() {
        let current_wave: Vec<usize> = queue.drain(..).collect();
        seen += current_wave.len();

        let mut specs: Vec<Node> = Vec::new();
        for i in current_wave.iter().copied() {
            if let Some(node) = leaves[i].as_ref() {
                specs.push(node.clone());
            }
        }
        if !specs.is_empty() {
            epochs.push(specs);
        }

        let mut next_wave: Vec<usize> = Vec::new();
        for i in current_wave {
            for &j in &outgoing[i] {
                indegree_mut[j] -= 1;
                if indegree_mut[j] == 0 {
                    next_wave.push(j);
                }
            }
        }
        queue.extend(next_wave);
    }

    if seen != n {
        let remaining = n - seen;
        let on_cycle = leaves_on_a_cycle(&outgoing, &indegree_mut);
        return Err(EpochError::CycleDetected {
            remaining,
            on_cycle,
        });
    }

    Ok(epochs)
}

/// What each leaf of a tree requires directly: every leaf, in the tree's order,
/// with the leaves that come before it by an edge of the graph, in the tree's
/// order and each once.
///
/// An edge is one `compute_epochs` orders by: a leaf requires each leaf that a
/// `requires` of its own, or of a branch above it, names, and each leaf whose
/// `required_by` names it. What a leaf requires only through another leaf is not
/// listed with it.
///
/// # Errors
///
/// As [`compute_epochs`], but for a cycle, which this does not look for.
pub fn compute_requirements<Node, NodeId>(
    tree: CausalityTree<Node, NodeId>,
) -> Result<Vec<(Node, Vec<Node>)>, EpochError<NodeId>>
where
    Node: Clone,
    NodeId: Clone + Eq + Hash,
{
    let Graph {
        leaves, outgoing, ..
    } = build_graph(tree)?;
    let mut required: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); leaves.len()];
    for (before, after) in outgoing.iter().enumerate() {
        for &leaf in after {
            required[leaf].insert(before);
        }
    }
    Ok(leaves
        .iter()
        .zip(required)
        .map(|(leaf, required)| {
            let required = required.into_iter().map(|i| leaves[i].clone()).collect();
            (leaf.clone(), required)
        })
        .collect())
}

/// The leaves that stand on a cycle or between two, in rising order, of the leaves
/// Kahn's algorithm gave no epoch: those whose `indegree` is still above 0.
///
/// A leaf with no epoch waits on a cycle. One that nothing left waits on is at the
/// end of such a wait, and on no cycle, so it is dropped, and so on until every leaf
/// left has another waiting on it.
fn leaves_on_a_cycle(outgoing: &[Vec<usize>], indegree: &[usize]) -> Vec<usize> {
    let mut left: Vec<bool> = indegree.iter().map(|&degree| degree > 0).collect();
    // How many leaves still left wait on each leaf, an edge counted once each time
    // it is declared.
    let mut waiting: Vec<usize> = outgoing
        .iter()
        .map(|targets| targets.iter().filter(|&&j| left[j]).count())
        .collect();
    let mut incoming: Vec<Vec<usize>> = vec![Vec::new(); outgoing.len()];
    for (i, targets) in outgoing.iter().enumerate() {
        for &j in targets {
            incoming[j].push(i);
        }
    }

    let mut ends: Vec<usize> = (0..left.len())
        .filter(|&i| left[i] && waiting[i] == 0)
        .collect();
    while let Some(j) = ends.pop() {
        left[j] = false;
        for &i in &incoming[j] {
            if left[i] {
                waiting[i] -= 1;
                if waiting[i] == 0 {
                    ends.push(i);
                }
            }
        }
    }
    (0..left.len()).filter(|&i| left[i]).collect()
}

// Note(cc): branch-level `requires` inflates the edge count - a branch with k leaves
// whose `requires: [<id>]` resolves to m leaves produces k * m edges. Fine in practice for
// plan-sized inputs, but worth knowing before scaling this to huge trees.

#[cfg(test)]
mod tests {
    use super::*;

    type Meta = CausalityMeta<&'static str>;

    fn leaf(meta: Meta, node: &'static str) -> CausalityTree<Option<&'static str>, &'static str> {
        CausalityTree::leaf(meta, Some(node))
    }

    fn root(
        children: Vec<CausalityTree<Option<&'static str>, &'static str>>,
    ) -> CausalityTree<Option<&'static str>, &'static str> {
        CausalityTree::branch(Meta::default(), children)
    }

    /// The epochs of `tree`, each sorted: the order within an epoch says
    /// nothing.
    fn epochs(tree: CausalityTree<Option<&'static str>, &'static str>) -> Vec<Vec<&'static str>> {
        let mut epochs = compute_epochs(tree).expect("the tree has an order");
        epochs.iter_mut().for_each(|epoch| epoch.sort());
        epochs
    }

    /// `x` stands under `a`, and answers to `b`, a branch elsewhere, to
    /// `l`, a leaf that comes after it, and to `gone`, which is no node's
    /// id. `before b` holds `x` back, and nothing holds `l`.
    #[test]
    fn a_leaf_is_named_by_each_id_it_answers_to() {
        let x = Meta {
            answers_to: vec!["b", "l", "gone"],
            ..Meta::default()
        };
        let tree = root(vec![
            CausalityTree::branch(Meta::id("a"), [leaf(x, "x")]),
            CausalityTree::branch(Meta::id("b"), [leaf(Meta::default(), "in b")]),
            leaf(Meta::id("l"), "l"),
            leaf(Meta::requires(vec!["b"]), "after b"),
            leaf(Meta::requires(vec!["l"]), "after l"),
            leaf(Meta::requires(vec!["gone"]), "after gone"),
            leaf(Meta::required_by(vec!["b"]), "before b"),
        ]);

        assert_eq!(
            epochs(tree),
            [
                vec!["before b", "l"],
                vec!["in b", "x"],
                vec!["after b", "after gone", "after l"]
            ]
        );
    }

    #[test]
    fn a_branch_s_answers_to_goes_to_every_leaf_under_it() {
        let group = Meta {
            answers_to: vec!["b"],
            ..Meta::default()
        };
        let tree = root(vec![
            leaf(Meta::requires(vec!["b"]), "after b"),
            CausalityTree::branch(
                group,
                [leaf(Meta::default(), "x"), leaf(Meta::default(), "y")],
            ),
        ]);

        assert_eq!(epochs(tree), [vec!["x", "y"], vec!["after b"]]);
    }

    /// `c` requires `a` twice over, by its own `requires` and by that of the
    /// branch above it, and `b` by `b`'s `required_by`. `d` requires `c`,
    /// and what `c` requires is not listed with it.
    #[test]
    fn a_leaf_s_requirements_are_the_leaves_an_edge_puts_before_it_each_once() {
        let c = Meta {
            id: Some("c"),
            requires: vec!["a"],
            ..Meta::default()
        };
        let tree = CausalityTree::branch(
            Meta::default(),
            [
                CausalityTree::leaf(Meta::id("a"), "a"),
                CausalityTree::leaf(Meta::required_by(vec!["c"]), "b"),
                CausalityTree::branch(Meta::requires(vec!["a"]), [CausalityTree::leaf(c, "c")]),
                CausalityTree::leaf(Meta::requires(vec!["c"]), "d"),
            ],
        );

        assert_eq!(
            compute_requirements(tree).expect("every id is some leaf's"),
            [
                ("a", vec![]),
                ("b", vec![]),
                ("c", vec!["a", "b"]),
                ("d", vec!["c"]),
            ]
        );
    }

    /// `p` and `q` wait on each other. `between` stands on the way from
    /// that cycle to the one `r` makes with itself. `after` only waits on
    /// a cycle, and `free` on nothing.
    #[test]
    fn a_cycle_names_the_leaves_on_it_and_none_that_only_waits_on_one() {
        let waits = |id, on| Meta {
            id: Some(id),
            requires: vec![on],
            ..Meta::default()
        };
        let tree = root(vec![
            leaf(Meta::id("free"), "free"),
            leaf(waits("p", "q"), "p"),
            leaf(waits("q", "p"), "q"),
            leaf(waits("between", "p"), "between"),
            leaf(
                Meta {
                    id: Some("r"),
                    requires: vec!["r", "between"],
                    ..Meta::default()
                },
                "r",
            ),
            leaf(Meta::requires(vec!["r"]), "after"),
        ]);

        let error = compute_epochs(tree).expect_err("the tree has no order");

        let EpochError::CycleDetected {
            remaining,
            on_cycle,
        } = error
        else {
            panic!("a cycle: {error}");
        };
        assert_eq!(remaining, 5);
        assert_eq!(on_cycle, [1, 2, 3, 4]);
    }

    /// `before` has an epoch, and `p`, on the cycle, requires it. `then` and
    /// `last` wait on the cycle one after the other. Neither kind is on it.
    #[test]
    fn a_cycle_names_no_leaf_it_requires_nor_two_in_a_row_that_only_wait_on_it() {
        let waits = |id, on| Meta {
            id: Some(id),
            requires: on,
            ..Meta::default()
        };
        let tree = root(vec![
            leaf(Meta::id("before"), "before"),
            leaf(waits("p", vec!["q", "before"]), "p"),
            leaf(waits("q", vec!["p"]), "q"),
            leaf(waits("then", vec!["p"]), "then"),
            leaf(Meta::requires(vec!["then"]), "last"),
        ]);

        let error = compute_epochs(tree).expect_err("the tree has no order");

        let EpochError::CycleDetected {
            remaining,
            on_cycle,
        } = error
        else {
            panic!("a cycle: {error}");
        };
        assert_eq!(remaining, 4);
        assert_eq!(on_cycle, [1, 2]);
    }
}
