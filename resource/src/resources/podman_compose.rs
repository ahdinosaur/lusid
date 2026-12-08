use std::fmt::Display;
use std::path::Path;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError, ExitUnderSudo};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::podman_compose::{
        ComposeServicesError, ComposeSourceReadError, PodmanComposeOperation, compose_config_hash,
        compose_marker, compose_services, marker_network_name, marker_secret_name,
        services_made_args,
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

/// What a plan, a change and the stream hold of the content of a compose
/// project's files, which an apply held to a change set is held to.
///
/// The compose files are held by a digest, so files that changed since a
/// preview are another change. The env file is where a project's passwords
/// go, so it is held by its length and by nothing worked out from its
/// bytes: no hash, plain, salted, keyed or cut short. A reader who holds
/// this and the compose files has nothing to check a guess at the env file
/// against. Whether the env file changed is read by the probe, from the
/// marker on the machine, and never from two of these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeContent {
    /// A tagged SHA-256 over the compose files, which is never a marker.
    pub files_hash: String,

    /// How many bytes the env file holds, where the project has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_file_len: Option<u64>,
}

/// What a [`ComposeContent`] holds of a project's compose files: the
/// SHA-256 of a tag of its own and of [`compose_config_hash`] over the
/// files with no env file. The tag keeps it from ever being a marker, the
/// marker of a project with no env file included, so that no marker is on
/// the stream.
fn compose_files_hash(project: &str, sudo: bool, files: &[Vec<u8>]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b"lusid.compose_files\0");
    hasher.update(compose_config_hash(project, sudo, files, None).as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Plan-level parameters for the `@resource/podman-compose` resource.
///
/// Tagged by `state: "present" | "absent"`. Manages a podman-compose project
/// (one project per resource item). Drift is detected via a SHA-256 hash of
/// the declared spec, stored as the data of a lusid-owned podman secret
/// created alongside the project - see the resource-level docs in
/// `docs/reference/resources.md` for the full lifecycle.
///
/// The `content` field is populated by [`PodmanComposeParams::prepare`]
/// (run after `validate_host_paths` in the apply pipeline). At parse-time
/// it is `None`; resources expansion expects `Some(_)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[expect(
    clippy::large_enum_variant,
    reason = "one value for each compose item of a plan, and most are `Present`"
)]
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
        content: Option<ComposeContent>,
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
                    content: None,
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
        content: ComposeContent,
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
    /// No marker found for the project. Containers labeled with
    /// the project may still exist (e.g. operator brought it up manually):
    /// the `change` function treats this as drift and emits `Up`, which is
    /// mostly idempotent under `podman-compose up -d` on a healthy project.
    Absent,
    /// A marker is there: the marker secret, whose data is from the most
    /// recent successful apply, or the marker network of an earlier lusid.
    Present {
        /// Whether the data of the marker secret is the
        /// [marker](compose_marker) of the files the plan names, as the
        /// project holds them now. False where the marker is a network,
        /// whose label is not read, so that the project is brought down
        /// and up again and its marker kept as a secret. False too for an item
        /// that wants the project gone, which names no files.
        ///
        /// The marker itself is never held here: a state is on the stream,
        /// and the marker checks a guess at the env file.
        as_planned: bool,

        /// Whether a service that the plan's compose files name has no
        /// container that started, running or not ([`compose_services`]):
        /// none at all, or none but one that did not start. Looked for
        /// only where the marker is the plan's, and false elsewhere: a
        /// project that is not as planned is brought down and up again
        /// whatever it holds. Such a project is brought up again, and no
        /// container of it is removed first.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        lacks_a_container: bool,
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

    /// A compose file or the env file could not be read as the probe
    /// worked out the plan's marker, so the probe cannot say whether the
    /// project is as planned. Look at whether the file is still there, and
    /// at its mode.
    #[error("could not work out the compose project's marker in the probe: {0}")]
    ReadSource(#[from] ComposeSourceReadError),

    /// The compose files could not be read for the services whose
    /// containers the probe looks for, so it cannot say whether the
    /// project is up.
    #[error("{0}, so the probe cannot say whether the project is up")]
    Services(#[from] ComposeServicesError),

    /// The machine's podman, the one the marker's commands would run, is
    /// older than [`MARKER_PODMAN`]. lusid keeps no marker another way, so
    /// such a podman is refused before anything is asked of the project.
    /// The fix is a newer podman on the machine.
    #[error(
        "`{command}` printed `{printed}`, and a compose project needs podman {MARKER_PODMAN} or later: an older podman lacks commands lusid keeps the project's marker with"
    )]
    PodmanTooOld { command: String, printed: String },

    /// `podman --version` exited 0 and printed no version lusid reads
    /// ([`read_podman_version`]), so the probe cannot say whether that
    /// podman takes the marker's commands. Look at what `podman` is on the
    /// machine, as the probe's user or root finds it: a wrapper that prints
    /// more than podman's line is one such.
    #[error(
        "`{command}` printed {printed:?}, which is no podman version lusid can read, so the probe cannot say whether that podman takes the commands of a compose project's marker"
    )]
    PodmanVersionUnreadable { command: String, printed: String },

    /// `podman --version` ran and failed, or under `sudo` exited other
    /// than 0. What it printed on its stderr says why: run the command on
    /// the machine to read it again.
    #[error("could not ask podman for its version: {command} ({ended})\n{stderr}")]
    PodmanVersionFailed {
        command: String,
        ended: String,
        stderr: String,
    },
}

/// The first podman that takes every command of a compose project's
/// marker. By podman's `RELEASE_NOTES.md` at the tag `v5.4.2`, `podman
/// secret exists` is new in 4.5.0, and `podman secret create --replace`,
/// `podman secret inspect --showsecret` and `podman secret rm --ignore` are
/// each new in 4.7.0.
const MARKER_PODMAN: PodmanVersion = PodmanVersion {
    major: 4,
    minor: 7,
    patch: 0,
};

/// A podman's version, by its three numbers alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct PodmanVersion {
    major: u64,
    minor: u64,
    patch: u64,
}

impl Display for PodmanVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// The version in what `podman --version` printed: one line, `<program>
/// version <version>`, as `podman version 5.4.2`, which is cobra's line for
/// the version podman gives it (`cmd/podman/root.go` at `v5.4.2`). The
/// version is three numbers, and may go on with what a build adds after a
/// `-` or a `+`, as `4.9.4-rhel` and `5.4.2-dev` do. That is not read, so
/// a pre-release of a version is taken as the version. `None` for a line
/// of any other shape.
fn read_podman_version(printed: &str) -> Option<PodmanVersion> {
    let line = printed.strip_suffix('\n').unwrap_or(printed);
    let [_program, "version", version] = *line.split(' ').collect::<Vec<_>>() else {
        return None;
    };
    let end = version
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(version.len());
    let (numbers, added) = version.split_at(end);
    if !(added.is_empty() || added.starts_with(['-', '+'])) {
        return None;
    }
    // `numbers` holds digits and dots alone, so a part that is not a
    // number is an empty one, which `parse` refuses.
    let [major, minor, patch] = *numbers.split('.').collect::<Vec<_>>() else {
        return None;
    };
    Some(PodmanVersion {
        major: major.parse().ok()?,
        minor: minor.parse().ok()?,
        patch: patch.parse().ok()?,
    })
}

/// Refuse a machine whose podman is older than [`MARKER_PODMAN`], asked
/// with `podman --version` as the marker's commands would be run: under
/// `sudo` where the item has `sudo: true`, asked so that a `sudo` that ran
/// nothing and a `podman` that is not there are each told apart
/// ([`Command::ask_under_sudo`]).
///
/// Note(cc): no test holds that `podman --version` writes nothing a plan
/// manages (AGENTS.md, "A probe writes nothing a plan manages"): the suite
/// runs a stub `podman`. Run by hand on podman 5.4.2 as a user, with an
/// empty `HOME` and `XDG_RUNTIME_DIR` of its own, it made the two empty
/// directories `containers` and `libpod` in the runtime directory, and
/// `~/.config`, of mode `0700`, where `XDG_CONFIG_HOME` was not set and
/// there was none. A plan may manage `~/.config`. Trigger: the first test
/// harness that holds a real podman.
async fn refuse_an_older_podman(sudo: bool) -> Result<(), PodmanComposeStateError> {
    let mut cmd = Command::new("podman");
    cmd.arg("--version");
    let command = if sudo {
        format!("sudo {cmd}")
    } else {
        cmd.to_string()
    };
    let (stdout, failed) = if sudo {
        let asked = cmd.ask_under_sudo().await?;
        let failed = (asked.exit != ExitUnderSudo::Zero)
            .then(|| ("under sudo, not exit 0".to_string(), asked.stderr));
        (asked.stdout, failed)
    } else {
        let outcome = cmd.outcome().await?;
        let failed =
            (!outcome.status.success()).then(|| (outcome.status.to_string(), outcome.stderr));
        (outcome.stdout, failed)
    };
    if let Some((ended, stderr)) = failed {
        return Err(PodmanComposeStateError::PodmanVersionFailed {
            command,
            ended,
            stderr: String::from_utf8_lossy(&stderr).trim_end().to_string(),
        });
    }
    let printed = String::from_utf8_lossy(&stdout);
    match read_podman_version(&printed) {
        Some(version) if version >= MARKER_PODMAN => Ok(()),
        Some(_) => Err(PodmanComposeStateError::PodmanTooOld {
            command,
            printed: printed.trim_end().to_string(),
        }),
        None => Err(PodmanComposeStateError::PodmanVersionUnreadable {
            command,
            printed: printed.into_owned(),
        }),
    }
}

/// What the probe found of a compose project's marker on the machine.
enum MarkerFound {
    /// Neither a marker secret nor a marker network.
    None,

    /// The marker secret, with its data. It goes no further than
    /// [`PodmanCompose::state`], which compares it and drops it.
    Secret(Vec<u8>),

    /// No marker secret, and the marker network of an earlier lusid. Its
    /// label is not read.
    Network,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PodmanComposeChange {
    /// The project is declared present, and is absent on the target or
    /// lacks a container that started of a service its files name. Bring
    /// it up.
    Up {
        project: String,
        files: Vec<SourceName>,
        working_dir: SourceName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env_file: Option<SourceName>,
        content: ComposeContent,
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
        content: ComposeContent,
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
                content,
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
                content: content.expect(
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
    /// asks in a way that tells a `podman` that is not there too. A podman
    /// too old for the marker is one an earlier item may replace.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        match error {
            PodmanComposeStateError::Command(error) => error.program_not_found(),
            PodmanComposeStateError::PodmanTooOld { .. } => true,
            PodmanComposeStateError::Exists(_)
            | PodmanComposeStateError::ReadSource(_)
            | PodmanComposeStateError::Services(_)
            | PodmanComposeStateError::PodmanVersionUnreadable { .. }
            | PodmanComposeStateError::PodmanVersionFailed { .. } => false,
        }
    }

    /// The marker of a project that is wanted up is worked out here, from
    /// the files as the project holds them when the probe runs, and
    /// compared with the marker on the machine. So the state says whether
    /// they are the same, and holds neither.
    async fn state(
        ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let (project, sudo) = match resource {
            PodmanComposeResource::Present { project, sudo, .. }
            | PodmanComposeResource::Absent { project, sudo } => (project, *sudo),
        };
        // Before the marker is asked for, so that a preview on such a
        // machine promises no change that the apply's marker step refuses.
        refuse_an_older_podman(sudo).await?;
        // The files are read for their services whatever the marker says,
        // so that a compose file lusid cannot read ends the probe: the up
        // of a recreate would refuse it only once the project is down.
        let services = match resource {
            PodmanComposeResource::Present { files, .. } => {
                compose_services(ctx.root(), files).await?
            }
            PodmanComposeResource::Absent { .. } => Vec::new(),
        };
        let (as_planned, lacks) = match (probe_marker(project, sudo).await?, resource) {
            (MarkerFound::None, _) => return Ok(PodmanComposeState::Absent),
            (
                MarkerFound::Secret(on_the_machine),
                PodmanComposeResource::Present {
                    files, env_file, ..
                },
            ) => {
                let root = ctx.root();
                let marker = compose_marker(root, project, sudo, files, env_file.as_ref()).await?;
                let as_planned = on_the_machine == marker.as_bytes();
                // A marker says that an up succeeded once, and nothing of
                // what the project holds now: `podman-compose` 1.3.0 exits
                // 0 from an up that made no container, or made one it could
                // not start, and a container is removed by hand.
                let lacks = as_planned && lacks_a_container(project, sudo, &services).await?;
                (as_planned, lacks)
            }
            (MarkerFound::Secret(_), PodmanComposeResource::Absent { .. })
            | (MarkerFound::Network, _) => (false, false),
        };
        Ok(PodmanComposeState::Present {
            as_planned,
            lacks_a_container: lacks,
        })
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
                    content,
                    sudo,
                },
                PodmanComposeState::Absent,
            ) => Some(PodmanComposeChange::Up {
                project: project.clone(),
                files: files.clone(),
                working_dir: working_dir.clone(),
                env_file: env_file.clone(),
                content: content.clone(),
                sudo: *sudo,
            }),
            (
                PodmanComposeResource::Present {
                    project,
                    files,
                    working_dir,
                    env_file,
                    content,
                    sudo,
                },
                PodmanComposeState::Present {
                    as_planned,
                    lacks_a_container,
                },
            ) => {
                // A marker that is not the plan's (or one kept as a
                // network) is what says the files changed: the marker was
                // written by lusid with the same `compose_marker` function
                // the probe ran. A project whose marker is the plan's and
                // that lacks a container is brought up again, which makes
                // what is missing. No container is removed first, as a
                // recreate would.
                if *as_planned && *lacks_a_container {
                    Some(PodmanComposeChange::Up {
                        project: project.clone(),
                        files: files.clone(),
                        working_dir: working_dir.clone(),
                        env_file: env_file.clone(),
                        content: content.clone(),
                        sudo: *sudo,
                    })
                } else if *as_planned {
                    None
                } else {
                    Some(PodmanComposeChange::Recreate {
                        project: project.clone(),
                        files: files.clone(),
                        working_dir: working_dir.clone(),
                        env_file: env_file.clone(),
                        content: content.clone(),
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
                content: _,
                sudo,
            } => up_ops(project, files, working_dir, env_file, sudo, None),
            PodmanComposeChange::Recreate {
                project,
                files,
                working_dir,
                env_file,
                content: _,
                sudo,
            } => recreate_ops(project, files, working_dir, env_file, sudo),
            PodmanComposeChange::Down { project, sudo } => down_ops(project, sudo),
        }
    }
}

/// Probe a compose project's lusid marker. Asks `podman secret exists`
/// first, which alone tells a secret that is not there from a podman that
/// failed. A marker secret that is there is then inspected for its data,
/// and an inspect that fails is the probe's error. Where there is no
/// secret, `podman network exists` says whether an earlier lusid left the
/// project's [marker network](marker_network_name).
///
/// `podman secret inspect` prints the data only under `--showsecret`, and
/// then with a line end after it, which is no part of the marker.
async fn probe_marker(project: &str, sudo: bool) -> Result<MarkerFound, PodmanComposeStateError> {
    let secret = marker_secret_name(project);
    if !podman_exists::<PodmanComposeStateError>("secret", &secret, sudo).await? {
        let network = marker_network_name(project);
        return Ok(
            if podman_exists::<PodmanComposeStateError>("network", &network, sudo).await? {
                MarkerFound::Network
            } else {
                MarkerFound::None
            },
        );
    }

    let mut cmd = Command::new("podman");
    cmd.args([
        "secret",
        "inspect",
        "--showsecret",
        "--format",
        "{{.SecretData}}",
        &secret,
    ]);
    let mut cmd = if sudo { cmd.sudo() } else { cmd };
    let mut data = cmd.run().await?;
    if data.last() == Some(&b'\n') {
        data.pop();
    }
    Ok(MarkerFound::Secret(data))
}

/// Whether one of `services`, those the project's compose files name
/// ([`compose_services`]), has no container among those podman lists for
/// the project as started, running or not
/// ([`services_made_args`]). A project with no service to look for
/// lacks none, and podman is not asked.
///
/// Note(cc): no test holds that what this `podman ps -a` reads is byte
/// for byte as it was (AGENTS.md, "A probe writes nothing a plan
/// manages"): the suite runs a stub `podman`, as for the marker's probe.
/// Trigger: the first test harness that holds a real podman.
async fn lacks_a_container(
    project: &str,
    sudo: bool,
    services: &[String],
) -> Result<bool, PodmanComposeStateError> {
    if services.is_empty() {
        return Ok(false);
    }
    let mut cmd = Command::new("podman");
    cmd.args(services_made_args(project));
    let mut cmd = if sudo { cmd.sudo() } else { cmd };
    let made = cmd.run().await?;
    let made = String::from_utf8_lossy(&made);
    let made: Vec<&str> = made.lines().collect();
    Ok(services
        .iter()
        .any(|service| !made.contains(&service.as_str())))
}

/// Build the operation list for an `Up`: one operation, which brings the
/// project up and then installs the marker. Where `after_down_id` is
/// `Some`, it requires that id, which an operation the caller adds beside
/// it must carry. Used by both `Up` and `Recreate` changes so the causality
/// wiring lives in one place.
fn up_ops(
    project: String,
    files: Vec<SourceName>,
    working_dir: SourceName,
    env_file: Option<SourceName>,
    sudo: bool,
    after_down_id: Option<&'static str>,
) -> Vec<CausalityTree<Operation>> {
    let meta = CausalityMeta {
        id: Some("compose_up".into()),
        requires: after_down_id.map(|id| vec![id.into()]).unwrap_or_default(),
        ..CausalityMeta::default()
    };
    vec![CausalityTree::leaf(
        meta,
        Operation::PodmanCompose(PodmanComposeOperation::UpAndMark {
            project,
            files,
            working_dir,
            env_file,
            sudo,
        }),
    )]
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
/// So the scheduler runs them in turn: marker uninstall, down, then the up
/// that installs the marker.
fn recreate_ops(
    project: String,
    files: Vec<SourceName>,
    working_dir: SourceName,
    env_file: Option<SourceName>,
    sudo: bool,
) -> Vec<CausalityTree<Operation>> {
    let mut ops = down_ops(project.clone(), sudo);
    let up = up_ops(
        project,
        files,
        working_dir,
        env_file,
        sudo,
        Some(COMPOSE_DOWN_ID),
    );
    ops.extend(up);
    ops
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
    /// Read the compose files referenced by the params and bake what a
    /// change holds of them, a [`ComposeContent`], into the params. Called
    /// by the apply pipeline between
    /// [`crate::ResourceParams::validate_host_paths`] and the `resources()`
    /// expansion. For `Absent` variants this is a pass-through. Each file is
    /// read where the project at `root` holds it, and the content is of what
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
                content: _,
                sudo,
            } => {
                let mut files_bytes: Vec<Vec<u8>> = Vec::with_capacity(files.len());
                for (index, file) in files.iter().enumerate() {
                    let bytes = tokio::fs::read(file.location(root))
                        .await
                        .map_err(|source| PodmanComposePrepareError::ComposeFileRead {
                            path: file.clone(),
                            span: files_spans[index].clone(),
                            index,
                            source,
                        })?;
                    files_bytes.push(bytes);
                }
                // Only the env file's length is read: nothing held from
                // here on is worked out from its bytes.
                let env_file_len = match (env_file.as_ref(), env_file_span.as_ref()) {
                    (Some(ef), Some(span)) => {
                        let metadata =
                            tokio::fs::metadata(ef.location(root))
                                .await
                                .map_err(|source| {
                                    PodmanComposePrepareError::ComposeEnvFileRead {
                                        path: ef.clone(),
                                        span: span.clone(),
                                        source,
                                    }
                                })?;
                        Some(metadata.len())
                    }
                    _ => None,
                };
                let content = ComposeContent {
                    files_hash: compose_files_hash(&project, sudo, &files_bytes),
                    env_file_len,
                };
                Ok(PodmanComposeParams::Present {
                    project,
                    project_span,
                    files,
                    files_spans,
                    working_dir,
                    working_dir_span,
                    env_file,
                    env_file_span,
                    content: Some(content),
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

    fn content(files_hash: &str) -> ComposeContent {
        ComposeContent {
            files_hash: files_hash.into(),
            env_file_len: None,
        }
    }

    fn resource(project: &str) -> PodmanComposeResource {
        PodmanComposeResource::Present {
            project: project.into(),
            files: vec![SourceName::Outside("/etc/compose/app.yaml".into())],
            working_dir: SourceName::Outside("/etc/compose".into()),
            env_file: None,
            content: content("abc123"),
            sudo: false,
        }
    }

    #[test]
    fn change_none_when_the_marker_is_the_plan_s() {
        let r = resource("app");
        let s = PodmanComposeState::Present {
            as_planned: true,
            lacks_a_container: false,
        };
        assert!(PodmanCompose::change(&r, &s).is_none());
    }

    /// Such a project is brought up again, and no container is removed:
    /// a recreate would remove each one that is there.
    #[test]
    fn change_up_when_the_marker_is_the_plan_s_and_a_service_lacks_a_container() {
        let r = resource("app");
        let s = PodmanComposeState::Present {
            as_planned: true,
            lacks_a_container: true,
        };
        assert!(matches!(
            PodmanCompose::change(&r, &s),
            Some(PodmanComposeChange::Up { .. })
        ));
    }

    /// A reader of the stream who holds the compose files hashes them, and
    /// has every field here but the length. So two env files of one length
    /// are held alike.
    #[tokio::test]
    async fn prepare_holds_of_an_env_file_its_length_and_nothing_worked_out_from_its_bytes() {
        let dir = tempfile::tempdir().expect("a scratch project");
        let compose = b"services: {}\n";
        std::fs::write(dir.path().join("compose.yaml"), compose).expect("write the compose file");
        let span = || Span::new(rimu::SourceId::empty(), 0, 0);
        let prepared = async |env: &str| {
            std::fs::write(dir.path().join("app.env"), env).expect("write the env file");
            let params = PodmanComposeParams::Present {
                project: "app".into(),
                project_span: span(),
                files: vec![SourceName::InProject("compose.yaml".into())],
                files_spans: vec![span()],
                working_dir: SourceName::InProject("".into()),
                working_dir_span: span(),
                env_file: Some(SourceName::InProject("app.env".into())),
                env_file_span: Some(span()),
                content: None,
                sudo: false,
            };
            match params.prepare(dir.path()).await.expect("prepare") {
                PodmanComposeParams::Present { content, .. } => content.expect("a content"),
                other => panic!("expected Present, got {other:?}"),
            }
        };

        let held = prepared("PIN=4827\n").await;

        assert_eq!(
            held,
            ComposeContent {
                files_hash: compose_files_hash("app", false, &[compose.to_vec()]),
                env_file_len: Some(9),
            }
        );
        assert_eq!(prepared("PIN=9310\n").await, held);
    }

    /// A project with no env file has a marker of its compose files alone.
    /// What a change holds of those files is still no marker.
    #[test]
    fn the_hash_of_the_compose_files_is_never_a_marker() {
        let files = [b"services: {}\n".to_vec()];
        assert_ne!(
            compose_files_hash("app", false, &files),
            compose_config_hash("app", false, &files, None)
        );
    }

    #[test]
    fn change_up_when_marker_absent() {
        // Adoption: marker missing on a project the operator may have
        // brought up manually. The eventual `up -d` is mostly idempotent
        // and installs the marker on the way through.
        let r = resource("app");
        let s = PodmanComposeState::Absent;
        let change = PodmanCompose::change(&r, &s).expect("change");
        assert!(matches!(change, PodmanComposeChange::Up { .. }));
    }

    #[test]
    fn change_recreate_when_the_marker_is_not_the_plan_s() {
        let r = resource("app");
        let s = PodmanComposeState::Present {
            as_planned: false,
            lacks_a_container: false,
        };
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
            as_planned: false,
            lacks_a_container: false,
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
            content: content("h"),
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
    fn up_change_lowers_to_the_up_that_installs_the_marker() {
        let change = PodmanComposeChange::Up {
            project: "app".into(),
            files: vec![SourceName::Outside("/c/a.yaml".into())],
            working_dir: SourceName::Outside("/c".into()),
            env_file: None,
            content: content("h"),
            sudo: false,
        };
        let ops = PodmanCompose::operations(change);
        assert!(
            matches!(
                ops.as_slice(),
                [CausalityTree::Leaf {
                    node: Operation::PodmanCompose(PodmanComposeOperation::UpAndMark { .. }),
                    ..
                }]
            ),
            "{ops:?}"
        );
    }

    /// The scheduler, not the list's order, decides what runs when: so the
    /// operations are scheduled here by `compute_epochs`, as an apply orders
    /// one atom's operations.
    #[test]
    fn a_recreate_s_operations_schedule_into_three_epochs_marker_uninstall_down_up_and_mark() {
        let change = PodmanComposeChange::Recreate {
            project: "app".into(),
            files: vec![SourceName::Outside("/c/a.yaml".into())],
            working_dir: SourceName::Outside("/c".into()),
            env_file: None,
            content: content("h"),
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
                        Operation::PodmanCompose(PodmanComposeOperation::UpAndMark { .. }) => {
                            "up and mark"
                        }
                        other => panic!("not an operation of a compose project: {other:?}"),
                    })
                    .collect()
            })
            .collect();
        assert_eq!(
            names,
            [vec!["marker uninstall"], vec!["down"], vec!["up and mark"],]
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
            content: Some(ComposeContent {
                files_hash: "0".repeat(64),
                env_file_len: None,
            }),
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
        let present = |file: &str, files_hash: &str| {
            ResourceParams::PodmanCompose(PodmanComposeParams::Present {
                project: "blog".into(),
                project_span: span(),
                files: vec![SourceName::Outside(file.into())],
                files_spans: vec![span()],
                working_dir: SourceName::Outside("/plan".into()),
                working_dir_span: span(),
                env_file: None,
                env_file_span: None,
                content: Some(ComposeContent {
                    files_hash: files_hash.repeat(64),
                    env_file_len: None,
                }),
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
mod version_tests {
    use super::*;

    fn version(major: u64, minor: u64, patch: u64) -> PodmanVersion {
        PodmanVersion {
            major,
            minor,
            patch,
        }
    }

    #[test]
    fn the_version_line_podman_prints_is_read_with_or_without_a_build_s_suffix() {
        for (printed, read) in [
            ("podman version 5.4.2\n", version(5, 4, 2)),
            ("podman version 5.4.2", version(5, 4, 2)),
            ("podman version 4.9.4-rhel\n", version(4, 9, 4)),
            ("podman version 5.4.2-dev\n", version(5, 4, 2)),
            ("podman version 4.7.0-rc1\n", version(4, 7, 0)),
            ("podman version 4.7.0+build.3\n", version(4, 7, 0)),
            ("podman version 4.6.2\n", version(4, 6, 2)),
            ("podman version 10.0.0\n", version(10, 0, 0)),
            ("podman-remote version 5.4.2\n", version(5, 4, 2)),
        ] {
            assert_eq!(read_podman_version(printed), Some(read), "{printed:?}");
        }
    }

    #[test]
    fn a_line_of_any_other_shape_is_no_version() {
        for printed in [
            "",
            "\n",
            "podman version\n",
            "version 5.4.2\n",
            "podman version 5.4\n",
            "podman version 5.4.2.1\n",
            "podman version v5.4.2\n",
            "podman version 5.4.2rc1\n",
            "podman version 5..2\n",
            "podman version 5.4.x\n",
            "podman version 5.4.2 extra\n",
            "podman release 5.4.2\n",
            "podman version 5.4.2\npodman version 5.4.2\n",
            "podman version 99999999999999999999999.0.0\n",
            "Error: unknown flag: --version\n",
        ] {
            assert_eq!(read_podman_version(printed), None, "{printed:?}");
        }
    }

    #[test]
    fn the_marker_needs_podman_4_7_0_whatever_a_build_adds_to_it() {
        let read = |printed: &str| read_podman_version(printed).expect("a version");
        assert!(read("podman version 4.6.2\n") < MARKER_PODMAN);
        assert!(read("podman version 4.6.99-rhel\n") < MARKER_PODMAN);
        assert!(read("podman version 3.99.99\n") < MARKER_PODMAN);
        assert!(read("podman version 4.7.0\n") >= MARKER_PODMAN);
        assert!(read("podman version 4.7.0-rc1\n") >= MARKER_PODMAN);
        assert!(read("podman version 4.10.0\n") >= MARKER_PODMAN);
        assert!(read("podman version 5.0.0\n") >= MARKER_PODMAN);
        assert_eq!(MARKER_PODMAN.to_string(), "4.7.0");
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

    /// An earlier item may bring a newer podman, as a preview cannot know.
    /// A version podman printed that lusid cannot read is no such case.
    #[test]
    fn a_podman_compose_atom_cannot_be_probed_yet_where_podman_is_older_than_the_marker_needs() {
        let too_old = PodmanComposeStateError::PodmanTooOld {
            command: "podman --version".into(),
            printed: "podman version 4.6.2".into(),
        };
        assert!(PodmanCompose::cannot_probe_yet(&too_old));
        let unreadable = PodmanComposeStateError::PodmanVersionUnreadable {
            command: "podman --version".into(),
            printed: "podman version 4.6".into(),
        };
        assert!(!PodmanCompose::cannot_probe_yet(&unreadable));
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
