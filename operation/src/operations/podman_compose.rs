use async_trait::async_trait;
use jiff::Timestamp;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_params::{ParamsContext, ParseError, ParseParams, QuotedValue, SourceName, StructFields};
use rimu::{Span, Spanned, Value};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fmt::{Display, Write},
    io,
    path::Path,
    pin::Pin,
};
use thiserror::Error;
use tokio::io::AsyncWriteExt;
use tokio::process::{ChildStderr, ChildStdout};
use tracing::info;

use crate::spawn::{CommandFuture, spawn_checked, spawn_checked_reading};
use crate::{Offline, OperationType, Printed};

/// Wire-format version baked into [`compose_config_hash`]. Bumping this
/// invalidates every existing compose marker on the next apply, forcing a
/// recreate cycle. Treat as a versioned hash input.
const COMPOSE_CONFIG_HASH_WIRE_VERSION: &str = "v1";

/// Compute the SHA-256 of a compose project's declared spec, from the
/// bytes of its compose files and of its env file.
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
/// runtimes keep entirely separate markers - matches the
/// single-container resource's per-spec philosophy.
///
/// The hash has no key, so whoever holds it and the compose files checks a
/// guess at the env file. Over an env file it is the marker on the machine,
/// and goes nowhere else. With `env_file` as `None` it is the marker of a
/// project that has no env file.
pub fn compose_config_hash(
    project: &str,
    sudo: bool,
    files: &[Vec<u8>],
    env_file: Option<&[u8]>,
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
    for bytes in files {
        hasher.update(bytes);
        hasher.update(b"\0");
    }
    match env_file {
        Some(bytes) => {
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

/// A source of a compose project that could not be read, as its marker
/// was worked out or its compose files were read for their services.
#[derive(Error, Debug)]
#[error("failed to read {path}, a file of the compose project: {source}")]
pub struct ComposeSourceReadError {
    /// The compose file or the env file that could not be read.
    pub path: SourceName,

    /// Why the read failed.
    #[source]
    pub source: io::Error,
}

/// The marker of the compose project as the project at `root` holds its
/// files now: [`compose_config_hash`] over each compose file and the env
/// file. The probe compares it with the marker on the machine, the data of
/// the [marker secret](marker_secret_name), and a marker install writes it
/// there.
pub async fn compose_marker(
    root: &Path,
    project: &str,
    sudo: bool,
    files: &[SourceName],
    env_file: Option<&SourceName>,
) -> Result<String, ComposeSourceReadError> {
    let read = async |source: &SourceName| {
        tokio::fs::read(source.location(root))
            .await
            .map_err(|error| ComposeSourceReadError {
                path: source.clone(),
                source: error,
            })
    };
    let mut files_bytes = Vec::with_capacity(files.len());
    for file in files {
        files_bytes.push(read(file).await?);
    }
    let env_file_bytes = match env_file {
        Some(env_file) => Some(read(env_file).await?),
        None => None,
    };
    Ok(compose_config_hash(
        project,
        sudo,
        &files_bytes,
        env_file_bytes.as_deref(),
    ))
}

/// The label `podman-compose` gives each container it makes, whose value
/// is the container's service. Read on `podman-compose` 1.3.0, from what
/// `podman inspect` printed of a container it made.
const SERVICE_LABEL: &str = "com.docker.compose.service";

/// The states of a container that did not start, as `podman ps` prints
/// its `.State`: podman holds it as made, or as made ready, and not as
/// one that runs or has ended. `podman-ps(1)` of podman 5.4.2 lists the
/// states as `created`, `initialized`, `exited`, `paused`, `running` and
/// `unknown`, and `podman-init(1)` says that to initialize a container
/// does not start it.
///
/// Seen on podman 5.4.2 with `podman-compose` 1.3.0: a container whose
/// host port another program held, and one whose command its image lacks,
/// were each left `created` by an up that exited 0. A container that ran
/// was `exited` after it ended, whatever its status, and after the
/// machine started again.
///
/// Most such containers never ran, and not all: podman 5.4.2 puts a
/// container it made ready and then cleaned up back to `created`
/// (`cleanupRuntime` in its `libpod/container_internal.go`), and a start
/// makes an ended container ready first (`prepareToStart` there). So a
/// container that ran and whose later start failed can be `created`
/// again. It is down either way. One such start was run, of a container
/// whose port was held, and left it `exited`.
const NOT_STARTED: [&str; 2] = ["created", "initialized"];

/// The words of the `podman` command that prints the service of each
/// container of the compose project `project` that started, one to a
/// line, running or not. A container that did not start
/// ([`NOT_STARTED`]) gets an empty line, so its service is not among
/// them. A resource's probe runs it, and an up's script holds it
/// ([`LOOK_FOR_SERVICES`]).
pub fn services_made_args(project: &str) -> [String; 6] {
    let started = NOT_STARTED.map(|state| format!("(ne .State \"{state}\")"));
    [
        "ps".into(),
        "-a".into(),
        "--filter".into(),
        format!("label=com.docker.compose.project={project}"),
        "--format".into(),
        format!(
            "{{{{if and {}}}}}{{{{index .Labels \"{SERVICE_LABEL}\"}}}}{{{{end}}}}",
            started.join(" ")
        ),
    ]
}

/// What lusid reads of a compose file: the names of its services, and of
/// each service the four keys that say it may rightly have no container.
/// Every other key is passed over, so nothing else of the file is held.
#[derive(Deserialize)]
struct ComposeFile {
    #[serde(default)]
    services: Option<BTreeMap<String, Option<ComposeService>>>,
}

#[derive(Deserialize)]
struct ComposeService {
    #[serde(default)]
    profiles: Option<IgnoredAny>,
    #[serde(default)]
    extends: Option<IgnoredAny>,
    #[serde(default)]
    scale: Option<IgnoredAny>,
    #[serde(default)]
    deploy: Option<ComposeDeploy>,
}

#[derive(Deserialize)]
struct ComposeDeploy {
    #[serde(default)]
    replicas: Option<IgnoredAny>,
}

impl ComposeService {
    /// Whether the compose file says of the service something by which an
    /// up may rightly make it no container: a profile that is not on, a
    /// count of zero, or a base it extends, which may hold either.
    fn may_have_no_container(&self) -> bool {
        self.profiles.is_some()
            || self.extends.is_some()
            || self.scale.is_some()
            || self.deploy.as_ref().is_some_and(|d| d.replicas.is_some())
    }
}

/// Why lusid cannot say which services a compose project's files name.
#[derive(Error, Debug)]
pub enum ComposeServicesError {
    /// A compose file could not be read from the project. It was there as
    /// the plan was read: look at whether it was removed since, and at
    /// its mode.
    #[error("cannot read which services the compose project names: {0}")]
    Read(#[from] ComposeSourceReadError),

    /// The file is not YAML as lusid reads it, or its `services` is no
    /// mapping of services. The words hold where, and nothing of the
    /// file: a compose file can hold a password.
    #[error(
        "cannot read which services the compose file {path} names{}: lusid reads it as YAML whose `services` is a mapping, to look for each service's container after an up",
        .at.map(|(line, column)| format!(", at line {line}, column {column}")).unwrap_or_default()
    )]
    NotRead {
        path: SourceName,
        at: Option<(u64, u64)>,
    },

    /// A service's name holds a character no compose file may give one, so
    /// lusid does not look for it by that name.
    #[error(
        "the compose file {path} names a service whose name is not made of letters, digits, `.`, `_` and `-` alone"
    )]
    ServiceName { path: SourceName },
}

/// The services that an up of a compose project must leave with a
/// container that started: each one that a file of `files` names, in the
/// order of their names, but for one that any of the files gives
/// `profiles`, `extends`, `scale` or `deploy.replicas`
/// ([`ComposeService::may_have_no_container`]). Each of `files` is a
/// compose file's name and its bytes.
///
/// `podman-compose` 1.3.0 exits 0 from an up whose container podman could
/// not make, so its exit says nothing of this. Nothing here reads what it
/// printed, and nothing here reads a file as it does: a service that is
/// left out is one lusid does not look for, and no service is looked for
/// that the files do not name. A service named twice in one file is read
/// with the later one winning, as `podman-compose` 1.3.0 was seen to read
/// it. A file that writes `services`, or one of a service's four keys,
/// twice is refused.
fn services_looked_for(
    files: &[(&SourceName, &[u8])],
) -> Result<Vec<String>, ComposeServicesError> {
    let mut named = BTreeSet::new();
    let mut left_out = BTreeSet::new();
    for (path, bytes) in files {
        let options = serde_saphyr::options! {
            duplicate_keys: serde_saphyr::DuplicateKeyPolicy::LastWins,
            with_snippet: false,
        };
        let file: Option<ComposeFile> = serde_saphyr::from_slice_with_options(bytes, options)
            .map_err(|error| ComposeServicesError::NotRead {
                path: (*path).clone(),
                at: error
                    .location()
                    .map(|location| (location.line(), location.column())),
            })?;
        let services = file.and_then(|file| file.services).unwrap_or_default();
        for (name, service) in services {
            if !is_a_service_name(&name) {
                return Err(ComposeServicesError::ServiceName {
                    path: (*path).clone(),
                });
            }
            if service.is_some_and(|service| service.may_have_no_container()) {
                left_out.insert(name.clone());
            }
            named.insert(name);
        }
    }
    Ok(named.difference(&left_out).cloned().collect())
}

/// Whether `name` is made of letters, digits, `.`, `_` and `-` alone, as
/// a compose file may name a service. Such a name is a word of a shell
/// script as it is ([`LOOK_FOR_SERVICES`]).
fn is_a_service_name(name: &str) -> bool {
    let is_of_a_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-');
    !name.is_empty() && name.chars().all(is_of_a_name)
}

/// [`services_looked_for`] over the compose files `files`, each read
/// where the project at `root` holds it.
pub async fn compose_services(
    root: &Path,
    files: &[SourceName],
) -> Result<Vec<String>, ComposeServicesError> {
    let mut read = Vec::with_capacity(files.len());
    for file in files {
        let bytes = tokio::fs::read(file.location(root))
            .await
            .map_err(|source| ComposeSourceReadError {
                path: file.clone(),
                source,
            })?;
        read.push((file, bytes));
    }
    let read: Vec<_> = read
        .iter()
        .map(|(file, bytes)| (*file, bytes.as_slice()))
        .collect();
    services_looked_for(&read)
}

/// Name of the lusid-owned podman secret whose data is a compose project's
/// marker. Its presence says that lusid brought the project up. The
/// `lusid-compose-marker-` prefix is reserved: operators are documented not
/// to declare a secret or a network under this name.
///
/// The marker is a podman secret because of who reads one and how it is
/// written. With the compose files, the marker checks a guess at the env
/// file, so on the machine it is for whoever reads the project's
/// containers and nobody else. podman keeps a secret of the default `file`
/// driver under its storage root, which only its own user reads, root's
/// included, and `podman secret create` reads the data on its stdin, so
/// the marker is a word of no command, which every user of the machine
/// could read in the list of processes.
pub fn marker_secret_name(project: &str) -> String {
    format!("lusid-compose-marker-{project}")
}

/// Name of the network that held a compose project's marker as a label,
/// before the marker was a [secret](marker_secret_name). Root's podman
/// keeps a network's labels in a file every user of the machine reads, so
/// lusid makes none now, and removes one it meets.
///
/// TODO(cc): a machine keeps such a network until a run brings its project
/// up or down. Once no machine lusid manages holds one, remove this name,
/// the probe's look for it and [`REMOVE_MARKER_NETWORK`].
pub fn marker_network_name(project: &str) -> String {
    format!("lusid-compose-marker-{project}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PodmanComposeOperation {
    /// Bring a compose project up via `podman-compose -p <project> -f f1 ... up -d`.
    /// Does *not* install the marker: this is the `up` a plan
    /// writes, as `@operation/podman-compose action: "up"`. A resource's
    /// change lowers to [`PodmanComposeOperation::UpAndMark`].
    Up {
        project: String,
        files: Vec<SourceName>,
        working_dir: SourceName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env_file: Option<SourceName>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
        /// Where the plan wrote each source. Skipped on the wire.
        #[serde(skip, default)]
        spans: ComposeSpans,
    },

    /// Tear down a compose project. Uses the `com.docker.compose.project`
    /// label that `podman-compose` itself writes - the compose files are
    /// not required at teardown. Named volumes are preserved (matches
    /// `podman-compose down` default; avoids data loss). Runs as a single
    /// `sh -c` script so the apply-tuple's single-child-stream contract is
    /// preserved.
    Down {
        project: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },

    /// Refresh images via `podman-compose -p <project> -f f1 ... pull`,
    /// and then ask podman whether a pull failed meanwhile
    /// ([`PULL_AND_LOOK`]).
    /// Author-facing only: emitted by `@operation/podman-compose action: "pull"`,
    /// never lowered from a resource's change. Pair with a follow-up `up`
    /// to roll services onto the new images.
    Pull {
        project: String,
        files: Vec<SourceName>,
        working_dir: SourceName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env_file: Option<SourceName>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
        /// Where the plan wrote each source. Skipped on the wire.
        #[serde(skip, default)]
        spans: ComposeSpans,
    },

    /// Bring a compose project up as [`PodmanComposeOperation::Up`] does,
    /// then install its lusid [marker secret](marker_secret_name), whose
    /// data is the project's [marker](compose_marker). One command does
    /// both, and installs no marker where the up fails, so a half-up
    /// failure leaves none. A marker that is there by then is replaced, so
    /// the project ends with the marker of the files it was brought up
    /// from, and a [marker network](marker_network_name) is removed.
    /// Lowered from a resource's change alone: no plan writes it.
    ///
    /// The marker is worked out as the operation starts, from the files it
    /// names, just before `podman-compose` reads them. So the operation
    /// holds no marker, and the stream holds none. Where a file changes as
    /// the operation runs, the marker is of the older bytes at worst, and
    /// the next run finds a change.
    UpAndMark {
        project: String,
        files: Vec<SourceName>,
        working_dir: SourceName,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        env_file: Option<SourceName>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },

    /// Remove the lusid marker of a compose project: its
    /// [secret](marker_secret_name), and a
    /// [marker network](marker_network_name) where one is there.
    /// Causality-wired to run *before* [`PodmanComposeOperation::Down`] so
    /// a half-failed down does not leave a marker pointing at a stale
    /// project. A missing marker is not an error.
    MarkerUninstall {
        project: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sudo: bool,
    },
}

/// Where a plan wrote each source of an `up` or a `pull` it declares, so
/// that a source that is not there is a plan error at its place. `files`
/// holds a span for each compose file, and `working_dir` the first file's
/// where the plan writes none. An operation no plan wrote, as one lowered
/// from a resource's change, holds none: the resource's own check covers
/// its sources.
#[derive(Debug, Clone, Default)]
pub struct ComposeSpans {
    /// The span of each entry of `files`, in its order.
    pub files: Vec<Span>,

    /// The span of `working_dir`, or of the first file where the plan
    /// writes no `working_dir`.
    pub working_dir: Span,

    /// The span of `env_file`, where the plan writes one.
    pub env_file: Option<Span>,
}

impl PodmanComposeOperation {
    /// Where what this operation prints may go: nowhere, for each
    /// operation that runs `podman-compose`.
    ///
    /// `podman-compose` reads the project's env file, and a `.env` beside
    /// the project that lusid was never told of, and may print what it
    /// read: an older one prints each `podman` command it runs, with `-e
    /// KEY=VALUE` for each variable of a service. A compose file can hold
    /// a password too. None of those is a secret the run decrypted, so the
    /// run's redactor knows none of them, and lusid does not read what
    /// `podman-compose` prints to tell. So nothing it prints is on the
    /// run's stream, with an env file or without one.
    ///
    /// The two operations that run `podman` alone print the names and ids
    /// of containers, networks and the marker secret, and stay on the
    /// stream. The secret's data, the marker, is printed by neither.
    pub fn printed(&self) -> Printed {
        match self {
            PodmanComposeOperation::Up { .. }
            | PodmanComposeOperation::Pull { .. }
            | PodmanComposeOperation::UpAndMark { .. } => Printed::Withheld,
            PodmanComposeOperation::Down { .. }
            | PodmanComposeOperation::MarkerUninstall { .. } => Printed::Streamed,
        }
    }
}

impl Display for PodmanComposeOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let prefix = |sudo: bool| if sudo { "[sudo] " } else { "" };
        match self {
            PodmanComposeOperation::Up { project, sudo, .. } => {
                write!(f, "{}PodmanCompose::Up(project = {project})", prefix(*sudo))
            }
            PodmanComposeOperation::Down { project, sudo } => write!(
                f,
                "{}PodmanCompose::Down(project = {project})",
                prefix(*sudo)
            ),
            PodmanComposeOperation::Pull { project, sudo, .. } => write!(
                f,
                "{}PodmanCompose::Pull(project = {project})",
                prefix(*sudo)
            ),
            PodmanComposeOperation::UpAndMark { project, sudo, .. } => write!(
                f,
                "{}PodmanCompose::UpAndMark(project = {project})",
                prefix(*sudo)
            ),
            PodmanComposeOperation::MarkerUninstall { project, sudo } => write!(
                f,
                "{}PodmanCompose::MarkerUninstall(project = {project})",
                prefix(*sudo)
            ),
        }
    }
}

#[derive(Error, Debug)]
pub enum PodmanComposeApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// A compose file or the env file could not be read as the up started,
    /// so no marker was worked out and nothing ran. The file was there as
    /// the plan was read: look at whether it was removed since, and at its
    /// mode.
    #[error("could not work out the compose project's marker before the up: {0}")]
    ReadSource(#[from] ComposeSourceReadError),

    /// The compose files could not be read for the services an up must
    /// leave with a container, so nothing ran.
    #[error("{0}, so the up was not run")]
    Services(#[from] ComposeServicesError),

    /// The up exited 0 and left a service with no container that
    /// started, which `podman-compose` 1.3.0 does where podman could not
    /// make one, as for an image that is not there or a port podman
    /// refuses, and where podman could not start the one it made, as for
    /// a host port another program holds or a command the image lacks.
    /// The project is not up, and no marker was installed after it. `ps`
    /// is the command that lists the containers the project has, with the
    /// state of each, and `by_hand` is as in
    /// [`PodmanComposeApplyError::Withheld`].
    #[error(
        "the up of the compose project `{project}` exited 0 and left a service that its compose files name with no container, or with one that did not start, so the project is not up: `{ps}` lists the containers it has and the state of each, and what the up printed is withheld from the run's stream, so to read why, {by_hand}"
    )]
    NoContainer {
        project: String,
        ps: String,
        by_hand: String,
    },

    /// The up exited 0, and podman then failed to list the project's
    /// containers, so nothing says whether each service has one. No
    /// marker was installed after it. `ps` is as in
    /// [`PodmanComposeApplyError::NoContainer`], and running it says why:
    /// what it printed here is withheld with the rest.
    #[error(
        "the up of the compose project `{project}` exited 0, and the look for each service's container then failed: run `{ps}` on the machine to read why, since what it printed is withheld from the run's stream with the up's"
    )]
    CouldNotLook { project: String, ps: String },

    /// The pull was not run: `podman --version`, which `version` names
    /// for a person, did not say that the machine's podman is
    /// [`RECORDS_FAILED_PULLS`] or later. An older podman keeps no event
    /// of a pull that failed, so nothing would say whether each image
    /// was fetched.
    #[error(
        "the pull of the compose project `{project}` was not run: `{version}` did not say that podman is 5.0.0 or later, and an older podman keeps no event of a pull that failed, which is what lusid asks for after a pull, since `podman-compose` exits 0 where an image could not be fetched"
    )]
    NoRecordOfPulls { project: String, version: String },

    /// The pull exited 0, and podman holds an event of a pull that
    /// failed since it started, which `podman-compose` 1.3.0 leaves
    /// where a registry could not be reached or refused an image. So an
    /// image of the project was not fetched, or another pull by the same
    /// podman failed meanwhile. `events` is the command that lists each
    /// such pull with its image and podman's reason.
    #[error(
        "the pull of the compose project `{project}` exited 0, and podman holds an event of a pull that failed while it ran: `{events}` lists each pull that failed since the pull started, this project's or another's by the same podman, with its image and podman's reason, and what the pull printed is withheld from the run's stream"
    )]
    NotFetched { project: String, events: String },

    /// The pull exited 0, and podman then failed to list its events, as
    /// one that keeps none does (`events_logger = "none"`), so nothing
    /// says whether each image was fetched. `events` is as in
    /// [`PodmanComposeApplyError::NotFetched`], and running it says why.
    #[error(
        "the pull of the compose project `{project}` exited 0, and the look for a pull that failed while it ran then failed: run `{events}` on the machine to read why, since what it printed is withheld from the run's stream with the pull's"
    )]
    CouldNotAskOfPulls { project: String, events: String },

    /// A command that ran `podman-compose` exited unsuccessfully. What it
    /// printed says why, and none of that is on the run's stream
    /// ([`PodmanComposeOperation::printed`]). `ran` is the command that
    /// failed, as the worker ran it, and `by_hand` what a person does on
    /// the machine to read why: the `podman-compose` command it holds,
    /// with each source by its place in the project, and for an up that
    /// installs the marker, the step that failed where that command
    /// succeeds.
    #[error(
        "{ran}: what the command printed is withheld from the run's stream, so to read why it failed, {by_hand}"
    )]
    Withheld {
        /// What to do by hand on the machine, as words for a person.
        by_hand: String,

        /// The failure of the command the worker ran.
        #[source]
        ran: CommandError,
    },
}

/// The future of the up of `project`, whose command is [`UP_AND_LOOK`]
/// and ran `podman-compose`: a failure says that what the command printed
/// is withheld ([`PodmanComposeApplyError::Withheld`]), but that an exit
/// of [`NO_CONTAINER`] is the script's own word that the up exited 0 and
/// left a service with no container that started
/// ([`PodmanComposeApplyError::NoContainer`]), and one of
/// [`COULD_NOT_LOOK`] that podman could not list the containers
/// ([`PodmanComposeApplyError::CouldNotLook`]). `up` is the up's
/// `podman-compose` command for a person ([`compose_by_hand`]), and
/// `by_hand` what the error of any other failure says to do.
fn withheld_up(
    project: &str,
    sudo: bool,
    up: &str,
    working_dir: &SourceName,
    by_hand_words: String,
    future: CommandFuture<CommandError>,
) -> <PodmanCompose as OperationType>::ApplyOutput {
    // The command for a person lists the containers whole, so it holds
    // the look's words up to its format.
    let ps = format!(
        "{}podman {}",
        if sudo { "sudo " } else { "" },
        services_made_args(project)[..4].join(" ")
    );
    let project = project.to_owned();
    let by_hand = by_hand(up, working_dir);
    Box::pin(async move {
        future.await.map_err(|ran| {
            let status = match &ran {
                CommandError::Status { status, .. } => status.code(),
                _ => None,
            };
            match status {
                Some(NO_CONTAINER) => PodmanComposeApplyError::NoContainer {
                    project,
                    ps,
                    by_hand,
                },
                Some(COULD_NOT_LOOK) => PodmanComposeApplyError::CouldNotLook { project, ps },
                _ => PodmanComposeApplyError::Withheld {
                    by_hand: by_hand_words,
                    ran,
                },
            }
        })
    })
}

/// As [`withheld_up`], for the pull of `project`, whose command is
/// [`PULL_AND_LOOK`] over the pulls that failed since `since`: an exit
/// of [`NO_RECORD`], [`NOT_FETCHED`] or [`COULD_NOT_LOOK`] is the
/// script's own word, and each has an error of its own. `by_hand` is
/// what the error of any other failure says to do.
fn withheld_pull(
    project: &str,
    sudo: bool,
    since: Timestamp,
    by_hand: String,
    future: CommandFuture<CommandError>,
) -> <PodmanCompose as OperationType>::ApplyOutput {
    let sudo = if sudo { "sudo " } else { "" };
    let events = format!("{sudo}podman {}", failed_pulls_args(since).join(" "));
    let version = format!("{sudo}podman --version");
    let project = project.to_owned();
    Box::pin(async move {
        future.await.map_err(|ran| {
            let status = match &ran {
                CommandError::Status { status, .. } => status.code(),
                _ => None,
            };
            match status {
                Some(NO_RECORD) => PodmanComposeApplyError::NoRecordOfPulls { project, version },
                Some(NOT_FETCHED) => PodmanComposeApplyError::NotFetched { project, events },
                Some(COULD_NOT_LOOK) => {
                    PodmanComposeApplyError::CouldNotAskOfPulls { project, events }
                }
                _ => PodmanComposeApplyError::Withheld { by_hand, ran },
            }
        })
    })
}

/// What a person does on the machine to read why the `podman-compose`
/// command `command` failed ([`compose_by_hand`]).
///
/// `command` names each source of the project from the project's root,
/// and the worker ran its own in `working_dir`, which may be another
/// directory. The words say both, and leave the paths as the project
/// writes them: a person sets them to where the files then are.
fn by_hand(command: &str, working_dir: &SourceName) -> String {
    format!(
        "run `{command}` on the machine, with the project's files: each path of the project is from its root, and the worker ran the command in the directory `{working_dir}`"
    )
}

/// As [`by_hand`], for the up of an [`PodmanComposeOperation::UpAndMark`]
/// of `project`. Its command runs `podman` too, once the up has
/// succeeded, and what that printed is withheld with the rest. So where
/// the up succeeds by hand, the install of the marker is what failed. The
/// words name that step's two commands and not the whole of either, which
/// [`UP_AND_MARK`] holds: run by hand, the second would replace the
/// project's marker with whatever it was handed.
fn by_hand_and_mark(command: &str, working_dir: &SourceName, project: &str, sudo: bool) -> String {
    format!(
        "{}: where that succeeds, the step after it failed, the install of the marker secret `{secret}`, which is a `{sudo}podman network rm` of a marker network that is there and then a `{sudo}podman secret create`",
        by_hand(command, working_dir),
        sudo = if sudo { "sudo " } else { "" },
        secret = marker_secret_name(project)
    )
}

/// A `podman-compose` command as a person would run it by hand: each
/// source by its place in the project, and not where a run staged it,
/// which is gone when the run ends.
fn compose_by_hand(
    project: &str,
    files: &[SourceName],
    env_file: Option<&SourceName>,
    sudo: bool,
    action: &str,
) -> String {
    let mut command = String::new();
    if sudo {
        command.push_str("sudo ");
    }
    let _ = write!(command, "podman-compose -p {project}");
    for file in files {
        let _ = write!(command, " -f {file}");
    }
    if let Some(env_file) = env_file {
        let _ = write!(command, " --env-file {env_file}");
    }
    let _ = write!(command, " {action}");
    command
}

#[derive(Debug, Clone)]
pub struct PodmanCompose;

#[async_trait]
impl OperationType for PodmanCompose {
    type Operation = PodmanComposeOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    // Note(cc): merge is a no-op. Each op targets a single named project and
    // intra-project ordering matters (down before up, marker uninstall before
    // down) - the causality tree already expresses
    // that. Duplicate projects never reach here: a project's key names
    // one atom, since two items that declare one project either differ,
    // which is a key conflict, or are one atom (`merge_atoms` in
    // `lusid-plan`).
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = PodmanComposeApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        match operation {
            PodmanComposeOperation::Up {
                project,
                files,
                working_dir,
                env_file,
                sudo,
                ..
            } => {
                info!(
                    sudo,
                    project = %project,
                    files = ?files.iter().map(|file| file.to_string()).collect::<Vec<_>>(),
                    "[podman-compose] up"
                );
                let root = ctx.root();
                let services = compose_services(root, files).await?;
                let cmd = build_up(
                    root,
                    project,
                    files,
                    working_dir,
                    env_file.as_ref(),
                    &services,
                );
                let (future, stdout, stderr) =
                    spawn_checked(if *sudo { cmd.sudo() } else { cmd }).await?;
                let command = compose_by_hand(project, files, env_file.as_ref(), *sudo, "up -d");
                let what_to_do = by_hand(&command, working_dir);
                Ok((
                    withheld_up(project, *sudo, &command, working_dir, what_to_do, future),
                    stdout,
                    stderr,
                ))
            }
            PodmanComposeOperation::Down { project, sudo } => {
                // The teardown filter is `com.docker.compose.project`,
                // which podman-compose writes. It matches no marker: the
                // marker secret and a marker network carry no such label,
                // and `MarkerUninstall` alone removes them.
                info!(sudo, project = %project, "[podman-compose] down");
                let cmd = build_down(project);
                spawn_checked(if *sudo { cmd.sudo() } else { cmd }).await
            }
            PodmanComposeOperation::Pull {
                project,
                files,
                working_dir,
                env_file,
                sudo,
                ..
            } => {
                info!(sudo, project = %project, "[podman-compose] pull");
                // The worker runs on the machine whose podman it asks, so
                // its clock is the one podman's events are timed by.
                let since = Timestamp::now();
                let cmd = build_pull(
                    ctx.root(),
                    project,
                    files,
                    working_dir,
                    env_file.as_ref(),
                    since,
                );
                let (future, stdout, stderr) =
                    spawn_checked(if *sudo { cmd.sudo() } else { cmd }).await?;
                let command = compose_by_hand(project, files, env_file.as_ref(), *sudo, "pull");
                let what_to_do = by_hand(&command, working_dir);
                Ok((
                    withheld_pull(project, *sudo, since, what_to_do, future),
                    stdout,
                    stderr,
                ))
            }
            PodmanComposeOperation::UpAndMark {
                project,
                files,
                working_dir,
                env_file,
                sudo,
            } => {
                info!(
                    sudo,
                    project = %project,
                    files = ?files.iter().map(|file| file.to_string()).collect::<Vec<_>>(),
                    "[podman-compose] up and mark"
                );
                let root = ctx.root();
                let marker = compose_marker(root, project, *sudo, files, env_file.as_ref()).await?;
                let services = compose_services(root, files).await?;
                let cmd = build_up_and_mark(
                    root,
                    project,
                    files,
                    working_dir,
                    env_file.as_ref(),
                    &services,
                );
                let (future, stdout, stderr, mut stdin) =
                    spawn_checked_reading(if *sudo { cmd.sudo() } else { cmd }).await?;
                // A command that was handed no marker ends with a `podman
                // secret create` that refuses a secret of no data, and
                // that exit is the operation's error. So a write that
                // fails here is not reported a second time.
                let _ = stdin.write_all(marker.as_bytes()).await;
                drop(stdin);
                let command = compose_by_hand(project, files, env_file.as_ref(), *sudo, "up -d");
                let what_to_do = by_hand_and_mark(&command, working_dir, project, *sudo);
                Ok((
                    withheld_up(project, *sudo, &command, working_dir, what_to_do, future),
                    stdout,
                    stderr,
                ))
            }
            PodmanComposeOperation::MarkerUninstall { project, sudo } => {
                info!(
                    sudo,
                    project = %project,
                    "[podman-compose] marker uninstall"
                );
                let cmd = build_marker_uninstall(project);
                spawn_checked(if *sudo { cmd.sudo() } else { cmd }).await
            }
        }
    }
}

/// Build the command of an up: [`UP_AND_LOOK`] over `podman-compose ...
/// up -d`, which looks for a container of each of `services` once the up
/// has exited 0. Pure: no I/O, no sudo wrap. Each source is handed to the
/// command where this machine holds it, under `root` for a source in the
/// project, as a word of the command and no part of the script.
fn build_up(
    root: &Path,
    project: &str,
    files: &[SourceName],
    working_dir: &SourceName,
    env_file: Option<&SourceName>,
    services: &[String],
) -> Command {
    let script = up_script(UP_AND_LOOK, project, services);
    let mut cmd = Command::new_sh(&script);
    cmd.current_dir(working_dir.location(root));
    cmd.arg("podman-compose");
    cmd.args(compose_args(root, project, files, env_file, &["up", "-d"]));
    cmd
}

/// The words of a `podman-compose` command after its program: the project,
/// each compose file and the env file where this machine holds them, then
/// `action`.
fn compose_args(
    root: &Path,
    project: &str,
    files: &[SourceName],
    env_file: Option<&SourceName>,
    action: &[&str],
) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["-p".into(), project.into()];
    for file in files {
        args.push("-f".into());
        args.push(file.location(root).into());
    }
    if let Some(env_file) = env_file {
        args.push("--env-file".into());
        args.push(env_file.location(root).into());
    }
    args.extend(action.iter().map(OsString::from));
    args
}

/// Build the compose-down command: a single `sh -c` script that enumerates
/// containers and networks bearing `com.docker.compose.project=<project>`
/// and removes them. `project` is pre-validated upstream against
/// `^[a-z0-9][a-z0-9_-]{0,62}$` so direct interpolation cannot inject shell
/// metacharacters; this is what allows the single-child-stream contract to
/// be satisfied without `shell-words` quoting acrobatics.
fn build_down(project: &str) -> Command {
    debug_assert!(is_valid_project_name(project), "project not pre-validated");
    let script = format!(
        "set -e\n\
         ids=$(podman ps -a --format '{{{{.ID}}}}' --filter label=com.docker.compose.project={project})\n\
         [ -n \"$ids\" ] && podman rm --force $ids\n\
         networks=$(podman network ls --format '{{{{.Name}}}}' --filter label=com.docker.compose.project={project})\n\
         [ -n \"$networks\" ] && podman network rm $networks\n\
         true\n"
    );
    Command::new_sh(&script)
}

/// The first major version of podman that keeps an event of a pull that
/// failed, `pull-error`: `libpod/events/config.go` of podman holds it at
/// the tag `v5.0.0` and not at `v4.9.0`. An older podman takes the filter
/// and lists nothing, as podman 5.4.2 was seen to for an event it does
/// not know, so a pull on one is refused and never taken as checked.
const RECORDS_FAILED_PULLS: u32 = 5;

/// The status a pull's script exits with where `podman --version` did not
/// say that podman is [`RECORDS_FAILED_PULLS`] or later, before the pull
/// runs.
const NO_RECORD: i32 = 115;

/// The status a pull's script exits with where the pull exited 0 and
/// podman lists a pull that failed since it started. It is the number of
/// [`NO_CONTAINER`], which is of another script. Where the pull
/// exited 0 and `podman events` then failed, the script exits with
/// [`COULD_NOT_LOOK`], as an up's does for its `podman ps`.
const NOT_FETCHED: i32 = 113;

/// The words of the `podman` command that lists each pull that failed
/// since `since`, and ends: an image event of the status `pull-error`,
/// which podman writes once for a pull that failed, with the image's
/// name (`Runtime.Pull` in `libimage/pull.go` of
/// `containers/common` 0.62.3, which podman 5.4.2 builds on).
/// `podman-events(1)` of podman 5.4.2 gives `--since` an RFC 3339
/// timestamp, which is how a [`Timestamp`] prints.
///
/// Seen on podman 5.4.2 with `podman-compose` 1.3.0: a pull whose
/// registry refused one image, and one whose registry could not be
/// reached for an image the machine held, each exited 0 and left one such
/// event, and a pull that fetched each image left none.
fn failed_pulls_args(since: Timestamp) -> [String; 6] {
    [
        "events".into(),
        "--stream=false".into(),
        "--since".into(),
        since.to_string(),
        "--filter".into(),
        "event=pull-error".into(),
    ]
}

/// What [`build_pull`] runs, as `sh -c <this> podman-compose <args>`. It
/// reads the major version from the line `podman --version` prints,
/// `podman version 5.4.2`, and ends with [`NO_RECORD`] where that is not
/// a number of [`RECORDS_FAILED_PULLS`] or more. Then it runs the `pull`
/// it was handed, with no input, and asks podman for the pulls that
/// failed since the pull started: [`failed_pulls_args`] in the place of
/// `{events}`. One listed ends it with [`NOT_FETCHED`], and a `podman`
/// that cannot list them with [`COULD_NOT_LOOK`]. A failed `pull` ends it
/// with that `pull`'s status, but for the three statuses of its own.
const PULL_AND_LOOK: &str = r#"version=$(podman --version </dev/null) || exit {no_record}
major=${version#podman version }
major=${major%%.*}
case $major in
''|*[!0-9]*) exit {no_record} ;;
esac
[ "$major" -ge {records} ] || exit {no_record}
"$0" "$@" </dev/null
status=$?
case $status in
0) ;;
{not_fetched}|{could_not_look}|{no_record}) exit 1 ;;
*) exit $status ;;
esac
failed=$(podman {events} </dev/null) || exit {could_not_look}
[ -z "$failed" ] || exit {not_fetched}
"#;

/// [`PULL_AND_LOOK`] with the look for a pull that failed since `since`,
/// and each status, in their places. A timestamp prints as digits, `-`,
/// `:`, `.`, `T` and `Z`, so it is a word of the script as it is.
fn pull_script(since: Timestamp) -> String {
    PULL_AND_LOOK
        .replace("{events}", &failed_pulls_args(since).join(" "))
        .replace("{records}", &RECORDS_FAILED_PULLS.to_string())
        .replace("{no_record}", &NO_RECORD.to_string())
        .replace("{not_fetched}", &NOT_FETCHED.to_string())
        .replace("{could_not_look}", &COULD_NOT_LOOK.to_string())
}

/// Build the command of a pull: [`PULL_AND_LOOK`] over `podman-compose
/// ... pull`, which asks podman afterwards for the pulls that failed
/// since `since`. Each source is handed to the command where this machine
/// holds it, as [`build_up`] has it.
fn build_pull(
    root: &Path,
    project: &str,
    files: &[SourceName],
    working_dir: &SourceName,
    env_file: Option<&SourceName>,
    since: Timestamp,
) -> Command {
    let mut cmd = Command::new_sh(&pull_script(since));
    cmd.current_dir(working_dir.location(root));
    cmd.arg("podman-compose");
    cmd.args(compose_args(root, project, files, env_file, &["pull"]));
    cmd
}

/// The lines of a script that remove the [marker network] of an earlier
/// lusid, whose name stands in the place of `{network}`, where it is
/// there. One that is not there is left at that, and a `podman` that
/// cannot say whether it is ends the script with that failure's status.
///
/// podman's manual gives `podman network rm` no flag that passes over a
/// network that is not there, so `podman network exists` is asked first:
/// by `podman-network-exists(1)` it exits 0 for one that is there and 1
/// for one that is not. podman 5.4.2 was seen to exit 0 for a forced `rm`
/// of a network that is not there, which no page of it says, so nothing
/// here leans on that. Each flag here is one that `--help` lists on
/// podman 5.4.2, and so is each of [`UP_AND_MARK`] and
/// [`MARKER_UNINSTALL`]. Each command is given no input, so that none can
/// take the marker that [`UP_AND_MARK`] holds on its stdin for the command
/// after them.
///
/// [marker network]: marker_network_name
const REMOVE_MARKER_NETWORK: &str = r#"podman network exists -- {network} </dev/null
status=$?
case $status in
0) podman network rm --force -- {network} </dev/null || exit ;;
1) ;;
*) exit $status ;;
esac
"#;

/// The status an up's script exits with where the up exited 0 and left a
/// service with no container that started. An up that itself exits with
/// it ends the script with 1 ([`UP_AND_LOOK`]). The `podman` commands of a
/// marker install pass their own status on: podman's manual gives its
/// commands 125 for a failure of theirs, and `exists` 1.
const NO_CONTAINER: i32 = 113;

/// The status an up's script exits with where the up exited 0 and `podman
/// ps` then failed, whatever its own status. Kept from the up's own
/// status as [`NO_CONTAINER`] is. A pull's script exits with it too,
/// where the pull exited 0 and `podman events` then failed
/// ([`PULL_AND_LOOK`]).
const COULD_NOT_LOOK: i32 = 114;

/// What [`build_up`] runs, as `sh -c <this> podman-compose <args>`: the
/// `up` it was handed, with no input, and then [`LOOK_FOR_SERVICES`] in
/// the place of `{look}`, or nothing where no service is looked for. A
/// failed `up` ends it with that `up`'s status, but for [`NO_CONTAINER`]
/// and [`COULD_NOT_LOOK`].
const UP_AND_LOOK: &str = r#""$0" "$@" </dev/null
status=$?
case $status in
0) ;;
{no_container}|{could_not_look}) exit 1 ;;
*) exit $status ;;
esac
{look}"#;

/// The lines of an up's script that look for a container of each service
/// in the place of `{services}`, among those `podman ps -a` lists for
/// the project as started, running or not: [`services_made_args`] in the
/// place of `{ps}`. The first service with none ends the script with
/// [`NO_CONTAINER`], and a `podman` that cannot list them with
/// [`COULD_NOT_LOOK`]. Each name is one [`services_looked_for`] let through, so it is
/// a word of the script as it is.
const LOOK_FOR_SERVICES: &str = r#"made=$(podman {ps} </dev/null) || exit {could_not_look}
for service in {services}; do
case "
$made
" in
*"
$service
"*) ;;
*) exit {no_container} ;;
esac
done
"#;

/// What [`build_up_and_mark`] runs: [`UP_AND_LOOK`], and then, with the
/// marker secret's name, the marker network's and
/// [`REMOVE_MARKER_NETWORK`] each in the place of its `{...}`, the install
/// of the marker: `podman secret create` reads the script's own stdin,
/// which holds the marker and nothing else, as the secret's data. A
/// failed `up`, or one that left a service with no container that
/// started, ends the script before that, so it installs no marker.
///
/// `--replace` puts the new data in the place of a marker secret that is
/// there. The marker network of an earlier lusid goes first, so a script
/// that fails there leaves no marker, and the next run brings the project
/// up again and tries once more.
const UP_AND_MARK: &str = r#"{up}{remove}exec podman secret create --replace -- {secret} -"#;

/// What [`build_marker_uninstall`] runs, with the names in the place of
/// each `{...}` as in [`UP_AND_MARK`]: the removal of the marker secret,
/// where `--ignore` passes over one that is not there, and then
/// [`REMOVE_MARKER_NETWORK`].
const MARKER_UNINSTALL: &str = r#"podman secret rm --ignore -- {secret} || exit
{remove}"#;

/// Build the command of an up that installs the marker: the `up` of
/// [`build_up`], then the removal of a marker network that is there and
/// `podman secret create --replace lusid-compose-marker-<project> -`, as
/// [`UP_AND_MARK`] has it.
///
/// The marker is not a word of this command, nor of any command it
/// starts: a command that fails is named whole in the run's error, which
/// is on the stream, and every user of the machine reads the words of a
/// command that runs. The command reads the marker on its stdin.
/// `project` is pre-validated as [`build_down`] says, so it is
/// interpolated as it is. Each path is a word of the command and no part
/// of the script.
fn build_up_and_mark(
    root: &Path,
    project: &str,
    files: &[SourceName],
    working_dir: &SourceName,
    env_file: Option<&SourceName>,
    services: &[String],
) -> Command {
    let script = marker_script(&up_script(UP_AND_MARK, project, services), project);
    let mut cmd = Command::new_sh(&script);
    cmd.current_dir(working_dir.location(root));
    cmd.arg("podman-compose");
    cmd.args(compose_args(root, project, files, env_file, &["up", "-d"]));
    cmd
}

/// Build the marker-uninstall command: [`MARKER_UNINSTALL`] for the
/// project, as one `sh -c` script. A marker that is not there is no
/// failure, which is what a teardown wants.
fn build_marker_uninstall(project: &str) -> Command {
    Command::new_sh(&marker_script(MARKER_UNINSTALL, project))
}

/// `script`, one of [`UP_AND_LOOK`] and [`UP_AND_MARK`], with the up of
/// `project` and the look for a container of each of `services` in their
/// places. `project` is pre-validated as [`build_down`] says, so it is
/// interpolated as it is.
fn up_script(script: &str, project: &str, services: &[String]) -> String {
    debug_assert!(is_valid_project_name(project), "project not pre-validated");
    debug_assert!(
        services.iter().all(|service| is_a_service_name(service)),
        "a service's name was not checked"
    );
    let look = if services.is_empty() {
        String::new()
    } else {
        let [ps, all, filter, label, format_flag, format] = services_made_args(project);
        LOOK_FOR_SERVICES
            .replace(
                "{ps}",
                &format!("{ps} {all} {filter} {label} {format_flag} '{format}'"),
            )
            .replace("{services}", &services.join(" "))
    };
    script
        .replace("{up}", UP_AND_LOOK)
        .replace("{look}", &look)
        .replace("{no_container}", &NO_CONTAINER.to_string())
        .replace("{could_not_look}", &COULD_NOT_LOOK.to_string())
}

/// `script`, one of [`UP_AND_MARK`] and [`MARKER_UNINSTALL`], with the
/// names of the project's marker in their places. `project` is
/// pre-validated as [`build_down`] says, so it is interpolated as it is.
fn marker_script(script: &str, project: &str) -> String {
    debug_assert!(is_valid_project_name(project), "project not pre-validated");
    script
        .replace("{remove}", REMOVE_MARKER_NETWORK)
        .replace("{secret}", &marker_secret_name(project))
        .replace("{network}", &marker_network_name(project))
}

/// Mirror of the project-name regex enforced at parse-time. Kept here as a
/// debug-only assertion guard for each command that interpolates the value
/// into a shell script, as [`build_down`] does, so a future bypass at the
/// parser layer trips loudly in tests instead of silently shipping a
/// shell-injection hole.
fn is_valid_project_name(project: &str) -> bool {
    let bytes = project.as_bytes();
    if bytes.is_empty() || bytes.len() > 63 {
        return false;
    }
    let first_ok = bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit();
    if !first_ok {
        return false;
    }
    bytes[1..]
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_' || *b == b'-')
}

impl ParseParams for PodmanComposeOperation {
    /// Parse an `@operation/podman-compose` author-facing params object.
    /// Discriminator: `action: "up" | "down" | "pull"`. The marker variants
    /// are internal-only - they're emitted by the resource layer to keep
    /// the marker's lifecycle bound to the resource's hash, and
    /// exposing them author-side would let plan authors leave half-installed
    /// markers behind.
    fn parse_params(
        value: Spanned<Value>,
        ctx: &ParamsContext,
    ) -> Result<Self, Spanned<ParseError>> {
        let mut fields = StructFields::new(value, ctx)?;
        let action = fields.take_discriminator("action", &["up", "down", "pull"])?;
        let out = match action {
            "up" => parse_with_files(
                &mut fields,
                |project, files, working_dir, env_file, sudo, spans| PodmanComposeOperation::Up {
                    project,
                    files,
                    working_dir,
                    env_file,
                    sudo,
                    spans,
                },
            )?,
            "down" => {
                let (project, project_span) = fields.required_string_spanned("project")?.take();
                check_project_name(&project, &project_span)?;
                PodmanComposeOperation::Down {
                    project,
                    sudo: fields.optional_bool("sudo")?.unwrap_or(false),
                }
            }
            "pull" => parse_with_files(
                &mut fields,
                |project, files, working_dir, env_file, sudo, spans| PodmanComposeOperation::Pull {
                    project,
                    files,
                    working_dir,
                    env_file,
                    sudo,
                    spans,
                },
            )?,
            _ => unreachable!(),
        };
        fields.finish()?;
        Ok(out)
    }
}

/// Shared parsing for `up` and `pull`: project + files (≥1) + optional
/// working_dir + optional env_file + optional sudo, and where each source
/// is written. The closure picks which variant to build.
fn parse_with_files<F>(
    fields: &mut StructFields,
    build: F,
) -> Result<PodmanComposeOperation, Spanned<ParseError>>
where
    F: FnOnce(
        String,
        Vec<SourceName>,
        SourceName,
        Option<SourceName>,
        bool,
        ComposeSpans,
    ) -> PodmanComposeOperation,
{
    let (project, project_span) = fields.required_string_spanned("project")?.take();
    check_project_name(&project, &project_span)?;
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
    let (working_dir, working_dir_span) = match fields.optional_host_path_spanned("working_dir")? {
        Some(spanned) => spanned.take(),
        // The directory that holds the first compose file.
        None => (files[0].directory(), files_spans[0].clone()),
    };
    let (env_file, env_file_span) = match fields.optional_host_path_spanned("env_file")? {
        Some(spanned) => {
            let (env_file, span) = spanned.take();
            (Some(env_file), Some(span))
        }
        None => (None, None),
    };
    let sudo = fields.optional_bool("sudo")?.unwrap_or(false);
    let spans = ComposeSpans {
        files: files_spans,
        working_dir: working_dir_span,
        env_file: env_file_span,
    };
    Ok(build(project, files, working_dir, env_file, sudo, spans))
}

/// Enforce the project-name regex on author-facing input. Refuses a
/// malicious value before it can reach [`build_down`]'s shell interpolation.
/// Kept in this crate so the parser and the `is_valid_project_name`
/// debug-assert can't drift.
fn check_project_name(value: &str, span: &Span) -> Result<(), Spanned<ParseError>> {
    if is_valid_project_name(value) {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_podman_compose_operation_is_a_plan_error_offline_whatever_it_does() {
        let pull = PodmanComposeOperation::Pull {
            project: "app".into(),
            files: vec![SourceName::Outside("/srv/app/compose.yaml".into())],
            working_dir: SourceName::Outside("/srv/app".into()),
            env_file: None,
            sudo: false,
            spans: ComposeSpans::default(),
        };
        let down = PodmanComposeOperation::Down {
            project: "app".into(),
            sudo: true,
        };
        for operation in [pull, down] {
            assert_eq!(PodmanCompose::offline(&operation), Offline::PlanError);
        }
    }

    #[test]
    fn what_an_operation_that_runs_podman_compose_prints_is_withheld_and_what_one_that_runs_podman_prints_is_not()
     {
        let files = vec![at("/srv/app/compose.yaml")];
        let working_dir = at("/srv/app");
        let up = PodmanComposeOperation::Up {
            project: "app".into(),
            files: files.clone(),
            working_dir: working_dir.clone(),
            env_file: None,
            sudo: false,
            spans: ComposeSpans::default(),
        };
        let pull = PodmanComposeOperation::Pull {
            project: "app".into(),
            files: files.clone(),
            working_dir: working_dir.clone(),
            env_file: None,
            sudo: false,
            spans: ComposeSpans::default(),
        };
        let up_and_mark = PodmanComposeOperation::UpAndMark {
            project: "app".into(),
            files,
            working_dir,
            env_file: Some(at("/srv/app/.env")),
            sudo: true,
        };
        for operation in [up, pull, up_and_mark] {
            assert_eq!(operation.printed(), Printed::Withheld, "{operation}");
        }

        let down = PodmanComposeOperation::Down {
            project: "app".into(),
            sudo: false,
        };
        let marker_uninstall = PodmanComposeOperation::MarkerUninstall {
            project: "app".into(),
            sudo: false,
        };
        for operation in [down, marker_uninstall] {
            assert_eq!(operation.printed(), Printed::Streamed, "{operation}");
        }
    }

    /// The staged place of a source is gone when its run ends, and the
    /// command a resource's up runs reads a marker on its stdin. So the
    /// command a failure names for a person holds neither.
    #[test]
    fn the_command_to_run_by_hand_names_each_source_by_its_place_in_the_project() {
        let files = [in_project("compose/app.yaml"), at("/etc/app/extra.yaml")];
        let env_file = in_project("compose/.env");

        assert_eq!(
            compose_by_hand("app", &files, Some(&env_file), true, "up -d"),
            "sudo podman-compose -p app -f compose/app.yaml -f /etc/app/extra.yaml \
             --env-file compose/.env up -d"
        );
        assert_eq!(
            compose_by_hand("app", &files[..1], None, false, "pull"),
            "podman-compose -p app -f compose/app.yaml pull"
        );
    }

    /// A compose file in a directory of the project is named from the
    /// project's root, and the worker runs in that directory. Words that
    /// said to run the command there would name a file that is not.
    #[test]
    fn what_to_do_by_hand_says_that_each_path_is_from_the_root_and_where_the_worker_ran() {
        let said = by_hand(
            "podman-compose -p app -f compose/app.yaml up -d",
            &in_project("compose"),
        );
        assert_eq!(
            said,
            "run `podman-compose -p app -f compose/app.yaml up -d` on the machine, with the \
             project's files: each path of the project is from its root, and the worker ran the \
             command in the directory `compose`"
        );

        let marked = by_hand_and_mark(
            "sudo podman-compose -p app up -d",
            &in_project(""),
            "app",
            true,
        );
        assert!(
            marked.ends_with(
                "the worker ran the command in the directory `.`: where that succeeds, the step \
                 after it failed, the install of the marker secret `lusid-compose-marker-app`, \
                 which is a `sudo podman network rm` of a marker network that is there and then \
                 a `sudo podman secret create`"
            ),
            "{marked}"
        );
    }

    /// A source outside the project, at `path`.
    fn at(path: &str) -> SourceName {
        SourceName::Outside(path.into())
    }

    /// A source of the project, at `name` in it.
    fn in_project(name: &str) -> SourceName {
        SourceName::InProject(name.into())
    }

    #[test]
    fn up_and_pull_read_a_source_of_the_project_where_this_machine_holds_the_project() {
        let files = [in_project("compose/app.yaml")];
        let working_dir = in_project("compose");
        let env_file = in_project("compose/.env");
        let root = Path::new("/stage/runs/a/project");

        let up = build_up(root, "app", &files, &working_dir, Some(&env_file), &[]);
        let pull = build_pull(root, "app", &files, &working_dir, None, since());

        let up = up.to_string();
        assert!(
            up.ends_with(
                "' podman-compose -p app -f /stage/runs/a/project/compose/app.yaml \
                 --env-file /stage/runs/a/project/compose/.env up -d"
            ),
            "got: {up}"
        );
        let pull = pull.to_string();
        assert!(
            pull.ends_with(
                "' podman-compose -p app -f /stage/runs/a/project/compose/app.yaml pull"
            ),
            "got: {pull}"
        );
    }

    /// The moment a pull of these tests started.
    fn since() -> Timestamp {
        "2026-12-08T21:03:22.5Z".parse().expect("a timestamp")
    }

    #[test]
    fn up_includes_project_and_files() {
        let cmd = build_up(
            Path::new("/project"),
            "my_app",
            &[at("/etc/compose/a.yaml"), at("/etc/compose/b.yaml")],
            &at("/etc/compose"),
            None,
            &[],
        );
        let s = cmd.to_string();
        assert!(
            s.ends_with(
                "' podman-compose -p my_app -f /etc/compose/a.yaml -f /etc/compose/b.yaml up -d"
            ),
            "got: {s}"
        );
    }

    #[test]
    fn up_passes_env_file_when_set() {
        let cmd = build_up(
            Path::new("/project"),
            "app",
            &[at("/c/compose.yaml")],
            &at("/c"),
            Some(&at("/c/.env")),
            &[],
        );
        let s = cmd.to_string();
        assert!(
            s.contains("--env-file /c/.env"),
            "env-file should appear: {s}"
        );
    }

    #[test]
    fn up_omits_env_file_when_unset() {
        let cmd = build_up(
            Path::new("/project"),
            "app",
            &[at("/c/compose.yaml")],
            &at("/c"),
            None,
            &[],
        );
        let s = cmd.to_string();
        assert!(!s.contains("--env-file"), "env-file should not appear: {s}");
    }

    #[test]
    fn up_under_sudo_prefixes_with_sudo() {
        let cmd = build_up(
            Path::new("/project"),
            "app",
            &[at("/c/compose.yaml")],
            &at("/c"),
            None,
            &[],
        )
        .sudo();
        let s = cmd.to_string();
        assert!(s.starts_with("sudo -n sh -c "), "got: {s}");
        assert!(s.contains("' podman-compose -p app "), "got: {s}");
    }

    #[test]
    fn down_filters_on_compose_project_label_and_id_format() {
        let cmd = build_down("my_app");
        let s = cmd.to_string();
        assert!(s.starts_with("sh -c "), "expected sh -c: {s}");
        assert!(
            s.contains("com.docker.compose.project=my_app"),
            "label filter missing: {s}"
        );
        assert!(s.contains("{{.ID}}"), "ID format missing: {s}");
        assert!(s.contains("{{.Name}}"), "Name format missing: {s}");
    }

    #[test]
    fn pull_uses_pull_action() {
        let cmd = build_pull(
            Path::new("/project"),
            "app",
            &[at("/c/compose.yaml")],
            &at("/c"),
            None,
            since(),
        );
        let s = cmd.to_string();
        assert!(s.starts_with("sh -c "), "got: {s}");
        assert!(
            s.ends_with("' podman-compose -p app -f /c/compose.yaml pull"),
            "got: {s}"
        );
    }

    /// What a pull's script exits with where `podman --version` prints
    /// `version`, the pull exits with `pull`, and `podman events` prints
    /// `failed` and exits with `events`. `podman` and the pull are
    /// functions of the shell.
    fn pull_and_look(version: &str, pull: u8, failed: &str, events: u8) -> Option<i32> {
        let script = format!(
            "podman() {{\n\
             if [ \"$1\" = --version ]; then printf '{version}'; return 0; fi\n\
             printf '{failed}'; return {events}\n\
             }}\n\
             pull() {{ return {pull}; }}\n\
             {}",
            pull_script(since()).replace("\"$0\" \"$@\"", "pull")
        );
        std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .status()
            .expect("run the script")
            .code()
    }

    /// What `podman --version` prints on podman 5.4.2.
    const PODMAN_5: &str = "podman version 5.4.2\\n";

    /// One line of `podman events`, as podman 5.4.2 printed it for a pull
    /// that a registry refused.
    const A_FAILED_PULL: &str =
        "2026-12-08 21:03:25 +0000 UTC image pull-error  docker.io/library/none:none denied\\n";

    /// `podman-compose` 1.3.0 exits 0 from a pull whose image could not
    /// be fetched, and podman keeps an event of the pull that failed.
    #[test]
    fn a_pull_s_script_exits_with_its_own_status_where_the_pull_exits_0_and_podman_lists_a_pull_that_failed()
     {
        assert_eq!(pull_and_look(PODMAN_5, 0, "", 0), Some(0));
        assert_eq!(
            pull_and_look(PODMAN_5, 0, A_FAILED_PULL, 0),
            Some(NOT_FETCHED)
        );
    }

    /// The statuses that say what the look found are the script's alone:
    /// a pull that exits with one is a failed pull like any other.
    #[test]
    fn a_pull_s_script_exits_with_the_status_of_a_failed_pull_and_never_with_its_own_for_one() {
        assert_eq!(pull_and_look(PODMAN_5, 7, A_FAILED_PULL, 0), Some(7));
        for own in [NOT_FETCHED, COULD_NOT_LOOK, NO_RECORD] {
            assert_eq!(pull_and_look(PODMAN_5, own as u8, "", 0), Some(1));
        }
    }

    /// A podman that keeps no events exits 125 from `podman events`, and
    /// that is neither a failed pull nor an image that was not fetched.
    #[test]
    fn a_pull_s_script_exits_with_a_status_of_its_own_where_podman_cannot_list_its_events() {
        assert_eq!(pull_and_look(PODMAN_5, 0, "", 125), Some(COULD_NOT_LOOK));
        assert_eq!(
            pull_and_look(PODMAN_5, 0, A_FAILED_PULL, 1),
            Some(COULD_NOT_LOOK)
        );
    }

    /// A podman older than 5.0.0 keeps no event of a pull that failed,
    /// so the look would find nothing whatever happened. The pull is not
    /// run there: one that exits 9 is never asked.
    #[test]
    fn a_pull_s_script_runs_no_pull_where_podman_does_not_say_it_is_5_0_0_or_later() {
        for version in [
            "podman version 4.9.4\\n",
            "podman version 4.9.4-rhel\\n",
            "podman version five\\n",
            "podman 5.4.2\\n",
            "",
        ] {
            assert_eq!(
                pull_and_look(version, 9, "", 0),
                Some(NO_RECORD),
                "{version}"
            );
        }
        for version in ["podman version 5.0.0\\n", "podman version 12.1.0-dev\\n"] {
            assert_eq!(pull_and_look(version, 9, "", 0), Some(9), "{version}");
        }
        // A `podman --version` that fails, as for a podman that is not
        // there. `podman` is a function here too, so the machine's own is
        // never asked.
        let script = format!(
            "podman() {{ return 127; }}\npull() {{ return 9; }}\n{}",
            pull_script(since()).replace("\"$0\" \"$@\"", "pull")
        );
        let status = std::process::Command::new("sh")
            .args(["-c", &script])
            .status()
            .expect("run the script");
        assert_eq!(status.code(), Some(NO_RECORD));
    }

    #[test]
    fn a_pull_s_script_asks_podman_for_the_pulls_that_failed_since_the_pull_started() {
        let script = pull_script(since());
        assert!(
            script.contains(
                "failed=$(podman events --stream=false --since 2026-12-08T21:03:22.5Z \
                 --filter event=pull-error </dev/null) || exit 114\n"
            ),
            "{script}"
        );
    }

    /// The script holds no place for a marker: `podman secret create`
    /// reads it on the stdin the script was started with.
    #[test]
    fn up_and_mark_runs_the_up_and_then_has_podman_read_the_marker_as_a_secret_from_its_stdin() {
        let cmd = build_up_and_mark(
            Path::new("/stage/project"),
            "app",
            &[in_project("compose.yaml")],
            &in_project(""),
            Some(&in_project("app.env")),
            &[],
        );
        let s = cmd.to_string();
        assert!(
            s.starts_with(
                "sh -c '\"$0\" \"$@\" </dev/null\nstatus=$?\n\
                 case $status in\n0) ;;\n113|114) exit 1 ;;\n*) exit $status ;;\nesac\n\
                 podman network exists -- lusid-compose-marker-app </dev/null\nstatus=$?\n\
                 case $status in\n\
                 0) podman network rm --force -- lusid-compose-marker-app </dev/null || exit ;;\n\
                 1) ;;\n\
                 *) exit $status ;;\nesac\n\
                 exec podman secret create --replace -- lusid-compose-marker-app -'"
            ),
            "got: {s}"
        );
        assert!(
            s.ends_with(
                " podman-compose -p app -f /stage/project/compose.yaml \
                 --env-file /stage/project/app.env up -d"
            ),
            "got: {s}"
        );
    }

    fn looked_for(files: &[&str]) -> Result<Vec<String>, ComposeServicesError> {
        let path = in_project("compose.yaml");
        let files: Vec<_> = files.iter().map(|file| (&path, file.as_bytes())).collect();
        services_looked_for(&files)
    }

    /// `podman-compose` 1.3.0 was seen to make no container for a service
    /// with a profile that is not on or with no replicas, and to exit 0.
    /// A service that extends another may hold either, in a file lusid
    /// does not read.
    #[test]
    fn the_services_looked_for_are_those_the_files_name_but_for_one_that_may_rightly_have_no_container()
     {
        let first = "services:
  web:
    image: nginx
  db:
  debug:
    image: busybox
    profiles: [debug]
  child:
    extends: {service: web}
  none:
    deploy: {replicas: 0}
  limited:
    deploy: {resources: {limits: {cpus: '1'}}}
  many:
    scale: 3
volumes:
  data:
";
        let second = "services:
  web:
    environment: {A: b}
  added:
    image: redis
  db:
    profiles: [later]
";

        assert_eq!(
            looked_for(&[first, second]).expect("both files are read"),
            ["added", "limited", "web"]
        );
        assert_eq!(
            looked_for(&["services: {}\n", "volumes: {}\n", ""]).expect("each file is read"),
            [] as [&str; 0]
        );
    }

    /// A file lusid cannot read is refused, never taken to name nothing.
    /// The error holds where, and no word of the file.
    #[test]
    fn a_compose_file_that_cannot_be_read_for_its_services_is_refused_with_no_word_of_the_file() {
        for file in [
            "services:\n  web: {image: Wq7-in-the-file\n",
            "services: Wq7-in-the-file\n",
            "- Wq7-in-the-file\n",
            "services:\n  web:\n    deploy: Wq7-in-the-file\n",
        ] {
            let error = looked_for(&[file]).expect_err(file);
            assert!(
                matches!(error, ComposeServicesError::NotRead { .. }),
                "{error:?}"
            );
            let said = error.to_string();
            assert!(said.contains("compose.yaml"), "{said}");
            assert!(!said.contains("Wq7"), "{said}");
            assert!(!format!("{error:?}").contains("Wq7"), "{error:?}");
        }

        // The later `web` wins, and it has a profile.
        let twice = "services:\n  web: {image: a}\n  web: {image: b, profiles: [x]}\n  db: {}\n";
        assert_eq!(looked_for(&[twice]).expect("a service named twice"), ["db"]);
        let error = looked_for(&["services: {}\nservices: {web: {}}\n"]).expect_err("twice");
        assert!(
            matches!(error, ComposeServicesError::NotRead { .. }),
            "{error:?}"
        );

        let error = looked_for(&["services:\n  'a b; c':\n    image: x\n"]).expect_err("a name");
        assert!(
            matches!(error, ComposeServicesError::ServiceName { .. }),
            "{error:?}"
        );
    }

    /// What an up's script exits with for the project `app` and the
    /// services `web` and `db`, where the up exits with `up` and `podman
    /// ps` prints `made`. `podman` and the up are functions of the shell.
    fn up_and_look_with(up: u8, made: &str) -> Option<i32> {
        up_and_look(up, made, 0)
    }

    /// As [`up_and_look_with`], where `podman ps` exits with `ps`.
    fn up_and_look(up: u8, made: &str, ps: u8) -> Option<i32> {
        let services = ["web".to_owned(), "db".to_owned()];
        let script = format!(
            "podman() {{ printf '{made}'; return {ps}; }}\nup() {{ return {up}; }}\n{}",
            up_script(UP_AND_LOOK, "app", &services).replace("\"$0\" \"$@\"", "up")
        );
        std::process::Command::new("sh")
            .arg("-c")
            .arg(script)
            .status()
            .expect("run the script")
            .code()
    }

    #[test]
    fn an_up_s_script_exits_with_its_own_status_where_the_up_exits_0_and_a_service_has_no_container()
     {
        assert_eq!(up_and_look_with(0, "web\\ndb\\n"), Some(0));
        assert_eq!(up_and_look_with(0, "db\\nother\\nweb\\n"), Some(0));
        assert_eq!(up_and_look_with(0, "web\\n"), Some(NO_CONTAINER));
        assert_eq!(up_and_look_with(0, ""), Some(NO_CONTAINER));
        // A name that another one holds is no container of the service.
        assert_eq!(up_and_look_with(0, "web\\ndb2\\n"), Some(NO_CONTAINER));
    }

    /// podman prints an empty line for a container that did not start
    /// ([`services_made_args`]), so its service is as one with no
    /// container, whatever else the project holds.
    #[test]
    fn an_up_s_script_exits_with_its_own_status_where_a_service_s_one_container_did_not_start() {
        assert_eq!(up_and_look_with(0, "web\\n\\n"), Some(NO_CONTAINER));
        assert_eq!(up_and_look_with(0, "\\n\\n"), Some(NO_CONTAINER));
        assert_eq!(up_and_look_with(0, "\\nweb\\n\\ndb\\n"), Some(0));
    }

    /// The status that says a service has no container is the script's
    /// alone: an up that exits with it is a failed up like any other.
    #[test]
    fn an_up_s_script_exits_with_the_status_of_a_failed_up_and_never_with_its_own_for_one() {
        assert_eq!(up_and_look_with(7, ""), Some(7));
        assert_eq!(up_and_look_with(NO_CONTAINER as u8, "web\\ndb\\n"), Some(1));
        assert_eq!(
            up_and_look_with(COULD_NOT_LOOK as u8, "web\\ndb\\n"),
            Some(1)
        );
    }

    /// A `podman` that cannot list the containers is neither a failed up
    /// nor a service with no container, and the error names it apart.
    #[test]
    fn an_up_s_script_exits_with_a_status_of_its_own_where_podman_cannot_list_the_containers() {
        assert_eq!(up_and_look(0, "", 125), Some(COULD_NOT_LOOK));
        assert_eq!(up_and_look(0, "web\\ndb\\n", 1), Some(COULD_NOT_LOOK));
    }

    #[test]
    fn an_up_s_script_asks_podman_for_the_service_of_each_container_of_the_project() {
        let script = up_script(UP_AND_LOOK, "app", &["web".to_owned()]);
        assert!(
            script.contains(
                "made=$(podman ps -a --filter label=com.docker.compose.project=app \
                 --format '{{if and (ne .State \"created\") (ne .State \"initialized\")}}\
                 {{index .Labels \"com.docker.compose.service\"}}{{end}}' </dev/null) \
                 || exit 114\n\
                 for service in web; do\n"
            ),
            "{script}"
        );
        assert!(!up_script(UP_AND_LOOK, "app", &[]).contains("podman"));
    }

    fn file(body: &[u8]) -> Vec<u8> {
        body.to_vec()
    }

    #[test]
    fn hash_changes_when_project_name_changes() {
        let files = vec![file(b"services:\n  web:\n    image: nginx\n")];
        let a = compose_config_hash("app", false, &files, None);
        let b = compose_config_hash("renamed", false, &files, None);
        assert_ne!(a, b);
    }

    #[test]
    fn hash_changes_when_file_bytes_change() {
        let a = compose_config_hash(
            "app",
            false,
            &[file(b"services: { a: { image: nginx } }")],
            None,
        );
        let b = compose_config_hash(
            "app",
            false,
            &[file(b"services: { a: { image: redis } }")],
            None,
        );
        assert_ne!(a, b);
    }

    #[test]
    fn hash_changes_when_file_order_changes() {
        let a_bytes = b"services:\n  a: { image: nginx }\n";
        let b_bytes = b"services:\n  a: { image: redis }\n";
        let a = compose_config_hash("app", false, &[file(a_bytes), file(b_bytes)], None);
        let b = compose_config_hash("app", false, &[file(b_bytes), file(a_bytes)], None);
        assert_ne!(a, b);
    }

    #[test]
    fn hash_changes_when_env_file_added() {
        let files = vec![file(b"x")];
        let without = compose_config_hash("app", false, &files, None);
        let with = compose_config_hash("app", false, &files, Some(b"X=1\n"));
        assert_ne!(without, with);
    }

    /// The second env file has the first one's length.
    #[test]
    fn hash_changes_when_env_file_contents_change() {
        let files = vec![file(b"x")];
        let a = compose_config_hash("app", false, &files, Some(b"X=1\n"));
        let b = compose_config_hash("app", false, &files, Some(b"X=2\n"));
        assert_ne!(a, b);
    }

    #[test]
    fn hash_changes_when_sudo_flag_flips() {
        let files = vec![file(b"x")];
        let rootless = compose_config_hash("app", false, &files, None);
        let rootful = compose_config_hash("app", true, &files, None);
        assert_ne!(rootless, rootful);
    }

    /// A marker on a machine was written by an earlier lusid, and a hash
    /// that came out another way would recreate every project. The digest
    /// is worked out apart from lusid, as the doc of the function has it.
    #[test]
    fn the_hash_of_a_project_is_the_one_a_marker_on_a_machine_holds() {
        assert_eq!(
            compose_config_hash(
                "app",
                false,
                &[file(b"services: {}\n")],
                Some(b"PIN=4827\n")
            ),
            "cdb4faa6777ad3ca3ae64cdd0c9b7d087802826d80646427a49d4128d672bdf7"
        );
    }

    /// What the marker uninstall of the project `app` prints and exits
    /// with, where `podman secret rm` exits with `secret_rm`, `podman
    /// network exists` with `exists` and `podman network rm` with
    /// `network_rm`. `podman` is a function of the shell here, which
    /// prints each command it is asked for.
    fn marker_uninstall_with(secret_rm: u8, exists: u8, network_rm: u8) -> (String, Option<i32>) {
        let podman = format!(
            "podman() {{ echo \"$*\"; case \"$1 $2\" in \"secret rm\") return {secret_rm} ;; \
             \"network exists\") return {exists} ;; \"network rm\") return {network_rm} ;; esac; }}\n"
        );
        let output = std::process::Command::new("sh")
            .arg("-c")
            .arg(podman + &marker_script(MARKER_UNINSTALL, "app"))
            .output()
            .expect("run the script");
        (
            String::from_utf8(output.stdout).expect("the script's output"),
            output.status.code(),
        )
    }

    const SECRET_REMOVED: &str = "secret rm --ignore -- lusid-compose-marker-app\n";
    const ASKED: &str = "network exists -- lusid-compose-marker-app\n";
    const REMOVED: &str = "network rm --force -- lusid-compose-marker-app\n";

    /// `podman network rm` takes no flag that passes over a network that
    /// is not there, so the script asks whether it is first.
    #[test]
    fn marker_uninstall_removes_the_marker_secret_and_the_marker_network_only_where_it_is_there() {
        assert_eq!(
            marker_uninstall_with(0, 0, 0),
            (format!("{SECRET_REMOVED}{ASKED}{REMOVED}"), Some(0))
        );
        assert_eq!(
            marker_uninstall_with(0, 1, 0),
            (format!("{SECRET_REMOVED}{ASKED}"), Some(0))
        );
    }

    /// A removal that fails leaves a marker there, and an exit of 125 is a
    /// podman that could not look: each is the operation's failure.
    #[test]
    fn marker_uninstall_fails_where_podman_cannot_say_or_cannot_remove() {
        assert_eq!(
            marker_uninstall_with(125, 0, 0),
            (SECRET_REMOVED.to_owned(), Some(125))
        );
        assert_eq!(
            marker_uninstall_with(0, 125, 0),
            (format!("{SECRET_REMOVED}{ASKED}"), Some(125))
        );
        assert_eq!(
            marker_uninstall_with(0, 0, 2),
            (format!("{SECRET_REMOVED}{ASKED}{REMOVED}"), Some(2))
        );
    }

    #[test]
    fn the_marker_s_names_are_stable() {
        assert_eq!(marker_secret_name("foo"), "lusid-compose-marker-foo");
        assert_eq!(marker_network_name("foo"), "lusid-compose-marker-foo");
    }

    #[test]
    fn is_valid_project_name_accepts_lower_digit_hyphen_underscore() {
        assert!(is_valid_project_name("a"));
        assert!(is_valid_project_name("a-b"));
        assert!(is_valid_project_name("a_b"));
        assert!(is_valid_project_name("a1b2"));
        assert!(is_valid_project_name("0xabc"));
    }

    #[test]
    fn is_valid_project_name_rejects_uppercase_or_leading_hyphen() {
        assert!(!is_valid_project_name(""));
        assert!(!is_valid_project_name("A"));
        assert!(!is_valid_project_name("-abc"));
        assert!(!is_valid_project_name("_abc"));
        assert!(!is_valid_project_name("a;b"));
        assert!(!is_valid_project_name("a b"));
    }

    #[test]
    fn op_serdes_omit_sudo_when_false() {
        let op = PodmanComposeOperation::Down {
            project: "app".into(),
            sudo: false,
        };
        let json = serde_json::to_string(&op).unwrap();
        assert!(!json.contains("sudo"), "sudo:false should omit: {json}");
    }

    #[test]
    fn op_serdes_include_sudo_when_true() {
        let op = PodmanComposeOperation::Down {
            project: "app".into(),
            sudo: true,
        };
        let json = serde_json::to_string(&op).unwrap();
        assert!(json.contains(r#""sudo":true"#), "got: {json}");
    }

    // -- ParseParams ------------------------------------------------------

    fn empty_span() -> rimu::Span {
        rimu::Span::new(rimu::SourceId::empty(), 0, 0)
    }

    fn sv(value: Value) -> Spanned<Value> {
        Spanned::new(value, empty_span())
    }

    fn obj(pairs: Vec<(&str, Value)>) -> Spanned<Value> {
        use indexmap::IndexMap;
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (k, v) in pairs {
            map.insert(k.to_string(), sv(v));
        }
        sv(Value::Object(map))
    }

    /// The project a test's params are parsed in.
    fn project() -> ParamsContext {
        ParamsContext::new("/project")
    }

    fn hp(p: &str) -> Value {
        Value::HostPath(std::path::PathBuf::from(p))
    }

    #[test]
    fn parse_up_with_files() {
        let op = PodmanComposeOperation::parse_params(
            obj(vec![
                ("action", Value::String("up".into())),
                ("project", Value::String("app".into())),
                ("files", Value::List(vec![sv(hp("/c/app.yaml"))])),
            ]),
            &project(),
        )
        .expect("parse");
        match op {
            PodmanComposeOperation::Up {
                project,
                files,
                working_dir,
                ..
            } => {
                assert_eq!(project, "app");
                assert_eq!(files.len(), 1);
                assert_eq!(working_dir, at("/c"));
            }
            other => panic!("expected Up, got {other:?}"),
        }
    }

    #[test]
    fn parse_down_action() {
        let op = PodmanComposeOperation::parse_params(
            obj(vec![
                ("action", Value::String("down".into())),
                ("project", Value::String("app".into())),
            ]),
            &project(),
        )
        .expect("parse");
        assert!(matches!(op, PodmanComposeOperation::Down { .. }));
    }

    #[test]
    fn parse_pull_action() {
        let op = PodmanComposeOperation::parse_params(
            obj(vec![
                ("action", Value::String("pull".into())),
                ("project", Value::String("app".into())),
                ("files", Value::List(vec![sv(hp("/c/app.yaml"))])),
            ]),
            &project(),
        )
        .expect("parse");
        assert!(matches!(op, PodmanComposeOperation::Pull { .. }));
    }

    #[test]
    fn parse_rejects_unknown_action() {
        let err = PodmanComposeOperation::parse_params(
            obj(vec![("action", Value::String("delete".into()))]),
            &project(),
        )
        .expect_err("should reject unknown action");
        assert!(matches!(
            err.inner(),
            ParseError::UnknownDiscriminator { .. }
        ));
    }

    #[test]
    fn parse_rejects_empty_files_for_up() {
        let err = PodmanComposeOperation::parse_params(
            obj(vec![
                ("action", Value::String("up".into())),
                ("project", Value::String("app".into())),
                ("files", Value::List(vec![])),
            ]),
            &project(),
        )
        .expect_err("should reject empty files");
        assert!(matches!(err.inner(), ParseError::InvalidValue { .. }));
    }

    /// Refuse a project name with shell metacharacters before it can reach
    /// `build_down`'s `format!()` interpolation.
    #[test]
    fn parse_down_rejects_shell_metacharacters_in_project() {
        let err = PodmanComposeOperation::parse_params(
            obj(vec![
                ("action", Value::String("down".into())),
                ("project", Value::String("x; rm -rf $HOME".into())),
            ]),
            &project(),
        )
        .expect_err("should reject malicious project name");
        match err.inner() {
            ParseError::InvalidValue { reason, .. } => {
                assert!(reason.contains("project name"), "got reason: {reason}");
            }
            other => panic!("expected InvalidValue, got {other:?}"),
        }
    }

    #[test]
    fn parse_up_rejects_invalid_project_name() {
        let err = PodmanComposeOperation::parse_params(
            obj(vec![
                ("action", Value::String("up".into())),
                ("project", Value::String("My_App".into())),
                ("files", Value::List(vec![sv(hp("/c/app.yaml"))])),
            ]),
            &project(),
        )
        .expect_err("should reject uppercase project");
        assert!(matches!(err.inner(), ParseError::InvalidValue { .. }));
    }

    #[test]
    fn parse_pull_rejects_invalid_project_name() {
        let err = PodmanComposeOperation::parse_params(
            obj(vec![
                ("action", Value::String("pull".into())),
                ("project", Value::String("-bad".into())),
                ("files", Value::List(vec![sv(hp("/c/app.yaml"))])),
            ]),
            &project(),
        )
        .expect_err("should reject leading-hyphen project");
        assert!(matches!(err.inner(), ParseError::InvalidValue { .. }));
    }
}
