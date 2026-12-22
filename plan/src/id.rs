//! Identifiers for plans and their internal nodes.
//!
//! - [`PlanId`] - a plan file's name: its location within the project.
//! - [`PlanNodeId`] - how to name a specific node inside a planned tree for causality
//!   references (`requires` / `required_by`).

use std::{
    fmt::Display,
    path::{Path, PathBuf},
};

use displaydoc::Display as DisplayDoc;
use rimu::SourceId;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use url::Url;

use lusid_params::{DotDotAfterSymlink, leaves_project, resolve_by_text};
use lusid_resource::AtomKey;
use lusid_system::{OsKind, is_relative, name_in_project};

use crate::path::PlanPath;

/// A plan file, by its name.
///
/// `Path` holds the file's location within the project, relative to the
/// directory that holds `lusid.toml`, with no `.` and no `..` in it and a
/// `/` between its parts on every system, as `plans/web.lusid`
/// ([`name_in_project`]). So a path has the same name on every machine and
/// by every way in, and the name is what lusid sends and shows. Where the
/// file is read from is another thing: [`location`](Self::location), under
/// the project's directory as this machine holds it.
///
/// `Git` is declared but not yet wired through the store (see
/// [`location`](Self::location)).
///
/// Note(cc): `Path` is public and read off the wire, so nothing holds a
/// value to the rule above but the functions that make one, `within`,
/// `as_written` and `join`. Make the field private once a caller builds
/// one from input.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum PlanId {
    Path(PathBuf),
    Git(Url, PathBuf),
}

/// Why a path names no plan file of the project.
#[derive(Debug, Clone, PartialEq, Eq, Error, DisplayDoc)]
pub enum PlanNameError {
    /// it is outside the project
    OutsideProject,

    /// a ".." in it follows the symlink "{symlink}", so its text and the disk lead to different files
    DotDotAfterSymlink { symlink: String },

    /// it names the project's own directory, and no file
    ProjectDirectory,

    /// it is an absolute path, where a path is written relative to the file that names it
    Absolute,
}

impl PlanNameError {
    /// `error`, with its symlink named within the project at `root` where
    /// it is in it.
    fn dot_dot(root: &Path, error: DotDotAfterSymlink) -> Self {
        let symlink = match error.symlink.strip_prefix(root) {
            Ok(name) => name_in_project(OsKind::BUILT_FOR, name),
            Err(_) => error.symlink,
        };
        Self::DotDotAfterSymlink {
            symlink: symlink.to_string_lossy().into_owned(),
        }
    }
}

impl PlanId {
    /// The name of the plan file at `location`, in the project at `root`.
    /// `root` is absolute and spelled one way, and `location` is spelled
    /// one way here, by its text ([`resolve_by_text`]).
    ///
    /// A location outside the project has no name, and neither has one
    /// whose `..` follows a symlink, nor the project's directory itself.
    ///
    /// A path a plan or `lusid.toml` writes is named by
    /// [`as_written`](Self::as_written), which also refuses one that leaves
    /// the project and comes back: here the `..` is taken out first.
    pub fn within(root: &Path, location: &Path) -> Result<Self, PlanNameError> {
        let location =
            resolve_by_text(location).map_err(|error| PlanNameError::dot_dot(root, error))?;
        match location.strip_prefix(root) {
            Ok(name) if name.as_os_str().is_empty() => Err(PlanNameError::ProjectDirectory),
            Ok(name) if name.file_name().is_some() => {
                Ok(PlanId::Path(name_in_project(OsKind::BUILT_FOR, name)))
            }
            _ => Err(PlanNameError::OutsideProject),
        }
    }

    /// The name of the plan file a plan or `lusid.toml` writes, as
    /// `written`: a path joined under `root`, with its `.` and `..` still
    /// in it. As [`within`](Self::within), and a path whose text leaves
    /// the project is outside it though it comes back
    /// ([`leaves_project`]): the name it comes back by is the project's
    /// directory on one machine and another on the next.
    pub fn as_written(root: &Path, written: &Path) -> Result<Self, PlanNameError> {
        if leaves_project(root, written) {
            return Err(PlanNameError::OutsideProject);
        }
        Self::within(root, written)
    }

    /// The plan file a `module` string of this plan names: `module`
    /// resolved against this file's directory, by its text.
    ///
    /// So joining `"plans/web.lusid"` with `"../shared/tools.lusid"` yields
    /// `"shared/tools.lusid"`.
    ///
    /// An absolute `module` is refused, though it may lie in the project
    /// here: the project is another directory on another machine, so the
    /// path would name the file by one way in and nothing by the next. It
    /// is any that is not relative on this machine ([`is_relative`]). So
    /// is one that leaves the project and comes back, as
    /// `"../desk/tools.lusid"` from `plan.lusid` in a project named `desk`
    /// ([`as_written`](Self::as_written)).
    pub fn join(&self, root: &Path, module: &str) -> Result<PlanId, PlanNameError> {
        if !is_relative(OsKind::BUILT_FOR, module) {
            return Err(PlanNameError::Absolute);
        }
        match self {
            PlanId::Path(_) => Self::as_written(root, &relative(&self.location(root), module)),
            PlanId::Git(url, current_path) => {
                Ok(PlanId::Git(url.clone(), relative(current_path, module)))
            }
        }
    }

    /// Where this machine holds the file: under `root`, the project's
    /// directory here.
    pub fn location(&self, root: &Path) -> PathBuf {
        match self {
            PlanId::Path(name) => root.join(name),
            // TODO(cc): wire `PlanId::Git` through the store. The rest of the pipeline
            // already accepts it (SourceId, diagnostics, etc.) - the missing piece is
            // a Git-aware `StoreItemId` variant.
            PlanId::Git(_url, _path) => todo!(),
        }
    }

    /// The name, as it is sent and shown: `plans/web.lusid`.
    pub fn name(&self) -> String {
        match self {
            PlanId::Path(name) => name.to_string_lossy().into_owned(),
            PlanId::Git(url, path) => git_source(url, path),
        }
    }

    /// The id rimu knows the file's source by. It is the file's location,
    /// since a relative `host-path` is resolved against it, and a span in
    /// the file is turned back into the name by [`of_source`](Self::of_source).
    pub fn source_id(&self, root: &Path) -> SourceId {
        match self {
            PlanId::Path(_) => SourceId::from(self.location(root).to_string_lossy().into_owned()),
            PlanId::Git(url, path) => SourceId::from(git_source(url, path)),
        }
    }

    /// The name of the plan file whose [`source_id`](Self::source_id) is
    /// `source`, in the project at `root`.
    pub fn of_source(root: &Path, source: &SourceId) -> Result<Self, PlanNameError> {
        Self::within(root, Path::new(source.as_str()))
    }
}

fn relative(current_path: &Path, next_path: &str) -> PathBuf {
    current_path
        .parent()
        .unwrap_or(&PathBuf::default())
        .join(next_path)
}

fn git_source(url: &Url, path: &Path) -> String {
    let mut url = url.clone();
    url.query_pairs_mut()
        .append_pair("path", &path.to_string_lossy());
    url.to_string()
}

impl Display for PlanId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanId::Path(path) => write!(f, "Path({})", path.display()),
            PlanId::Git(url, path) => write!(f, "Git({}, {})", url, path.display()),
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

    fn plan_item(path: &str) -> PlanNodeId {
        PlanNodeId::PlanItem {
            path: path.parse().expect("the test's path is one"),
            plan_id: PlanId::Path(PathBuf::from("nginx.lusid")),
        }
    }

    fn named(root: &str, location: &str) -> Result<String, PlanNameError> {
        PlanId::within(Path::new(root), Path::new(location)).map(|id| id.name())
    }

    #[test]
    fn a_plan_file_is_named_by_its_location_within_the_project() {
        assert_eq!(
            named("/project", "/project/plan.lusid"),
            Ok("plan.lusid".into())
        );
        assert_eq!(
            named("/project", "/project/./plans/../plans/web.lusid"),
            Ok("plans/web.lusid".into())
        );
        let id = PlanId::Path(PathBuf::from("plans/web.lusid"));
        assert_eq!(
            id.location(Path::new("/var/lib/lusid/stage/project")),
            PathBuf::from("/var/lib/lusid/stage/project/plans/web.lusid")
        );
    }

    /// The location is put together as this machine joins a path, which
    /// is with `\` on Windows, and the name holds `/` all the same: in
    /// the text lusid shows and in what it sends.
    #[test]
    fn a_plan_file_in_a_directory_of_the_project_is_named_with_a_slash_on_every_system() {
        let root = Path::new("repos").join("desk");
        let location = root.join("plans").join("web.lusid");

        let id = PlanId::within(&root, &location).expect("the file is in the project");

        assert_eq!(id.name(), "plans/web.lusid");
        let sent = serde_json::to_string(&id).expect("a name");
        assert_eq!(sent, r#"{"Path":"plans/web.lusid"}"#);
        // The name leads back to the file as this machine holds it, and a
        // module is resolved against it.
        assert_eq!(id.location(&root), location);
        let tools = id.join(&root, "../shared/tools.lusid");
        assert_eq!(tools.map(|id| id.name()), Ok("shared/tools.lusid".into()));
        let source = id.source_id(&root);
        assert_eq!(PlanId::of_source(&root, &source), Ok(id));
    }

    #[test]
    fn a_location_outside_the_project_has_no_name() {
        let outside = Err(PlanNameError::OutsideProject);
        assert_eq!(named("/project", "/elsewhere/plan.lusid"), outside);
        assert_eq!(named("/project", "/project/../shared/plan.lusid"), outside);
        assert_eq!(named("/project", "/projects/plan.lusid"), outside);
    }

    #[test]
    fn the_project_directory_is_no_plan_file() {
        let no_file = Err(PlanNameError::ProjectDirectory);
        assert_eq!(named("/project", "/project"), no_file);
        assert_eq!(named("/project", "/project/plans/.."), no_file);
    }

    #[test]
    fn a_module_is_resolved_against_the_name_of_the_file_that_calls_it() {
        let root = Path::new("/project");
        let caller = PlanId::Path(PathBuf::from("plans/web.lusid"));
        let joined = |module: &str| caller.join(root, module).map(|id| id.name());
        assert_eq!(joined("./tools.lusid"), Ok("plans/tools.lusid".into()));
        assert_eq!(
            joined("./../shared/./tools.lusid"),
            Ok("shared/tools.lusid".into())
        );
        assert_eq!(
            joined("../../tools.lusid"),
            Err(PlanNameError::OutsideProject)
        );
        // An absolute module is refused wherever it leads: the project is
        // another directory on the next machine.
        assert_eq!(
            joined("/project/shared/tools.lusid"),
            Err(PlanNameError::Absolute)
        );
        assert_eq!(
            joined("/elsewhere/tools.lusid"),
            Err(PlanNameError::Absolute)
        );
    }

    // A `module` is judged as it is written, as a host path is: the name
    // it comes back by is the project's directory on one machine and
    // another on the next, as a staged copy's `project`.
    #[test]
    fn a_module_that_leaves_the_project_and_comes_back_is_outside_the_project_under_every_root() {
        let outside = Err(PlanNameError::OutsideProject);
        // Each caller, and the climb from its directory to the project's.
        for (caller, climb) in [("plan.lusid", ".."), ("plans/web.lusid", "../..")] {
            let caller = PlanId::Path(PathBuf::from(caller));
            for root in ["/home/me/desk", "/var/lib/lusid/stage/me/runs/t/project"] {
                for back_by in ["desk", "project"] {
                    let module = format!("{climb}/{back_by}/tools.lusid");
                    assert_eq!(
                        caller.join(Path::new(root), &module),
                        outside,
                        "{module} from {} under {root}",
                        caller.name()
                    );
                }
            }
        }
    }

    // Rests on `/` as the separator of a path on the machine lusid runs on,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_source_id_is_the_location_and_reads_back_as_the_name() {
        let root = Path::new("/var/lib/lusid/stage/project");
        let id = PlanId::Path(PathBuf::from("plans/web.lusid"));
        let source = id.source_id(root);
        assert_eq!(
            source.as_str(),
            "/var/lib/lusid/stage/project/plans/web.lusid"
        );
        assert_eq!(PlanId::of_source(root, &source), Ok(id));
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_module_whose_dot_dot_follows_a_symlink_names_the_symlink_within_the_project() {
        let dir = tempfile::tempdir().expect("create the temp dir");
        let root = dir.path();
        std::fs::create_dir(root.join("real")).expect("create the real directory");
        std::os::unix::fs::symlink(root.join("real"), root.join("linked"))
            .expect("create the symlink");

        let caller = PlanId::Path(PathBuf::from("plan.lusid"));
        assert_eq!(
            caller.join(root, "./linked/../tools.lusid"),
            Err(PlanNameError::DotDotAfterSymlink {
                symlink: "linked".into()
            })
        );
        assert_eq!(
            caller.join(root, "./real/../tools.lusid"),
            Ok(PlanId::Path(PathBuf::from("tools.lusid")))
        );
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
