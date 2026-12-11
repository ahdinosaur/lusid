use std::{fmt::Display, path::PathBuf};

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_fs::{self as fs, FsError};
use lusid_operation::{
    Operation,
    operations::{file::FilePath, git::GitOperation},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::OsKind;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo, UndoReach,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GitParams {
    pub repo: String,
    pub path: FilePath,
    pub version: Option<String>,
    pub update: Option<bool>,
    pub force: Option<bool>,
}

impl DeclaredParams for GitParams {
    const MEANS: &'static str = "A git checkout at a path on the machine.";

    const SHAPES: &'static [Shape] = &[Shape::of(
        &[
            Param::new("repo", Kind::String, "The repository's URL."),
            Param::new(
                "path",
                Kind::TargetPath,
                "Where the checkout is on the machine.",
            ),
        ],
        &[
            Param::new(
                "version",
                Kind::String,
                "The branch, tag or commit to check out.",
            ),
            Param::new(
                "update",
                Kind::Boolean,
                "Whether a checkout on a branch is pulled on every apply, fast-forward only, and whether a checkout of `version` fetches first. True where it is left out.",
            ),
            Param::new(
                "force",
                Kind::Boolean,
                "True to go on where the checkout has local changes: a checkout of `version` then discards them. False where it is left out, and such a checkout then fails where it would be pulled or checked out.",
            ),
        ],
    )];

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let repo = fields.required_string("repo")?;
        let path = FilePath::new(fields.required_target_path("path")?);
        let version = fields.optional_string("version")?;
        let update = fields.optional_bool("update")?;
        let force = fields.optional_bool("force")?;
        Ok(GitParams {
            repo,
            path,
            version,
            update,
            force,
        })
    }
}

impl Display for GitParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Git(repo = {}, path = {}, version = {:?}, update = {:?}, force = {:?})",
            self.repo, self.path, self.version, self.update, self.force
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitResource {
    pub repo: String,
    pub path: FilePath,
    pub version: Option<String>,
    pub update: bool,
    pub force: bool,
}

impl Display for GitResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Git(repo = {}, path = {}, version = {:?}, update = {}, force = {})",
            self.repo, self.path, self.version, self.update, self.force
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GitState {
    Absent,
    Present {
        head: Option<String>,
        /// The name of the local branch `HEAD` is on, as an item's
        /// `version` names it: none where `HEAD` is detached.
        branch: Option<String>,
        is_dirty: bool,
        /// The commit the item's `version` names in the checkout, where it
        /// is no branch of it and resolves there. A checkout of a tag or
        /// of a short commit leaves `HEAD` detached at this commit, which
        /// is not `version` as written.
        version_commit: Option<String>,
    },
}

impl Display for GitState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitState::Absent => write!(f, "Git::Absent"),
            GitState::Present {
                head,
                branch,
                is_dirty,
                version_commit,
            } => {
                write!(
                    f,
                    "Git::Present(head = {:?}, branch = {:?}, is_dirty = {is_dirty}, version_commit = {:?})",
                    head, branch, version_commit
                )
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum GitStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error(transparent)]
    Fs(#[from] FsError),

    #[error("path is not a git repo: {path}")]
    NotRepo { path: FilePath },

    #[error("git dir mismatch: expected {expected}, got {actual}")]
    GitDirMismatch { expected: String, actual: String },

    #[error("remote origin mismatch: expected {expected}, got {actual:?}")]
    RemoteMismatch {
        expected: String,
        actual: Option<String>,
    },

    #[error("working tree has uncommitted changes")]
    Dirty,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GitChange {
    /// A clone, and where the item names a `version`, a checkout of it
    /// in the same change: what requires the item reads that version
    /// from the first apply.
    Clone {
        repo: String,
        path: FilePath,
        version: Option<String>,
    },
    Checkout {
        path: FilePath,
        version: String,
        force: bool,
        fetch: bool,
    },
    Pull {
        path: FilePath,
    },
}

impl Display for GitChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GitChange::Clone {
                repo,
                path,
                version,
            } => write!(
                f,
                "Git::Clone(repo = {}, path = {}, version = {:?})",
                repo, path, version
            ),
            GitChange::Checkout {
                path,
                version,
                force,
                fetch,
            } => write!(
                f,
                "Git::Checkout(path = {}, version = {}, force = {}, fetch = {})",
                path, version, force, fetch
            ),
            GitChange::Pull { path } => write!(f, "Git::Pull(path = {})", path),
        }
    }
}

impl ResourceChangeTrait for GitChange {
    fn kind(&self) -> ChangeKind {
        match self {
            GitChange::Clone { .. } => ChangeKind::Added,
            GitChange::Checkout { .. } | GitChange::Pull { .. } => ChangeKind::Modified,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Git;

#[async_trait]
impl ResourceType for Git {
    const ID: &'static str = "git";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux, OsKind::Macos];

    type Params = GitParams;
    type Resource = GitResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            GitResource {
                repo: params.repo,
                path: params.path,
                version: params.version,
                update: params.update.unwrap_or(true),
                force: params.force.unwrap_or(false),
            },
        )]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    /// A checkout is pinned where its `version` is a commit's full id,
    /// which names the commit by its content.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource.version.as_deref() {
            Some(version) if is_a_full_commit_id(version) => crate::Fetch::Pinned,
            _ => crate::Fetch::NotPinned(crate::NotPinned::GitVersion {
                version: resource.version.clone(),
            }),
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: nothing at the path.
        let nothing_there = matches!(state, GitState::Absent);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A checkout has no undo: it is left behind, since a working tree
    /// may hold work lusid did not write. The entry is dropped and the
    /// run says so.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Leave
    }

    /// No removal of a checkout is made. One built later would delete a
    /// tree of files.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, resource.path.to_string())
    }

    type State = GitState;
    type StateError = GitStateError;

    /// The probe starts `git`, once the checkout's directory is there. With
    /// no directory it answers `Absent` and starts nothing.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, GitStateError::Command(error) if error.program_not_found())
    }

    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        if !fs::path_exists(resource.path.as_path()).await? {
            return Ok(GitState::Absent);
        }

        // Check path is a git directory
        let git_dir = git_run(resource, ["rev-parse", "--git-dir"]).await?;
        let git_dir = String::from_utf8_lossy(&git_dir).trim().to_string();
        let expected_git_dir = resource.path.as_path().join(".git");
        let actual_git_dir = resolve_git_dir(resource.path.as_path(), &git_dir);
        if expected_git_dir != actual_git_dir {
            return Err(GitStateError::GitDirMismatch {
                expected: expected_git_dir.display().to_string(),
                actual: actual_git_dir.display().to_string(),
            });
        }

        // Check git remote of path matches the expected repo url
        let remote = match git_run(resource, ["config", "--get", "remote.origin.url"]).await {
            Ok(output) => Some(String::from_utf8_lossy(&output).trim().to_string()),
            Err(_) => None,
        };
        if remote.as_deref() != Some(resource.repo.as_str()) {
            return Err(GitStateError::RemoteMismatch {
                expected: resource.repo.clone(),
                actual: remote,
            });
        }

        // A probe writes nothing a plan manages, and a preview probes
        // every atom. A plain `git status` refreshes the index and writes
        // it back, so it is told to take no lock it can do without.
        let status = git_run(resource, ["--no-optional-locks", "status", "--porcelain"]).await?;
        let is_dirty = !status.is_empty();

        let head = git_run(resource, ["rev-parse", "HEAD"])
            .await
            .ok()
            .map(|s| String::from_utf8_lossy(&s).trim().to_string());
        // The full ref, since `--short` gives `heads/<name>` where a tag
        // shares the branch's name.
        let branch = git_run(resource, ["symbolic-ref", "--quiet", "HEAD"])
            .await
            .ok()
            .and_then(|s| {
                String::from_utf8_lossy(&s)
                    .trim()
                    .strip_prefix("refs/heads/")
                    .map(str::to_string)
            });
        let version_commit = match resource.version.as_deref() {
            Some(version) => version_commit(resource, version).await,
            None => None,
        };

        // Refuse a dirty working tree only when the resource would otherwise
        // mutate it (pull/checkout). A clone whose tree is dirtied by some
        // downstream resource but which lusid no longer intends to touch
        // (e.g. `update: false`, no `version`) stays a no-op so re-applies
        // remain idempotent. `force: true` defers the decision to the
        // underlying git op: `pull --ff-only` still refuses non-fast-forward
        // merges, but `checkout -f` will discard local changes - that is
        // what `force` opts into.
        if is_dirty && !resource.force {
            let intended = change_for_present(
                resource,
                head.as_deref(),
                branch.as_deref(),
                version_commit.as_deref(),
            );
            if matches!(
                intended,
                Some(GitChange::Pull { .. } | GitChange::Checkout { .. })
            ) {
                return Err(GitStateError::Dirty);
            }
        }

        Ok(GitState::Present {
            head,
            branch,
            is_dirty,
            version_commit,
        })
    }

    type Change = GitChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match state {
            GitState::Absent => Some(GitChange::Clone {
                repo: resource.repo.clone(),
                path: resource.path.clone(),
                version: resource.version.clone(),
            }),
            GitState::Present {
                head,
                branch,
                version_commit,
                ..
            } => change_for_present(
                resource,
                head.as_deref(),
                branch.as_deref(),
                version_commit.as_deref(),
            ),
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            GitChange::Clone {
                repo,
                path,
                version: None,
            } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                Operation::Git(GitOperation::Clone { repo, path }),
            )],
            // A checkout after the clone, and not `git clone --branch`,
            // since a `version` may be a commit, which `--branch` refuses.
            // The clone fetched everything, so the checkout fetches nothing.
            GitChange::Clone {
                repo,
                path,
                version: Some(version),
            } => vec![
                CausalityTree::leaf(
                    CausalityMeta::id("clone".into()),
                    Operation::Git(GitOperation::Clone {
                        repo,
                        path: path.clone(),
                    }),
                ),
                CausalityTree::leaf(
                    CausalityMeta::requires(vec!["clone".into()]),
                    Operation::Git(GitOperation::Checkout {
                        path,
                        version: checked_out_as(version),
                        force: false,
                    }),
                ),
            ],
            GitChange::Checkout {
                path,
                version,
                force,
                fetch,
            } => {
                if fetch {
                    vec![
                        CausalityTree::leaf(
                            CausalityMeta::id("fetch".into()),
                            Operation::Git(GitOperation::Fetch { path: path.clone() }),
                        ),
                        CausalityTree::leaf(
                            CausalityMeta::requires(vec!["fetch".into()]),
                            Operation::Git(GitOperation::Checkout {
                                path,
                                version: checked_out_as(version),
                                force,
                            }),
                        ),
                    ]
                } else {
                    vec![CausalityTree::leaf(
                        CausalityMeta::default(),
                        Operation::Git(GitOperation::Checkout {
                            path,
                            version: checked_out_as(version),
                            force,
                        }),
                    )]
                }
            }
            GitChange::Pull { path } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                Operation::Git(GitOperation::Pull { path }),
            )],
        }
    }
}

/// What a checkout that is there needs. It is at its `version` where it is
/// on that branch, or where `HEAD` is the commit `version` names, as
/// written or as `version_commit` resolves it.
fn change_for_present(
    resource: &GitResource,
    head: Option<&str>,
    branch: Option<&str>,
    version_commit: Option<&str>,
) -> Option<GitChange> {
    if let Some(version) = resource.version.as_deref() {
        // A commit's full id names that commit, and never a branch. A
        // checkout may hold a local branch of the same name all the same,
        // as a clone does where the repository's default branch is named
        // so. It is never followed: the checkout is at its version only
        // where `HEAD` is the commit.
        if is_a_full_commit_id(version) {
            if head.is_some_and(|head| head.eq_ignore_ascii_case(version)) {
                return None;
            }
            return Some(GitChange::Checkout {
                path: resource.path.clone(),
                version: version.to_string(),
                force: resource.force,
                fetch: resource.update,
            });
        }
        let matches = branch == Some(version)
            || head == Some(version)
            || version_commit.is_some_and(|commit| head == Some(commit));
        if matches {
            if resource.update && branch == Some(version) {
                return Some(GitChange::Pull {
                    path: resource.path.clone(),
                });
            }
            return None;
        }

        return Some(GitChange::Checkout {
            path: resource.path.clone(),
            version: version.to_string(),
            force: resource.force,
            fetch: resource.update,
        });
    }

    if resource.update && branch.is_some() {
        return Some(GitChange::Pull {
            path: resource.path.clone(),
        });
    }

    None
}

fn resolve_git_dir(base: &std::path::Path, git_dir: &str) -> PathBuf {
    let git_dir_path = PathBuf::from(git_dir);
    if git_dir_path.is_absolute() {
        git_dir_path
    } else {
        base.join(git_dir_path)
    }
}

/// The commit `version` names in the checkout, where it is a tag or a
/// commit, short or full, and resolves there. A tag not fetched yet
/// resolves to nothing. So does a branch, local or remote-tracking: a
/// checkout of a local one puts `HEAD` on it, which a detached `HEAD` at
/// its commit is not, and a checkout that fetches first follows a
/// remote-tracking one upstream. Where a branch and a tag share a name,
/// `git checkout` takes the branch.
async fn version_commit(resource: &GitResource, version: &str) -> Option<String> {
    if has_ref(resource, &format!("refs/heads/{version}")).await {
        return None;
    }
    let tag = format!("refs/tags/{version}");
    let named = if has_ref(resource, &tag).await {
        tag
    } else if names_a_commit(version) {
        version.to_string()
    } else {
        return None;
    };
    // `^{commit}` peels an annotated tag, an object of its own, to the
    // commit it points to.
    let commit = format!("{named}^{{commit}}");
    git_run(
        resource,
        [
            "rev-parse",
            "--verify",
            "--quiet",
            "--end-of-options",
            commit.as_str(),
        ],
    )
    .await
    .ok()
    .map(|s| String::from_utf8_lossy(&s).trim().to_string())
}

async fn has_ref(resource: &GitResource, name: &str) -> bool {
    git_run(resource, ["show-ref", "--verify", "--quiet", name])
        .await
        .is_ok()
}

/// Whether `version` has the form of a commit's name: from the 4 hex
/// digits git shortens a name to at least, to the 64 of a SHA-256 one.
fn names_a_commit(version: &str) -> bool {
    (4..=64).contains(&version.len()) && version.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Whether `version` is a commit's full id: the 40 hex digits of a
/// SHA-1 name, or the 64 of a SHA-256 one. It names one commit for
/// good, where it is checked out as [`checked_out_as`] writes it.
fn is_a_full_commit_id(version: &str) -> bool {
    matches!(version.len(), 40 | 64) && version.bytes().all(|b| b.is_ascii_hexdigit())
}

/// What `git checkout` is told for `version`. A commit's full id is
/// written as `<id>^{commit}`, which names the object and can be no
/// branch's name: told the bare id, git 2.47.3 takes a local branch of
/// that name where the checkout holds one, and leaves `HEAD` on it.
fn checked_out_as(version: String) -> String {
    match is_a_full_commit_id(&version) {
        true => format!("{version}^{{commit}}"),
        false => version,
    }
}

async fn git_run<'a>(
    resource: &GitResource,
    args: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<u8>, CommandError> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(resource.path.as_path()).args(args);
    cmd.run().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use tempfile::tempdir;

    fn resource(
        version: Option<&str>,
        update: bool,
        force: bool,
        path: &Path,
        repo: &str,
    ) -> GitResource {
        GitResource {
            repo: repo.to_string(),
            path: FilePath::new(path.to_string_lossy().into_owned()),
            version: version.map(str::to_string),
            update,
            force,
        }
    }

    fn dummy(version: Option<&str>, update: bool, force: bool) -> GitResource {
        // The `change_for_present` tests never touch the filesystem, so any
        // path-shaped placeholder works.
        resource(version, update, force, Path::new("/nonexistent"), "repo")
    }

    /// A checkout at a commit's full id is never on a branch that it
    /// follows: on a local branch that shares the id's name it is checked
    /// out again, as the object, and never pulled. Where `HEAD` is the
    /// commit it changes nothing, on that branch or off it.
    #[test]
    fn a_checkout_at_a_commit_s_full_id_never_follows_a_branch_of_that_name() {
        let id = "9fceb02d0ae598e95dc970b74767f19372d61af8";
        let elsewhere = "7d03e59a9ed75d3654a407e1f8ee10cf8247292a";
        let r = dummy(Some(id), true, false);

        let change = change_for_present(&r, Some(elsewhere), Some(id), None).expect("a checkout");
        assert!(
            matches!(&change, GitChange::Checkout { version, .. } if version == id),
            "{change}"
        );
        let operations = crate::key::leaves(Git::operations(change));
        let told: Vec<String> = operations.iter().map(ToString::to_string).collect();
        assert!(
            told.iter()
                .any(|operation| operation.contains(&format!("{id}^{{commit}}"))),
            "{told:?}"
        );

        for branch in [Some(id), Some("main"), None] {
            assert!(change_for_present(&r, Some(id), branch, None).is_none());
        }
        // A shortened id and a branch are checked out as written.
        assert_eq!(checked_out_as("9fceb02".into()), "9fceb02");
        assert_eq!(checked_out_as("main".into()), "main");
    }

    // --- change_for_present: no `version` -------------------------------

    #[test]
    fn no_version_update_false_is_noop() {
        let r = dummy(None, false, false);
        assert!(change_for_present(&r, Some("HEAD"), Some("main"), None).is_none());
    }

    #[test]
    fn no_version_update_true_on_branch_pulls() {
        let r = dummy(None, true, false);
        let change = change_for_present(&r, Some("HEAD"), Some("main"), None);
        assert!(matches!(change, Some(GitChange::Pull { .. })));
    }

    #[test]
    fn no_version_update_true_detached_head_is_noop() {
        // No branch to pull onto - nothing meaningful to do.
        let r = dummy(None, true, false);
        assert!(change_for_present(&r, Some("HEAD"), None, None).is_none());
    }

    // --- change_for_present: `version` matches --------------------------

    #[test]
    fn version_matches_branch_update_true_pulls() {
        let r = dummy(Some("main"), true, false);
        let change = change_for_present(&r, Some("HEAD"), Some("main"), None);
        assert!(matches!(change, Some(GitChange::Pull { .. })));
    }

    #[test]
    fn version_matches_branch_update_false_is_noop() {
        let r = dummy(Some("main"), false, false);
        assert!(change_for_present(&r, Some("HEAD"), Some("main"), None).is_none());
    }

    #[test]
    fn version_matches_head_only_is_noop() {
        // Pinned to a sha (or tag) that happens to be HEAD: no branch to pull,
        // no checkout needed.
        let r = dummy(Some("deadbeef"), true, false);
        assert!(change_for_present(&r, Some("deadbeef"), Some("main"), None).is_none());
    }

    // --- change_for_present: `version` mismatches -----------------------

    #[test]
    fn version_mismatch_checks_out_with_resource_flags() {
        let r = dummy(Some("v1"), true, true);
        let change = change_for_present(&r, Some("HEAD"), Some("main"), None).expect("checkout");
        match change {
            GitChange::Checkout {
                version,
                force,
                fetch,
                ..
            } => {
                assert_eq!(version, "v1");
                assert!(force, "force flag should follow resource.force");
                assert!(fetch, "fetch flag should follow resource.update");
            }
            other => panic!("expected Checkout, got {other:?}"),
        }
    }

    #[test]
    fn version_mismatch_no_update_no_force_checks_out_without_fetch() {
        let r = dummy(Some("v1"), false, false);
        let change = change_for_present(&r, Some("HEAD"), Some("main"), None).expect("checkout");
        match change {
            GitChange::Checkout { force, fetch, .. } => {
                assert!(!force);
                assert!(!fetch);
            }
            other => panic!("expected Checkout, got {other:?}"),
        }
    }

    // --- change_for_present: `version` as the probe resolved it ---------

    const COMMIT: &str = "0123abcd0123abcd0123abcd0123abcd0123abcd";

    /// A checkout of a tag or of a short commit leaves `HEAD` detached at
    /// a full commit that is not `version` as written: it is at its
    /// version where `version` resolves to that commit.
    #[test]
    fn a_checkout_at_the_commit_its_version_resolves_to_has_no_change() {
        let r = dummy(Some("v1"), true, false);
        assert!(change_for_present(&r, Some(COMMIT), None, Some(COMMIT)).is_none());
    }

    #[test]
    fn a_checkout_at_another_commit_than_its_version_resolves_to_is_checked_out() {
        let r = dummy(Some("v1"), true, false);
        let change = change_for_present(&r, Some(COMMIT), None, Some("4567"));
        assert!(matches!(change, Some(GitChange::Checkout { .. })));
    }

    /// A repository with no commit yet has no `HEAD`, which is not the
    /// version that resolved to nothing.
    #[test]
    fn a_checkout_with_no_head_is_checked_out() {
        let r = dummy(Some("v1"), true, false);
        let change = change_for_present(&r, None, None, None);
        assert!(matches!(change, Some(GitChange::Checkout { .. })));
    }

    #[test]
    fn a_version_names_a_commit_where_it_is_4_to_64_hex_digits() {
        assert!(names_a_commit("0123"));
        assert!(names_a_commit(COMMIT));
        assert!(names_a_commit(&"a".repeat(64)));
        assert!(!names_a_commit("012"));
        assert!(!names_a_commit(&"a".repeat(65)));
        assert!(!names_a_commit("v1.0"));
        assert!(!names_a_commit("origin/main"));
    }

    // --- change(): nothing at the path ----------------------------------

    /// Each operation of `change`, with its id and what it requires.
    fn operations_of(change: GitChange) -> Vec<(Option<String>, Vec<String>, GitOperation)> {
        Git::operations(change)
            .into_iter()
            .map(|tree| match tree {
                CausalityTree::Leaf {
                    meta,
                    node: Operation::Git(operation),
                } => (meta.id, meta.requires, operation),
                other => panic!("a git change's operations are git leaves: {other:?}"),
            })
            .collect()
    }

    /// The first apply of an item with a `version` leaves the clone on
    /// that version, a branch, a tag or a commit, so what requires the
    /// item reads it in that apply.
    #[test]
    fn a_checkout_that_is_not_there_is_cloned_then_put_on_its_version_in_one_change() {
        let r = dummy(Some("live"), true, false);
        let change = Git::change(&r, &GitState::Absent).expect("a clone");

        let operations = operations_of(change);

        let [
            (clone_id, clone_requires, clone),
            (_, checkout_requires, checkout),
        ] = operations.as_slice()
        else {
            panic!("a clone and a checkout: {operations:?}");
        };
        assert!(matches!(clone, GitOperation::Clone { repo, .. } if repo == "repo"));
        assert!(clone_requires.is_empty());
        assert!(matches!(
            checkout,
            GitOperation::Checkout { version, force: false, .. } if version == "live"
        ));
        let clone_id = clone_id.clone().expect("the clone has an id");
        assert_eq!(
            checkout_requires,
            &[clone_id],
            "the checkout follows the clone"
        );
    }

    #[test]
    fn a_checkout_that_is_not_there_with_no_version_is_cloned_alone() {
        let r = dummy(None, true, false);
        let change = Git::change(&r, &GitState::Absent).expect("a clone");

        let operations = operations_of(change);

        assert!(
            matches!(
                operations.as_slice(),
                [(_, requires, GitOperation::Clone { .. })] if requires.is_empty()
            ),
            "{operations:?}"
        );
    }

    // --- state(): dirty refusal is conditional on intent ----------------
    //
    // These tests drive a real `git` against a tempdir. The `run_git`
    // helper isolates the spawned process from the contributor's global
    // git config (e.g. `commit.gpgsign`, `core.hooksPath`) by pointing
    // `GIT_CONFIG_GLOBAL` and `GIT_CONFIG_SYSTEM` at `/dev/null`.

    /// Run `git` in `dir` and return what it printed, trimmed.
    async fn run_git(dir: &Path, args: &[&str]) -> String {
        let output = tokio::process::Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .await
            .expect("spawn git");
        assert!(output.status.success(), "git {args:?} failed in {dir:?}");
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    /// Initialise a git repo at `path` with an initial commit on `main` and
    /// `remote.origin.url` set to `repo_url` so the remote-mismatch check
    /// in `state()` passes. No network access.
    async fn init_repo(path: &Path, repo_url: &str) {
        run_git(path, &["init", "--quiet", "--initial-branch=main", "."]).await;
        run_git(path, &["config", "user.email", "test@example.invalid"]).await;
        run_git(path, &["config", "user.name", "test"]).await;
        run_git(path, &["commit", "--quiet", "--allow-empty", "-m", "init"]).await;
        run_git(path, &["remote", "add", "origin", repo_url]).await;
    }

    const TEST_REPO_URL: &str = "https://example.invalid/repo.git";

    #[tokio::test]
    async fn dirty_tree_with_noop_intent_does_not_error() {
        // Regression: `update: false`, no `version`. A dirty working tree
        // left by some downstream resource must not block re-applies when
        // lusid has no intent to mutate the tree.
        let dir = tempdir().unwrap();
        init_repo(dir.path(), TEST_REPO_URL).await;
        tokio::fs::write(dir.path().join("artifact.bin"), b"x")
            .await
            .unwrap();

        let r = resource(None, false, false, dir.path(), TEST_REPO_URL);
        let mut ctx = lusid_ctx::Context::create(dir.path()).expect("ctx");
        let state = Git::state(&mut ctx, &r).await.expect("state probe");
        assert!(matches!(state, GitState::Present { is_dirty: true, .. }));
    }

    #[tokio::test]
    async fn dirty_tree_with_pull_intent_errors() {
        // `update: true`, on the named branch, dirty, no `force`: refuse to
        // clobber user changes with a pull.
        let dir = tempdir().unwrap();
        init_repo(dir.path(), TEST_REPO_URL).await;
        tokio::fs::write(dir.path().join("artifact.bin"), b"x")
            .await
            .unwrap();

        let r = resource(None, true, false, dir.path(), TEST_REPO_URL);
        let mut ctx = lusid_ctx::Context::create(dir.path()).expect("ctx");
        let err = Git::state(&mut ctx, &r)
            .await
            .expect_err("dirty tree with pull intent should error");
        assert!(matches!(err, GitStateError::Dirty));
    }

    #[tokio::test]
    async fn dirty_tree_with_checkout_intent_errors() {
        // `version` mismatches the current branch, dirty, no `force`:
        // refuse to clobber user changes with a checkout.
        let dir = tempdir().unwrap();
        init_repo(dir.path(), TEST_REPO_URL).await;
        tokio::fs::write(dir.path().join("artifact.bin"), b"x")
            .await
            .unwrap();

        let r = resource(Some("v1"), false, false, dir.path(), TEST_REPO_URL);
        let mut ctx = lusid_ctx::Context::create(dir.path()).expect("ctx");
        let err = Git::state(&mut ctx, &r)
            .await
            .expect_err("dirty tree with checkout intent should error");
        assert!(matches!(err, GitStateError::Dirty));
    }

    #[tokio::test]
    async fn dirty_tree_with_force_passes_through() {
        // `force: true`: the operator opts back into mutating a dirty tree;
        // state() must not refuse, leaving the call to the downstream op.
        let dir = tempdir().unwrap();
        init_repo(dir.path(), TEST_REPO_URL).await;
        tokio::fs::write(dir.path().join("artifact.bin"), b"x")
            .await
            .unwrap();

        let r = resource(None, true, true, dir.path(), TEST_REPO_URL);
        let mut ctx = lusid_ctx::Context::create(dir.path()).expect("ctx");
        let state = Git::state(&mut ctx, &r).await.expect("state probe");
        assert!(matches!(state, GitState::Present { is_dirty: true, .. }));

        // And `change()` produces a Pull - the dirty gate no longer
        // silently swallows the work; the downstream `pull --ff-only`
        // either succeeds or fails loudly.
        let change = Git::change(&r, &state);
        assert!(matches!(change, Some(GitChange::Pull { .. })));
    }

    /// A probe is a read: a preview makes one of every atom, and may write
    /// nothing a plan manages. A plain `git status` refreshes the index
    /// and writes it back where a tracked file's time has moved since the
    /// index was written.
    #[tokio::test]
    async fn the_probe_leaves_the_checkout_s_index_byte_for_byte_as_it_was() {
        let dir = tempdir().unwrap();
        init_repo(dir.path(), TEST_REPO_URL).await;
        let tracked = dir.path().join("tracked.txt");
        tokio::fs::write(&tracked, b"x").await.unwrap();
        run_git(dir.path(), &["add", "tracked.txt"]).await;
        run_git(dir.path(), &["commit", "--quiet", "-m", "track a file"]).await;
        // The file's time moves after the index was last written, and its
        // content stays. The time is far in the past, so git's own guard
        // for a file written in the same second as the index is not in
        // play.
        let moved = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
        std::fs::File::options()
            .write(true)
            .open(&tracked)
            .and_then(|file| file.set_modified(moved))
            .expect("change the tracked file's time");
        let index = dir.path().join(".git/index");
        let before = std::fs::read(&index).expect("read the index");

        // A `version` with a commit's form, so the probe looks for it as a
        // branch, then as a tag, then resolves it.
        let r = resource(Some("0123"), false, false, dir.path(), TEST_REPO_URL);
        let mut ctx = lusid_ctx::Context::create(dir.path()).expect("ctx");
        let state = Git::state(&mut ctx, &r).await.expect("state probe");

        assert!(matches!(
            state,
            GitState::Present {
                is_dirty: false,
                ..
            }
        ));
        let after = std::fs::read(&index).expect("read the index");
        assert!(after == before, "the probe wrote the index");

        // The checkout is one whose index a plain status does rewrite, so
        // the assertion above holds something.
        run_git(dir.path(), &["status", "--porcelain"]).await;
        let rewritten = std::fs::read(&index).expect("read the index");
        assert!(
            rewritten != before,
            "a plain `git status` left this index as it was, so this test holds nothing"
        );
    }

    // --- state(): `version` resolved to its commit ----------------------

    async fn version_commit_of(dir: &Path, version: &str) -> Option<String> {
        let r = resource(Some(version), false, false, dir, TEST_REPO_URL);
        let mut ctx = lusid_ctx::Context::create(dir).expect("ctx");
        match Git::state(&mut ctx, &r).await.expect("state probe") {
            GitState::Present { version_commit, .. } => version_commit,
            GitState::Absent => panic!("the checkout is there"),
        }
    }

    /// An annotated tag is an object of its own: the probe reads the
    /// commit it points to, which is what `HEAD` holds after a checkout
    /// of it.
    #[tokio::test]
    async fn the_probe_resolves_an_annotated_tag_and_a_short_commit_to_their_commit() {
        let dir = tempdir().unwrap();
        init_repo(dir.path(), TEST_REPO_URL).await;
        run_git(dir.path(), &["tag", "--annotate", "-m", "one", "v1"]).await;
        let commit = run_git(dir.path(), &["rev-parse", "HEAD"]).await;
        assert_ne!(
            run_git(dir.path(), &["rev-parse", "v1"]).await,
            commit,
            "the tag is an object of its own, so this test holds something"
        );

        assert_eq!(
            version_commit_of(dir.path(), "v1").await.as_deref(),
            Some(commit.as_str())
        );
        assert_eq!(
            version_commit_of(dir.path(), &commit[..7]).await.as_deref(),
            Some(commit.as_str())
        );
        assert_eq!(version_commit_of(dir.path(), "v2").await, None);
    }

    /// A checkout of a branch puts `HEAD` on it, which a detached `HEAD`
    /// at its commit is not: the probe resolves no branch. Nor a
    /// remote-tracking branch, which a checkout that fetches first follows
    /// upstream.
    #[tokio::test]
    async fn the_probe_resolves_no_branch() {
        let dir = tempdir().unwrap();
        init_repo(dir.path(), TEST_REPO_URL).await;
        run_git(
            dir.path(),
            &["update-ref", "refs/remotes/origin/main", "HEAD"],
        )
        .await;
        run_git(dir.path(), &["checkout", "--quiet", "--detach", "main"]).await;

        assert_eq!(version_commit_of(dir.path(), "main").await, None);
        assert_eq!(version_commit_of(dir.path(), "origin/main").await, None);
        let r = resource(Some("main"), false, false, dir.path(), TEST_REPO_URL);
        let mut ctx = lusid_ctx::Context::create(dir.path()).expect("ctx");
        let state = Git::state(&mut ctx, &r).await.expect("state probe");
        assert!(matches!(
            Git::change(&r, &state),
            Some(GitChange::Checkout { .. })
        ));
    }

    // --- state(): the branch `HEAD` is on ------------------------------

    /// Where a tag shares the branch's name, git shortens the branch's ref
    /// to `heads/<name>`. A checkout on that branch is at its version all
    /// the same: `git checkout <name>` takes the branch. The branch moves
    /// past the tag, so the checkout is at its version by its branch alone.
    #[tokio::test]
    async fn a_checkout_on_a_branch_that_shares_its_name_with_a_tag_reads_as_at_its_version() {
        let dir = tempdir().unwrap();
        init_repo(dir.path(), TEST_REPO_URL).await;
        run_git(dir.path(), &["tag", "v1"]).await;
        run_git(dir.path(), &["checkout", "--quiet", "-b", "v1"]).await;
        run_git(
            dir.path(),
            &["commit", "--quiet", "--allow-empty", "-m", "two"],
        )
        .await;
        assert_eq!(
            run_git(dir.path(), &["symbolic-ref", "--short", "HEAD"]).await,
            "heads/v1",
            "git shortens the branch's ref, so this test holds something"
        );

        let mut ctx = lusid_ctx::Context::create(dir.path()).expect("ctx");
        let r = resource(Some("v1"), false, false, dir.path(), TEST_REPO_URL);
        let state = Git::state(&mut ctx, &r).await.expect("state probe");
        assert!(
            matches!(&state, GitState::Present { branch: Some(branch), .. } if branch == "v1"),
            "{state}"
        );
        assert!(Git::change(&r, &state).is_none(), "{state}");

        let r = resource(Some("v1"), true, false, dir.path(), TEST_REPO_URL);
        let state = Git::state(&mut ctx, &r).await.expect("state probe");
        assert!(
            matches!(Git::change(&r, &state), Some(GitChange::Pull { .. })),
            "{state}"
        );
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    /// A checkout is keyed by where it is, whichever repository and
    /// version it is asked to hold.
    #[test]
    fn a_git_atom_s_key_is_the_checkout_s_location() {
        let params = GitParams {
            repo: "https://example.com/dotfiles.git".into(),
            path: FilePath::new("/home/me/dotfiles"),
            version: Some("main".into()),
            update: None,
            force: None,
        };
        assert_eq!(written_keys::<Git>(params), ["git:/home/me/dotfiles"]);
    }

    #[test]
    fn two_git_atoms_of_one_location_agree_on_one_repo_one_version_and_one_way_to_update() {
        let checkout = |repo: &str, version: &str, update, force| {
            ResourceParams::Git(GitParams {
                repo: repo.into(),
                path: FilePath::new("/home/me/dotfiles"),
                version: Some(version.into()),
                update,
                force,
            })
        };
        let repo = "https://example.com/dotfiles.git";
        let plain = || checkout(repo, "main", None, None);
        let key = "git:/home/me/dotfiles";
        // A field left out is the default written out.
        assert_eq!(
            agreement(plain(), checkout(repo, "main", Some(true), Some(false))),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(
                plain(),
                checkout("https://example.com/other.git", "main", None, None)
            ),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(plain(), checkout(repo, "v1", None, None)),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(plain(), checkout(repo, "main", Some(false), None)),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(plain(), checkout(repo, "main", None, Some(true))),
            [format!("{key} differs")]
        );
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_git_atom_cannot_be_probed_yet_where_git_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Git::cannot_probe_yet(&error.into())).await;
    }

    #[test]
    fn a_git_atom_applies_offline_as_on_a_live_machine() {
        let params = GitParams {
            repo: "https://example.com/dotfiles.git".into(),
            path: FilePath::new("/home/me/dotfiles"),
            version: None,
            update: None,
            force: None,
        };
        assert_eq!(
            crate::key::offline_answers::<Git>(params),
            [Offline::AsLive]
        );
    }

    #[test]
    fn a_git_atom_s_fetch_is_pinned_where_its_version_is_a_commit_s_full_id() {
        let at = |version: Option<&str>| GitResource {
            repo: "https://example.com/dotfiles.git".into(),
            path: FilePath::new("/home/me/dotfiles"),
            version: version.map(str::to_owned),
            update: true,
            force: false,
        };
        let sha1 = "9fceb02d0ae598e95dc970b74767f19372d61af8";
        let sha256 = "0".repeat(64);
        for full in [sha1, sha256.as_str()] {
            assert_eq!(Git::fetch(&at(Some(full))), crate::Fetch::Pinned, "{full}");
        }
        // A branch, a tag, a shortened id and no version at all: each
        // can come to name another commit.
        for moves in [Some("main"), Some("v1.2.0"), Some(&sha1[..12]), None] {
            assert_eq!(
                Git::fetch(&at(moves)),
                crate::Fetch::NotPinned(crate::NotPinned::GitVersion {
                    version: moves.map(str::to_owned),
                }),
                "{moves:?}"
            );
        }
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_checkout_that_is_not_there_reads_as_made_and_one_at_another_version_as_changed() {
        let atom = GitResource {
            repo: "https://example.org/app.git".into(),
            path: FilePath::new("/srv/app"),
            version: Some("v2".into()),
            update: false,
            force: false,
        };
        let at = |branch: &str| GitState::Present {
            head: Some("0123abc".into()),
            branch: Some(branch.into()),
            is_dirty: false,
            version_commit: None,
        };
        assert_eq!(
            Git::first(&atom, &GitState::Absent),
            First::Thing(Did::Made)
        );
        assert_eq!(Git::first(&atom, &at("v1")), First::Thing(Did::Changed));
        assert_eq!(Git::first(&atom, &at("v2")), First::Thing(Did::Found));

        // A checkout on its branch with `update` always has a pull to
        // make, so it never reads as found.
        let updated = GitResource {
            update: true,
            ..atom
        };
        assert_eq!(Git::first(&updated, &at("v2")), First::Thing(Did::Changed));
    }

    /// A checkout of a tag or a short commit is detached at the commit it
    /// names, and reads as found there, though `update` is set.
    #[test]
    fn a_checkout_detached_at_the_commit_its_version_names_reads_as_found() {
        let commit = "0123abcd0123abcd0123abcd0123abcd0123abcd";
        let atom = GitResource {
            repo: "https://example.org/app.git".into(),
            path: FilePath::new("/srv/app"),
            version: Some("v2".into()),
            update: true,
            force: false,
        };
        let detached = |version_commit: &str| GitState::Present {
            head: Some(commit.into()),
            branch: None,
            is_dirty: false,
            version_commit: Some(version_commit.into()),
        };
        assert_eq!(
            Git::first(&atom, &detached(commit)),
            First::Thing(Did::Found)
        );
        assert_eq!(
            Git::first(&atom, &detached("4567")),
            First::Thing(Did::Changed)
        );
    }
}
