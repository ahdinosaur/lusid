//! Tree aliases and helpers for planned trees.

use std::collections::BTreeMap;

use lusid_causality::CausalityMeta;
use lusid_operation::Operation;
use lusid_tree::{FlatTree, FlatTreeNode, Tree};
use serde::{Deserialize, Serialize};

use crate::{ItemAtom, PlanId, PlanNodeId, PlanPath, SubItemScope};

/// A nested planned tree. Branch/leaf metadata carries [`PlanNodeId`] identifiers
/// for dependency scheduling, plus any `on_change` handler operations parsed at
/// plan-time.
pub type PlanTree<Node> = Tree<Node, PlanMeta>;

/// Plan-side metadata: causality fields plus install-hook handlers.
///
/// Handlers live here (not on `CausalityMeta`) because they're plan-layer
/// concepts. They flow alongside resource params from plan-load through atom
/// expansion and are fired by the apply loop directly, keyed by the arena
/// index of the owning plan-item branch.
///
/// Invariant: every `map_tree` call that turns a `PlanTree` leaf into a branch
/// must pass `meta` straight through to the produced branch. The apply loop
/// reads `meta.handlers` from the atoms tree at apply time, so a dropped
/// `handlers` vector silently disables `on_change` for that plan item with no
/// other symptom.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlanMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<PlanNodeId>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<PlanNodeId>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_by: Vec<PlanNodeId>,

    /// The ids that name this node beside its own, as
    /// `CausalityMeta::answers_to` has them. The merge of equal atoms
    /// fills it, for the places the one atom was also declared at.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub answers_to: Vec<PlanNodeId>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub handlers: Vec<Operation>,
}

impl PlanMeta {
    /// The path of the plan item this node is, where a plan item declared
    /// it: a resource item's leaf or branch, or a plan call's branch.
    pub fn item_path(&self) -> Option<&PlanPath> {
        self.item().map(|(path, _)| path)
    }

    /// The path of the plan item this node is and the plan file that
    /// declares the item, where a plan item declared the node.
    pub fn item(&self) -> Option<(&PlanPath, &PlanId)> {
        match &self.id {
            Some(PlanNodeId::PlanItem { path, plan_id }) => Some((path, plan_id)),
            _ => None,
        }
    }

    /// Drop handlers, returning the pure causality view of this meta.
    ///
    /// Used at every site that converts a `PlanTree`/`PlanFlatTree` to a
    /// `CausalityTree`/`CausalityFlatTree`. Kept as an explicit method (no
    /// `From` / `Into`) so the lossy drop is visible at the call site.
    pub fn to_causality(self) -> CausalityMeta<PlanNodeId> {
        CausalityMeta {
            id: self.id,
            requires: self.requires,
            required_by: self.required_by,
            answers_to: self.answers_to,
        }
    }
}

/// Flat (arena-backed) view of a [`PlanTree`].
pub type PlanFlatTree<Node> = FlatTree<Node, PlanMeta>;
/// A single node in a [`PlanFlatTree`].
pub type PlanFlatTreeNode<Node> = FlatTreeNode<Node, PlanMeta>;

/// Expand a node into a set of child trees whose `CausalityMeta<String>` ids (e.g. the
/// `"file"` id emitted by `file` to order mode/user/group atoms) are scoped under
/// `scope` and rewrapped as [`PlanNodeId::SubItem`].
///
/// This is what keeps intra-resource ids unique across the whole plan: `"file"` from
/// two different file resources stands under two scopes. The caller gives each
/// expansion a scope no other has: [`SubItemScope::Atoms`] for the atoms of an item,
/// [`SubItemScope::Operations`] for the operations of one atom.
pub fn map_plan_subitems<Node, NextNode, MapFn, MapFnIter>(
    scope: SubItemScope,
    node: Node,
    map: MapFn,
) -> impl Iterator<Item = PlanTree<NextNode>>
where
    MapFn: Fn(Node) -> MapFnIter,
    MapFnIter: IntoIterator<Item = Tree<NextNode, CausalityMeta<String>>>,
{
    let scoped = move |item_id| PlanNodeId::SubItem {
        scope: scope.clone(),
        item_id,
    };
    map(node).into_iter().map(move |tree| {
        tree.map_meta(|meta| PlanMeta {
            id: meta.id.map(&scoped),
            requires: meta.requires.into_iter().map(&scoped).collect(),
            required_by: meta.required_by.into_iter().map(&scoped).collect(),
            answers_to: meta.answers_to.into_iter().map(&scoped).collect(),
            handlers: Vec::new(),
        })
    })
}

/// One leaf of a planned tree, with the plan item that declared it.
#[derive(Debug)]
pub struct ItemLeaf<'a, Node> {
    /// The leaf's arena index under `lusid_tree::FlatTree::from` (pre-order,
    /// branches and leaves both taking a slot).
    pub index: usize,
    /// The item's path, which is the path of each of its leaves.
    pub path: &'a PlanPath,
    /// The plan file the item is declared in.
    pub plan_id: &'a PlanId,
    /// Which of the item's leaves this is, counted from 0 in the tree's
    /// order.
    pub nth: usize,
    /// What the leaf holds.
    pub node: &'a Node,
}

/// Each leaf of a planned tree with its plan item, in the tree's order.
///
/// A leaf's item is the nearest node at or above it that a plan item
/// declared: the branch its atoms were expanded under in a tree of atoms,
/// the leaf itself in a tree of resource params. A leaf under no plan item
/// is left out, and a tree that [`plan`](crate::plan) made holds none.
pub fn item_leaves<Node>(tree: &PlanTree<Node>) -> Vec<ItemLeaf<'_, Node>> {
    struct Walk<'a, Node> {
        next_index: usize,
        /// The item the walk is inside, and how many of its leaves it has
        /// passed.
        item: Option<((&'a PlanPath, &'a PlanId), usize)>,
        leaves: Vec<ItemLeaf<'a, Node>>,
    }

    fn walk<'a, Node>(tree: &'a PlanTree<Node>, state: &mut Walk<'a, Node>) {
        let (Tree::Branch { meta, .. } | Tree::Leaf { meta, .. }) = tree;
        let index = state.next_index;
        state.next_index += 1;
        let outer = meta.item().map(|item| state.item.replace((item, 0)));
        match tree {
            Tree::Leaf { node, .. } => {
                if let Some(((path, plan_id), passed)) = &mut state.item {
                    state.leaves.push(ItemLeaf {
                        index,
                        path,
                        plan_id,
                        nth: *passed,
                        node,
                    });
                    *passed += 1;
                }
            }
            Tree::Branch { children, .. } => {
                for child in children {
                    walk(child, state);
                }
            }
        }
        if let Some(outer) = outer {
            state.item = outer;
        }
    }

    let mut state = Walk {
        next_index: 0,
        item: None,
        leaves: Vec::new(),
    };
    walk(tree, &mut state);
    state.leaves
}

/// Each leaf of a planned tree as an atom of its plan item, by the leaf's
/// arena index. [`item_leaves`] says which item a leaf is of.
pub fn item_atoms<Node>(tree: &PlanTree<Node>) -> BTreeMap<usize, ItemAtom> {
    item_leaves(tree)
        .into_iter()
        .map(|leaf| {
            let atom = ItemAtom {
                path: leaf.path.clone(),
                nth: leaf.nth,
            };
            (leaf.index, atom)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PlanId;
    use lusid_causality::compute_epochs;
    use lusid_operation::operations::file::FilePath;
    use lusid_resource::Resource;
    use lusid_resource::file::FileResource;
    use std::path::PathBuf;

    fn file_resource(path: &str) -> Resource {
        Resource::File(FileResource::Present {
            path: FilePath::new(path),
            sudo: false,
        })
    }

    fn plan_item_id(item: &str) -> PlanNodeId {
        PlanNodeId::PlanItem {
            path: item.parse().expect("the test's path is one"),
            plan_id: PlanId::Path(PathBuf::from("test.lusid")),
        }
    }

    /// `requires: [<branch-id>]` puts the requirer in a strictly-later epoch
    /// than every leaf inside the required branch. This is the foundation the
    /// apply layer's change-phase / on-change-phase ordering relies on.
    #[test]
    fn dependent_lands_strictly_after_plan_item_atoms() {
        let p = PlanTree::Branch {
            meta: PlanMeta {
                id: Some(plan_item_id("p")),
                ..PlanMeta::default()
            },
            children: vec![Tree::Leaf {
                meta: PlanMeta::default(),
                node: file_resource("/tmp/x"),
            }],
        };
        let b = PlanTree::Leaf {
            meta: PlanMeta {
                requires: vec![plan_item_id("p")],
                ..PlanMeta::default()
            },
            node: file_resource("/tmp/b"),
        };
        let root = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![p, b],
        };
        let causality = root.map(Some).map_meta(PlanMeta::to_causality);
        let epochs = compute_epochs(causality).expect("compute_epochs");

        let epoch_of = |needle: &str| -> usize {
            for (i, epoch) in epochs.iter().enumerate() {
                for resource in epoch {
                    if let Resource::File(FileResource::Present { path, sudo: _ }) = resource
                        && path.as_path() == std::path::Path::new(needle)
                    {
                        return i;
                    }
                }
            }
            panic!("did not find resource for {needle:?}");
        };
        let p_epoch = epoch_of("/tmp/x");
        let b_epoch = epoch_of("/tmp/b");
        assert!(
            b_epoch > p_epoch,
            "b's atom epoch ({b_epoch}) must be strictly later than p's ({p_epoch})",
        );
    }
}
