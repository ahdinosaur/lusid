//! The atoms of a tree by key, and the check that atoms of one key agree.

use std::{collections::BTreeMap, fmt};

use lusid_resource::{AtomKey, Resource};
use thiserror::Error;

use crate::{ItemLeaf, PlanId, PlanPath, PlanTree, item_leaves};

/// The atoms of a tree of atoms by key: under each key, every atom that has
/// it, in the tree's order. Two atoms under one key manage one thing.
/// [`check_keys`] holds that they agree, and
/// [`merge_atoms`](crate::merge_atoms) makes one atom of them.
pub fn atoms_by_key(tree: &PlanTree<Resource>) -> BTreeMap<AtomKey, Vec<ItemLeaf<'_, Resource>>> {
    let mut by_key: BTreeMap<AtomKey, Vec<ItemLeaf<'_, Resource>>> = BTreeMap::new();
    for atom in item_leaves(tree) {
        by_key
            .entry(atom.node.key(atom.path))
            .or_default()
            .push(atom);
    }
    by_key
}

/// Hold that the atoms of each key agree: every atom of one key is equal
/// to every other, as [`Resource`] says two atoms are.
///
/// Where the atoms of several keys differ, the error is the conflict whose
/// first atom stands first in the tree.
pub fn check_keys(tree: &PlanTree<Resource>) -> Result<(), KeyConflict> {
    let conflict = atoms_by_key(tree)
        .into_iter()
        .filter(|(_, atoms)| atoms.iter().any(|atom| atom.node != atoms[0].node))
        .min_by_key(|(_, atoms)| atoms[0].index);
    match conflict {
        None => Ok(()),
        Some((key, atoms)) => Err(KeyConflict {
            key,
            places: atoms.iter().map(ItemPlace::of).collect(),
        }),
    }
}

/// Atoms of one key that want different things: two or more items manage
/// one thing, and do not agree on it.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub struct KeyConflict {
    /// The key the atoms share.
    pub key: AtomKey,

    /// The item of each atom of the key, in the tree's order, those that
    /// agree with another among them. Two items of one path are two
    /// places.
    pub places: Vec<ItemPlace>,
}

impl fmt::Display for KeyConflict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let places: Vec<String> = self.places.iter().map(ItemPlace::to_string).collect();
        write!(
            f,
            "items that declare {} want different things for it: {}",
            self.key,
            places.join(", ")
        )
    }
}

/// Where a plan item is declared: its path, and its plan file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemPlace {
    /// The item's path.
    pub path: PlanPath,

    /// The plan file the item stands in.
    pub plan_id: PlanId,
}

impl ItemPlace {
    fn of<Node>(leaf: &ItemLeaf<'_, Node>) -> Self {
        Self {
            path: leaf.path.clone(),
            plan_id: leaf.plan_id.clone(),
        }
    }

    /// The plan file, named as a plan error names its file.
    pub fn file(&self) -> String {
        self.plan_id.name()
    }
}

impl fmt::Display for ItemPlace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} in {}", self.path, self.file())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use lusid_operation::operations::file::{FileMode, FilePath};
    use lusid_params::SourceName;
    use lusid_resource::{apt::AptResource, file::FileResource};

    use super::*;
    use crate::{PlanMeta, PlanNodeId};

    fn plan_item(path: &str, file: &str) -> PlanMeta {
        PlanMeta {
            id: Some(PlanNodeId::PlanItem {
                path: path.parse().expect("the test's path is one"),
                plan_id: PlanId::Path(PathBuf::from(file)),
            }),
            ..PlanMeta::default()
        }
    }

    /// The item at `path` of `file`, expanded into `atoms` as the worker
    /// expands one.
    fn item(path: &str, file: &str, atoms: Vec<Resource>) -> PlanTree<Resource> {
        let leaves = atoms.into_iter().map(|node| PlanTree::Leaf {
            meta: PlanMeta::default(),
            node,
        });
        PlanTree::branch(plan_item(path, file), leaves)
    }

    fn root(children: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        PlanTree::branch(PlanMeta::default(), children)
    }

    fn sourced(source: &str) -> Resource {
        Resource::File(FileResource::Sourced {
            mode: None,
            owner: Default::default(),
            source: SourceName::Outside(source.into()),
            path: FilePath::new("/etc/motd"),
            is_secret: false,
            sudo: false,
        })
    }

    fn mode(mode: u32) -> Resource {
        Resource::File(FileResource::Mode {
            path: FilePath::new("/etc/motd"),
            mode: FileMode::new(mode),
            sudo: false,
        })
    }

    fn apt(package: &str) -> Resource {
        Resource::Apt(AptResource::Present {
            package: package.into(),
        })
    }

    fn places(conflict: &KeyConflict) -> Vec<String> {
        conflict.places.iter().map(ItemPlace::to_string).collect()
    }

    #[test]
    fn atoms_are_grouped_by_key_in_the_tree_s_order_each_with_its_item() {
        let tree = root(vec![
            item("motd", "/p/plan.lusid", vec![sourced("/p/a"), mode(0o644)]),
            PlanTree::branch(
                plan_item("web", "/p/plan.lusid"),
                [
                    item("web/motd", "/p/web.lusid", vec![sourced("/p/a")]),
                    item("web/tools", "/p/web.lusid", vec![apt("curl")]),
                ],
            ),
        ]);

        let by_key: Vec<(String, Vec<(usize, String)>)> = atoms_by_key(&tree)
            .into_iter()
            .map(|(key, atoms)| {
                let atoms = atoms
                    .iter()
                    .map(|atom| (atom.index, ItemPlace::of(atom).to_string()))
                    .collect();
                (key.to_string(), atoms)
            })
            .collect();
        let at = |index, place: &str| (index, place.to_string());
        assert_eq!(
            by_key,
            [
                (
                    "apt:curl".to_string(),
                    vec![at(8, "web/tools in /p/web.lusid")]
                ),
                (
                    "file:/etc/motd".to_string(),
                    vec![
                        at(2, "motd in /p/plan.lusid"),
                        at(6, "web/motd in /p/web.lusid")
                    ]
                ),
                (
                    "file.mode:/etc/motd".to_string(),
                    vec![at(3, "motd in /p/plan.lusid")]
                ),
            ]
        );
        assert_eq!(check_keys(&tree), Ok(()));
    }

    #[test]
    fn atoms_of_one_key_that_differ_are_a_conflict_that_names_every_item_that_declares_the_key() {
        let tree = root(vec![
            item("motd", "/p/plan.lusid", vec![sourced("/p/a"), mode(0o644)]),
            item("again", "/p/plan.lusid", vec![sourced("/p/a")]),
            PlanTree::branch(
                plan_item("web", "/p/plan.lusid"),
                [item("web/motd", "/p/web.lusid", vec![sourced("/p/b")])],
            ),
        ]);

        let conflict = check_keys(&tree).expect_err("two sources for one file");

        assert_eq!(conflict.key.to_string(), "file:/etc/motd");
        assert_eq!(
            places(&conflict),
            [
                "motd in /p/plan.lusid",
                "again in /p/plan.lusid",
                "web/motd in /p/web.lusid"
            ]
        );
        assert_eq!(
            conflict.to_string(),
            "items that declare file:/etc/motd want different things for it: \
             motd in /p/plan.lusid, again in /p/plan.lusid, web/motd in /p/web.lusid"
        );
    }

    /// One aspect of a thing is a key of its own, so two items that agree
    /// on a file's content and not on its mode conflict on the mode alone.
    #[test]
    fn the_conflict_is_over_the_one_key_whose_atoms_differ() {
        let tree = root(vec![
            item("one", "/p/plan.lusid", vec![sourced("/p/a"), mode(0o644)]),
            item("other", "/p/plan.lusid", vec![sourced("/p/a"), mode(0o600)]),
        ]);

        let conflict = check_keys(&tree).expect_err("two modes for one file");

        assert_eq!(conflict.key.to_string(), "file.mode:/etc/motd");
        assert_eq!(
            places(&conflict),
            ["one in /p/plan.lusid", "other in /p/plan.lusid"]
        );
    }

    /// The keys are held in their own order, `file:/etc/motd` before
    /// `file.mode:/etc/motd`, whatever the tree's. The conflict named is
    /// the one a reader of the plan meets first.
    #[test]
    fn of_two_conflicts_the_one_that_stands_first_in_the_tree_is_named() {
        let tree = root(vec![
            item("one", "/p/plan.lusid", vec![sourced("/p/a"), mode(0o644)]),
            item("other", "/p/plan.lusid", vec![mode(0o600), sourced("/p/b")]),
        ]);
        let keys: Vec<String> = atoms_by_key(&tree).keys().map(AtomKey::to_string).collect();
        assert_eq!(keys, ["file:/etc/motd", "file.mode:/etc/motd"]);

        let swapped = root(vec![
            item("one", "/p/plan.lusid", vec![mode(0o644), sourced("/p/a")]),
            item("other", "/p/plan.lusid", vec![mode(0o600), sourced("/p/b")]),
        ]);

        let first = check_keys(&tree).expect_err("the content and the mode both differ");
        assert_eq!(first.key.to_string(), "file:/etc/motd");
        let first = check_keys(&swapped).expect_err("the content and the mode both differ");
        assert_eq!(first.key.to_string(), "file.mode:/etc/motd");
    }

    /// Two items of one path are a mistake of their own, which the epochs
    /// refuse after this check. Here they are two places.
    #[test]
    fn two_items_of_one_path_that_differ_are_two_places() {
        let tree = root(vec![
            item("motd", "/p/plan.lusid", vec![sourced("/p/a")]),
            item("motd", "/p/plan.lusid", vec![sourced("/p/b")]),
        ]);

        let conflict = check_keys(&tree).expect_err("two sources for one file");

        assert_eq!(
            places(&conflict),
            ["motd in /p/plan.lusid", "motd in /p/plan.lusid"]
        );
    }

    /// One item may make two atoms of one key, as a list that names one
    /// package twice does. They are equal, so they are no conflict.
    #[test]
    fn two_equal_atoms_of_one_item_are_no_conflict() {
        let tree = root(vec![item(
            "tools",
            "/p/plan.lusid",
            vec![apt("curl"), apt("curl")],
        )]);

        assert_eq!(check_keys(&tree), Ok(()));
    }
}
