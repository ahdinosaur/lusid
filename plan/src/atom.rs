//! An atom with its names: its key, and the path of each item that
//! declares it.

use serde::{Deserialize, Serialize};

use lusid_resource::{AtomKey, Resource};
use lusid_tree::Tree;

use crate::{PlanPath, PlanTree};

/// An atom as a tree of atoms names it: what it is on the machine, where
/// the plan declares it, and what the plan asks of it.
///
/// The key and the paths hold from run to run of one plan, and for every
/// other atom where an item is added or dropped. An atom's place in the
/// tree does not.
///
/// On the wire: `{"key":"apt:curl","paths":["web/tools"],"resource":{...}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Atom {
    /// What the atom is on the machine.
    pub key: AtomKey,

    /// The path of each plan item that declares the atom, in the tree's
    /// order. Never empty.
    pub paths: Vec<PlanPath>,

    /// What the plan asks of the thing.
    pub resource: Resource,
}

impl Atom {
    /// The atom the item at `path` declares as `resource`.
    pub fn of(resource: Resource, path: PlanPath) -> Self {
        Self {
            key: resource.key(&path),
            paths: vec![path],
            resource,
        }
    }
}

/// Give each atom of a tree of atoms its names. The tree keeps its shape,
/// so a node's arena index is the same in both.
///
/// An atom's item is the nearest node at or above it that a plan item
/// declared, as [`item_leaves`](crate::item_leaves) has it. Two atoms of
/// one key stay two atoms, each with its own item's path.
///
/// # Panics
///
/// On an atom under no plan item. A tree that [`plan`](crate::plan) made
/// and the worker expanded holds none.
pub fn name_atoms(tree: PlanTree<Resource>) -> PlanTree<Atom> {
    fn walk(tree: PlanTree<Resource>, outer: Option<&PlanPath>) -> PlanTree<Atom> {
        match tree {
            Tree::Branch { meta, children } => {
                let item = meta.item_path().or(outer).cloned();
                let children = children
                    .into_iter()
                    .map(|child| walk(child, item.as_ref()))
                    .collect();
                Tree::Branch { meta, children }
            }
            Tree::Leaf { meta, node } => {
                let path = meta
                    .item_path()
                    .or(outer)
                    .expect("every atom of a planned tree is under a plan item")
                    .clone();
                Tree::Leaf {
                    meta,
                    node: Atom::of(node, path),
                }
            }
        }
    }

    walk(tree, None)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use lusid_operation::operations::file::{FileMode, FilePath};
    use lusid_resource::{
        apt::AptResource,
        command::{CommandResource, CommandStatus},
        file::FileResource,
    };
    use lusid_tree::FlatTree;

    use super::*;
    use crate::{PlanId, PlanMeta, PlanNodeId, item_atoms};

    fn plan_item(path: &str) -> PlanMeta {
        PlanMeta {
            id: Some(PlanNodeId::PlanItem {
                path: path.parse().expect("the test's path is one"),
                plan_id: PlanId::Path(PathBuf::from("/p/plan.lusid")),
            }),
            ..PlanMeta::default()
        }
    }

    /// The item at `path`, expanded into `atoms` as the worker expands one.
    fn item(path: &str, atoms: Vec<Resource>) -> PlanTree<Resource> {
        let leaves = atoms.into_iter().map(|node| PlanTree::Leaf {
            meta: PlanMeta::default(),
            node,
        });
        PlanTree::branch(plan_item(path), leaves)
    }

    fn present() -> Resource {
        Resource::File(FileResource::Present {
            path: FilePath::new("/etc/motd"),
            sudo: false,
        })
    }

    fn mode() -> Resource {
        Resource::File(FileResource::Mode {
            path: FilePath::new("/etc/motd"),
            mode: FileMode::new(0o644),
            sudo: false,
        })
    }

    fn apt(package: &str) -> Resource {
        Resource::Apt(AptResource {
            package: package.into(),
        })
    }

    fn command() -> Resource {
        Resource::Command(CommandResource {
            status: CommandStatus::Install,
            is_installed: None,
            install: Some("true".into()),
            uninstall: None,
            sudo: false,
        })
    }

    /// Each atom of `tree` by its arena index, as its written key and its
    /// written paths.
    fn names(tree: PlanTree<Atom>) -> Vec<(usize, String, Vec<String>)> {
        FlatTree::from(tree)
            .nodes_indexed()
            .filter_map(|(index, node)| match node {
                lusid_tree::FlatTreeNode::Leaf { node, .. } => Some((
                    index,
                    node.key.to_string(),
                    node.paths.iter().map(PlanPath::to_string).collect(),
                )),
                lusid_tree::FlatTreeNode::Branch { .. } => None,
            })
            .collect()
    }

    #[test]
    fn each_atom_gets_its_key_and_the_path_of_its_item_where_it_stood() {
        let tree = PlanTree::branch(
            PlanMeta::default(),
            [
                item("motd", vec![present(), mode()]),
                PlanTree::branch(
                    plan_item("web"),
                    [
                        item("web/tools", vec![apt("curl")]),
                        item("web/migrate", vec![command()]),
                    ],
                ),
            ],
        );
        let items: Vec<(usize, String)> = item_atoms(&tree)
            .into_iter()
            .map(|(index, atom)| (index, atom.path.to_string()))
            .collect();

        let names = names(name_atoms(tree));

        let name = |index, key: &str, path: &str| (index, key.to_string(), vec![path.to_string()]);
        assert_eq!(
            names,
            [
                name(2, "file:/etc/motd", "motd"),
                name(3, "file.mode:/etc/motd", "motd"),
                name(6, "apt:curl", "web/tools"),
                // Nothing on the machine names a command, so its path does.
                name(8, "command:web/migrate", "web/migrate"),
            ]
        );
        // The tree kept its shape, and each atom's item is the one
        // `item_atoms` gives it.
        let named: Vec<(usize, String)> = names
            .into_iter()
            .map(|(index, _, paths)| (index, paths.join(" ")))
            .collect();
        assert_eq!(named, items);
    }

    #[test]
    fn two_atoms_of_one_key_stay_two_atoms_each_with_its_own_path() {
        let tree = PlanTree::branch(
            PlanMeta::default(),
            [
                item("tools", vec![apt("curl"), apt("curl")]),
                item("more", vec![apt("curl")]),
            ],
        );

        let names = names(name_atoms(tree));

        let name = |index, path: &str| (index, "apt:curl".to_string(), vec![path.to_string()]);
        assert_eq!(names, [name(2, "tools"), name(3, "tools"), name(5, "more")]);
    }

    #[test]
    fn an_atom_goes_on_the_wire_as_its_key_its_paths_and_its_resource() {
        let atom = Atom::of(apt("curl"), "web/tools".parse().expect("a path"));

        let wire = serde_json::to_value(&atom).expect("an atom encodes");

        assert_eq!(
            wire,
            serde_json::json!({
                "key": "apt:curl",
                "paths": ["web/tools"],
                "resource": { "Apt": { "package": "curl" } },
            })
        );
        let read: Atom = serde_json::from_value(wire).expect("an atom decodes");
        assert_eq!(read, atom);
    }
}
