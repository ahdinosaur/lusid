use lusid_tree::Tree;

/// A [`Tree`] whose metadata carries dependency information for epoch scheduling.
pub type CausalityTree<Node, NodeId = String> = Tree<Node, CausalityMeta<NodeId>>;

/// Dependency metadata attached to every node.
///
/// - `id`: an optional label that other nodes can reference via `requires` / `required_by`.
///   Must be unique across the tree.
/// - `requires`: ids this node depends on (this node runs after those).
/// - `required_by`: ids that depend on this node (those run after this one).
/// - `answers_to`: ids that name this node beside its own. A `requires` or
///   `required_by` entry that names one of them names this node too, along with
///   whatever else the id names. Such an id need not be any node's `id`, and is
///   not held unique. It lets one leaf stand in two groups, which nesting cannot.
///
/// When set on a branch, the dependency applies transitively to every descendant leaf,
/// and the branch id acts as a group reference - requiring a branch id means requiring
/// all leaves within it. A branch's `answers_to` goes to every descendant leaf too.
#[derive(Debug, Clone)]
pub struct CausalityMeta<NodeId> {
    pub id: Option<NodeId>,
    pub requires: Vec<NodeId>,
    pub required_by: Vec<NodeId>,
    pub answers_to: Vec<NodeId>,
}

impl<NodeId> Default for CausalityMeta<NodeId> {
    fn default() -> Self {
        Self {
            id: None,
            requires: Vec::new(),
            required_by: Vec::new(),
            answers_to: Vec::new(),
        }
    }
}

impl<NodeId> CausalityMeta<NodeId> {
    pub fn id(id: NodeId) -> Self {
        Self {
            id: Some(id),
            ..Self::default()
        }
    }

    pub fn requires(requires: Vec<NodeId>) -> Self {
        Self {
            requires,
            ..Self::default()
        }
    }

    pub fn required_by(required_by: Vec<NodeId>) -> Self {
        Self {
            required_by,
            ..Self::default()
        }
    }
}
