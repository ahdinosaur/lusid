//! `@resource/secret`: materialise an age-decrypted plaintext onto the target
//! filesystem, referenced by name (agenix-style - the plan names the secret,
//! the plaintext is resolved at apply time against the decrypted secrets
//! bundle on [`Context`]).
//!
//! Differences from `@resource/file`:
//!
//! - `name` names a `*.age` secret by its file stem (e.g. `api_key` →
//!   `secrets/api_key.age`). Plaintext never flows through the plan.
//! - `mode` defaults to `0o600` (owner read/write, nothing for group/world)
//!   when omitted. `@resource/file` leaves mode to the umask.
//!
//! Under the hood this delegates to `@resource/file`'s state/change/operation
//! machinery - the atoms produced are ordinary [`FileResource::Secret`]
//! variants, so downstream scheduling and application are identical.
//!
//! `path` is required and must be an absolute path on the target. Prefer
//! a `/run/...` (tmpfs) location when the consumer doesn't need the
//! plaintext to survive reboots - that keeps plaintext out of backups
//! and off persistent disk.
//!
//! `sudo: true` opts the underlying write, chmod/chown, and state probe
//! into `sudo -A` - same shape as `@resource/file`. Use when the
//! consuming service expects the plaintext under a root-owned path
//! (`/etc/grafana/admin_password`, `/root/.config/certbot/credentials.ini`,
//! etc.). Default `false`; the secret stays a user-side write.

use std::fmt::{self, Display};

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::file::{FileGroup, FileMode, FileOwner, FilePath, FileUser},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::OsKind;
use rimu::Spanned;
use serde::{Deserialize, Serialize};

use crate::resources::file::{File, FileChange, FileResource, FileState, FileStateError};
use crate::{AtomKey, First, Made, Offline, ResourceType, Undo, UndoReach};

/// Default mode applied when the plan omits `mode`. `0o600` = read/write
/// for the owner only. Overridable by the plan (e.g. a secret that is
/// deliberately group-readable for a multi-user service).
pub const DEFAULT_MODE: u32 = 0o600;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretParams {
    pub name: String,
    pub path: FilePath,
    pub mode: Option<FileMode>,
    pub user: Option<FileUser>,
    pub group: Option<FileGroup>,
    /// See module docs. When true, the write + chmod/chown + state
    /// probe shell out under `sudo -A`.
    pub sudo: bool,
}

impl DeclaredParams for SecretParams {
    const MEANS: &'static str =
        "A file that holds one of the project's secrets, decrypted on the way to the machine.";

    const SHAPES: &'static [Shape] = &[Shape::of(
        &[
            Param::new(
                "name",
                Kind::String,
                "The secret's name: the file `<name>.age` in the project's secrets directory.",
            ),
            Param::new(
                "path",
                Kind::TargetPath,
                "Where the file is on the machine.",
            ),
        ],
        &[
            Param::new(
                "mode",
                Kind::Number,
                "The file's mode. `0o600` where it is left out.",
            ),
            Param::new("user", Kind::String, "The user that owns the file."),
            Param::new("group", Kind::String, "The group that owns the file."),
            Param::new(
                "sudo",
                Kind::Boolean,
                "True to read and write the file under `sudo -A`. False where it is left out.",
            ),
        ],
    )];

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let name = fields.required_string("name")?;
        let path = FilePath::new(fields.required_target_path("path")?);
        let mode = fields.optional_u32("mode")?.map(FileMode::new);
        let user = fields.optional_string("user")?.map(FileUser::new);
        let group = fields.optional_string("group")?.map(FileGroup::new);
        let sudo = fields.optional_bool("sudo")?.unwrap_or(false);
        Ok(SecretParams {
            name,
            path,
            mode,
            user,
            group,
            sudo,
        })
    }
}

impl Display for SecretParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let prefix = if self.sudo { "[sudo] " } else { "" };
        write!(f, "{prefix}Secret(name={}, path={})", self.name, self.path)
    }
}

#[derive(Debug, Clone)]
pub struct Secret;

#[async_trait]
impl ResourceType for Secret {
    const ID: &'static str = "secret";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux, OsKind::Macos];

    type Params = SecretParams;
    type Resource = FileResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let SecretParams {
            name,
            path,
            mode,
            user,
            group,
            sudo,
        } = params;
        let mode = mode.unwrap_or_else(|| FileMode::new(DEFAULT_MODE));

        let mut nodes = vec![
            CausalityTree::leaf(
                CausalityMeta::id("file".into()),
                FileResource::Secret {
                    name,
                    path: path.clone(),
                    mode: None,
                    owner: FileOwner::default(),
                    sudo,
                },
            ),
            // Always emit a Mode atom: the default mode is a guarantee of this
            // module, not a suggestion. A no-op (already-correct mode) collapses
            // to no change at the change() layer.
            CausalityTree::leaf(
                CausalityMeta::requires(vec!["file".into()]),
                FileResource::Mode {
                    path: path.clone(),
                    mode,
                    sudo,
                },
            ),
        ];

        if let Some(user) = user {
            nodes.push(CausalityTree::leaf(
                CausalityMeta::requires(vec!["file".into()]),
                FileResource::User {
                    path: path.clone(),
                    user,
                    sudo,
                },
            ));
        }

        if let Some(group) = group {
            nodes.push(CausalityTree::leaf(
                CausalityMeta::requires(vec!["file".into()]),
                FileResource::Group { path, group, sudo },
            ));
        }

        nodes
    }

    fn offline(resource: &Self::Resource) -> Offline {
        File::offline(resource)
    }

    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        File::fetch(resource)
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        <File as ResourceType>::first(resource, state)
    }

    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        <File as ResourceType>::undo(made)
    }

    fn undo_reach() -> UndoReach {
        <File as ResourceType>::undo_reach()
    }

    fn key(resource: &Self::Resource, path: &impl Display) -> AtomKey {
        <File as ResourceType>::key(resource, path)
    }

    type State = FileState;
    type StateError = FileStateError;

    /// A secret's atoms are file atoms, probed as a file's are.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        File::cannot_probe_yet(error)
    }

    async fn state(
        ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        <File as ResourceType>::state(ctx, resource).await
    }

    type Change = FileChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        <File as ResourceType>::change(resource, state)
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        <File as ResourceType>::operations(change)
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    /// A secret's atoms are file atoms, so the file a secret writes and a
    /// file an `@resource/file` item writes at one location have one key.
    #[test]
    fn a_secret_s_atoms_take_a_file_s_keys() {
        let params = SecretParams {
            name: "api_token".into(),
            path: FilePath::new("/etc/myapp/token"),
            mode: None,
            user: Some(FileUser::new("myapp")),
            group: Some(FileGroup::new("myapp")),
            sudo: false,
        };
        assert_eq!(
            written_keys::<Secret>(params),
            [
                "file:/etc/myapp/token",
                "file.mode:/etc/myapp/token",
                "file.user:/etc/myapp/token",
                "file.group:/etc/myapp/token",
            ]
        );
    }

    /// A secret's atoms are file atoms, so they agree as a file's do, and a
    /// secret and a file at one location never agree on what it holds.
    #[test]
    fn two_secret_atoms_of_one_key_agree_on_one_secret_one_value_and_one_sudo() {
        let secret = |name: &str, mode, sudo| {
            ResourceParams::Secret(SecretParams {
                name: name.into(),
                path: FilePath::new("/etc/myapp/token"),
                mode,
                user: None,
                group: None,
                sudo,
            })
        };
        let plain = || secret("api_token", None, false);
        let content = "file:/etc/myapp/token";
        let mode = "file.mode:/etc/myapp/token";

        assert_eq!(
            agreement(plain(), plain()),
            [format!("{content} agrees"), format!("{mode} agrees")]
        );
        assert_eq!(
            agreement(plain(), secret("other_token", None, false)),
            [format!("{content} differs"), format!("{mode} agrees")]
        );
        assert_eq!(
            agreement(
                plain(),
                secret("api_token", Some(FileMode::new(0o640)), false)
            ),
            [format!("{content} agrees"), format!("{mode} differs")]
        );
        assert_eq!(
            agreement(plain(), secret("api_token", None, true)),
            [format!("{content} differs"), format!("{mode} differs")]
        );

        let file = ResourceParams::File(crate::file::FileParams::Present {
            path: FilePath::new("/etc/myapp/token"),
            mode: None,
            user: None,
            group: None,
            sudo: false,
        });
        assert_eq!(agreement(plain(), file), [format!("{content} differs")]);
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::{ProbeError, cannot_probe_yet_without_its_program};

    #[tokio::test]
    async fn a_secret_atom_under_sudo_cannot_be_probed_yet_where_sudo_is_not_there() {
        cannot_probe_yet_without_its_program(|error| {
            Secret::cannot_probe_yet(&ProbeError::from(error).into())
        })
        .await;
    }

    /// The atom that holds the secret is the plan error. The atoms beside
    /// it are a file's own, and answer as a file's do.
    #[test]
    fn a_secret_s_file_is_a_plan_error_offline() {
        let params = SecretParams {
            name: "api_token".into(),
            path: FilePath::new("/etc/myapp/token"),
            mode: None,
            user: None,
            group: None,
            sudo: false,
        };
        assert_eq!(
            crate::key::offline_answers::<Secret>(params),
            [Offline::PlanError, Offline::AsLive]
        );
    }

    #[test]
    fn a_secret_s_atoms_fetch_nothing() {
        let params = SecretParams {
            name: "api_token".into(),
            path: FilePath::new("/etc/myapp/token"),
            mode: None,
            user: None,
            group: None,
            sudo: false,
        };
        assert_eq!(
            crate::key::fetch_answers::<Secret>(params),
            [crate::Fetch::Nothing, crate::Fetch::Nothing]
        );
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;
    use crate::file::Content;

    /// A secret's atoms are a file's, and read as a file's do.
    #[test]
    fn a_secret_that_is_not_there_reads_as_made_and_one_that_differs_as_changed() {
        let atom = FileResource::Secret {
            name: "api_token".into(),
            path: FilePath::new("/etc/myapp/token"),
            mode: None,
            owner: Default::default(),
            sudo: false,
        };
        let desired = Content::redacted(b"new");
        let differs = |current: Option<Content>| FileState::NotSourced {
            current,
            desired: desired.clone(),
        };
        assert_eq!(
            Secret::first(&atom, &differs(None)),
            First::Thing(Did::Made)
        );
        assert_eq!(
            Secret::first(&atom, &differs(Some(Content::redacted(b"old")))),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Secret::first(
                &atom,
                &FileState::Sourced {
                    content: desired.clone()
                }
            ),
            First::Thing(Did::Found)
        );
    }
}
