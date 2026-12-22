use std::collections::BTreeMap;
use std::fmt::Display;
use std::fmt::Write;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{AskedUnderSudo, Command, CommandError, CommandOutcome, ExitUnderSudo};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::podman::{CONFIG_HASH_LABEL, PodmanOperation},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::OsKind;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Scope, Undo,
    UndoReach,
};

/// Plan-level parameters for the `@resource/podman` resource.
///
/// Tagged by `state: "present" | "absent"`. Mirrors the shape of Ansible's
/// `containers.podman.podman_container` at a conservative subset - enough to
/// declare a long-running container without wrapping every podman flag.
///
/// Drift is decided by the *declared* spec, not the resolved image digest.
/// An upstream change to a floating tag (e.g. `nginx:latest` republished)
/// will not trigger a recreate - pin with `@sha256:...` for digest-level
/// control.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PodmanParams {
    Present {
        name: String,
        image: String,
        command: Option<Vec<String>>,
        env: Option<Vec<String>>,
        ports: Option<Vec<String>>,
        volumes: Option<Vec<String>>,
        restart_policy: Option<String>,
        /// Passed straight through to `podman create --network <value>`.
        /// Common values: `host` (share the host's network namespace -
        /// `ports` becomes meaningless and podman refuses the combination),
        /// `none`, a user-defined network name. `None` here omits the flag
        /// and podman uses its default (rootful: the `podman` bridge
        /// network; rootless: pasta or slirp4netns depending on version).
        network: Option<String>,
        running: Option<bool>,
        /// When set, the state probe (`podman container exists`, then
        /// `inspect`) and every emitted [`PodmanOperation`] run under
        /// `sudo -A`. Selects rootful
        /// podman: containers live in root's podman runtime and can
        /// bind-mount root-owned host paths or bind privileged ports.
        sudo: bool,
    },
    Absent {
        name: String,
        /// See [`PodmanParams::Present::sudo`].
        sudo: bool,
    },
}

impl DeclaredParams for PodmanParams {
    const MEANS: &'static str = "A podman container.";

    const SHAPES: &'static [Shape] = {
        const NAME: Param = Param::new("name", Kind::String, "The container's name.");
        const SUDO: Param = Param::new(
            "sudo",
            Kind::Boolean,
            "True for root's containers, reached under `sudo -A`, false for the user's own. False where it is left out.",
        );
        &[
            Shape::when(
                "state",
                "present",
                "The container is there, made from what the item declares.",
                &[
                    NAME,
                    Param::new("image", Kind::String, "The image, as `docker.io/redis:7`."),
                ],
                &[
                    Param::new(
                        "command",
                        Kind::StringList,
                        "The command the container runs, in place of the image's.",
                    ),
                    Param::new(
                        "env",
                        Kind::StringList,
                        "Environment variables, each as `KEY=value`.",
                    ),
                    Param::new(
                        "ports",
                        Kind::StringList,
                        "Published ports, each as `8080:80`.",
                    ),
                    Param::new(
                        "volumes",
                        Kind::StringList,
                        "Mounts, each as `/data/redis:/data`.",
                    ),
                    Param::new(
                        "restart_policy",
                        Kind::String,
                        "Podman's restart policy, as `always`.",
                    ),
                    Param::new(
                        "network",
                        Kind::String,
                        "The network: `host`, `none` or a network's name. Podman's default where it is left out.",
                    ),
                    Param::new(
                        "running",
                        Kind::Boolean,
                        "Whether the container runs. True where it is left out.",
                    ),
                    SUDO,
                ],
            ),
            Shape::when(
                "state",
                "absent",
                "The container is not there.",
                &[NAME],
                &[SUDO],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let state = fields.take_discriminator("state", &["present", "absent"])?;
        Ok(match state {
            "present" => PodmanParams::Present {
                name: fields.required_string("name")?,
                image: fields.required_string("image")?,
                command: fields.optional_string_list("command")?,
                env: fields.optional_string_list("env")?,
                ports: fields.optional_string_list("ports")?,
                volumes: fields.optional_string_list("volumes")?,
                restart_policy: fields.optional_string("restart_policy")?,
                network: fields.optional_string("network")?,
                running: fields.optional_bool("running")?,
                sudo: fields.optional_bool("sudo")?.unwrap_or(false),
            },
            "absent" => PodmanParams::Absent {
                name: fields.required_string("name")?,
                sudo: fields.optional_bool("sudo")?.unwrap_or(false),
            },
            _ => unreachable!(),
        })
    }
}

impl Display for PodmanParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            PodmanParams::Present {
                name, image, sudo, ..
            } => write!(
                f,
                "{}Podman::Present(name = {name}, image = {image})",
                prefix(*sudo)
            ),
            PodmanParams::Absent { name, sudo } => {
                write!(f, "{}Podman::Absent(name = {name})", prefix(*sudo))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PodmanResource {
    Present {
        name: String,
        image: String,
        command: Option<Vec<String>>,
        env: Vec<String>,
        ports: Vec<String>,
        volumes: Vec<String>,
        restart_policy: Option<String>,
        /// See [`PodmanParams::Present::network`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        network: Option<String>,
        running: bool,
        /// See [`PodmanParams::Present::sudo`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    Absent {
        name: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

impl PodmanResource {
    /// Whether the container is root's, reached under `sudo`: its item's
    /// `sudo: true`.
    pub fn sudo(&self) -> bool {
        match self {
            PodmanResource::Present { sudo, .. } | PodmanResource::Absent { sudo, .. } => *sudo,
        }
    }
}

impl Display for PodmanResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            PodmanResource::Present {
                name,
                image,
                running,
                sudo,
                ..
            } => write!(
                f,
                "{}Podman::Present(name = {name}, image = {image}, running = {running})",
                prefix(*sudo)
            ),
            PodmanResource::Absent { name, sudo } => {
                write!(f, "{}Podman::Absent(name = {name})", prefix(*sudo))
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PodmanState {
    Absent,
    Present {
        /// Image reference reported by `podman inspect`. Informational only -
        /// drift detection uses [`config_hash`] below.
        image: String,
        running: bool,
        /// Value of the [`CONFIG_HASH_LABEL`] on the running container, or
        /// `None` if the label is missing. `None` is treated as drift.
        config_hash: Option<String>,
    },
}

impl Display for PodmanState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PodmanState::Absent => write!(f, "Podman::Absent"),
            PodmanState::Present { image, running, .. } => {
                write!(f, "Podman::Present(image = {image}, running = {running})")
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum PodmanStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error(transparent)]
    Exists(#[from] PodmanExistsError),

    #[error("failed to parse podman inspect output: {source}\noutput: {output}")]
    ParseInspect {
        #[source]
        source: serde_json::Error,
        output: String,
    },

    #[error("podman inspect returned empty array for container")]
    InspectEmpty,
}

/// `podman container exists` ended in a way that says neither "there" nor "not
/// there": podman failed, or a signal ended it.
#[derive(Error, Debug)]
#[error("could not ask whether it is there: {command} ({ended})\n{stderr}")]
pub struct PodmanExistsError {
    command: String,
    /// How it ended, in words: under `sudo` the exit status is not passed
    /// on whole.
    ended: String,
    stderr: String,
}

impl PodmanExistsError {
    fn new(command: &str, ended: impl Display, stderr: &[u8]) -> Self {
        Self {
            command: command.to_string(),
            ended: ended.to_string(),
            stderr: String::from_utf8_lossy(stderr).trim_end().to_string(),
        }
    }
}

/// Whether podman holds the container named `name`, among root's under
/// `sudo`, asked with `podman container exists`.
///
/// Under `sudo` the question is asked so that a `sudo` that ran nothing and
/// a `podman` that is not there are each an error, and never the 1 that
/// says "not there": [`Command::ask_under_sudo`].
async fn container_exists<E>(name: &str, sudo: bool) -> Result<bool, E>
where
    E: From<CommandError> + From<PodmanExistsError>,
{
    let mut cmd = Command::new("podman");
    cmd.args(["container", "exists", name]);
    let command = cmd.to_string();
    if sudo {
        let asked = cmd.ask_under_sudo().await?;
        return Ok(read_exists_under_sudo(&command, &asked)?);
    }
    let outcome = cmd.outcome().await?;
    Ok(read_exists(&command, &outcome)?)
}

/// What an `exists` of podman said, by its exit code: 0 for there, 1 for
/// not there. Every other ending is podman's own failure, 125 where it
/// could not reach its storage, and is an error: the caller gets no answer
/// to read a state from.
fn read_exists(command: &str, outcome: &CommandOutcome) -> Result<bool, PodmanExistsError> {
    match outcome.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(PodmanExistsError::new(
            command,
            outcome.status,
            &outcome.stderr,
        )),
    }
}

/// As [`read_exists`], of an `exists` that ran under `sudo`.
fn read_exists_under_sudo(
    command: &str,
    asked: &AskedUnderSudo,
) -> Result<bool, PodmanExistsError> {
    match asked.exit {
        ExitUnderSudo::Zero => Ok(true),
        ExitUnderSudo::One => Ok(false),
        ExitUnderSudo::Other => Err(PodmanExistsError::new(
            command,
            "under sudo, neither exit 0 nor exit 1",
            &asked.stderr,
        )),
    }
}

/// Subset of `podman container inspect` JSON we care about. We deliberately
/// avoid pulling fields that podman normalises in version-dependent ways
/// (`.Config.Env` mixes user values with image defaults, `.HostConfig.Binds`
/// can rewrite SELinux flags, `.HostConfig.PortBindings` is a different
/// shape than the user's port strings) - drift over those fields is detected
/// via the [`CONFIG_HASH_LABEL`] instead.
#[derive(Debug, Clone, Deserialize)]
struct InspectContainer {
    #[serde(rename = "ImageName", default)]
    image_name: String,

    #[serde(rename = "Config", default)]
    config: InspectConfig,

    #[serde(rename = "State", default)]
    state: InspectState,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct InspectConfig {
    #[serde(rename = "Labels", default)]
    labels: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct InspectState {
    #[serde(rename = "Running", default)]
    running: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PodmanChange {
    /// Container doesn't exist - create and optionally start.
    Create {
        name: String,
        image: String,
        command: Option<Vec<String>>,
        env: Vec<String>,
        ports: Vec<String>,
        volumes: Vec<String>,
        restart_policy: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        network: Option<String>,
        start: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Container exists with the right config, but needs to be started.
    Start {
        name: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Container exists with the right config, but needs to be stopped.
    Stop {
        name: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Container exists but its config hash no longer matches; remove and recreate.
    Recreate {
        name: String,
        image: String,
        command: Option<Vec<String>>,
        env: Vec<String>,
        ports: Vec<String>,
        volumes: Vec<String>,
        restart_policy: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        network: Option<String>,
        start: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
    /// Declared absent but the container exists; remove it.
    Remove {
        name: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

impl Display for PodmanChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            PodmanChange::Create {
                name, image, sudo, ..
            } => write!(
                f,
                "{}Podman::Create(name = {name}, image = {image})",
                prefix(*sudo)
            ),
            PodmanChange::Start { name, sudo } => {
                write!(f, "{}Podman::Start({name})", prefix(*sudo))
            }
            PodmanChange::Stop { name, sudo } => {
                write!(f, "{}Podman::Stop({name})", prefix(*sudo))
            }
            PodmanChange::Recreate {
                name, image, sudo, ..
            } => write!(
                f,
                "{}Podman::Recreate(name = {name}, image = {image})",
                prefix(*sudo)
            ),
            PodmanChange::Remove { name, sudo } => {
                write!(f, "{}Podman::Remove({name})", prefix(*sudo))
            }
        }
    }
}

impl ResourceChangeTrait for PodmanChange {
    fn kind(&self) -> ChangeKind {
        match self {
            PodmanChange::Create { .. } => ChangeKind::Added,
            PodmanChange::Start { .. }
            | PodmanChange::Stop { .. }
            | PodmanChange::Recreate { .. } => ChangeKind::Modified,
            PodmanChange::Remove { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Podman;

#[async_trait]
impl ResourceType for Podman {
    const ID: &'static str = "podman";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = PodmanParams;
    type Resource = PodmanResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let resource = match params {
            PodmanParams::Present {
                name,
                image,
                command,
                env,
                ports,
                volumes,
                restart_policy,
                network,
                running,
                sudo,
            } => PodmanResource::Present {
                name,
                image,
                command,
                env: env.unwrap_or_default(),
                ports: ports.unwrap_or_default(),
                volumes: volumes.unwrap_or_default(),
                restart_policy,
                network,
                running: running.unwrap_or(true),
                sudo,
            },
            PodmanParams::Absent { name, sudo } => PodmanResource::Absent { name, sudo },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), resource)]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// A container's image is pulled as its registry serves it, and no
    /// lock refuses it yet.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            PodmanResource::Present { .. } => crate::Fetch::Floats,
            PodmanResource::Absent { .. } => crate::Fetch::Nothing,
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: no container of the name.
        let nothing_there = matches!(state, PodmanState::Absent);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A container lusid created is removed, by the atom that wants it
    /// gone, among root's containers or the user's as its key says. The
    /// remove takes no volume: `podman rm` without `--volumes` keeps the
    /// container's anonymous volumes, and never takes a named one.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if !made.first.made() {
            return Undo::Wait;
        }
        Undo::Remove(PodmanResource::Absent {
            name: made.key.name().to_owned(),
            sudo: made.key.scope() == Scope::System,
        })
    }

    /// A container that stops may write as it goes, to a volume or a bound
    /// directory.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// `sudo` picks root's containers, and without it the name is one of
    /// the containers of the user the run is as: two sets, so two keys.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let (PodmanResource::Present { name, sudo, .. } | PodmanResource::Absent { name, sudo }) =
            resource;
        AtomKey::new(Self::ID, name).in_scope(Scope::of_user(!sudo))
    }

    type State = PodmanState;
    type StateError = PodmanStateError;

    /// The probe starts `podman`, or `sudo` under `sudo: true`, where it
    /// asks in a way that tells a `podman` that is not there too.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, PodmanStateError::Command(error) if error.program_not_found())
    }

    /// Asks `podman container exists` first, which alone tells a container
    /// that is not there from a podman that failed: `podman container
    /// inspect` exits 125 for both. A container that is there is then
    /// inspected, and an inspect that fails is the probe's error.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let (name, sudo) = match resource {
            PodmanResource::Present { name, sudo, .. } | PodmanResource::Absent { name, sudo } => {
                (name, *sudo)
            }
        };

        // Rootful and rootless podman are entirely separate runtimes, so the
        // probe must run under sudo when the resource declares it - otherwise
        // we'd inspect the worm-user runtime while the container actually
        // lives in root's, see "Absent" every time, and recreate forever.
        if !container_exists::<PodmanStateError>(name, sudo).await? {
            return Ok(PodmanState::Absent);
        }

        let mut cmd = Command::new("podman");
        cmd.args(["container", "inspect", name]);
        let mut cmd = if sudo { cmd.sudo() } else { cmd };
        let stdout = cmd.run().await?;

        let containers: Vec<InspectContainer> =
            serde_json::from_slice(&stdout).map_err(|source| PodmanStateError::ParseInspect {
                source,
                output: String::from_utf8_lossy(&stdout).into_owned(),
            })?;
        let container = containers
            .into_iter()
            .next()
            .ok_or(PodmanStateError::InspectEmpty)?;

        let config_hash = container.config.labels.get(CONFIG_HASH_LABEL).cloned();

        Ok(PodmanState::Present {
            image: container.image_name,
            running: container.state.running,
            config_hash,
        })
    }

    type Change = PodmanChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (PodmanResource::Absent { .. }, PodmanState::Absent) => None,

            (PodmanResource::Absent { name, sudo }, PodmanState::Present { .. }) => {
                Some(PodmanChange::Remove {
                    name: name.clone(),
                    sudo: *sudo,
                })
            }

            (
                PodmanResource::Present {
                    name,
                    image,
                    command,
                    env,
                    ports,
                    volumes,
                    restart_policy,
                    network,
                    running,
                    sudo,
                },
                PodmanState::Absent,
            ) => Some(PodmanChange::Create {
                name: name.clone(),
                image: image.clone(),
                command: command.clone(),
                env: env.clone(),
                ports: ports.clone(),
                volumes: volumes.clone(),
                restart_policy: restart_policy.clone(),
                network: network.clone(),
                start: *running,
                sudo: *sudo,
            }),

            (
                PodmanResource::Present {
                    name,
                    image,
                    command,
                    env,
                    ports,
                    volumes,
                    restart_policy,
                    network,
                    running,
                    sudo,
                },
                PodmanState::Present {
                    running: current_running,
                    config_hash: current_config_hash,
                    ..
                },
            ) => {
                // The hash is the single source of truth for "did the spec
                // change?". Comparing it (instead of the inspect output's
                // image / env / port / volume / cmd / restart fields) sidesteps
                // podman's version-dependent normalisation of those fields.
                // A missing label is also treated as drift so older or foreign
                // containers get adopted-by-recreate, which installs the label.
                let declared_hash = config_hash(
                    image,
                    command.as_ref(),
                    env,
                    ports,
                    volumes,
                    restart_policy.as_ref(),
                    network.as_ref(),
                );
                let hash_matches = current_config_hash.as_deref() == Some(declared_hash.as_str());

                if !hash_matches {
                    Some(PodmanChange::Recreate {
                        name: name.clone(),
                        image: image.clone(),
                        command: command.clone(),
                        env: env.clone(),
                        ports: ports.clone(),
                        volumes: volumes.clone(),
                        restart_policy: restart_policy.clone(),
                        network: network.clone(),
                        start: *running,
                        sudo: *sudo,
                    })
                } else if *running != *current_running {
                    if *running {
                        Some(PodmanChange::Start {
                            name: name.clone(),
                            sudo: *sudo,
                        })
                    } else {
                        Some(PodmanChange::Stop {
                            name: name.clone(),
                            sudo: *sudo,
                        })
                    }
                } else {
                    None
                }
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            PodmanChange::Create {
                name,
                image,
                command,
                env,
                ports,
                volumes,
                restart_policy,
                network,
                start,
                sudo,
            } => create_ops(
                name,
                image,
                command,
                env,
                ports,
                volumes,
                restart_policy,
                network,
                start,
                sudo,
                None,
            ),
            PodmanChange::Start { name, sudo } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                Operation::Podman(PodmanOperation::Start { name, sudo }),
            )],
            PodmanChange::Stop { name, sudo } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                Operation::Podman(PodmanOperation::Stop { name, sudo }),
            )],
            PodmanChange::Recreate {
                name,
                image,
                command,
                env,
                ports,
                volumes,
                restart_policy,
                network,
                start,
                sudo,
            } => create_ops(
                name,
                image,
                command,
                env,
                ports,
                volumes,
                restart_policy,
                network,
                start,
                sudo,
                Some("remove"),
            ),
            PodmanChange::Remove { name, sudo } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                Operation::Podman(PodmanOperation::Remove { name, sudo }),
            )],
        }
    }
}

/// Build the Create (+ optional Start) operations, optionally preceded by a
/// Remove op when `remove_id` is `Some`. Used for both `Create` and `Recreate`
/// changes to keep the causality wiring in one place.
#[allow(clippy::too_many_arguments)]
fn create_ops(
    name: String,
    image: String,
    command: Option<Vec<String>>,
    env: Vec<String>,
    ports: Vec<String>,
    volumes: Vec<String>,
    restart_policy: Option<String>,
    network: Option<String>,
    start: bool,
    sudo: bool,
    remove_id: Option<&'static str>,
) -> Vec<CausalityTree<Operation>> {
    let mut ops: Vec<CausalityTree<Operation>> = Vec::new();

    if let Some(id) = remove_id {
        ops.push(CausalityTree::leaf(
            CausalityMeta::id(id.into()),
            Operation::Podman(PodmanOperation::Remove {
                name: name.clone(),
                sudo,
            }),
        ));
    }

    let hash = config_hash(
        &image,
        command.as_ref(),
        &env,
        &ports,
        &volumes,
        restart_policy.as_ref(),
        network.as_ref(),
    );

    let create_meta = CausalityMeta {
        id: Some("create".into()),
        requires: remove_id.map(|id| vec![id.into()]).unwrap_or_default(),
        ..CausalityMeta::default()
    };
    ops.push(CausalityTree::leaf(
        create_meta,
        Operation::Podman(PodmanOperation::Create {
            name: name.clone(),
            image,
            command,
            env,
            ports,
            volumes,
            restart_policy,
            network,
            config_hash: hash,
            sudo,
        }),
    ));

    if start {
        ops.push(CausalityTree::leaf(
            CausalityMeta::requires(vec!["create".into()]),
            Operation::Podman(PodmanOperation::Start { name, sudo }),
        ));
    }

    ops
}

/// Compute the SHA-256 of the canonical representation of a container's
/// declared spec. Stored as the [`CONFIG_HASH_LABEL`] value at create time
/// and compared against on every state observation to detect drift.
///
/// Inputs are taken in canonical form so that logically-equivalent
/// declarations (e.g. `nginx:latest` vs `docker.io/library/nginx:latest`)
/// produce the same hash. Field order is preserved within each list - for
/// `env` in particular, `KEY=a` then `KEY=b` is meaningfully different from
/// the reverse (last-write-wins under `podman create -e`), so reordering
/// should be drift.
///
/// `running` is intentionally excluded: it's a runtime state that can flip
/// without a recreate, handled by Start/Stop in [`Podman::change`].
fn config_hash(
    image: &str,
    command: Option<&Vec<String>>,
    env: &[String],
    ports: &[String],
    volumes: &[String],
    restart_policy: Option<&String>,
    network: Option<&String>,
) -> String {
    /// Stable, declaration-ordered serialisation target for hashing. Adding,
    /// removing, or reordering a field changes the hash for every existing
    /// container - that is, every container will be recreated once on the
    /// next apply. Treat this as a versioned wire format.
    #[derive(Serialize)]
    struct ConfigForHash<'a> {
        image: &'a str,
        command: Option<&'a Vec<String>>,
        env: &'a [String],
        ports: &'a [String],
        volumes: &'a [String],
        restart_policy: Option<&'a String>,
        network: Option<&'a String>,
    }

    let canonical_image = canonicalize_image(image);
    let cfg = ConfigForHash {
        image: &canonical_image,
        command,
        env,
        ports,
        volumes,
        restart_policy,
        network,
    };
    // Serialising a fixed-shape struct of owned-string-like fields cannot fail.
    let bytes = serde_json::to_vec(&cfg).expect("ConfigForHash serialisation is infallible");

    let digest = Sha256::digest(&bytes);
    let mut out = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Best-effort canonicalisation of a container image reference to the form
/// that `podman inspect` typically reports (`<registry>/<repo>:<tag>` or
/// `<registry>/<repo>@<digest>`). Used to keep [`config_hash`] stable across
/// short and fully-qualified declarations of the same image.
fn canonicalize_image(reference: &str) -> String {
    // Split off a digest if present. The digest itself is already unambiguous,
    // but the name preceding it still needs the same registry/repo prefixing
    // as a tagged reference. OCI also permits `name:tag@digest`, so the tag
    // splitting below still applies to the `head` either way.
    let (head, digest) = match reference.split_once('@') {
        Some((head, digest)) => (head, Some(digest.to_string())),
        None => (reference, None),
    };

    // Split off a tag from the head, if any. The tag delimiter is the *last*
    // `:`, but only when it's after the final `/` (otherwise it's a registry
    // port like `localhost:5000/foo`).
    let (name, tag) = match head.rsplit_once(':') {
        Some((name, tag)) if !tag.contains('/') => (name.to_string(), Some(tag.to_string())),
        _ => (head.to_string(), None),
    };

    // Default to `:latest` only when nothing pins the image. A digest reference
    // without an explicit tag is left tag-less, which is the form `inspect`
    // reports for digest-pinned containers.
    let tag = match (&tag, &digest) {
        (None, None) => Some("latest".to_string()),
        _ => tag,
    };

    // Does `name` start with a registry host? The OCI rule: if the first
    // path segment contains a `.` or `:`, or is exactly `localhost`, it's
    // treated as a registry host; otherwise it defaults to `docker.io`.
    let name = match name.split_once('/') {
        Some((first, _)) if first.contains('.') || first.contains(':') || first == "localhost" => {
            name
        }
        Some(_) => format!("docker.io/{name}"),
        None => format!("docker.io/library/{name}"),
    };

    let mut out = name;
    if let Some(tag) = tag {
        out.push(':');
        out.push_str(&tag);
    }
    if let Some(digest) = digest {
        out.push('@');
        out.push_str(&digest);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct ResourceSpec {
        image: String,
        command: Option<Vec<String>>,
        env: Vec<String>,
        ports: Vec<String>,
        volumes: Vec<String>,
        restart_policy: Option<String>,
        network: Option<String>,
        running: bool,
    }

    impl Default for ResourceSpec {
        fn default() -> Self {
            Self {
                image: "docker.io/library/nginx:latest".into(),
                command: None,
                env: vec![],
                ports: vec!["8080:80".into()],
                volumes: vec![],
                restart_policy: Some("unless-stopped".into()),
                network: None,
                running: true,
            }
        }
    }

    fn resource(spec: ResourceSpec) -> PodmanResource {
        PodmanResource::Present {
            name: "web".into(),
            image: spec.image,
            command: spec.command,
            env: spec.env,
            ports: spec.ports,
            volumes: spec.volumes,
            restart_policy: spec.restart_policy,
            network: spec.network,
            running: spec.running,
            sudo: false,
        }
    }

    /// Build a state matching `spec`'s declared config - i.e. the label hash
    /// is computed from the same inputs. Use this for "no drift" tests.
    fn state_matching(spec: &ResourceSpec) -> PodmanState {
        PodmanState::Present {
            image: canonicalize_image(&spec.image),
            running: spec.running,
            config_hash: Some(config_hash(
                &spec.image,
                spec.command.as_ref(),
                &spec.env,
                &spec.ports,
                &spec.volumes,
                spec.restart_policy.as_ref(),
                spec.network.as_ref(),
            )),
        }
    }

    #[test]
    fn change_none_when_hash_matches() {
        let spec = ResourceSpec::default();
        let state = state_matching(&spec);
        assert!(Podman::change(&resource(spec), &state).is_none());
    }

    #[test]
    fn change_create_when_absent() {
        let change = Podman::change(&resource(ResourceSpec::default()), &PodmanState::Absent)
            .expect("change");
        assert!(matches!(change, PodmanChange::Create { start: true, .. }));
    }

    #[test]
    fn change_recreate_when_image_differs() {
        let spec = ResourceSpec::default();
        let other = ResourceSpec {
            image: "docker.io/library/nginx:1.25".into(),
            ..ResourceSpec::default()
        };
        let current = state_matching(&other);
        let change = Podman::change(&resource(spec), &current).expect("change");
        assert!(matches!(change, PodmanChange::Recreate { .. }));
    }

    #[test]
    fn change_none_when_image_short_form_matches_qualified() {
        // Declared short form should hash the same as its fully-qualified form.
        let qualified = ResourceSpec::default();
        let short = ResourceSpec {
            image: "nginx:latest".into(),
            ..ResourceSpec::default()
        };
        let current = state_matching(&qualified);
        assert!(Podman::change(&resource(short), &current).is_none());
    }

    #[test]
    fn change_recreate_when_command_differs() {
        let declared = ResourceSpec {
            command: Some(vec!["nginx".into(), "-g".into(), "daemon off;".into()]),
            ..ResourceSpec::default()
        };
        let current = state_matching(&ResourceSpec {
            command: Some(vec!["nginx".into()]),
            ..ResourceSpec::default()
        });
        let change = Podman::change(&resource(declared), &current).expect("change");
        assert!(matches!(change, PodmanChange::Recreate { .. }));
    }

    #[test]
    fn change_recreate_when_restart_policy_differs() {
        let declared = ResourceSpec::default();
        let current = state_matching(&ResourceSpec {
            restart_policy: Some("always".into()),
            ..ResourceSpec::default()
        });
        let change = Podman::change(&resource(declared), &current).expect("change");
        assert!(matches!(change, PodmanChange::Recreate { .. }));
    }

    #[test]
    fn change_recreate_when_env_differs() {
        let declared = ResourceSpec {
            env: vec!["FOO=bar".into()],
            ..ResourceSpec::default()
        };
        let current = state_matching(&ResourceSpec {
            env: vec!["FOO=baz".into()],
            ..ResourceSpec::default()
        });
        let change = Podman::change(&resource(declared), &current).expect("change");
        assert!(matches!(change, PodmanChange::Recreate { .. }));
    }

    #[test]
    fn change_recreate_when_ports_differ() {
        let declared = ResourceSpec {
            ports: vec!["8080:80".into()],
            ..ResourceSpec::default()
        };
        let current = state_matching(&ResourceSpec {
            ports: vec!["9090:80".into()],
            ..ResourceSpec::default()
        });
        let change = Podman::change(&resource(declared), &current).expect("change");
        assert!(matches!(change, PodmanChange::Recreate { .. }));
    }

    #[test]
    fn change_recreate_when_volumes_differ() {
        let declared = ResourceSpec {
            volumes: vec!["/srv/data:/data".into()],
            ..ResourceSpec::default()
        };
        let current = state_matching(&ResourceSpec::default());
        let change = Podman::change(&resource(declared), &current).expect("change");
        assert!(matches!(change, PodmanChange::Recreate { .. }));
    }

    #[test]
    fn change_recreate_when_env_order_differs() {
        // Order matters for env (last-write-wins under podman -e KEY=...);
        // reordering the user's declared list is treated as drift.
        let declared = ResourceSpec {
            env: vec!["A=1".into(), "B=2".into()],
            ..ResourceSpec::default()
        };
        let current = state_matching(&ResourceSpec {
            env: vec!["B=2".into(), "A=1".into()],
            ..ResourceSpec::default()
        });
        let change = Podman::change(&resource(declared), &current).expect("change");
        assert!(matches!(change, PodmanChange::Recreate { .. }));
    }

    #[test]
    fn change_recreate_when_label_missing() {
        // A container without our label is either pre-hash (older lusid) or
        // foreign. Recreate so the label is installed and we own state going
        // forward.
        let current = PodmanState::Present {
            image: "docker.io/library/nginx:latest".into(),
            running: true,
            config_hash: None,
        };
        let change = Podman::change(&resource(ResourceSpec::default()), &current).expect("change");
        assert!(matches!(change, PodmanChange::Recreate { .. }));
    }

    #[test]
    fn change_start_when_only_running_differs() {
        let spec = ResourceSpec::default();
        // Hash matches, only `running` flips - should be Start, not Recreate.
        let current = match state_matching(&spec) {
            PodmanState::Present {
                image, config_hash, ..
            } => PodmanState::Present {
                image,
                running: false,
                config_hash,
            },
            PodmanState::Absent => unreachable!(),
        };
        let change = Podman::change(&resource(spec), &current).expect("change");
        assert!(matches!(change, PodmanChange::Start { .. }));
    }

    #[test]
    fn change_stop_when_declared_not_running() {
        let declared = ResourceSpec {
            running: false,
            ..ResourceSpec::default()
        };
        // The state's hash must be computed against the same logical config
        // (running isn't part of the hash, so this is fine).
        let current = state_matching(&declared);
        let current = match current {
            PodmanState::Present {
                image, config_hash, ..
            } => PodmanState::Present {
                image,
                running: true,
                config_hash,
            },
            PodmanState::Absent => unreachable!(),
        };
        let change = Podman::change(&resource(declared), &current).expect("change");
        assert!(matches!(change, PodmanChange::Stop { .. }));
    }

    #[test]
    fn change_remove_when_declared_absent_but_present() {
        let declared = PodmanResource::Absent {
            name: "web".into(),
            sudo: false,
        };
        let current = state_matching(&ResourceSpec::default());
        let change = Podman::change(&declared, &current).expect("change");
        assert!(matches!(change, PodmanChange::Remove { .. }));
    }

    #[test]
    fn change_none_when_absent_matches() {
        let declared = PodmanResource::Absent {
            name: "web".into(),
            sudo: false,
        };
        assert!(Podman::change(&declared, &PodmanState::Absent).is_none());
    }

    #[test]
    fn config_hash_is_stable_for_equivalent_image_refs() {
        let a = config_hash("nginx", None, &[], &[], &[], None, None);
        let b = config_hash(
            "docker.io/library/nginx:latest",
            None,
            &[],
            &[],
            &[],
            None,
            None,
        );
        assert_eq!(a, b);
    }

    #[test]
    fn config_hash_changes_when_any_input_changes() {
        let base = config_hash(
            "nginx",
            Some(&vec!["sh".into()]),
            &["A=1".into()],
            &["80:80".into()],
            &["/x:/x".into()],
            Some(&"always".into()),
            None,
        );

        // Each variation should produce a distinct hash. We don't assert exact
        // values - just that no two collide and none equals the base.
        let variants: Vec<String> = vec![
            config_hash(
                "nginx:1.25",
                Some(&vec!["sh".into()]),
                &["A=1".into()],
                &["80:80".into()],
                &["/x:/x".into()],
                Some(&"always".into()),
                None,
            ),
            config_hash(
                "nginx",
                Some(&vec!["bash".into()]),
                &["A=1".into()],
                &["80:80".into()],
                &["/x:/x".into()],
                Some(&"always".into()),
                None,
            ),
            config_hash(
                "nginx",
                Some(&vec!["sh".into()]),
                &["A=2".into()],
                &["80:80".into()],
                &["/x:/x".into()],
                Some(&"always".into()),
                None,
            ),
            config_hash(
                "nginx",
                Some(&vec!["sh".into()]),
                &["A=1".into()],
                &["81:80".into()],
                &["/x:/x".into()],
                Some(&"always".into()),
                None,
            ),
            config_hash(
                "nginx",
                Some(&vec!["sh".into()]),
                &["A=1".into()],
                &["80:80".into()],
                &["/y:/y".into()],
                Some(&"always".into()),
                None,
            ),
            config_hash(
                "nginx",
                Some(&vec!["sh".into()]),
                &["A=1".into()],
                &["80:80".into()],
                &["/x:/x".into()],
                Some(&"unless-stopped".into()),
                None,
            ),
            config_hash(
                "nginx",
                None,
                &["A=1".into()],
                &["80:80".into()],
                &["/x:/x".into()],
                Some(&"always".into()),
                None,
            ),
            config_hash(
                "nginx",
                Some(&vec!["sh".into()]),
                &["A=1".into()],
                &["80:80".into()],
                &["/x:/x".into()],
                None,
                None,
            ),
            config_hash(
                "nginx",
                Some(&vec!["sh".into()]),
                &["A=1".into()],
                &["80:80".into()],
                &["/x:/x".into()],
                Some(&"always".into()),
                Some(&"host".into()),
            ),
        ];
        for v in &variants {
            assert_ne!(*v, base, "variant collided with base: {v}");
        }
    }

    #[test]
    fn change_recreate_when_network_differs() {
        let declared = ResourceSpec {
            network: Some("host".into()),
            ..ResourceSpec::default()
        };
        let current = state_matching(&ResourceSpec::default());
        let change = Podman::change(&resource(declared), &current).expect("change");
        assert!(matches!(change, PodmanChange::Recreate { .. }));
    }

    #[test]
    fn canonicalize_bare_image_adds_docker_hub_and_latest() {
        assert_eq!(
            canonicalize_image("nginx"),
            "docker.io/library/nginx:latest"
        );
    }

    #[test]
    fn canonicalize_tagged_bare_image_adds_docker_hub() {
        assert_eq!(
            canonicalize_image("nginx:1.25"),
            "docker.io/library/nginx:1.25"
        );
    }

    #[test]
    fn canonicalize_user_repo_adds_docker_hub() {
        assert_eq!(
            canonicalize_image("bitnami/redis"),
            "docker.io/bitnami/redis:latest"
        );
    }

    #[test]
    fn canonicalize_fully_qualified_passthrough() {
        assert_eq!(
            canonicalize_image("ghcr.io/foo/bar:v1"),
            "ghcr.io/foo/bar:v1"
        );
    }

    #[test]
    fn canonicalize_localhost_registry_preserved() {
        assert_eq!(
            canonicalize_image("localhost:5000/app:dev"),
            "localhost:5000/app:dev"
        );
    }

    #[test]
    fn canonicalize_fully_qualified_digest_unchanged() {
        let digest = "docker.io/library/nginx@sha256:deadbeef";
        assert_eq!(canonicalize_image(digest), digest);
    }

    #[test]
    fn canonicalize_bare_digest_adds_docker_hub() {
        // The digest itself is unambiguous, but the name still needs the
        // registry prefix so it matches the form `podman inspect` reports.
        assert_eq!(
            canonicalize_image("nginx@sha256:deadbeef"),
            "docker.io/library/nginx@sha256:deadbeef"
        );
    }

    #[test]
    fn canonicalize_user_repo_digest_adds_docker_hub() {
        assert_eq!(
            canonicalize_image("bitnami/redis@sha256:deadbeef"),
            "docker.io/bitnami/redis@sha256:deadbeef"
        );
    }
}

#[cfg(test)]
mod exists_tests {
    use super::*;

    const COMMAND: &str = "podman container exists redis";

    /// The outcome of a command that exited with `code`.
    fn exited(code: i32, stderr: &str) -> CommandOutcome {
        CommandOutcome {
            status: lusid_cmd::exited_with(code),
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }

    // Rests on how Unix writes a wait status, `exit status: 125`.
    #[cfg(unix)]
    #[test]
    fn an_exists_that_could_not_look_is_an_error_that_holds_what_podman_said() {
        let error = read_exists(COMMAND, &exited(125, "Error: no storage\n"))
            .expect_err("125 is podman's own failure");
        let message = error.to_string();
        assert!(message.contains(COMMAND), "{message}");
        assert!(message.contains("exit status: 125"), "{message}");
        assert!(message.contains("Error: no storage"), "{message}");
    }

    // Rests on a wait status that holds a signal, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn an_exists_that_a_signal_ended_or_that_exited_with_any_other_code_is_an_error() {
        use std::os::unix::process::ExitStatusExt as _;

        let killed = CommandOutcome {
            status: std::process::ExitStatus::from_raw(9),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        assert!(read_exists(COMMAND, &killed).is_err());
        for code in [2, 126, 127, 255] {
            assert!(read_exists(COMMAND, &exited(code, "")).is_err(), "{code}");
        }
    }

    #[test]
    fn an_exists_under_sudo_answers_only_where_podman_exited_0_or_1() {
        let asked = |exit| AskedUnderSudo {
            exit,
            stdout: Vec::new(),
            stderr: b"Error: no storage\n".to_vec(),
        };
        assert!(read_exists_under_sudo(COMMAND, &asked(ExitUnderSudo::Zero)).expect("there"));
        assert!(!read_exists_under_sudo(COMMAND, &asked(ExitUnderSudo::One)).expect("not there"));
        let error = read_exists_under_sudo(COMMAND, &asked(ExitUnderSudo::Other))
            .expect_err("podman failed")
            .to_string();
        assert!(error.contains(COMMAND), "{error}");
        assert!(error.contains("Error: no storage"), "{error}");
    }

    #[test]
    fn an_exists_answers_there_with_0_and_not_there_with_1() {
        assert!(read_exists(COMMAND, &exited(0, "")).expect("0 is an answer"));
        assert!(!read_exists(COMMAND, &exited(1, "")).expect("1 is an answer"));
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    /// A rootless container and a rootful one of the same name are two
    /// containers, so `sudo` is part of what names one.
    #[test]
    fn a_podman_atom_s_key_is_the_container_s_name_among_the_user_s_or_root_s() {
        let present = |sudo| PodmanParams::Present {
            name: "redis".into(),
            image: "docker.io/redis:7".into(),
            command: None,
            env: None,
            ports: None,
            volumes: None,
            restart_policy: None,
            network: None,
            running: None,
            sudo,
        };
        let absent = |sudo| PodmanParams::Absent {
            name: "redis".into(),
            sudo,
        };
        assert_eq!(
            written_keys::<Podman>(present(false)),
            ["podman@user:redis"]
        );
        assert_eq!(written_keys::<Podman>(absent(false)), ["podman@user:redis"]);
        assert_eq!(written_keys::<Podman>(present(true)), ["podman:redis"]);
        assert_eq!(written_keys::<Podman>(absent(true)), ["podman:redis"]);
    }

    #[test]
    fn two_podman_atoms_of_one_key_agree_on_one_state_and_one_container() {
        let present = |image: &str, env: &[&str], running| {
            ResourceParams::Podman(PodmanParams::Present {
                name: "redis".into(),
                image: image.into(),
                command: None,
                env: Some(env.iter().map(|entry| entry.to_string()).collect()),
                ports: None,
                volumes: None,
                restart_policy: None,
                network: None,
                running,
                sudo: false,
            })
        };
        let absent = ResourceParams::Podman(PodmanParams::Absent {
            name: "redis".into(),
            sudo: false,
        });
        let image = "docker.io/redis:7";
        let plain = || present(image, &["A=1", "B=2"], None);
        let key = "podman@user:redis";
        assert_eq!(agreement(plain(), plain()), [format!("{key} agrees")]);
        assert_eq!(
            agreement(plain(), present("docker.io/redis:8", &["A=1", "B=2"], None)),
            [format!("{key} differs")]
        );
        // A list is compared as it is written, its order included.
        assert_eq!(
            agreement(plain(), present(image, &["B=2", "A=1"], None)),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(plain(), present(image, &["A=1", "B=2"], Some(false))),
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
    async fn a_podman_atom_cannot_be_probed_yet_where_podman_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Podman::cannot_probe_yet(&error.into())).await;
    }

    #[test]
    fn a_podman_atom_is_a_plan_error_offline() {
        let params = PodmanParams::Absent {
            name: "redis".into(),
            sudo: false,
        };
        assert_eq!(
            crate::key::offline_answers::<Podman>(params),
            [Offline::PlanError]
        );
    }

    #[test]
    fn a_podman_atom_s_fetch_floats_and_one_that_wants_its_container_gone_fetches_nothing() {
        let present = PodmanResource::Present {
            name: "redis".into(),
            image: "docker.io/library/redis:7".into(),
            command: None,
            env: Vec::new(),
            ports: Vec::new(),
            volumes: Vec::new(),
            restart_policy: None,
            network: None,
            running: true,
            sudo: false,
        };
        assert_eq!(Podman::fetch(&present), crate::Fetch::Floats);
        let gone = PodmanResource::Absent {
            name: "redis".into(),
            sudo: false,
        };
        assert_eq!(Podman::fetch(&gone), crate::Fetch::Nothing);
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_container_that_is_not_there_reads_as_made_and_one_of_another_config_as_changed() {
        let present = PodmanResource::Present {
            name: "web".into(),
            image: "nginx".into(),
            command: None,
            env: Vec::new(),
            ports: Vec::new(),
            volumes: Vec::new(),
            restart_policy: None,
            network: None,
            running: true,
            sudo: false,
        };
        let there = |running, config_hash: Option<String>| PodmanState::Present {
            image: "nginx".into(),
            running,
            config_hash,
        };
        let wanted = config_hash("nginx", None, &[], &[], &[], None, None);
        assert_eq!(
            Podman::first(&present, &PodmanState::Absent),
            First::Thing(Did::Made)
        );
        // A container lusid did not make, and one that is stopped.
        assert_eq!(
            Podman::first(&present, &there(true, None)),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Podman::first(&present, &there(false, Some(wanted.clone()))),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Podman::first(&present, &there(true, Some(wanted.clone()))),
            First::Thing(Did::Found)
        );

        // An atom that wants the container gone is never made.
        let absent = PodmanResource::Absent {
            name: "web".into(),
            sudo: false,
        };
        assert_eq!(
            Podman::first(&absent, &there(true, Some(wanted))),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Podman::first(&absent, &PodmanState::Absent),
            First::Thing(Did::Found)
        );
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn undo_of(key: &AtomKey, did: Did) -> Undo<PodmanResource> {
        Podman::undo(&Made {
            key,
            sudo: false,
            first: First::Thing(did),
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    /// A container lusid created lowers to the type's own remove, among
    /// root's containers or the user's as its key says, and the remove
    /// names the container alone: no volume.
    #[test]
    fn a_dropped_container_lusid_made_lowers_to_the_type_s_remove_and_names_no_volume() {
        for (key, sudo) in [
            (AtomKey::new("podman", "web"), true),
            (AtomKey::new("podman", "web").in_scope(Scope::User), false),
        ] {
            let Undo::Remove(undo) = undo_of(&key, Did::Made) else {
                panic!("a container lusid made has an undo");
            };
            assert_eq!(
                undo,
                PodmanResource::Absent {
                    name: "web".into(),
                    sudo
                }
            );
            assert_eq!(Podman::key(&undo, &""), key);
            let found = PodmanState::Present {
                image: "docker.io/library/nginx:1".into(),
                running: true,
                config_hash: None,
            };
            let change = Podman::change(&undo, &found).expect("a container there is removed");
            let operations = crate::key::leaves(Podman::operations(change));
            let [Operation::Podman(PodmanOperation::Remove { name, sudo: under })] =
                &operations[..]
            else {
                panic!("the undo lowers to one remove, got {operations:?}");
            };
            assert_eq!((name.as_str(), *under), ("web", sudo));
            assert!(Podman::change(&undo, &PodmanState::Absent).is_none());
        }
        for did in [Did::Found, Did::Changed] {
            assert_eq!(undo_of(&AtomKey::new("podman", "web"), did), Undo::Wait);
        }
    }
}
