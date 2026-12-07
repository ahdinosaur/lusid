use std::collections::BTreeMap;
use std::fmt::Display;
use std::fmt::Write;
use std::path::Path;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::podman_compose::{
        COMPOSE_CONFIG_HASH_LABEL, ComposeSpans, PodmanComposeOperation, marker_network_name,
    },
};
use lusid_params::{
    DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, SourceName, StructFields,
};
use rimu::{Span, Spanned, Value};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;
use tokio::io;

use crate::resources::podman::{PodmanExistsError, podman_exists};
use crate::{AtomKey, ChangeKind, Offline, ResourceChangeTrait, ResourceType, Scope};

/// Wire-format version baked into [`compose_config_hash`]. Bumping this
/// invalidates every existing compose marker network on the next apply,
/// forcing a recreate cycle. Treat as a versioned hash input.
const COMPOSE_CONFIG_HASH_WIRE_VERSION: &str = "v1";

/// Plan-level parameters for the `@resource/podman-compose` resource.
///
/// Tagged by `state: "present" | "absent"`. Manages a podman-compose project
/// (one project per resource item). Drift is detected via a SHA-256 hash of
/// the declared spec, stored as a label on a lusid-owned marker network
/// created alongside the project - see the resource-level docs in
/// `docs/reference/resources.md` for the full lifecycle.
///
/// The `config_hash` field is populated by [`PodmanComposeParams::prepare`]
/// (run after `validate_host_paths` in the apply pipeline). At parse-time
/// it is `None`; resources expansion expects `Some(_)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PodmanComposeParams {
    Present {
        project: String,
        /// Span of the `project:` value, kept for project-name regex
        /// diagnostics that surface post-parse. Skipped on the wire.
        #[serde(skip, default)]
        project_span: Span,
        files: Vec<SourceName>,
        /// Parallel to `files`: span per element so a "this file is missing"
        /// diagnostic points at the offending list entry. Skipped on the
        /// wire (validation runs pre-emit).
        #[serde(skip, default)]
        files_spans: Vec<Span>,
        /// Compose project working directory. Defaults at parse-time to the
        /// parent directory of `files[0]` so relative paths inside the
        /// compose YAML resolve consistently.
        working_dir: SourceName,
        #[serde(skip, default)]
        working_dir_span: Span,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env_file: Option<SourceName>,
        #[serde(skip, default)]
        env_file_span: Option<Span>,
        /// Populated by [`PodmanComposeParams::prepare`]; `None` until then.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        config_hash: Option<String>,
        /// When set, every shell-out (probe + apply ops) runs under
        /// `sudo -n`. Selects rootful podman: project lives in root's
        /// podman runtime, entirely separate from rootless.
        sudo: bool,
    },
    Absent {
        project: String,
        #[serde(skip, default)]
        project_span: Span,
        sudo: bool,
    },
}

impl DeclaredParams for PodmanComposeParams {
    const MEANS: &'static str =
        "A podman-compose project. `podman-compose` must be on the machine.";

    const SHAPES: &'static [Shape] = {
        const PROJECT: Param = Param::new(
            "project",
            Kind::String,
            "The project's name: lowercase letters, digits, `_` and `-`, starting with a letter or a digit, 63 at most.",
        );
        const SUDO: Param = Param::new(
            "sudo",
            Kind::Boolean,
            "True for root's podman, reached under `sudo -n`, false for the user's own. False where it is left out.",
        );
        &[
            Shape::when(
                "state",
                "present",
                "The project is up, from its compose files as they are now.",
                &[
                    PROJECT,
                    Param::new(
                        "files",
                        Kind::HostPathList,
                        "The compose files, in order: at least one.",
                    ),
                ],
                &[
                    Param::new(
                        "working_dir",
                        Kind::HostPath,
                        "The project's working directory. The first file's directory where it is left out.",
                    ),
                    Param::new(
                        "env_file",
                        Kind::HostPath,
                        "A file of environment variables for the project.",
                    ),
                    SUDO,
                ],
            ),
            Shape::when(
                "state",
                "absent",
                "The project is down. Its named volumes are kept.",
                &[PROJECT],
                &[SUDO],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let state = fields.take_discriminator("state", &["present", "absent"])?;
        Ok(match state {
            "present" => {
                let (project, project_span) = fields.required_string_spanned("project")?.take();
                validate_project_name(&project, &project_span)?;
                let files_spanned = fields.required_host_path_spanned_list("files")?;
                if files_spanned.is_empty() {
                    return Err(Spanned::new(
                        ParseError::InvalidValue {
                            reason: "compose `files:` must contain at least one entry",
                            got: QuotedValue::new(Value::List(vec![])),
                        },
                        project_span,
                    ));
                }
                let (files, files_spans): (Vec<SourceName>, Vec<Span>) =
                    files_spanned.into_iter().map(Spanned::take).unzip();
                let working_dir_spanned = fields.optional_host_path_spanned("working_dir")?;
                let (working_dir, working_dir_span) = match working_dir_spanned {
                    Some(spanned) => spanned.take(),
                    // Default to the directory that holds the first compose
                    // file. The list-non-empty check above guarantees
                    // indexing is safe.
                    None => (files[0].directory(), files_spans[0].clone()),
                };
                let env_file_spanned = fields.optional_host_path_spanned("env_file")?;
                let (env_file, env_file_span) = match env_file_spanned {
                    Some(spanned) => {
                        let (env_file, span) = spanned.take();
                        (Some(env_file), Some(span))
                    }
                    None => (None, None),
                };
                let sudo = fields.optional_bool("sudo")?.unwrap_or(false);
                PodmanComposeParams::Present {
                    project,
                    project_span,
                    files,
                    files_spans,
                    working_dir,
                    working_dir_span,
                    env_file,
                    env_file_span,
                    config_hash: None,
                    sudo,
                }
            }
            "absent" => {
                let (project, project_span) = fields.required_string_spanned("project")?.take();
                validate_project_name(&project, &project_span)?;
                PodmanComposeParams::Absent {
                    project,
                    project_span,
                    sudo: fields.optional_bool("sudo")?.unwrap_or(false),
                }
            }
            _ => unreachable!(),
        })
    }
}

/// Validate a compose project name against `^[a-z0-9][a-z0-9_-]{0,62}$`.
///
/// The regex is enforced here so the value is safe to interpolate into the
/// `down` shell script (see `operation/src/operations/podman_compose.rs`),
/// and so an operator typo like `My_App` surfaces with a spanned diagnostic
/// pointing at the `project:` line rather than failing late inside
/// `podman-compose`'s own argument-parsing.
fn validate_project_name(value: &str, span: &Span) -> Result<(), Spanned<ParseError>> {
    let bytes = value.as_bytes();
    let valid = (1..=63).contains(&bytes.len())
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-');
    if valid {
        Ok(())
    } else {
        Err(Spanned::new(
            ParseError::InvalidValue {
                reason: "compose project name must match ^[a-z0-9][a-z0-9_-]{0,62}$ (lowercase letters, digits, `_`, `-`; ≤63 chars; cannot start with `-` or `_`)",
                got: QuotedValue::new(Value::String(value.to_string())),
            },
            span.clone(),
        ))
    }
}

impl Display for PodmanComposeParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            PodmanComposeParams::Present { project, sudo, .. } => write!(
                f,
                "{}PodmanCompose::Present(project = {project})",
                prefix(*sudo)
            ),
            PodmanComposeParams::Absent { project, sudo, .. } => write!(
                f,
                "{}PodmanCompose::Absent(project = {project})",
                prefix(*sudo)
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PodmanComposeResource {
    Present {
        project: String,
        files: Vec<SourceName>,
        working_dir: SourceName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env_file: Option<SourceName>,
        config_hash: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Absent {
        project: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

impl Display for PodmanComposeResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            PodmanComposeResource::Present { project, sudo, .. } => write!(
                f,
                "{}PodmanCompose::Present(project = {project})",
                prefix(*sudo)
            ),
            PodmanComposeResource::Absent { project, sudo } => write!(
                f,
                "{}PodmanCompose::Absent(project = {project})",
                prefix(*sudo)
            ),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PodmanComposeState {
    /// Marker network not found for the project. Containers labelled with
    /// the project may still exist (e.g. operator brought it up manually):
    /// the `change` function treats this as drift and emits `Up`, which is
    /// mostly idempotent under `podman-compose up -d` on a healthy project.
    Absent,
    /// Marker network exists, carrying the hash label from the most recent
    /// successful apply.
    Present {
        /// Value of the [`COMPOSE_CONFIG_HASH_LABEL`] on the marker network.
        /// `None` if the label is missing - treated as drift so old or
        /// foreign markers get recreated.
        config_hash: Option<String>,
    },
}

impl Display for PodmanComposeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PodmanComposeState::Absent => write!(f, "PodmanCompose::Absent"),
            PodmanComposeState::Present { .. } => write!(f, "PodmanCompose::Present"),
        }
    }
}

#[derive(Error, Debug)]
pub enum PodmanComposeStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error(transparent)]
    Exists(#[from] PodmanExistsError),

    #[error("failed to parse podman network inspect output: {source}\noutput: {output}")]
    ParseNetworkInspect {
        #[source]
        source: serde_json::Error,
        output: String,
    },

    #[error("podman network inspect returned empty array for marker network")]
    NetworkInspectEmpty,
}

/// Subset of `podman network inspect` JSON we care about: just the labels
/// map, where lusid stamps its config-hash on the marker network.
#[derive(Debug, Clone, Default, Deserialize)]
struct InspectNetwork {
    #[serde(rename = "labels", default)]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PodmanComposeChange {
    /// Project absent on target but declared present. Bring it up.
    Up {
        project: String,
        files: Vec<SourceName>,
        working_dir: SourceName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env_file: Option<SourceName>,
        config_hash: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Project present but its hash no longer matches; tear it down and
    /// bring it back up. Marker is uninstalled first, then `down`, then
    /// `up`, then marker is reinstalled - chained via causality `requires`
    /// edges (see [`PodmanCompose::operations`]).
    Recreate {
        project: String,
        files: Vec<SourceName>,
        working_dir: SourceName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env_file: Option<SourceName>,
        config_hash: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Declared absent and the project is up. Tear it down (containers +
    /// networks; named volumes preserved).
    Down {
        project: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

impl Display for PodmanComposeChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            PodmanComposeChange::Up { project, sudo, .. } => {
                write!(f, "{}PodmanCompose::Up(project = {project})", prefix(*sudo))
            }
            PodmanComposeChange::Recreate { project, sudo, .. } => write!(
                f,
                "{}PodmanCompose::Recreate(project = {project})",
                prefix(*sudo)
            ),
            PodmanComposeChange::Down { project, sudo } => write!(
                f,
                "{}PodmanCompose::Down(project = {project})",
                prefix(*sudo)
            ),
        }
    }
}

impl ResourceChangeTrait for PodmanComposeChange {
    fn kind(&self) -> ChangeKind {
        match self {
            PodmanComposeChange::Up { .. } => ChangeKind::Added,
            PodmanComposeChange::Recreate { .. } => ChangeKind::Modified,
            PodmanComposeChange::Down { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PodmanCompose;

#[async_trait]
impl ResourceType for PodmanCompose {
    const ID: &'static str = "podman-compose";

    type Params = PodmanComposeParams;
    type Resource = PodmanComposeResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let resource = match params {
            PodmanComposeParams::Present {
                project,
                files,
                working_dir,
                env_file,
                config_hash,
                sudo,
                ..
            } => PodmanComposeResource::Present {
                project,
                files,
                working_dir,
                env_file,
                // Programmer-invariant: `prepare()` must have run before
                // `resources()`. The apply pipeline (lusid-apply) wires this
                // between `validate_host_paths` and resources expansion;
                // missing here means a caller is bypassing the pipeline.
                config_hash: config_hash.expect(
                    "PodmanComposeParams::prepare must run before PodmanCompose::resources",
                ),
                sudo,
            },
            PodmanComposeParams::Absent { project, sudo, .. } => {
                PodmanComposeResource::Absent { project, sudo }
            }
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), resource)]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// `sudo` picks root's projects, as it picks root's containers for
    /// `@resource/podman`.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let (PodmanComposeResource::Present { project, sudo, .. }
        | PodmanComposeResource::Absent { project, sudo }) = resource;
        AtomKey::new(Self::ID, project).in_scope(Scope::of_user(!sudo))
    }

    type State = PodmanComposeState;
    type StateError = PodmanComposeStateError;

    /// The probe starts `podman`, or `sudo` under `sudo: true`, where it
    /// asks in a way that tells a `podman` that is not there too.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, PodmanComposeStateError::Command(error) if error.program_not_found())
    }

    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let (project, sudo) = match resource {
            PodmanComposeResource::Present { project, sudo, .. }
            | PodmanComposeResource::Absent { project, sudo } => (project, *sudo),
        };
        probe_state(project, sudo).await
    }

    type Change = PodmanComposeChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (PodmanComposeResource::Absent { .. }, PodmanComposeState::Absent) => None,
            (
                PodmanComposeResource::Absent { project, sudo },
                PodmanComposeState::Present { .. },
            ) => Some(PodmanComposeChange::Down {
                project: project.clone(),
                sudo: *sudo,
            }),
            (
                PodmanComposeResource::Present {
                    project,
                    files,
                    working_dir,
                    env_file,
                    config_hash,
                    sudo,
                },
                PodmanComposeState::Absent,
            ) => Some(PodmanComposeChange::Up {
                project: project.clone(),
                files: files.clone(),
                working_dir: working_dir.clone(),
                env_file: env_file.clone(),
                config_hash: config_hash.clone(),
                sudo: *sudo,
            }),
            (
                PodmanComposeResource::Present {
                    project,
                    files,
                    working_dir,
                    env_file,
                    config_hash,
                    sudo,
                },
                PodmanComposeState::Present {
                    config_hash: current_config_hash,
                },
            ) => {
                // Hash mismatch (or missing label on a foreign marker) is the
                // sole drift signal. Match-by-hex avoids podman-compose
                // version-dependent labelling quirks - the marker label was
                // written by lusid with the same `compose_config_hash`
                // function that ran here.
                let hash_matches = current_config_hash.as_deref() == Some(config_hash.as_str());
                if hash_matches {
                    None
                } else {
                    Some(PodmanComposeChange::Recreate {
                        project: project.clone(),
                        files: files.clone(),
                        working_dir: working_dir.clone(),
                        env_file: env_file.clone(),
                        config_hash: config_hash.clone(),
                        sudo: *sudo,
                    })
                }
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            PodmanComposeChange::Up {
                project,
                files,
                working_dir,
                env_file,
                config_hash,
                sudo,
            } => up_ops(
                project,
                files,
                working_dir,
                env_file,
                config_hash,
                sudo,
                None,
            ),
            PodmanComposeChange::Recreate {
                project,
                files,
                working_dir,
                env_file,
                config_hash,
                sudo,
            } => recreate_ops(project, files, working_dir, env_file, config_hash, sudo),
            PodmanComposeChange::Down { project, sudo } => down_ops(project, sudo),
        }
    }
}

/// Probe a compose project's state by its lusid marker network. Asks
/// `podman network exists` first, which alone tells a network that is not
/// there from a podman that failed. A marker that is there is then
/// inspected for its hash, and an inspect that fails is the probe's error.
async fn probe_state(
    project: &str,
    sudo: bool,
) -> Result<PodmanComposeState, PodmanComposeStateError> {
    let marker = marker_network_name(project);
    if !podman_exists::<PodmanComposeStateError>("network", &marker, sudo).await? {
        return Ok(PodmanComposeState::Absent);
    }

    let mut cmd = Command::new("podman");
    cmd.args(["network", "inspect", &marker]);
    let mut cmd = if sudo { cmd.sudo() } else { cmd };
    let stdout = cmd.run().await?;

    let networks: Vec<InspectNetwork> = serde_json::from_slice(&stdout).map_err(|source| {
        PodmanComposeStateError::ParseNetworkInspect {
            source,
            output: String::from_utf8_lossy(&stdout).into_owned(),
        }
    })?;
    let network = networks
        .into_iter()
        .next()
        .ok_or(PodmanComposeStateError::NetworkInspectEmpty)?;
    let config_hash = network.labels.get(COMPOSE_CONFIG_HASH_LABEL).cloned();
    Ok(PodmanComposeState::Present { config_hash })
}

/// Build the operation list for an `Up`: the up, then the marker install,
/// which requires it. Where `after_down_id` is `Some`, the up requires that
/// id too, which an operation the caller adds beside these must carry. Used by
/// both `Up` and `Recreate` changes so the causality wiring lives in one
/// place.
fn up_ops(
    project: String,
    files: Vec<SourceName>,
    working_dir: SourceName,
    env_file: Option<SourceName>,
    config_hash: String,
    sudo: bool,
    after_down_id: Option<&'static str>,
) -> Vec<CausalityTree<Operation>> {
    let mut ops: Vec<CausalityTree<Operation>> = Vec::new();

    let up_meta = CausalityMeta {
        id: Some("compose_up".into()),
        requires: after_down_id.map(|id| vec![id.into()]).unwrap_or_default(),
        ..CausalityMeta::default()
    };
    ops.push(CausalityTree::leaf(
        up_meta,
        Operation::PodmanCompose(PodmanComposeOperation::Up {
            project: project.clone(),
            files,
            working_dir,
            env_file,
            sudo,
            spans: ComposeSpans::default(),
        }),
    ));

    ops.push(CausalityTree::leaf(
        CausalityMeta::requires(vec!["compose_up".into()]),
        Operation::PodmanCompose(PodmanComposeOperation::MarkerInstall {
            project,
            config_hash,
            sudo,
        }),
    ));

    ops
}

/// The id of a down's teardown, which a recreate's up requires.
const COMPOSE_DOWN_ID: &str = "compose_down";

/// Build the operation list for a `Down`: marker uninstall, then project
/// teardown, which requires the uninstall. The teardown carries
/// [`COMPOSE_DOWN_ID`], which a recreate's up requires. Causality IDs are scoped
/// per atom by the `SubItemScope` that `map_plan_subitems` takes (see
/// AGENTS.md), so the same IDs are reused by `recreate_ops` without
/// collision.
///
/// Marker uninstall runs first so a half-failed down does not leave a
/// marker pointing at a stale project.
fn down_ops(project: String, sudo: bool) -> Vec<CausalityTree<Operation>> {
    vec![
        CausalityTree::leaf(
            CausalityMeta::id("compose_marker_uninstall".into()),
            Operation::PodmanCompose(PodmanComposeOperation::MarkerUninstall {
                project: project.clone(),
                sudo,
            }),
        ),
        CausalityTree::leaf(
            CausalityMeta {
                id: Some(COMPOSE_DOWN_ID.into()),
                requires: vec!["compose_marker_uninstall".into()],
                ..CausalityMeta::default()
            },
            Operation::PodmanCompose(PodmanComposeOperation::Down { project, sudo }),
        ),
    ]
}

/// Build the operation list for a `Recreate`: the operations of a `Down`,
/// then those of an `Up`, whose up requires the down's [`COMPOSE_DOWN_ID`].
/// So the scheduler runs them in turn: marker uninstall, down, up, marker
/// install.
fn recreate_ops(
    project: String,
    files: Vec<SourceName>,
    working_dir: SourceName,
    env_file: Option<SourceName>,
    config_hash: String,
    sudo: bool,
) -> Vec<CausalityTree<Operation>> {
    let mut ops = down_ops(project.clone(), sudo);
    let up = up_ops(
        project,
        files,
        working_dir,
        env_file,
        config_hash,
        sudo,
        Some(COMPOSE_DOWN_ID),
    );
    ops.extend(up);
    ops
}

/// Compute the SHA-256 of the compose project's declared spec. Stored as
/// the [`COMPOSE_CONFIG_HASH_LABEL`] on the marker network at apply time
/// and compared against on every state observation to detect drift.
///
/// Inputs are taken in declaration order with `\0` separators so reordering
/// the `files` list (which has meaningful compose-merge semantics) busts
/// the hash and triggers a recreate. The wire-version prefix
/// ([`COMPOSE_CONFIG_HASH_WIRE_VERSION`]) lets a future input-schema change
/// be observably distinct: bump it, and every existing marker is invalidated
/// on the next apply.
///
/// Including the `sudo` flag in the hash means a runtime switch
/// (rootless ↔ rootful) produces a distinct hash even though the two
/// runtimes maintain entirely separate marker networks - matches the
/// single-container resource's per-spec philosophy.
fn compose_config_hash(
    project: &str,
    sudo: bool,
    files: &[(SourceName, Vec<u8>)],
    env_file: Option<(&SourceName, &[u8])>,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(COMPOSE_CONFIG_HASH_WIRE_VERSION.as_bytes());
    hasher.update(b"\0");
    hasher.update(project.as_bytes());
    hasher.update(b"\0");
    hasher.update([if sudo { 0x01 } else { 0x00 }]);
    hasher.update(b"\0");
    let file_count = u32::try_from(files.len()).unwrap_or(u32::MAX);
    hasher.update(file_count.to_le_bytes());
    for (_path, bytes) in files {
        hasher.update(bytes);
        hasher.update(b"\0");
    }
    match env_file {
        Some((_path, bytes)) => {
            hasher.update([0x01]);
            hasher.update(bytes);
        }
        None => hasher.update([0x00]),
    }
    let digest = hasher.finalize();
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Span-aware errors surfaced by [`PodmanComposeParams::prepare`].
#[derive(Debug, Error)]
pub enum PodmanComposePrepareError {
    #[error("failed to read compose file {path} (entry {index} of `files:`): {source}")]
    ComposeFileRead {
        path: SourceName,
        span: Span,
        index: usize,
        #[source]
        source: io::Error,
    },

    #[error("failed to read compose env_file {path}: {source}")]
    ComposeEnvFileRead {
        path: SourceName,
        span: Span,
        #[source]
        source: io::Error,
    },
}

impl PodmanComposeParams {
    /// Read the compose files referenced by the params and bake the
    /// resulting hash into the params. Called by the apply pipeline between
    /// [`crate::ResourceParams::validate_host_paths`] and the `resources()`
    /// expansion. For `Absent` variants this is a pass-through. Each file is
    /// read where the project at `root` holds it, and the hash is of what
    /// the files hold, so it is the same whatever `root` is.
    pub async fn prepare(self, root: &Path) -> Result<Self, PodmanComposePrepareError> {
        match self {
            PodmanComposeParams::Present {
                project,
                project_span,
                files,
                files_spans,
                working_dir,
                working_dir_span,
                env_file,
                env_file_span,
                config_hash: _,
                sudo,
            } => {
                let mut files_with_bytes: Vec<(SourceName, Vec<u8>)> =
                    Vec::with_capacity(files.len());
                for (index, file) in files.iter().enumerate() {
                    let bytes = tokio::fs::read(file.location(root))
                        .await
                        .map_err(|source| PodmanComposePrepareError::ComposeFileRead {
                            path: file.clone(),
                            span: files_spans[index].clone(),
                            index,
                            source,
                        })?;
                    files_with_bytes.push((file.clone(), bytes));
                }
                let env_file_bytes = match (env_file.as_ref(), env_file_span.as_ref()) {
                    (Some(ef), Some(span)) => {
                        let bytes = tokio::fs::read(ef.location(root)).await.map_err(|source| {
                            PodmanComposePrepareError::ComposeEnvFileRead {
                                path: ef.clone(),
                                span: span.clone(),
                                source,
                            }
                        })?;
                        Some(bytes)
                    }
                    _ => None,
                };
                let hash = compose_config_hash(
                    &project,
                    sudo,
                    &files_with_bytes,
                    env_file.as_ref().zip(env_file_bytes.as_deref()),
                );
                Ok(PodmanComposeParams::Present {
                    project,
                    project_span,
                    files,
                    files_spans,
                    working_dir,
                    working_dir_span,
                    env_file,
                    env_file_span,
                    config_hash: Some(hash),
                    sudo,
                })
            }
            other => Ok(other),
        }
    }
}

#[cfg(test)]
mod tests {
    use lusid_causality::compute_epochs;
    use lusid_params::{ParamsContext, ParseParams};

    use super::*;

    fn resource(project: &str, hash: &str) -> PodmanComposeResource {
        PodmanComposeResource::Present {
            project: project.into(),
            files: vec![SourceName::Outside("/etc/compose/app.yaml".into())],
            working_dir: SourceName::Outside("/etc/compose".into()),
            env_file: None,
            config_hash: hash.into(),
            sudo: false,
        }
    }

    #[test]
    fn change_none_when_hash_matches() {
        let r = resource("app", "abc123");
        let s = PodmanComposeState::Present {
            config_hash: Some("abc123".into()),
        };
        assert!(PodmanCompose::change(&r, &s).is_none());
    }

    #[test]
    fn change_up_when_marker_absent() {
        // Adoption: marker missing on a project the operator may have
        // brought up manually. The eventual `up -d` is mostly idempotent
        // and installs the marker on the way through.
        let r = resource("app", "abc123");
        let s = PodmanComposeState::Absent;
        let change = PodmanCompose::change(&r, &s).expect("change");
        assert!(matches!(change, PodmanComposeChange::Up { .. }));
    }

    #[test]
    fn change_recreate_when_hash_differs() {
        let r = resource("app", "newhash");
        let s = PodmanComposeState::Present {
            config_hash: Some("oldhash".into()),
        };
        let change = PodmanCompose::change(&r, &s).expect("change");
        assert!(matches!(change, PodmanComposeChange::Recreate { .. }));
    }

    #[test]
    fn change_recreate_when_label_missing() {
        let r = resource("app", "abc123");
        let s = PodmanComposeState::Present { config_hash: None };
        let change = PodmanCompose::change(&r, &s).expect("change");
        assert!(matches!(change, PodmanComposeChange::Recreate { .. }));
    }

    #[test]
    fn change_down_when_declared_absent_and_present() {
        let r = PodmanComposeResource::Absent {
            project: "app".into(),
            sudo: false,
        };
        let s = PodmanComposeState::Present {
            config_hash: Some("abc123".into()),
        };
        let change = PodmanCompose::change(&r, &s).expect("change");
        assert!(matches!(change, PodmanComposeChange::Down { .. }));
    }

    #[test]
    fn change_up_carries_files_and_sudo() {
        // Regression guard: the Up change must propagate every field from
        // the resource. Catches a `..` rest-pattern accidentally swallowing
        // a new field in a future refactor.
        let r = PodmanComposeResource::Present {
            project: "app".into(),
            files: vec![
                SourceName::Outside("/c/a.yaml".into()),
                SourceName::Outside("/c/b.yaml".into()),
            ],
            working_dir: SourceName::Outside("/c".into()),
            env_file: Some(SourceName::Outside("/c/.env".into())),
            config_hash: "h".into(),
            sudo: true,
        };
        let change = PodmanCompose::change(&r, &PodmanComposeState::Absent).expect("change");
        match change {
            PodmanComposeChange::Up {
                project,
                files,
                working_dir,
                env_file,
                sudo,
                ..
            } => {
                assert_eq!(project, "app");
                assert_eq!(files.len(), 2);
                assert_eq!(working_dir, SourceName::Outside("/c".into()));
                assert!(env_file.is_some());
                assert!(sudo);
            }
            other => panic!("expected Up, got {other:?}"),
        }
    }

    #[test]
    fn change_none_when_absent_matches() {
        let r = PodmanComposeResource::Absent {
            project: "app".into(),
            sudo: false,
        };
        let s = PodmanComposeState::Absent;
        assert!(PodmanCompose::change(&r, &s).is_none());
    }

    fn file_bytes(path: &str, body: &[u8]) -> (SourceName, Vec<u8>) {
        (SourceName::Outside(path.into()), body.to_vec())
    }

    #[test]
    fn hash_changes_when_project_name_changes() {
        let files = vec![file_bytes(
            "/c/a.yaml",
            b"services:\n  web:\n    image: nginx\n",
        )];
        let a = compose_config_hash("app", false, &files, None);
        let b = compose_config_hash("renamed", false, &files, None);
        assert_ne!(a, b);
    }

    #[test]
    fn hash_changes_when_file_bytes_change() {
        let a = compose_config_hash(
            "app",
            false,
            &[file_bytes(
                "/c/a.yaml",
                b"services: { a: { image: nginx } }",
            )],
            None,
        );
        let b = compose_config_hash(
            "app",
            false,
            &[file_bytes(
                "/c/a.yaml",
                b"services: { a: { image: redis } }",
            )],
            None,
        );
        assert_ne!(a, b);
    }

    #[test]
    fn hash_changes_when_file_order_changes() {
        let a_bytes = b"services:\n  a: { image: nginx }\n";
        let b_bytes = b"services:\n  a: { image: redis }\n";
        let a = compose_config_hash(
            "app",
            false,
            &[
                file_bytes("/c/a.yaml", a_bytes),
                file_bytes("/c/b.yaml", b_bytes),
            ],
            None,
        );
        let b = compose_config_hash(
            "app",
            false,
            &[
                file_bytes("/c/b.yaml", b_bytes),
                file_bytes("/c/a.yaml", a_bytes),
            ],
            None,
        );
        assert_ne!(a, b);
    }

    #[test]
    fn hash_changes_when_env_file_added() {
        let files = vec![file_bytes("/c/a.yaml", b"x")];
        let env_path = SourceName::Outside("/c/.env".into());
        let env_bytes: &[u8] = b"X=1\n";
        let without = compose_config_hash("app", false, &files, None);
        let with = compose_config_hash("app", false, &files, Some((&env_path, env_bytes)));
        assert_ne!(without, with);
    }

    #[test]
    fn hash_changes_when_env_file_contents_change() {
        let files = vec![file_bytes("/c/a.yaml", b"x")];
        let env_path = SourceName::Outside("/c/.env".into());
        let a = compose_config_hash("app", false, &files, Some((&env_path, b"X=1\n")));
        let b = compose_config_hash("app", false, &files, Some((&env_path, b"X=2\n")));
        assert_ne!(a, b);
    }

    #[test]
    fn hash_changes_when_sudo_flag_flips() {
        let files = vec![file_bytes("/c/a.yaml", b"x")];
        let rootless = compose_config_hash("app", false, &files, None);
        let rootful = compose_config_hash("app", true, &files, None);
        assert_ne!(rootless, rootful);
    }

    #[test]
    fn hash_stable_across_repeat_compute() {
        let files = vec![file_bytes("/c/a.yaml", b"a"), file_bytes("/c/b.yaml", b"b")];
        assert_eq!(
            compose_config_hash("app", false, &files, None),
            compose_config_hash("app", false, &files, None)
        );
    }

    // -- parser ------------------------------------------------------------

    fn empty_span() -> rimu::Span {
        rimu::Span::new(rimu::SourceId::empty(), 0, 0)
    }

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, empty_span())
    }

    fn object(pairs: Vec<(&str, Value)>) -> Spanned<Value> {
        use indexmap::IndexMap;
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (k, v) in pairs {
            map.insert(k.to_string(), s(v));
        }
        s(Value::Object(map))
    }

    fn host_path(p: &str) -> Value {
        Value::HostPath(std::path::PathBuf::from(p))
    }

    #[test]
    fn parse_present_minimal_form() {
        let params = PodmanComposeParams::parse_params(
            object(vec![
                ("state", Value::String("present".into())),
                ("project", Value::String("myapp".into())),
                ("files", Value::List(vec![s(host_path("/c/app.yaml"))])),
            ]),
            &ParamsContext::new("/project"),
        )
        .expect("parse");
        match params {
            PodmanComposeParams::Present {
                project,
                files,
                sudo,
                ..
            } => {
                assert_eq!(project, "myapp");
                assert_eq!(files.len(), 1);
                assert!(!sudo);
            }
            other => panic!("expected Present, got {other:?}"),
        }
    }

    #[test]
    fn a_compose_item_names_what_it_reads_by_its_place_in_the_project_whatever_the_project_s_root()
    {
        let parsed = |root: &str| {
            let files = vec![s(host_path(&format!("{root}/compose/app.yaml")))];
            let params = PodmanComposeParams::parse_params(
                object(vec![
                    ("state", Value::String("present".into())),
                    ("project", Value::String("myapp".into())),
                    ("files", Value::List(files)),
                    ("env_file", host_path(&format!("{root}/.env"))),
                ]),
                &ParamsContext::new(root),
            );
            serde_json::to_value(params.expect("parse")).expect("params are written as JSON")
        };

        let written = parsed("/stage/runs/a/project");

        assert_eq!(written, parsed("/stage/runs/b/project"));
        let present = &written["Present"];
        let in_project = |name: &str| serde_json::json!({ "InProject": name });
        assert_eq!(present["files"][0], in_project("compose/app.yaml"));
        // The working directory is the one that holds the first file.
        assert_eq!(present["working_dir"], in_project("compose"));
        assert_eq!(present["env_file"], in_project(".env"));
    }

    #[test]
    fn parse_present_defaults_working_dir_to_first_file_parent() {
        let params = PodmanComposeParams::parse_params(
            object(vec![
                ("state", Value::String("present".into())),
                ("project", Value::String("myapp".into())),
                (
                    "files",
                    Value::List(vec![s(host_path("/etc/compose/app.yaml"))]),
                ),
            ]),
            &ParamsContext::new("/project"),
        )
        .expect("parse");
        match params {
            PodmanComposeParams::Present { working_dir, .. } => {
                assert_eq!(working_dir, SourceName::Outside("/etc/compose".into()));
            }
            other => panic!("expected Present, got {other:?}"),
        }
    }

    #[test]
    fn parse_present_carries_env_file_when_set() {
        let params = PodmanComposeParams::parse_params(
            object(vec![
                ("state", Value::String("present".into())),
                ("project", Value::String("myapp".into())),
                ("files", Value::List(vec![s(host_path("/c/app.yaml"))])),
                ("env_file", host_path("/c/.env")),
            ]),
            &ParamsContext::new("/project"),
        )
        .expect("parse");
        match params {
            PodmanComposeParams::Present { env_file, .. } => {
                assert!(env_file.is_some());
            }
            other => panic!("expected Present, got {other:?}"),
        }
    }

    #[test]
    fn parse_present_rejects_invalid_project_name() {
        let err = PodmanComposeParams::parse_params(
            object(vec![
                ("state", Value::String("present".into())),
                ("project", Value::String("My_App".into())),
                ("files", Value::List(vec![s(host_path("/c/app.yaml"))])),
            ]),
            &ParamsContext::new("/project"),
        )
        .expect_err("should reject uppercase project");
        match err.inner() {
            ParseError::InvalidValue { reason, .. } => {
                assert!(reason.contains("project name"), "got reason: {reason}");
            }
            other => panic!("expected InvalidValue, got {other:?}"),
        }
    }

    #[test]
    fn parse_present_rejects_empty_files() {
        let err = PodmanComposeParams::parse_params(
            object(vec![
                ("state", Value::String("present".into())),
                ("project", Value::String("app".into())),
                ("files", Value::List(vec![])),
            ]),
            &ParamsContext::new("/project"),
        )
        .expect_err("should reject empty files");
        match err.inner() {
            ParseError::InvalidValue { reason, .. } => {
                assert!(reason.contains("at least one"), "got reason: {reason}");
            }
            other => panic!("expected InvalidValue, got {other:?}"),
        }
    }

    #[test]
    fn parse_absent_minimal_form() {
        let params = PodmanComposeParams::parse_params(
            object(vec![
                ("state", Value::String("absent".into())),
                ("project", Value::String("myapp".into())),
            ]),
            &ParamsContext::new("/project"),
        )
        .expect("parse");
        match params {
            PodmanComposeParams::Absent { project, sudo, .. } => {
                assert_eq!(project, "myapp");
                assert!(!sudo);
            }
            other => panic!("expected Absent, got {other:?}"),
        }
    }

    #[test]
    fn parse_absent_rejects_invalid_project_name() {
        let err = PodmanComposeParams::parse_params(
            object(vec![
                ("state", Value::String("absent".into())),
                ("project", Value::String("".into())),
            ]),
            &ParamsContext::new("/project"),
        )
        .expect_err("should reject empty project");
        assert!(matches!(err.inner(), ParseError::InvalidValue { .. }));
    }

    // -- operations lowering ----------------------------------------------

    #[test]
    fn up_change_lowers_to_up_plus_marker_install() {
        let change = PodmanComposeChange::Up {
            project: "app".into(),
            files: vec![SourceName::Outside("/c/a.yaml".into())],
            working_dir: SourceName::Outside("/c".into()),
            env_file: None,
            config_hash: "h".into(),
            sudo: false,
        };
        let ops = PodmanCompose::operations(change);
        assert_eq!(ops.len(), 2);
    }

    /// The scheduler, not the list's order, decides what runs when: so the
    /// operations are scheduled here by `compute_epochs`, as an apply orders
    /// one atom's operations.
    #[test]
    fn a_recreate_s_operations_schedule_into_four_epochs_marker_uninstall_down_up_marker_install() {
        let change = PodmanComposeChange::Recreate {
            project: "app".into(),
            files: vec![SourceName::Outside("/c/a.yaml".into())],
            working_dir: SourceName::Outside("/c".into()),
            env_file: None,
            config_hash: "h".into(),
            sudo: false,
        };
        let tree = CausalityTree::branch(
            CausalityMeta::default(),
            PodmanCompose::operations(change)
                .into_iter()
                .map(|op| op.map(Some))
                .collect::<Vec<_>>(),
        );
        let epochs = compute_epochs(tree).expect("a recreate's operations have an order");
        let names: Vec<Vec<&str>> = epochs
            .iter()
            .map(|epoch| {
                epoch
                    .iter()
                    .map(|op| match op {
                        Operation::PodmanCompose(PodmanComposeOperation::MarkerUninstall {
                            ..
                        }) => "marker uninstall",
                        Operation::PodmanCompose(PodmanComposeOperation::Down { .. }) => "down",
                        Operation::PodmanCompose(PodmanComposeOperation::Up { .. }) => "up",
                        Operation::PodmanCompose(PodmanComposeOperation::MarkerInstall {
                            ..
                        }) => "marker install",
                        other => panic!("not an operation of a compose project: {other:?}"),
                    })
                    .collect()
            })
            .collect();
        assert_eq!(
            names,
            [
                vec!["marker uninstall"],
                vec!["down"],
                vec!["up"],
                vec!["marker install"],
            ]
        );
    }

    #[test]
    fn down_change_lowers_to_marker_uninstall_plus_down() {
        let change = PodmanComposeChange::Down {
            project: "app".into(),
            sudo: false,
        };
        let ops = PodmanCompose::operations(change);
        assert_eq!(ops.len(), 2);
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    fn span() -> Span {
        Span::new(rimu::SourceId::empty(), 0, 0)
    }

    #[test]
    fn a_podman_compose_atom_s_key_is_the_project_among_the_user_s_or_root_s() {
        let present = |sudo| PodmanComposeParams::Present {
            project: "blog".into(),
            project_span: span(),
            files: vec![SourceName::Outside("/plan/compose.yaml".into())],
            files_spans: vec![span()],
            working_dir: SourceName::Outside("/plan".into()),
            working_dir_span: span(),
            env_file: None,
            env_file_span: None,
            config_hash: Some("0".repeat(64)),
            sudo,
        };
        let absent = |sudo| PodmanComposeParams::Absent {
            project: "blog".into(),
            project_span: span(),
            sudo,
        };
        let user = ["podman-compose@user:blog"];
        let root = ["podman-compose:blog"];
        assert_eq!(written_keys::<PodmanCompose>(present(false)), user);
        assert_eq!(written_keys::<PodmanCompose>(absent(false)), user);
        assert_eq!(written_keys::<PodmanCompose>(present(true)), root);
        assert_eq!(written_keys::<PodmanCompose>(absent(true)), root);
    }

    #[test]
    fn two_podman_compose_atoms_of_one_key_agree_on_one_state_and_one_set_of_files() {
        let present = |file: &str, config_hash: &str| {
            ResourceParams::PodmanCompose(PodmanComposeParams::Present {
                project: "blog".into(),
                project_span: span(),
                files: vec![SourceName::Outside(file.into())],
                files_spans: vec![span()],
                working_dir: SourceName::Outside("/plan".into()),
                working_dir_span: span(),
                env_file: None,
                env_file_span: None,
                config_hash: Some(config_hash.repeat(64)),
                sudo: false,
            })
        };
        let absent = ResourceParams::PodmanCompose(PodmanComposeParams::Absent {
            project: "blog".into(),
            project_span: span(),
            sudo: false,
        });
        let plain = || present("/plan/compose.yaml", "0");
        let key = "podman-compose@user:blog";
        assert_eq!(agreement(plain(), plain()), [format!("{key} agrees")]);
        assert_eq!(
            agreement(plain(), present("/plan/other.yaml", "0")),
            [format!("{key} differs")]
        );
        // The hash is of what the files hold as the plan is read.
        assert_eq!(
            agreement(plain(), present("/plan/compose.yaml", "1")),
            [format!("{key} differs")]
        );
        assert_eq!(agreement(plain(), absent), [format!("{key} differs")]);
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_podman_compose_atom_cannot_be_probed_yet_where_podman_is_not_there() {
        cannot_probe_yet_without_its_program(|error| {
            PodmanCompose::cannot_probe_yet(&error.into())
        })
        .await;
    }

    #[test]
    fn a_podman_compose_atom_is_a_plan_error_offline() {
        let params = PodmanComposeParams::Absent {
            project: "blog".into(),
            project_span: rimu::Span::new(rimu::SourceId::empty(), 0, 0),
            sudo: false,
        };
        assert_eq!(
            crate::key::offline_answers::<PodmanCompose>(params),
            [Offline::PlanError]
        );
    }
}
