//! The merge of equal atoms: the atoms of one key become one atom that
//! lists the path of every item that declares it.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use thiserror::Error;

use lusid_causality::{EpochError, compute_epochs};
use lusid_resource::{AtomKey, Resource};
use lusid_tree::{FlatTree, FlatTreeNode, Tree};

use crate::{
    Atom, KeyConflict, PlanMeta, PlanNodeId, PlanPath, PlanTree, atoms_by_key, check_keys,
    item_leaves,
};

/// Name each atom of a tree of atoms, and make one atom of the atoms of
/// each key. In the tree it returns a key names one atom, which is probed
/// once and changed once.
///
/// The one atom stands where the first of its key stood in `tree`, and
/// lists every item that declares it. The others are dropped, and their
/// items' branches stay, with their ids and their handlers, so the tree
/// keeps its shape where nothing was merged. What the one atom keeps of
/// each place it was declared at:
///
/// - It waits on everything that place waited on, and whatever was to
///   wait for that place waits for it.
/// - It answers to each id that named that place: the dropped atom's own,
///   which an atom beside it may require, as a file's mode requires its
///   content, and the id of each branch above it, its item's among them.
///   So whatever requires one of its items waits on it.
///
/// An atom that a `requires` names by its key answers to that key,
/// [`PlanNodeId::Key`], so the item that holds the entry waits on the atom
/// wherever in the tree it is declared. A key that no atom has gets no
/// answer here: [`check_entries`](crate::check_entries) refuses the entry
/// that names it, as it refuses an `id` that no item beside it has.
///
/// An atom that writes a file is told what that file's mode, user and
/// group atoms ask, where the tree holds them ([`Resource::told`]),
/// whichever of its items declared each. It is told once the atoms of each
/// key are known to agree, so two items agree on a file's content whether
/// or not each of them names a mode, a user or a group.
///
/// # Errors
///
/// - [`MergeError::KeyConflict`] where the atoms of one key differ, as
///   [`check_keys`] says. Atoms that are equal have nothing to choose
///   between.
/// - [`MergeError::Cycle`] where the order has a cycle that `tree` as it
///   was declared does not have. An order that is wrong as declared is no
///   error here: [`check_entries`](crate::check_entries) refuses an entry
///   that names nothing, and the epochs a cycle.
///
/// # Panics
///
/// On an atom under no plan item. A tree that [`plan`](crate::plan) made
/// and the worker expanded holds none.
pub fn merge_atoms(tree: &PlanTree<Resource>) -> Result<PlanTree<Atom>, MergeError> {
    check_keys(tree)?;

    // The cycle check below orders the declared tree, so the declared
    // tree needs these answers too.
    let tree = &answering_to_required_keys(tree);
    let nodes = nodes_by_index(tree);
    // From a node up to the root, the node first.
    let up = |index: usize| std::iter::successors(Some(index), |&at| nodes[at].1);

    // What each leaf becomes, by its arena index: the atom of its key, or
    // `None` for a leaf that is dropped, since the first of its key stands
    // for it.
    let mut fates: BTreeMap<usize, Option<Kept>> = BTreeMap::new();
    let mut merged_keys: BTreeSet<AtomKey> = BTreeSet::new();
    let by_key = atoms_by_key(tree);
    // What each atom that writes a file is to land it with, by that atom's
    // key: the atoms of a key agree, so the first speaks for all.
    let mut told: BTreeMap<AtomKey, Vec<_>> = BTreeMap::new();
    for (writer, aspect) in by_key
        .values()
        .filter_map(|leaves| leaves[0].node.aspect_of_its_thing())
    {
        told.entry(writer).or_default().push(aspect);
    }
    for (key, leaves) in by_key {
        let first = &leaves[0];
        let above_first: BTreeSet<usize> = up(first.index).collect();
        let mut paths = vec![first.path.clone()];
        let mut joined = Joined::default();
        for other in &leaves[1..] {
            if !paths.contains(other.path) {
                paths.push(other.path.clone());
            }
            // What holds at the other place and not at the first: the
            // dropped atom's own meta, and that of each branch above it
            // that is not above the first too.
            for index in up(other.index).take_while(|index| !above_first.contains(index)) {
                let meta = nodes[index].0;
                joined.answers_to.extend(meta.id.iter().cloned());
                joined.answers_to.extend(meta.answers_to.iter().cloned());
                joined.requires.extend(meta.requires.iter().cloned());
                joined.required_by.extend(meta.required_by.iter().cloned());
            }
            fates.insert(other.index, None);
        }
        if leaves.len() > 1 {
            merged_keys.insert(key.clone());
        }
        let aspects = told.remove(&key).into_iter().flatten();
        let resource = aspects.fold(first.node.clone(), Resource::told);
        let atom = Atom {
            key,
            paths,
            resource,
        };
        fates.insert(first.index, Some(Kept { atom, joined }));
    }

    let merged = rebuild(tree, &mut 0, &mut fates).expect("the root of a tree is never dropped");
    if merged_keys.is_empty() {
        return Ok(merged);
    }

    // A cycle of the merged tree that the declared tree has too is the
    // plan's own, and is left for the epochs to refuse.
    if let Some(on_cycle) = cycle_of(&merged)
        && cycle_of(tree).is_none()
    {
        let leaves = leaves(&merged);
        let atoms: Vec<(AtomKey, Vec<PlanPath>)> = on_cycle
            .into_iter()
            .map(|nth| leaves[nth])
            .filter(|atom| merged_keys.contains(&atom.key))
            .map(|atom| (atom.key.clone(), atom.paths.clone()))
            .collect();
        debug_assert!(
            !atoms.is_empty(),
            "a cycle the declared tree lacks runs through a merged atom",
        );
        return Err(MergeCycle { atoms }.into());
    }
    Ok(merged)
}

/// `tree` with each atom that a `requires` names by its key answering to
/// that key. Every atom of such a key answers to it, so the one atom they
/// become does.
fn answering_to_required_keys(tree: &PlanTree<Resource>) -> PlanTree<Resource> {
    let required: BTreeSet<&AtomKey> = nodes_by_index(tree)
        .into_iter()
        .flat_map(|(meta, _)| &meta.requires)
        .filter_map(|id| match id {
            PlanNodeId::Key(key) => Some(key),
            _ => None,
        })
        .collect();
    let mut answering = FlatTree::from(tree.clone());
    for leaf in item_leaves(tree) {
        let key = leaf.node.key(leaf.path);
        if required.contains(&key)
            && let Ok(FlatTreeNode::Leaf { meta, .. }) = answering.get_mut(leaf.index)
        {
            meta.answers_to.push(PlanNodeId::Key(key));
        }
    }
    answering.into()
}

/// The atom of a key, with what the dropped atoms of that key bring to its
/// meta.
struct Kept {
    atom: Atom,
    joined: Joined,
}

/// What the places of its dropped atoms add to a kept atom's meta.
#[derive(Default)]
struct Joined {
    requires: Vec<PlanNodeId>,
    required_by: Vec<PlanNodeId>,
    answers_to: Vec<PlanNodeId>,
}

/// Each node's meta and its parent's arena index, by the node's own arena
/// index: pre-order, as `lusid_tree::FlatTree::from` numbers a tree.
fn nodes_by_index(tree: &PlanTree<Resource>) -> Vec<(&PlanMeta, Option<usize>)> {
    fn walk<'a>(
        tree: &'a PlanTree<Resource>,
        parent: Option<usize>,
        nodes: &mut Vec<(&'a PlanMeta, Option<usize>)>,
    ) {
        let (Tree::Branch { meta, .. } | Tree::Leaf { meta, .. }) = tree;
        let index = nodes.len();
        nodes.push((meta, parent));
        if let Tree::Branch { children, .. } = tree {
            for child in children {
                walk(child, Some(index), nodes);
            }
        }
    }

    let mut nodes = Vec::new();
    walk(tree, None, &mut nodes);
    nodes
}

/// The tree with each leaf as `fates` has it, or `None` for a leaf that is
/// dropped. `next` is the arena index of `tree`'s root in the declared
/// tree.
fn rebuild(
    tree: &PlanTree<Resource>,
    next: &mut usize,
    fates: &mut BTreeMap<usize, Option<Kept>>,
) -> Option<PlanTree<Atom>> {
    let index = *next;
    *next += 1;
    match tree {
        Tree::Branch { meta, children } => Some(Tree::Branch {
            meta: meta.clone(),
            children: children
                .iter()
                .filter_map(|child| rebuild(child, next, fates))
                .collect(),
        }),
        Tree::Leaf { meta, .. } => {
            let Kept { atom, joined } = fates
                .remove(&index)
                .expect("every atom of a planned tree is under a plan item")?;
            let mut meta = meta.clone();
            join(&mut meta.requires, joined.requires);
            join(&mut meta.required_by, joined.required_by);
            join(&mut meta.answers_to, joined.answers_to);
            Some(Tree::Leaf { meta, node: atom })
        }
    }
}

/// Add each id of `more` that `ids` does not hold yet.
fn join(ids: &mut Vec<PlanNodeId>, more: Vec<PlanNodeId>) {
    for id in more {
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
}

/// The leaves on a cycle of `tree`'s order, where it has one, each by its
/// place among the tree's leaves. `None` where the leaves have an order,
/// and where the order is refused for an id.
fn cycle_of<Node>(tree: &PlanTree<Node>) -> Option<Vec<usize>>
where
    Node: fmt::Debug + Clone,
{
    let causality = tree.clone().map(Some).map_meta(PlanMeta::to_causality);
    match compute_epochs(causality) {
        Err(EpochError::CycleDetected { on_cycle, .. }) => Some(on_cycle),
        _ => None,
    }
}

/// The atoms of `tree`, in the tree's order.
fn leaves(tree: &PlanTree<Atom>) -> Vec<&Atom> {
    match tree {
        Tree::Leaf { node, .. } => vec![node],
        Tree::Branch { children, .. } => children.iter().flat_map(leaves).collect(),
    }
}

/// Why a tree of atoms could not be merged.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MergeError {
    /// The atoms of one key differ, so there is no one atom to make of
    /// them.
    #[error("{0}")]
    KeyConflict(#[from] KeyConflict),

    /// The atoms agree, and as one atom the plan's order has a cycle.
    #[error("{0}")]
    Cycle(#[from] MergeCycle),
}

/// Items that agree on a key and cannot be one atom: as one atom, the
/// plan's order puts it before something it waits on. One of the items
/// requires another, or something between them does.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub struct MergeCycle {
    /// Each merged atom on the cycle, in the tree's order: its key, and
    /// the path of each item that declares it.
    pub atoms: Vec<(AtomKey, Vec<PlanPath>)>,
}

impl fmt::Display for MergeCycle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let atoms: Vec<String> = self
            .atoms
            .iter()
            .map(|(key, paths)| {
                let paths: Vec<String> = paths.iter().map(PlanPath::to_string).collect();
                format!("{key} (declared by {})", paths.join(", "))
            })
            .collect();
        write!(
            f,
            "items that agree on a key are one atom, and the plan's order then has a cycle, \
             through {}",
            atoms.join("; ")
        )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use lusid_operation::operations::file::{FileGroup, FileMode, FileOwner, FilePath, FileUser};
    use lusid_resource::{
        apt::AptResource,
        command::{CommandResource, CommandStatus},
        file::FileResource,
    };

    use super::*;
    use crate::{PlanId, SubItemScope};

    fn item_id(path: &str) -> PlanNodeId {
        PlanNodeId::PlanItem {
            path: path.parse().expect("the test's path is one"),
            plan_id: PlanId::Path(PathBuf::from("/p/plan.lusid")),
        }
    }

    /// An id an item at `path` gives one of its own atoms.
    fn atom_id(path: &str, id: &str) -> PlanNodeId {
        PlanNodeId::SubItem {
            scope: SubItemScope::Atoms(path.parse().expect("the test's path is one")),
            item_id: id.to_string(),
        }
    }

    fn leaf(meta: PlanMeta, node: Resource) -> PlanTree<Resource> {
        PlanTree::Leaf { meta, node }
    }

    /// The item at `path`, which requires the items at `requires`, expanded
    /// into `atoms` as the worker expands one.
    fn item(path: &str, requires: &[&str], atoms: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        let meta = PlanMeta {
            id: Some(item_id(path)),
            requires: requires.iter().copied().map(item_id).collect(),
            ..PlanMeta::default()
        };
        PlanTree::branch(meta, atoms)
    }

    fn root(children: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        PlanTree::branch(PlanMeta::default(), children)
    }

    fn file(path: &str) -> PlanTree<Resource> {
        let resource = Resource::File(FileResource::Present {
            mode: None,
            owner: FileOwner::default(),
            path: FilePath::new(path),
            sudo: false,
        });
        leaf(PlanMeta::default(), resource)
    }

    fn mode(path: &str) -> Resource {
        Resource::File(FileResource::Mode {
            path: FilePath::new(path),
            mode: FileMode::new(0o644),
            sudo: false,
        })
    }

    fn apt(package: &str) -> PlanTree<Resource> {
        let resource = Resource::Apt(AptResource::Present {
            package: package.into(),
        });
        leaf(PlanMeta::default(), resource)
    }

    fn command() -> PlanTree<Resource> {
        let resource = Resource::Command(CommandResource {
            status: CommandStatus::Install,
            is_installed: "true".into(),
            install: Some("true".into()),
            uninstall: None,
            sudo: false,
        });
        leaf(PlanMeta::default(), resource)
    }

    /// Each atom of `tree` by its arena index, as its written key and its
    /// written paths.
    fn names(tree: &PlanTree<Atom>) -> Vec<(usize, String, Vec<String>)> {
        FlatTree::from(tree.clone())
            .nodes_indexed()
            .filter_map(|(index, node)| match node {
                FlatTreeNode::Leaf { node, .. } => Some((
                    index,
                    node.key.to_string(),
                    node.paths.iter().map(PlanPath::to_string).collect(),
                )),
                FlatTreeNode::Branch { .. } => None,
            })
            .collect()
    }

    fn name(index: usize, key: &str, paths: &[&str]) -> (usize, String, Vec<String>) {
        let paths = paths.iter().map(|path| path.to_string()).collect();
        (index, key.to_string(), paths)
    }

    /// The epochs of `tree`, each as its atoms' written keys, sorted: the
    /// order within an epoch says nothing.
    fn epochs(tree: &PlanTree<Atom>) -> Vec<Vec<String>> {
        let causality = tree
            .clone()
            .map(|atom| Some(atom.key.to_string()))
            .map_meta(PlanMeta::to_causality);
        let mut epochs = compute_epochs(causality).expect("the merged tree has an order");
        epochs.iter_mut().for_each(|epoch| epoch.sort());
        epochs
    }

    #[test]
    fn where_no_two_atoms_have_one_key_each_atom_gets_its_names_where_it_stood() {
        let tree = root(vec![
            item(
                "motd",
                &[],
                vec![
                    file("/etc/motd"),
                    leaf(PlanMeta::default(), mode("/etc/motd")),
                ],
            ),
            item(
                "web",
                &[],
                vec![
                    item("web/tools", &[], vec![apt("curl")]),
                    item("web/migrate", &[], vec![command()]),
                ],
            ),
        ]);
        let items: Vec<(usize, String)> = item_leaves(&tree)
            .into_iter()
            .map(|leaf| (leaf.index, leaf.path.to_string()))
            .collect();

        let names = names(&merge_atoms(&tree).expect("no two atoms differ"));

        assert_eq!(
            names,
            [
                name(2, "file:/etc/motd", &["motd"]),
                name(3, "file.mode:/etc/motd", &["motd"]),
                name(6, "apt:curl", &["web/tools"]),
                // Nothing on the machine names a command, so its path does.
                name(8, "command:web/migrate", &["web/migrate"]),
            ]
        );
        // The tree kept its shape, and each atom's item is the one
        // `item_leaves` gives it.
        let named: Vec<(usize, String)> = names
            .into_iter()
            .map(|(index, _, paths)| (index, paths.join(" ")))
            .collect();
        assert_eq!(named, items);
    }

    /// One item names the package twice, and another names it again. The
    /// item's path is listed once, and the second item's branch stays, with
    /// no atom under it.
    #[test]
    fn the_atoms_of_one_key_become_one_atom_where_the_first_stood_with_each_path_once() {
        let tree = root(vec![
            item("tools", &[], vec![apt("curl"), apt("curl"), apt("jq")]),
            item("more", &[], vec![apt("curl")]),
        ]);

        let merged = merge_atoms(&tree).expect("the atoms of the key are equal");

        assert_eq!(
            names(&merged),
            [
                name(2, "apt:curl", &["tools", "more"]),
                name(3, "apt:jq", &["tools"]),
            ]
        );
        let flat = FlatTree::from(merged);
        let Ok(FlatTreeNode::Branch { meta, children }) = flat.get(4) else {
            panic!("the second item's branch stays");
        };
        assert_eq!(meta.id, Some(item_id("more")));
        assert!(children.is_empty());
    }

    /// `again` requires `base`, so the one atom of `/m` waits on `base`,
    /// though `one`, where it stands, requires nothing. `late` requires
    /// `again` and `later` requires `one`, and both wait on that atom.
    #[test]
    fn the_merged_atom_waits_on_what_each_of_its_paths_requires_and_what_requires_either_item_waits_on_it()
     {
        let tree = root(vec![
            item("late", &["again"], vec![file("/late")]),
            item("later", &["one"], vec![file("/later")]),
            item("one", &[], vec![file("/m")]),
            item("again", &["base"], vec![file("/m")]),
            item("base", &[], vec![file("/base")]),
        ]);

        let merged = merge_atoms(&tree).expect("the order holds");

        assert_eq!(
            names(&merged),
            [
                name(2, "file:/late", &["late"]),
                name(4, "file:/later", &["later"]),
                name(6, "file:/m", &["one", "again"]),
                name(9, "file:/base", &["base"]),
            ]
        );
        assert_eq!(
            epochs(&merged),
            [
                vec!["file:/base"],
                vec!["file:/m"],
                vec!["file:/late", "file:/later"]
            ]
        );
    }

    /// `again` names `after` in its `required_by`, so `after` waits on the
    /// one atom of `/m`, which stands under `one`.
    #[test]
    fn what_one_of_its_items_is_required_by_waits_on_the_merged_atom() {
        let mut again = item("again", &[], vec![file("/m")]);
        let PlanTree::Branch { meta, .. } = &mut again else {
            unreachable!("an item is a branch");
        };
        meta.required_by = vec![item_id("after")];
        let tree = root(vec![
            item("after", &[], vec![file("/after")]),
            item("one", &[], vec![file("/m")]),
            again,
        ]);

        let merged = merge_atoms(&tree).expect("the order holds");

        assert_eq!(epochs(&merged), [vec!["file:/m"], vec!["file:/after"]]);
    }

    /// Both items hold the file, and `again` alone asks for a mode, which
    /// waits on the content inside its item, by the id the item gives that
    /// atom. `base` is required by `again`, so the content waits on it.
    #[test]
    fn an_aspect_only_one_item_asks_for_stays_an_atom_beside_the_merged_one_and_still_waits_on_it()
    {
        let content = |path: &str| {
            let PlanTree::Leaf { node, .. } = file("/etc/motd") else {
                unreachable!("a file is a leaf");
            };
            let meta = PlanMeta {
                id: Some(atom_id(path, "file")),
                ..PlanMeta::default()
            };
            leaf(meta, node)
        };
        let mode_of = |path: &str| {
            let meta = PlanMeta {
                requires: vec![atom_id(path, "file")],
                ..PlanMeta::default()
            };
            leaf(meta, mode("/etc/motd"))
        };
        let tree = root(vec![
            item("one", &[], vec![content("one")]),
            item("again", &["base"], vec![content("again"), mode_of("again")]),
            item("base", &[], vec![file("/base")]),
        ]);

        let merged = merge_atoms(&tree).expect("the order holds");

        assert_eq!(
            names(&merged),
            [
                name(2, "file:/etc/motd", &["one", "again"]),
                name(4, "file.mode:/etc/motd", &["again"]),
                name(6, "file:/base", &["base"]),
            ]
        );
        assert_eq!(
            epochs(&merged),
            [
                vec!["file:/base"],
                vec!["file:/etc/motd"],
                vec!["file.mode:/etc/motd"]
            ]
        );
    }

    /// `one` declares the file alone, and `again` the file and its mode:
    /// the two agree on the file, and its one atom is told the mode.
    #[test]
    fn an_atom_that_writes_a_file_is_told_the_mode_that_file_s_mode_atom_asks_whichever_item_asks_it()
     {
        let tree = root(vec![
            item("one", &[], vec![file("/etc/motd")]),
            item(
                "again",
                &[],
                vec![
                    file("/etc/motd"),
                    leaf(PlanMeta::default(), mode("/etc/motd")),
                ],
            ),
            item("other", &[], vec![file("/etc/other")]),
        ]);

        let merged = merge_atoms(&tree).expect("the atoms agree");

        let written_at = |key: &str| {
            let atom = leaves(&merged)
                .into_iter()
                .find(|atom| atom.key.to_string() == key)
                .expect("the tree holds the atom");
            match &atom.resource {
                Resource::File(FileResource::Present { mode, .. }) => *mode,
                other => panic!("no file that is present: {other:?}"),
            }
        };
        assert_eq!(written_at("file:/etc/motd"), Some(FileMode::new(0o644)));
        assert_eq!(written_at("file:/etc/other"), None);
    }

    /// `one` declares the file and its user, `again` the file and its
    /// group, and `other` its own file and both. Each atom that writes is
    /// told the user and the group its file's atoms ask, whichever item
    /// asks them, and the file nobody names an owner for is told none.
    #[test]
    fn an_atom_that_writes_a_file_is_told_the_user_and_the_group_that_file_s_atoms_ask_whichever_item_asks_them()
     {
        let user = |path: &str, name: &str| {
            let resource = Resource::File(FileResource::User {
                path: FilePath::new(path),
                user: FileUser::new(name),
                sudo: false,
            });
            leaf(PlanMeta::default(), resource)
        };
        let group = |path: &str, name: &str| {
            let resource = Resource::File(FileResource::Group {
                path: FilePath::new(path),
                group: FileGroup::new(name),
                sudo: false,
            });
            leaf(PlanMeta::default(), resource)
        };
        let tree = root(vec![
            item(
                "one",
                &[],
                vec![file("/etc/motd"), user("/etc/motd", "www")],
            ),
            item(
                "again",
                &[],
                vec![file("/etc/motd"), group("/etc/motd", "adm")],
            ),
            item(
                "other",
                &[],
                vec![
                    file("/etc/other"),
                    group("/etc/other", "staff"),
                    user("/etc/other", "bin"),
                ],
            ),
            item("bare", &[], vec![file("/etc/bare")]),
        ]);

        let merged = merge_atoms(&tree).expect("the atoms agree");

        let owner_of = |key: &str| {
            let atom = leaves(&merged)
                .into_iter()
                .find(|atom| atom.key.to_string() == key)
                .expect("the tree holds the atom");
            match &atom.resource {
                Resource::File(FileResource::Present { owner, mode, .. }) => {
                    assert_eq!(*mode, None, "no item asks a mode of {key}");
                    owner.clone()
                }
                other => panic!("no file that is present: {other:?}"),
            }
        };
        let owner = |user: &str, group: &str| FileOwner {
            user: Some(FileUser::new(user)),
            group: Some(FileGroup::new(group)),
        };
        assert_eq!(owner_of("file:/etc/motd"), owner("www", "adm"));
        assert_eq!(owner_of("file:/etc/other"), owner("bin", "staff"));
        assert_eq!(owner_of("file:/etc/bare"), FileOwner::default());
        // The atoms of the user and the group stay, to mend what something
        // else changes.
        let keys: Vec<String> = leaves(&merged)
            .iter()
            .map(|atom| atom.key.to_string())
            .collect();
        for key in ["file.user:/etc/motd", "file.group:/etc/motd"] {
            assert!(keys.iter().any(|held| held == key), "{keys:?}");
        }
    }

    /// `again` requires `one`, and both declare `/m`: as one atom it would
    /// wait on itself. `other` waits on it and is on no cycle.
    #[test]
    fn a_merge_that_turns_the_order_into_a_cycle_is_an_error_that_names_the_merged_atom() {
        let tree = root(vec![
            item("one", &[], vec![file("/m"), file("/one")]),
            item("again", &["one"], vec![file("/m")]),
            item("other", &["again"], vec![file("/other")]),
        ]);

        let error = merge_atoms(&tree).expect_err("the atom would wait on itself");

        let MergeError::Cycle(cycle) = &error else {
            panic!("a cycle: {error}");
        };
        let atoms: Vec<(String, Vec<String>)> = cycle
            .atoms
            .iter()
            .map(|(key, paths)| {
                let paths = paths.iter().map(PlanPath::to_string).collect();
                (key.to_string(), paths)
            })
            .collect();
        assert_eq!(
            atoms,
            [(
                "file:/m".to_string(),
                vec!["one".to_string(), "again".to_string()]
            )]
        );
        assert_eq!(
            error.to_string(),
            "items that agree on a key are one atom, and the plan's order then has a cycle, \
             through file:/m (declared by one, again)"
        );
    }

    /// `again` requires `mid`, which requires `one`, and `one` and `again`
    /// both declare `/m`: as one atom it waits on `/mid`, which waits on
    /// it. `/mid` is on the cycle, and only `mid` declares it.
    #[test]
    fn a_merge_s_cycle_leaves_out_an_atom_on_it_that_one_item_alone_declares() {
        let tree = root(vec![
            item("one", &[], vec![file("/m")]),
            item("mid", &["one"], vec![file("/mid")]),
            item("again", &["mid"], vec![file("/m")]),
        ]);

        let error = merge_atoms(&tree).expect_err("the atom would wait on itself");

        let MergeError::Cycle(cycle) = &error else {
            panic!("a cycle: {error}");
        };
        let keys: Vec<String> = cycle.atoms.iter().map(|(key, _)| key.to_string()).collect();
        assert_eq!(keys, ["file:/m"]);
    }

    /// `one` and `again` require each other as written, which the epochs
    /// refuse. The merged atom is on that cycle and did not make it.
    #[test]
    fn a_cycle_the_plan_has_as_declared_is_not_the_merge_s() {
        let tree = root(vec![
            item("one", &["again"], vec![file("/m")]),
            item("again", &["one"], vec![file("/m")]),
        ]);

        let merged = merge_atoms(&tree).expect("the merge made no cycle");

        assert_eq!(names(&merged), [name(2, "file:/m", &["one", "again"])]);
        let causality = merged.map(Some).map_meta(PlanMeta::to_causality);
        assert!(matches!(
            compute_epochs(causality),
            Err(EpochError::CycleDetected { .. })
        ));
    }

    fn key_id(key: &str) -> PlanNodeId {
        PlanNodeId::Key(key.parse().expect("the test's key is one"))
    }

    /// The item at `path`, whose `requires` names the atom of each of
    /// `keys`, expanded into `atoms`.
    fn item_requiring_keys(
        path: &str,
        keys: &[&str],
        atoms: Vec<PlanTree<Resource>>,
    ) -> PlanTree<Resource> {
        let meta = PlanMeta {
            id: Some(item_id(path)),
            requires: keys.iter().copied().map(key_id).collect(),
            ..PlanMeta::default()
        };
        PlanTree::branch(meta, atoms)
    }

    /// What the atom of `key` answers to in `tree`.
    fn answers_to(tree: &PlanTree<Atom>, key: &str) -> Vec<PlanNodeId> {
        FlatTree::from(tree.clone())
            .nodes_indexed()
            .find_map(|(_, node)| match node {
                FlatTreeNode::Leaf { node, meta } if node.key.to_string() == key => {
                    Some(meta.answers_to.clone())
                }
                _ => None,
            })
            .expect("the tree holds an atom of the key")
    }

    /// `late` names `/m` by its key. Two items of a nested plan declare
    /// `/m`, and neither is beside `late`. Nothing names `/other` by its
    /// key, so it answers to nothing.
    #[test]
    fn an_item_waits_on_the_atom_its_requires_names_by_key_wherever_that_atom_is_declared() {
        let tree = root(vec![
            item_requiring_keys("late", &["file:/m"], vec![file("/late")]),
            item(
                "web",
                &[],
                vec![
                    item("web/one", &[], vec![file("/m")]),
                    item("web/again", &[], vec![file("/m")]),
                ],
            ),
            item("other", &[], vec![file("/other")]),
        ]);

        let merged = merge_atoms(&tree).expect("the order holds");

        assert_eq!(
            epochs(&merged),
            [vec!["file:/m", "file:/other"], vec!["file:/late"]]
        );
        assert_eq!(
            answers_to(&merged, "file:/m"),
            [key_id("file:/m"), item_id("web/again")]
        );
        assert_eq!(answers_to(&merged, "file:/other"), []);
    }

    #[test]
    fn a_key_that_no_atom_has_is_no_error_of_the_merge() {
        let tree = root(vec![
            item_requiring_keys("late", &["file:/nowhere"], vec![file("/late")]),
            item("one", &[], vec![file("/m")]),
        ]);

        let merged = merge_atoms(&tree).expect("the merge refuses no entry of `requires`");

        let causality = merged.map(Some).map_meta(PlanMeta::to_causality);
        let error = compute_epochs(causality).expect_err("no atom has the key");
        assert!(
            matches!(&error, EpochError::UnknownRequiresRef(id) if *id == key_id("file:/nowhere")),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            "An entry of 'requires' names nothing: Key(file:/nowhere)"
        );
    }

    /// `one` waits on `/other` by its key, and `other` requires `one`.
    #[test]
    fn a_cycle_through_a_key_is_the_error_a_cycle_is() {
        let tree = root(vec![
            item_requiring_keys("one", &["file:/other"], vec![file("/m")]),
            item("other", &["one"], vec![file("/other")]),
        ]);

        let merged = merge_atoms(&tree).expect("the merge made no cycle");

        let causality = merged.map(Some).map_meta(PlanMeta::to_causality);
        assert!(matches!(
            compute_epochs(causality),
            Err(EpochError::CycleDetected { .. })
        ));
    }

    /// `again` names `/m` by its key and declares `/m` itself, so its atom
    /// waits on itself as the plan is written. The merged atom is on that
    /// cycle and did not make it.
    #[test]
    fn a_cycle_through_a_key_that_two_items_agree_on_is_the_plan_s_own_and_not_the_merge_s() {
        let tree = root(vec![
            item("one", &[], vec![file("/m")]),
            item_requiring_keys("again", &["file:/m"], vec![file("/m")]),
        ]);

        let merged = merge_atoms(&tree).expect("the merge made no cycle");

        assert_eq!(names(&merged), [name(2, "file:/m", &["one", "again"])]);
        let causality = merged.map(Some).map_meta(PlanMeta::to_causality);
        assert!(matches!(
            compute_epochs(causality),
            Err(EpochError::CycleDetected { .. })
        ));
    }

    #[test]
    fn atoms_of_one_key_that_differ_are_a_key_conflict() {
        let tree = root(vec![
            item("one", &[], vec![leaf(PlanMeta::default(), mode("/m"))]),
            item(
                "other",
                &[],
                vec![leaf(
                    PlanMeta::default(),
                    Resource::File(FileResource::Mode {
                        path: FilePath::new("/m"),
                        mode: FileMode::new(0o600),
                        sudo: false,
                    }),
                )],
            ),
        ]);

        let error = merge_atoms(&tree).expect_err("two modes for one file");

        assert!(matches!(error, MergeError::KeyConflict(_)), "{error}");
    }
}
