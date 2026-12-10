//! The check that each entry of an item's `requires` and `required_by`
//! names something in the tree.

use std::{collections::HashSet, fmt};

use thiserror::Error;

use lusid_tree::Tree;

use crate::{
    Atom, ItemPlace, PlanNodeId, PlanTree, Requirement,
    select::{resource_types, write_type_hint},
};

/// Hold that each entry of an item's `requires` and `required_by` names
/// something in `tree`: an `id` of the tree, or an id a node answers to,
/// which is what the epochs resolve an entry to.
///
/// `tree` is the tree of atoms [`merge_atoms`](crate::merge_atoms) makes,
/// in which an atom that a `requires` names by its key answers to it. The
/// entries checked are those a plan writes, on the node of the item that
/// holds them, so no such entry that passes here is refused by the epochs.
/// An id a resource gives its own parts is lusid's to get right, and is
/// left for the epochs.
///
/// Where several entries name nothing, the error is the first, in the
/// tree's order and each item's order of entries. It is boxed, as it holds
/// a key and a path and would make every `Ok` as large.
pub fn check_entries(tree: &PlanTree<Atom>) -> Result<(), Box<EntryNamesNothing>> {
    let mut named: HashSet<&PlanNodeId> = HashSet::new();
    let mut keys = Vec::new();
    let mut items = Vec::new();
    walk(tree, &mut |tree| {
        let (Tree::Branch { meta, .. } | Tree::Leaf { meta, .. }) = tree;
        named.extend(&meta.id);
        named.extend(&meta.answers_to);
        if let Tree::Leaf { node, .. } = tree {
            keys.push(&node.key);
        }
        if let Some((path, plan_id)) = meta.item() {
            let place = ItemPlace {
                path: path.clone(),
                plan_id: plan_id.clone(),
            };
            let requires = meta.requires.iter().map(|id| (EntryField::Requires, id));
            let required_by = meta
                .required_by
                .iter()
                .map(|id| (EntryField::RequiredBy, id));
            items.push((place, requires.chain(required_by)));
        }
    });

    for (place, entries) in items {
        for (field, id) in entries {
            if named.contains(id) {
                continue;
            }
            let entry = match id {
                PlanNodeId::PlanItem { path, .. } => Requirement::Sibling(path.item().clone()),
                PlanNodeId::Key(key) => Requirement::Key(key.clone()),
                PlanNodeId::Plan(_) | PlanNodeId::SubItem { .. } => {
                    debug_assert!(false, "a plan writes no entry that is {id}");
                    continue;
                }
            };
            return Err(Box::new(EntryNamesNothing {
                field,
                entry,
                place,
                types: resource_types(keys),
            }));
        }
    }
    Ok(())
}

/// Visit each node of `tree`, in the tree's order.
fn walk<'a, Node, Meta>(tree: &'a Tree<Node, Meta>, visit: &mut impl FnMut(&'a Tree<Node, Meta>)) {
    visit(tree);
    if let Tree::Branch { children, .. } = tree {
        for child in children {
            walk(child, visit);
        }
    }
}

/// The field of an item that an entry stands in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryField {
    /// `requires`: what the item waits on.
    Requires,

    /// `required_by`: what waits on the item.
    RequiredBy,
}

impl fmt::Display for EntryField {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            EntryField::Requires => write!(f, "requires"),
            EntryField::RequiredBy => write!(f, "required_by"),
        }
    }
}

/// An entry of an item's `requires` or `required_by` that names nothing:
/// no item beside the one that holds it has its `id`, or no atom of the
/// plan has its key.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub struct EntryNamesNothing {
    /// The field the entry stands in.
    pub field: EntryField,

    /// The entry, as the plan writes it.
    pub entry: Requirement,

    /// The item that holds the entry.
    pub place: ItemPlace,

    /// The resource type of every atom of the plan, each once, in order:
    /// what a key that names nothing is held against.
    pub types: Vec<String>,
}

impl fmt::Display for EntryNamesNothing {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            field,
            entry,
            place,
            types,
        } = self;
        write!(
            f,
            "the entry {entry} of the '{field}' of {place} names nothing: "
        )?;
        match entry {
            Requirement::Sibling(_) => write!(f, "no item beside {} has that id", place.path),
            Requirement::Key(key) => {
                write!(f, "no atom has that key")?;
                write_type_hint(f, key, types)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use lusid_operation::operations::file::FilePath;
    use lusid_resource::{Resource, apt::AptResource, file::FileResource};

    use super::*;
    use crate::{PlanId, PlanMeta, merge_atoms};

    fn item_id(path: &str, file: &str) -> PlanNodeId {
        PlanNodeId::PlanItem {
            path: path.parse().expect("the test's path is one"),
            plan_id: PlanId::Path(PathBuf::from(file)),
        }
    }

    fn key_id(key: &str) -> PlanNodeId {
        PlanNodeId::Key(key.parse().expect("the test's key is one"))
    }

    /// The item at `path` of `file`, with its entries, expanded into
    /// `atoms` as the worker expands one.
    fn item(
        path: &str,
        file: &str,
        requires: Vec<PlanNodeId>,
        required_by: Vec<PlanNodeId>,
        atoms: Vec<Resource>,
    ) -> PlanTree<Resource> {
        let leaves = atoms.into_iter().map(|node| PlanTree::Leaf {
            meta: PlanMeta::default(),
            node,
        });
        let meta = PlanMeta {
            id: Some(item_id(path, file)),
            requires,
            required_by,
            ..PlanMeta::default()
        };
        PlanTree::branch(meta, leaves)
    }

    fn root(children: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        PlanTree::branch(PlanMeta::default(), children)
    }

    /// Check the entries of `tree` once it is merged, as the worker does:
    /// only then does an atom that a `requires` names by key answer to it.
    fn check(tree: &PlanTree<Resource>) -> Result<(), Box<EntryNamesNothing>> {
        check_entries(&merge_atoms(tree).expect("the test's atoms agree"))
    }

    fn file(path: &str) -> Resource {
        Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            sudo: false,
        })
    }

    fn apt(package: &str) -> Resource {
        Resource::Apt(AptResource::Present {
            package: package.into(),
        })
    }

    /// `web`, a call of `web.lusid`, holds `root` and `index`, which
    /// requires `root`. `page`, in `plan.lusid`, has the entries given.
    fn plan(requires: Vec<PlanNodeId>, required_by: Vec<PlanNodeId>) -> PlanTree<Resource> {
        root(vec![
            item(
                "page",
                "plan.lusid",
                requires,
                required_by,
                vec![file("/web/page")],
            ),
            PlanTree::branch(
                PlanMeta {
                    id: Some(item_id("web", "plan.lusid")),
                    ..PlanMeta::default()
                },
                [
                    item("web/root", "web.lusid", vec![], vec![], vec![file("/web")]),
                    item(
                        "web/index",
                        "web.lusid",
                        vec![item_id("web/root", "web.lusid")],
                        vec![],
                        vec![file("/web/index")],
                    ),
                ],
            ),
        ])
    }

    #[test]
    fn an_entry_that_names_an_id_or_a_key_of_the_tree_passes() {
        let tree = plan(
            vec![item_id("web", "plan.lusid"), key_id("file:/web")],
            vec![],
        );
        assert_eq!(check(&tree), Ok(()));
    }

    #[test]
    fn a_key_no_atom_has_is_named_as_written_with_the_item_that_holds_it() {
        let tree = plan(vec![key_id("file:/nowhere")], vec![]);
        let error = check(&tree).expect_err("no atom has the key");
        assert_eq!(error.field, EntryField::Requires);
        assert_eq!(
            error.to_string(),
            "the entry file:/nowhere of the 'requires' of page in plan.lusid names nothing: \
             no atom has that key"
        );
    }

    #[test]
    fn a_key_of_a_type_no_atom_has_lists_the_types_the_plan_holds() {
        let mut tree = plan(vec![key_id("pacman:ngnix")], vec![]);
        let PlanTree::Branch { children, .. } = &mut tree else {
            unreachable!("the root is a branch");
        };
        children.push(item(
            "tools",
            "plan.lusid",
            vec![],
            vec![],
            vec![apt("curl")],
        ));
        let error = check(&tree).expect_err("no atom has the key");
        assert_eq!(
            error.to_string(),
            "the entry pacman:ngnix of the 'requires' of page in plan.lusid names nothing: \
             no atom has that key, and the plan holds none of the type pacman, only of apt, file"
        );
    }

    #[test]
    fn a_key_in_a_plan_with_no_atom_says_so() {
        let tree = root(vec![item(
            "page",
            "plan.lusid",
            vec![key_id("apt:curl")],
            vec![],
            vec![],
        )]);
        let error = check(&tree).expect_err("no atom has the key");
        assert_eq!(
            error.to_string(),
            "the entry apt:curl of the 'requires' of page in plan.lusid names nothing: \
             no atom has that key, and the plan holds no atom"
        );
    }

    /// `root` is an `id` of `web.lusid`, at the path `web/root`. From
    /// `page`, in the root plan, it names `root` at the root, which no
    /// item has.
    #[test]
    fn an_id_no_item_beside_this_one_has_is_named_as_written() {
        let tree = plan(vec![item_id("root", "plan.lusid")], vec![]);
        let error = check(&tree).expect_err("no item beside page is root");
        assert_eq!(
            error.to_string(),
            "the entry root of the 'requires' of page in plan.lusid names nothing: \
             no item beside page has that id"
        );
    }

    #[test]
    fn a_required_by_entry_that_names_nothing_reads_the_same_way() {
        let tree = plan(vec![], vec![item_id("ghost", "plan.lusid")]);
        let error = check(&tree).expect_err("no item beside page is ghost");
        assert_eq!(error.field, EntryField::RequiredBy);
        assert_eq!(
            error.to_string(),
            "the entry ghost of the 'required_by' of page in plan.lusid names nothing: \
             no item beside page has that id"
        );
    }

    /// The nested item's path and file are named, and the first entry
    /// that names nothing, in the tree's order, is the one given.
    #[test]
    fn the_first_entry_in_the_tree_s_order_is_named_with_its_item_s_path_and_file() {
        let mut tree = plan(vec![], vec![]);
        let PlanTree::Branch { children, .. } = &mut tree else {
            unreachable!("the root is a branch");
        };
        let PlanTree::Branch { children: web, .. } = &mut children[1] else {
            unreachable!("web is a branch");
        };
        let PlanTree::Branch { meta, .. } = &mut web[1] else {
            unreachable!("web/index is a branch");
        };
        meta.requires = vec![item_id("web/gone", "web.lusid"), key_id("apt:curl")];
        children.push(item(
            "later",
            "plan.lusid",
            vec![item_id("missing", "plan.lusid")],
            vec![],
            vec![],
        ));
        let error = check(&tree).expect_err("web/index requires gone");
        assert_eq!(
            error.to_string(),
            "the entry gone of the 'requires' of web/index in web.lusid names nothing: \
             no item beside web/index has that id"
        );
    }
}
