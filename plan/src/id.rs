//! Identifiers for plans and their internal nodes.
//!
//! - [`PlanId`] - where to find a plan (local path or, eventually, a git URL).
//! - [`PlanNodeId`] - how to name a specific node inside a planned tree for causality
//!   references (`requires` / `required_by`).

use lusid_resource::AtomKey;
use lusid_store::StoreItemId;
use rimu::SourceId;
use serde::{Deserialize, Serialize};
use std::{
    fmt::Display,
    path::{Path, PathBuf},
};
use url::Url;

use crate::path::PlanPath;

/// Location of a plan source. `PlanId::Git` is declared but not yet wired through the
/// store (see the `From<PlanId> for StoreItemId` impl below).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PlanId {
    Path(PathBuf),
    Git(Url, PathBuf),
}

impl PlanId {
    /// Resolve a child plan reference against this plan's directory.
    ///
    /// `self` is treated as a file path; the child is joined against the file's parent
    /// directory. So joining `"foo/bar.lusid"` with `"baz.lusid"` yields `"foo/baz.lusid"`.
    pub fn join<P: AsRef<Path>>(&self, path: P) -> PlanId {
        match self {
            PlanId::Path(current_path) => PlanId::Path(relative(current_path, path)),
            PlanId::Git(url, current_path) => {
                PlanId::Git(url.clone(), relative(current_path, path))
            }
        }
    }

    /// The local filesystem path, if this plan is a local file. `None` for `Git`.
    pub fn as_path(self) -> Option<PathBuf> {
        match self {
            PlanId::Path(path) => Some(path),
            PlanId::Git(_, _) => None,
        }
    }
}

fn relative<P: AsRef<Path>>(current_path: &Path, next_path: P) -> PathBuf {
    current_path
        .parent()
        .unwrap_or(&PathBuf::default())
        .join(next_path)
}

impl Display for PlanId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanId::Path(path) => write!(f, "Path({})", path.display()),
            PlanId::Git(url, path) => write!(f, "Git({}, {})", url, path.display()),
        }
    }
}

impl From<PlanId> for StoreItemId {
    fn from(value: PlanId) -> Self {
        match value {
            PlanId::Path(path) => StoreItemId::LocalFile(path),
            // TODO(cc): wire `PlanId::Git` through the store. The rest of the pipeline
            // already accepts it (SourceId, diagnostics, etc.) - the missing piece is
            // a Git-aware `StoreItemId` variant.
            PlanId::Git(_url, _path) => todo!(),
        }
    }
}

impl From<PlanId> for SourceId {
    fn from(value: PlanId) -> Self {
        match value {
            PlanId::Path(path) => SourceId::from(path.to_string_lossy().to_string()),
            PlanId::Git(mut url, path) => {
                url.query_pairs_mut()
                    .append_pair("path", &path.to_string_lossy());
                SourceId::from(url.to_string())
            }
        }
    }
}

/// Identifier for any node in a planned tree.
///
/// - `Plan` - the root of a plan.
/// - `PlanItem` - a plan item, by its `path` and the plan file it stands in.
///   Two calls of one nested plan give its items different paths, so their
///   ids don't collide.
/// - `SubItem` - an id a resource gives one of its own parts (e.g. the
///   `"file"` id used by `file` to order mode/user/group atoms), kept apart
///   from the same id elsewhere by its `scope`.
/// - `Key` - the atom of this key, wherever in the tree it is declared. It
///   is no node's own `id`: an entry of `requires` names an atom by it, and
///   [`merge_atoms`](crate::merge_atoms) has that atom answer to it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PlanNodeId {
    Plan(PlanId),
    PlanItem {
        path: PlanPath,
        plan_id: PlanId,
    },
    SubItem {
        scope: SubItemScope,
        item_id: String,
    },
    Key(AtomKey),
}

/// What the ids a resource gives its own parts are scoped by. A scope is
/// built from the item's path or the atom's key alone, so two runs of one
/// plan give every id the same scope.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SubItemScope {
    /// The atoms of the plan item at this path.
    Atoms(PlanPath),
    /// The operations of the change to the atom of this key.
    Operations(AtomKey),
}

impl Display for PlanNodeId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanNodeId::Plan(id) => write!(f, "Plan({id})"),
            PlanNodeId::PlanItem { path, plan_id } => {
                write!(f, "PlanItem(path = {path}, plan = {plan_id})")
            }
            PlanNodeId::SubItem { scope, item_id } => {
                write!(f, "SubItem(scope = {scope}, item = {item_id})")
            }
            PlanNodeId::Key(key) => write!(f, "Key({key})"),
        }
    }
}

impl Display for SubItemScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SubItemScope::Atoms(path) => write!(f, "atoms of {path}"),
            SubItemScope::Operations(key) => write!(f, "operations of {key}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn plan_item(path: &str) -> PlanNodeId {
        PlanNodeId::PlanItem {
            path: path.parse().expect("the test's path is one"),
            plan_id: PlanId::Path(PathBuf::from("nginx.lusid")),
        }
    }

    #[test]
    fn display_gives_a_plan_item_its_written_path() {
        assert_eq!(
            plan_item("outer/inner/package").to_string(),
            "PlanItem(path = outer/inner/package, plan = Path(nginx.lusid))"
        );
    }

    #[test]
    fn display_says_whose_parts_a_sub_item_s_scope_holds() {
        let path: PlanPath = "web/conf".parse().expect("the test's path is one");
        let atom = PlanNodeId::SubItem {
            scope: SubItemScope::Atoms(path),
            item_id: "file".into(),
        };
        assert_eq!(
            atom.to_string(),
            "SubItem(scope = atoms of web/conf, item = file)"
        );
        let operation = PlanNodeId::SubItem {
            scope: SubItemScope::Operations(AtomKey::new("file", "/etc/motd").with_aspect("mode")),
            item_id: "write".into(),
        };
        assert_eq!(
            operation.to_string(),
            "SubItem(scope = operations of file.mode:/etc/motd, item = write)"
        );
    }

    #[test]
    fn display_gives_a_key_as_it_is_written() {
        let key = AtomKey::new("file", "/etc/motd").with_aspect("mode");
        assert_eq!(PlanNodeId::Key(key).to_string(), "Key(file.mode:/etc/motd)");
    }
}
