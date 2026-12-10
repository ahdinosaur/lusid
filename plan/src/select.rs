//! A selection: the names a run is given, and the part of a plan they
//! cover.

use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    str::FromStr,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_resource::{AtomKey, AtomKeyError};

use crate::{Atom, PlanPath, PlanPathError, PlanTree, item_leaves};

/// One name of a selection: an atom's key, or a path.
///
/// A key names the one atom that has it. A path names every atom that an
/// item at the path, or under it, declares: an item's own path names the
/// item's atoms, and a plan call's path stands for every atom under the
/// call.
///
/// A name is written as its key or its path is. A written key holds a `:`
/// and no written path does, so a name needs no mark to say which it is.
/// The written form is how a name goes on the wire.
///
/// Names have an order: every key, in the order of the keys, then every
/// path, in the order of the paths. A change set holds its selection in
/// that order and computes its digest over it, so the order of the two
/// variants here is part of the wire.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum SelectionName {
    /// The atom of this key.
    Key(AtomKey),

    /// Every atom that lists this path, or a path under it.
    Path(PlanPath),
}

/// Why a string is no name of a selection.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SelectionNameError {
    /// The string holds a `:`, and is no key.
    #[error("a name with a `:` in it is read as a key: {0}")]
    Key(#[from] AtomKeyError),

    /// The string holds no `:`, and is no path.
    #[error("a name with no `:` in it is read as a path: {0}")]
    Path(#[from] PlanPathError),
}

impl SelectionName {
    /// Whether the name names `atom`.
    fn names(&self, atom: &Atom) -> bool {
        match self {
            SelectionName::Key(key) => atom.key == *key,
            SelectionName::Path(_) => atom
                .paths
                .iter()
                .any(|declared| self.is_at_or_above(declared)),
        }
    }

    /// Whether the name is a path, and `declared` is that path or one
    /// under it. A key is above no path.
    ///
    /// It reads no tree, so it holds for a path that no item is at any
    /// more: the path a managed set recorded for a thing the plan has
    /// stopped naming.
    fn is_at_or_above(&self, declared: &PlanPath) -> bool {
        match self {
            SelectionName::Key(_) => false,
            SelectionName::Path(path) => declared.ids().starts_with(path.ids()),
        }
    }
}

impl fmt::Display for SelectionName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SelectionName::Key(key) => key.fmt(f),
            SelectionName::Path(path) => path.fmt(f),
        }
    }
}

impl FromStr for SelectionName {
    type Err = SelectionNameError;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        if name.contains(':') {
            Ok(SelectionName::Key(name.parse()?))
        } else {
            Ok(SelectionName::Path(name.parse()?))
        }
    }
}

impl TryFrom<String> for SelectionName {
    type Error = SelectionNameError;

    fn try_from(name: String) -> Result<Self, Self::Error> {
        name.parse()
    }
}

impl From<SelectionName> for String {
    fn from(name: SelectionName) -> Self {
        name.to_string()
    }
}

/// The part of a plan a selection covers: the atoms its names name, and
/// every atom those require. Each atom is held by its arena index in the
/// tree, as [`item_leaves`] gives it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    names: Vec<SelectionName>,
    named: BTreeSet<usize>,
    pulled_in: BTreeSet<usize>,
}

impl Selected {
    /// The names of the selection, in the order [`SelectionName`] gives
    /// them, each once.
    pub fn names(&self) -> &[SelectionName] {
        &self.names
    }

    /// The atoms a name names.
    pub fn named(&self) -> &BTreeSet<usize> {
        &self.named
    }

    /// The atoms no name names, which are covered because a named atom
    /// requires them, directly or through other atoms.
    pub fn pulled_in(&self) -> &BTreeSet<usize> {
        &self.pulled_in
    }

    /// Whether one of `recorded`, the paths a managed set recorded for a
    /// thing, is under the selection: at a path one of its names gives,
    /// or under it. A thing in no tree is asked about so, where
    /// [`Selected::covers`] has no atom to ask about. A name that is a
    /// key is over no recorded path, and neither is what a selection
    /// pulled in: only what a name names.
    pub fn is_over(&self, recorded: &[PlanPath]) -> bool {
        let mut recorded = recorded.iter();
        recorded.any(|path| self.names.iter().any(|name| name.is_at_or_above(path)))
    }

    /// Whether the selection covers the atom at `atom`: a name names it,
    /// or it was pulled in.
    pub fn covers(&self, atom: usize) -> bool {
        self.named.contains(&atom) || self.pulled_in.contains(&atom)
    }
}

/// Names of a selection that name no atom of the plan.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub struct NothingNamed {
    /// Each name that names no atom, in the order [`SelectionName`] gives
    /// them, each once.
    pub names: Vec<SelectionName>,

    /// The resource type of every atom of the plan, each once, in order:
    /// what a key that names nothing is held against.
    pub types: Vec<String>,
}

impl fmt::Display for NothingNamed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, name) in self.names.iter().enumerate() {
            if index > 0 {
                write!(f, "; ")?;
            }
            match name {
                SelectionName::Path(path) => write!(
                    f,
                    "{path} names no atom: no item and no plan call at that path declares one"
                )?,
                SelectionName::Key(key) => {
                    write!(f, "{key} names no atom: none has that key")?;
                    write_type_hint(f, key, &self.types)?;
                }
            }
        }
        Ok(())
    }
}

/// The resource type of each key of `keys`, each once, in order: what a
/// key that names nothing is held against.
pub(crate) fn resource_types<'a>(keys: impl IntoIterator<Item = &'a AtomKey>) -> Vec<String> {
    let types: BTreeSet<&str> = keys.into_iter().map(AtomKey::resource_type).collect();
    types.into_iter().map(str::to_string).collect()
}

/// After a sentence that says no atom has `key`: where no atom of the plan
/// is of the key's resource type, say so, with `types`, the types the plan
/// holds, as [`resource_types`] gives them.
pub(crate) fn write_type_hint(
    f: &mut fmt::Formatter<'_>,
    key: &AtomKey,
    types: &[String],
) -> fmt::Result {
    let resource_type = key.resource_type();
    if types.is_empty() {
        write!(f, ", and the plan holds no atom")
    } else if !types.iter().any(|held| held == resource_type) {
        write!(
            f,
            ", and the plan holds none of the type {resource_type}, only of {}",
            types.join(", ")
        )
    } else {
        Ok(())
    }
}

/// The part of `tree` that `names` cover: each atom a name names, and
/// every atom those require, however far back. What depends on a covered
/// atom is left out, unless a name names it too.
///
/// `tree` is the tree of atoms in which a key names one atom, as
/// [`merge_atoms`](crate::merge_atoms) makes it. `requires` holds its
/// edges: for each atom that requires another, the atoms it requires
/// directly, each by its arena index. An atom that several items declare
/// is named by the path of each, so it is covered where any of them is.
///
/// The answer is a pure function of the three: it reads no machine.
///
/// # Errors
///
/// [`NothingNamed`] where a name names no atom. It holds every such name.
pub fn select(
    tree: &PlanTree<Atom>,
    requires: &HashMap<usize, BTreeSet<usize>>,
    names: &[SelectionName],
) -> Result<Selected, NothingNamed> {
    let names: Vec<SelectionName> = names
        .iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .cloned()
        .collect();
    let atoms = item_leaves(tree);

    let mut named: BTreeSet<usize> = BTreeSet::new();
    let mut nothing_named: Vec<SelectionName> = Vec::new();
    for name in &names {
        let mut names_one = false;
        for leaf in atoms.iter().filter(|leaf| name.names(leaf.node)) {
            names_one = true;
            named.insert(leaf.index);
        }
        if !names_one {
            nothing_named.push(name.clone());
        }
    }
    if !nothing_named.is_empty() {
        return Err(NothingNamed {
            names: nothing_named,
            types: resource_types(atoms.iter().map(|leaf| &leaf.node.key)),
        });
    }

    let mut pulled_in: BTreeSet<usize> = BTreeSet::new();
    let mut to_follow: Vec<usize> = named.iter().copied().collect();
    while let Some(atom) = to_follow.pop() {
        for &required in requires.get(&atom).into_iter().flatten() {
            if !named.contains(&required) && pulled_in.insert(required) {
                to_follow.push(required);
            }
        }
    }

    Ok(Selected {
        names,
        named,
        pulled_in,
    })
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, collections::VecDeque, path::PathBuf};

    use lusid_causality::compute_requirements;
    use lusid_operation::operations::file::{FileMode, FilePath};
    use lusid_resource::{Resource, apt::AptResource, file::FileResource};

    use super::*;
    use crate::{PlanId, PlanMeta, PlanNodeId, SubItemScope, merge_atoms};

    fn item_id(path: &str) -> PlanNodeId {
        PlanNodeId::PlanItem {
            path: path.parse().expect("the test's path is one"),
            plan_id: PlanId::Path(PathBuf::from("/p/plan.lusid")),
        }
    }

    /// The item at `path`, which requires the items at `requires`,
    /// expanded into `atoms` as the worker expands one.
    fn item(path: &str, requires: &[&str], atoms: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        let meta = PlanMeta {
            id: Some(item_id(path)),
            requires: requires.iter().copied().map(item_id).collect(),
            ..PlanMeta::default()
        };
        PlanTree::branch(meta, atoms)
    }

    /// The plan call at `path`, which holds `items`.
    fn call(path: &str, items: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        item(path, &[], items)
    }

    fn file(path: &str) -> PlanTree<Resource> {
        let resource = Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            sudo: false,
        });
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: resource,
        }
    }

    /// The content of the file at `path` and then its mode, as one item
    /// at `item` makes them: the mode requires the content.
    fn file_with_mode(item: &str, path: &str) -> Vec<PlanTree<Resource>> {
        let id = |id: &str| PlanNodeId::SubItem {
            scope: SubItemScope::Atoms(item.parse().expect("the test's path is one")),
            item_id: id.to_string(),
        };
        let content = PlanTree::Leaf {
            meta: PlanMeta {
                id: Some(id("file")),
                ..PlanMeta::default()
            },
            node: Resource::File(FileResource::Present {
                mode: None,
                owner: Default::default(),
                path: FilePath::new(path),
                sudo: false,
            }),
        };
        let mode = PlanTree::Leaf {
            meta: PlanMeta {
                requires: vec![id("file")],
                ..PlanMeta::default()
            },
            node: Resource::File(FileResource::Mode {
                path: FilePath::new(path),
                mode: FileMode::new(0o644),
                sudo: false,
            }),
        };
        vec![content, mode]
    }

    fn apt(package: &str) -> PlanTree<Resource> {
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: Resource::Apt(AptResource::Present {
                package: package.into(),
            }),
        }
    }

    /// The tree a run selects in: `items` under a root, with the atoms of
    /// one key as one atom.
    fn plan(items: Vec<PlanTree<Resource>>) -> PlanTree<Atom> {
        let root = PlanTree::branch(PlanMeta::default(), items);
        merge_atoms(&root).expect("the test's atoms agree, and have an order")
    }

    /// The edges of `tree`, as the worker computes them: for each atom,
    /// the atoms it requires directly, by arena index.
    fn edges(tree: &PlanTree<Atom>) -> HashMap<usize, BTreeSet<usize>> {
        let indices: RefCell<VecDeque<usize>> =
            RefCell::new(item_leaves(tree).iter().map(|leaf| leaf.index).collect());
        let next_index = |_: Atom| {
            let mut indices = indices.borrow_mut();
            indices.pop_front().expect("an index for each leaf")
        };
        let indexed = tree.clone().map(next_index);
        compute_requirements(indexed.map_meta(PlanMeta::to_causality))
            .expect("the test's plan has an order")
            .into_iter()
            .map(|(atom, required)| (atom, required.into_iter().collect()))
            .collect()
    }

    /// What `names` select in `tree`: the written keys of the atoms they
    /// name, then of the atoms pulled in, each list in the tree's order.
    fn selected(tree: &PlanTree<Atom>, names: &[&str]) -> (Vec<String>, Vec<String>) {
        let names: Vec<SelectionName> = names
            .iter()
            .map(|name| name.parse().expect("the test's name is one"))
            .collect();
        let selected = select(tree, &edges(tree), &names).expect("each name names an atom");
        let keys = |atoms: &BTreeSet<usize>| {
            item_leaves(tree)
                .iter()
                .filter(|leaf| atoms.contains(&leaf.index))
                .map(|leaf| leaf.node.key.to_string())
                .collect::<Vec<_>>()
        };
        (keys(selected.named()), keys(selected.pulled_in()))
    }

    /// A plan of four top-level items and one plan call:
    ///
    /// - `base` holds `/base`.
    /// - `web` is a call of two items: `web/conf` holds `/conf` and its
    ///   mode and requires `base`, and `web/tools` holds `apt:curl`.
    /// - `site` holds `/site` and requires `web`.
    /// - `other` holds `/other`, and `last` holds `/last` and requires
    ///   `site`.
    fn web_plan() -> PlanTree<Atom> {
        let conf = PlanTree::branch(
            PlanMeta {
                id: Some(item_id("web/conf")),
                requires: vec![item_id("base")],
                ..PlanMeta::default()
            },
            file_with_mode("web/conf", "/conf"),
        );
        plan(vec![
            item("base", &[], vec![file("/base")]),
            call("web", vec![conf, item("web/tools", &[], vec![apt("curl")])]),
            item("site", &["web"], vec![file("/site")]),
            item("other", &[], vec![file("/other")]),
            item("last", &["site"], vec![file("/last")]),
        ])
    }

    fn none() -> Vec<String> {
        Vec::new()
    }

    #[test]
    fn a_name_with_a_colon_reads_as_a_key_and_any_other_as_a_path() {
        let key: SelectionName = "file.mode:/etc/hosts".parse().expect("a key");
        assert!(matches!(key, SelectionName::Key(_)), "{key:?}");
        assert_eq!(key.to_string(), "file.mode:/etc/hosts");

        let path: SelectionName = "web/nginx".parse().expect("a path");
        assert!(matches!(path, SelectionName::Path(_)), "{path:?}");
        assert_eq!(path.to_string(), "web/nginx");

        // A name that is neither is refused as the kind its text says it
        // would be.
        let no_key = "Apt:curl".parse::<SelectionName>().expect_err("no key");
        assert!(matches!(no_key, SelectionNameError::Key(_)), "{no_key:?}");
        let no_path = "web//nginx".parse::<SelectionName>().expect_err("no path");
        assert!(matches!(no_path, SelectionNameError::Path(_)), "{no_path}");
    }

    #[test]
    fn a_name_goes_on_the_wire_as_its_written_form() {
        let names: Vec<SelectionName> = vec![
            "apt:curl".parse().expect("a key"),
            "web/conf".parse().expect("a path"),
        ];
        let wire = serde_json::to_value(&names).expect("names serialize");
        assert_eq!(wire, serde_json::json!(["apt:curl", "web/conf"]));
        let read: Vec<SelectionName> = serde_json::from_value(wire).expect("names read back");
        assert_eq!(read, names);
        assert!(serde_json::from_value::<SelectionName>(serde_json::json!("web//conf")).is_err());
    }

    #[test]
    fn a_key_selects_its_atom() {
        let tree = web_plan();

        // The key of one of an item's two atoms selects that atom alone.
        // The mode's key pulls in the content, which it requires, and the
        // content's key leaves the mode out.
        assert_eq!(
            selected(&tree, &["apt:curl"]),
            (vec!["apt:curl".to_string()], none())
        );
        assert_eq!(
            selected(&tree, &["file.mode:/conf"]),
            (
                vec!["file.mode:/conf".to_string()],
                vec!["file:/base".to_string(), "file:/conf".to_string()]
            )
        );
        assert_eq!(
            selected(&tree, &["file:/conf"]),
            (
                vec!["file:/conf".to_string()],
                vec!["file:/base".to_string()]
            )
        );
    }

    #[test]
    fn a_path_that_names_an_item_selects_every_atom_the_item_declares() {
        let tree = web_plan();

        assert_eq!(
            selected(&tree, &["web/conf"]),
            (
                vec!["file:/conf".to_string(), "file.mode:/conf".to_string()],
                vec!["file:/base".to_string()]
            )
        );
    }

    #[test]
    fn a_path_that_names_a_plan_call_selects_every_atom_under_it() {
        let tree = web_plan();

        assert_eq!(
            selected(&tree, &["web"]),
            (
                vec![
                    "file:/conf".to_string(),
                    "file.mode:/conf".to_string(),
                    "apt:curl".to_string()
                ],
                vec!["file:/base".to_string()]
            )
        );
        // A path names whole ids: `we` is no call, though `web` starts
        // with it.
        let names = ["we".parse().expect("a path")];
        let error = select(&tree, &edges(&tree), &names).expect_err("`we` names nothing");
        assert_eq!(error.names, names);
    }

    #[test]
    fn a_selection_takes_in_what_a_selected_atom_requires_and_what_that_requires_in_turn() {
        let tree = web_plan();

        // `last` requires `site`, which requires every atom of `web`, of
        // which the content requires `base`.
        assert_eq!(
            selected(&tree, &["last"]),
            (
                vec!["file:/last".to_string()],
                vec![
                    "file:/base".to_string(),
                    "file:/conf".to_string(),
                    "file.mode:/conf".to_string(),
                    "apt:curl".to_string(),
                    "file:/site".to_string()
                ]
            )
        );
    }

    #[test]
    fn what_depends_on_a_selected_atom_is_left_out() {
        let tree = web_plan();

        // `web/conf`, `site` and `last` each wait on `base`, and none is
        // taken in with it. Nor is `other`, which nothing ties to it.
        assert_eq!(
            selected(&tree, &["base"]),
            (vec!["file:/base".to_string()], none())
        );
        // What depends on a selected atom is in where a name names it too.
        assert_eq!(
            selected(&tree, &["base", "site"]),
            (
                vec!["file:/base".to_string(), "file:/site".to_string()],
                vec![
                    "file:/conf".to_string(),
                    "file.mode:/conf".to_string(),
                    "apt:curl".to_string()
                ]
            )
        );
    }

    #[test]
    fn an_atom_that_two_items_declare_is_selected_by_the_path_of_either() {
        // `/shared` is one atom, which stands under `one` and lists the
        // path of `two/again` too. `two` is a call that holds nothing else
        // of its own but `/two`.
        let tree = plan(vec![
            item("one", &[], vec![file("/shared")]),
            call(
                "two",
                vec![
                    item("two/again", &["two/first"], vec![file("/shared")]),
                    item("two/first", &[], vec![file("/two")]),
                ],
            ),
        ]);

        assert_eq!(
            selected(&tree, &["one"]),
            (
                vec!["file:/shared".to_string()],
                vec!["file:/two".to_string()]
            )
        );
        assert_eq!(
            selected(&tree, &["two/again"]),
            (
                vec!["file:/shared".to_string()],
                vec!["file:/two".to_string()]
            )
        );
        // The call's path stands for the atom too, though the atom stands
        // outside the call's branch.
        assert_eq!(
            selected(&tree, &["two"]),
            (
                vec!["file:/shared".to_string(), "file:/two".to_string()],
                none()
            )
        );
    }

    #[test]
    fn a_name_that_names_nothing_is_refused_and_the_error_holds_every_such_name() {
        let tree = web_plan();
        let names: Vec<SelectionName> = ["web", "web/nginx", "flie:/conf", "file:/cnof"]
            .iter()
            .map(|name| name.parse().expect("the test's name is one"))
            .collect();

        let error = select(&tree, &edges(&tree), &names).expect_err("three names name nothing");

        let refused: Vec<String> = error.names.iter().map(SelectionName::to_string).collect();
        assert_eq!(refused, ["file:/cnof", "flie:/conf", "web/nginx"]);
        assert_eq!(error.types, ["apt", "file"]);
        // A key of a type the plan holds none of is the place to name the
        // types it does hold.
        assert_eq!(
            error.to_string(),
            "file:/cnof names no atom: none has that key; \
             flie:/conf names no atom: none has that key, and the plan holds none of the type \
             flie, only of apt, file; \
             web/nginx names no atom: no item and no plan call at that path declares one"
        );
    }

    /// A path whose text sorts before a key's still stands after it.
    #[test]
    fn names_are_ordered_with_every_key_before_every_path() {
        let mut names: Vec<SelectionName> = ["web", "apt", "file:/etc/motd", "apt:curl"]
            .iter()
            .map(|name| name.parse().expect("the test's name is one"))
            .collect();

        names.sort();

        let written: Vec<String> = names.iter().map(SelectionName::to_string).collect();
        assert_eq!(written, ["apt:curl", "file:/etc/motd", "apt", "web"]);
    }

    #[test]
    fn a_key_given_to_a_plan_of_no_atoms_is_refused_and_the_error_says_the_plan_holds_none() {
        let tree = plan(vec![]);
        let names = ["file:/conf".parse().expect("a key")];

        let error = select(&tree, &HashMap::new(), &names).expect_err("no atom to name");

        assert_eq!(
            error.to_string(),
            "file:/conf names no atom: none has that key, and the plan holds no atom"
        );
    }

    #[test]
    fn a_selection_keeps_its_names_in_one_order_each_once_and_a_named_atom_is_not_pulled_in() {
        let tree = web_plan();
        let names = |names: &[&str]| -> Vec<SelectionName> {
            names
                .iter()
                .map(|name| name.parse().expect("the test's name is one"))
                .collect()
        };

        let one = select(&tree, &edges(&tree), &names(&["site", "base", "site"])).expect("named");
        let other = select(&tree, &edges(&tree), &names(&["base", "site"])).expect("named");

        assert_eq!(one, other);
        assert_eq!(one.names(), names(&["base", "site"]));
        // `site` requires `base` through `web`, and `base` is named.
        let base = item_leaves(&tree)[0].index;
        assert!(one.named().contains(&base) && !one.pulled_in().contains(&base));
        assert!(one.covers(base));
    }

    /// A selection is over a recorded path that one of its names gives or
    /// is above, whether or not an item is still at the path. It is over
    /// no path of what it pulled in, and a key is over none.
    #[test]
    fn a_selection_is_over_a_recorded_path_at_or_under_a_path_it_names_and_over_no_other() {
        let tree = web_plan();
        let names: Vec<SelectionName> = ["web", "file:/other"]
            .iter()
            .map(|name| name.parse().expect("the test's name is one"))
            .collect();
        let selected = select(&tree, &edges(&tree), &names).expect("named");
        let paths = |paths: &[&str]| -> Vec<PlanPath> {
            paths
                .iter()
                .map(|path| path.parse().expect("the test's path is one"))
                .collect()
        };

        assert!(selected.is_over(&paths(&["web"])));
        assert!(selected.is_over(&paths(&["web/conf"])));
        // No item is at this path: a set recorded it before the plan
        // stopped naming the thing.
        assert!(selected.is_over(&paths(&["web/gone"])));
        assert!(selected.is_over(&paths(&["site", "web/gone"])));
        // `base` is pulled in, and `other` is named by its atom's key.
        assert!(!selected.is_over(&paths(&["base"])));
        assert!(!selected.is_over(&paths(&["other"])));
        // A path names whole ids.
        assert!(!selected.is_over(&paths(&["we"])));
        assert!(!selected.is_over(&paths(&["website/conf"])));
        assert!(!selected.is_over(&[]));
    }
}
