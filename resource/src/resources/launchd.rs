use std::fmt::Display;

use async_trait::async_trait;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::CommandError;
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::launchd::{Domain, Job, LaunchdOperation, launchctl, worker_uid},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use lusid_system::{NoWindowsCase, OsKind};

use crate::probe::Ran;
use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Scope, Undo,
    UndoReach,
};

/// The params of a `launchd` item: one job, named by its label, the
/// user's or the machine's, loaded or not.
///
/// The type manages a job whose property list a `file` item wrote, as
/// `systemd` manages a unit a file wrote: a property list has many keys,
/// and a file's content is a `file` item's to hold, with its mode, its
/// owner and its undo. So an item that wants its job loaded names the
/// property list, and one that wants it not loaded names none, since a
/// job is taken out of its domain by its label.
///
/// Note(cc): a job's schedule and every other key of its property list
/// are the file's. A property list that changed is not loaded again, and
/// a job that `launchctl disable` turned off is not turned on. Trigger
/// for either: a description that needs it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LaunchdParams {
    /// The job's label.
    pub name: String,
    /// The job's property list, for a job that is to be loaded, and
    /// `None` for one that is to be not loaded.
    pub plist: Option<String>,
    /// `true` for a job of the run's user, `false` for the machine's.
    pub user: bool,
}

impl DeclaredParams for LaunchdParams {
    const MEANS: &'static str = "A launchd job of macOS: whether it is loaded. A user's job starts at sign-in, and the machine's at boot.";

    const SHAPES: &'static [Shape] = {
        const NAME: Param = Param::new(
            "name",
            Kind::String,
            "The job's label, the `Label` of its property list, as `com.example.sync`.",
        );
        const USER: Param = Param::new(
            "user",
            Kind::Boolean,
            "True for a job of the run's user, loaded into that user's login domain with no `sudo`. False where it is left out: the job is the machine's, loaded into the system domain under `sudo -A`.",
        );
        &[
            Shape::of(
                &[
                    NAME,
                    Param::new(
                        "plist",
                        Kind::TargetPath,
                        "The job's property list, which a `file` item wrote: under `~/Library/LaunchAgents` for a user's job, and under `/Library/LaunchDaemons` for the machine's. The job is loaded from it.",
                    ),
                ],
                &[
                    Param::new(
                        "loaded",
                        Kind::Boolean,
                        "True, which it is where the word is left out: the job is loaded.",
                    ),
                    USER,
                ],
            ),
            Shape::of(
                &[
                    NAME,
                    Param::new(
                        "loaded",
                        Kind::Boolean,
                        "False: the job is not loaded. Such an item holds no `plist`.",
                    ),
                ],
                &[USER],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let name = fields.required("name", parse_label)?;
        // An item with a `plist` wants its job loaded. One with neither a
        // `plist` nor a `loaded` lacks its `plist`.
        let plist = if fields.has("plist") || !fields.has("loaded") {
            let plist = fields.required_target_path("plist")?;
            fields.optional("loaded", |value| {
                parse_loaded(value, true, "an item with a `plist` wants its job loaded: one whose job is to be not loaded says `loaded: false` and holds no `plist`")
            })?;
            Some(plist)
        } else {
            fields.required("loaded", |value| {
                parse_loaded(
                    value,
                    false,
                    "a job that is to be loaded names its property list, in `plist`",
                )
            })?;
            None
        };
        let user = fields.optional_bool("user")?.unwrap_or(false);
        Ok(LaunchdParams { name, plist, user })
    }
}

fn refused(reason: &'static str, got: Value, span: rimu::Span) -> Spanned<ParseError> {
    let got = QuotedValue::new(got);
    Spanned::new(ParseError::InvalidValue { reason, got }, span)
}

/// A job's label. It is one word of a service target, as
/// `gui/501/<label>`, so a label that holds a `/` or a space would name
/// another target or none, and one that starts with `-` would be read as
/// an option of `launchctl`.
fn parse_label(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span().clone();
    let label = lusid_params::parse_string(value)?;
    let reason = if label.is_empty() {
        "a job's label is one or more characters, as `com.example.sync`"
    } else if label.contains('/') {
        "a job's label holds no `/`: it is the `Label` of the job's property list, and never the list's path"
    } else if label.contains(|c: char| c.is_whitespace() || c.is_control()) {
        "a job's label holds no space and no control character"
    } else if label.starts_with('-') {
        "a job's label does not start with `-`, which `launchctl` would read as an option"
    } else {
        return Ok(label);
    };
    Err(refused(reason, Value::String(label), span))
}

/// The `loaded` of an item, which must be `wanted`.
fn parse_loaded(
    value: Spanned<Value>,
    wanted: bool,
    reason: &'static str,
) -> Result<(), Spanned<ParseError>> {
    let span = value.span().clone();
    let loaded = lusid_params::parse_bool(value)?;
    match loaded == wanted {
        true => Ok(()),
        false => Err(refused(reason, Value::Boolean(loaded), span)),
    }
}

impl Display for LaunchdParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let LaunchdParams { name, plist, user } = self;
        write!(f, "Launchd(name = {name}")?;
        match plist {
            Some(plist) => write!(f, ", plist = {plist}")?,
            None => write!(f, ", loaded = false")?,
        }
        if *user {
            write!(f, ", user")?;
        }
        write!(f, ")")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaunchdResource {
    /// The job is loaded, from the property list at `plist`.
    Loaded { job: Job, plist: String },

    /// The job is not loaded: an item's `loaded: false`, and the undo of
    /// a job lusid loaded.
    NotLoaded { job: Job },
}

impl LaunchdResource {
    /// The job the atom holds, whatever it wants of it.
    pub fn job(&self) -> &Job {
        let (LaunchdResource::Loaded { job, .. } | LaunchdResource::NotLoaded { job }) = self;
        job
    }
}

impl Display for LaunchdResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchdResource::Loaded { job, plist } => {
                write!(f, "Launchd({job}, plist = {plist})")
            }
            LaunchdResource::NotLoaded { job } => write!(f, "Launchd::NotLoaded({job})"),
        }
    }
}

/// What a probe found of a job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaunchdState {
    /// The job is loaded into its domain. `running` is whether it runs
    /// now, and `None` where what `launchctl` printed did not say.
    Loaded { running: Option<bool> },

    /// The domain is there, and the job is not loaded into it.
    NotLoaded,

    /// The user's login domain is not there, so no job is loaded into
    /// it: the user has no desktop session.
    NoDomain,
}

impl LaunchdState {
    /// Whether nothing is there: the job is not loaded.
    fn nothing_there(&self) -> bool {
        matches!(self, LaunchdState::NotLoaded | LaunchdState::NoDomain)
    }
}

impl Display for LaunchdState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchdState::Loaded {
                running: Some(true),
            } => write!(f, "Launchd::Loaded(running)"),
            LaunchdState::Loaded {
                running: Some(false),
            } => write!(f, "Launchd::Loaded(not running)"),
            LaunchdState::Loaded { running: None } => write!(f, "Launchd::Loaded"),
            LaunchdState::NotLoaded => write!(f, "Launchd::NotLoaded"),
            LaunchdState::NoDomain => write!(f, "Launchd::NoDomain"),
        }
    }
}

#[derive(Error, Debug)]
pub enum LaunchdStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error(transparent)]
    NoWindowsCase(#[from] NoWindowsCase),

    #[error(transparent)]
    Reading(#[from] ReadingError),

    /// A user's job is wanted loaded, and the user's login domain is not
    /// there to load it into.
    #[error(
        "the job `{name}` cannot be loaded: `{domain}`, the login domain of the run's user, is not there. macOS makes it when the user signs in at the desktop, and this user has no desktop session, as over SSH. Sign in at the desktop, then run again"
    )]
    NoLoginDomain { name: String, domain: String },
}

/// Why what `launchctl print` came to is no reading of a job.
#[derive(Error, Debug, PartialEq, Eq)]
pub enum ReadingError {
    /// `launchctl print` failed, and not by saying that the job is not
    /// loaded or that the domain is not there. It is never read as a job
    /// that is not loaded.
    #[error(
        "`launchctl print` failed, and not for a job that is not loaded or a domain that is not there: {said}"
    )]
    Failed { said: String },
}

/// What `ran` printed where it failed: its stderr, or its stdout where
/// the stderr is empty.
fn said(ran: &Ran) -> String {
    let stderr = String::from_utf8_lossy(&ran.stderr);
    match stderr.trim() {
        "" => String::from_utf8_lossy(&ran.stdout).trim().to_owned(),
        stderr => stderr.to_owned(),
    }
}

/// Whether a `launchctl` that failed printed `words`, on either stream.
fn printed(ran: &Ran, words: &str) -> bool {
    [&ran.stderr, &ran.stdout]
        .iter()
        .any(|stream| String::from_utf8_lossy(stream).contains(words))
}

/// What `launchctl print <service-target>` answered for a job.
///
/// The manual says of this output: "This output is NOT API in any sense
/// at all" (launchctl(1), `print`). So the probe reads as little of it
/// as tells the states apart. That the job is loaded is read from the
/// exit alone, and the one line read of the output, `state = `, feeds
/// what a run shows and never a change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceAnswer {
    /// It exited 0: the job is loaded.
    Loaded { running: Option<bool> },

    /// `Could not find service "<label>" in domain for <domain>`.
    NoService,

    /// It failed, and said this.
    Failed { said: String },
}

impl ServiceAnswer {
    /// The answer of a `launchctl print <service-target>` that ran as
    /// `ran` says. The domain's name in the message is not read:
    /// a recorded reading names a login domain as `login: 100009`, by
    /// its audit session and not by the target's own words.
    pub fn read(ran: &Ran) -> Self {
        if ran.ok {
            let stdout = String::from_utf8_lossy(&ran.stdout);
            let state = stdout
                .lines()
                .find_map(|line| line.trim().strip_prefix("state = "));
            return ServiceAnswer::Loaded {
                running: state.map(|state| state == "running"),
            };
        }
        match printed(ran, "Could not find service") {
            true => ServiceAnswer::NoService,
            false => ServiceAnswer::Failed { said: said(ran) },
        }
    }
}

/// What `launchctl print <domain-target>` answered for a domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DomainAnswer {
    /// The print exited 0.
    There,

    /// The print said the domain could not be found.
    NotThere,
}

impl DomainAnswer {
    /// The answer of a `launchctl print <domain-target>` that ran as
    /// `ran` says: there where it exited 0, and not there where it said
    /// `Could not find domain for`. Any other failure is the probe's.
    pub fn read(ran: &Ran) -> Result<Self, ReadingError> {
        if ran.ok {
            Ok(DomainAnswer::There)
        } else if printed(ran, "Could not find domain for") {
            Ok(DomainAnswer::NotThere)
        } else {
            Err(ReadingError::Failed { said: said(ran) })
        }
    }
}

/// The state of a job, from what its service target and its domain
/// answered. A job that is not loaded is told from one whose domain is
/// not there by the domain's own answer, and never by the words a print
/// of the service failed with.
pub fn found(service: ServiceAnswer, domain: DomainAnswer) -> Result<LaunchdState, ReadingError> {
    match (service, domain) {
        (ServiceAnswer::Loaded { running }, _) => Ok(LaunchdState::Loaded { running }),
        (_, DomainAnswer::NotThere) => Ok(LaunchdState::NoDomain),
        (ServiceAnswer::NoService, DomainAnswer::There) => Ok(LaunchdState::NotLoaded),
        (ServiceAnswer::Failed { said }, DomainAnswer::There) => Err(ReadingError::Failed { said }),
    }
}

/// What the probe answers for `resource` whose job was found as `state`,
/// where the worker runs as the user `uid`.
///
/// A user's job that is wanted loaded, where the user's login domain is
/// not there, is an error by name: a `launchctl bootstrap` into that
/// domain would fail, so the run says why before any change. A job
/// wanted not loaded is as wanted there, since nothing is loaded into a
/// domain that is not there.
pub fn answer(
    resource: &LaunchdResource,
    state: LaunchdState,
    uid: u32,
) -> Result<LaunchdState, LaunchdStateError> {
    match (resource, &state) {
        (LaunchdResource::Loaded { job, .. }, LaunchdState::NoDomain) => {
            Err(LaunchdStateError::NoLoginDomain {
                name: job.name.clone(),
                domain: job.domain(uid).to_string(),
            })
        }
        _ => Ok(state),
    }
}

/// What makes a job as its atom wants it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum LaunchdChange {
    /// Load the job from its property list.
    Load { job: Job, plist: String },

    /// Take the job out of its domain.
    Unload { job: Job },
}

impl Display for LaunchdChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchdChange::Load { job, plist } => {
                write!(f, "Launchd::Load({job}, plist = {plist})")
            }
            LaunchdChange::Unload { job } => write!(f, "Launchd::Unload({job})"),
        }
    }
}

impl ResourceChangeTrait for LaunchdChange {
    fn kind(&self) -> ChangeKind {
        match self {
            LaunchdChange::Load { .. } => ChangeKind::Added,
            LaunchdChange::Unload { .. } => ChangeKind::Removed,
        }
    }
}

/// One start of `launchctl print` over `target`, as the worker's user:
/// "Anyone may read or query the system domain" (launchctl(1)), so the
/// machine's job is read with no `sudo` too.
async fn print(target: &str) -> Result<Ran, CommandError> {
    Ok(launchctl("print", [target]).outcome().await?.into())
}

/// The `launchd` resource type: one job of macOS's launchd.
#[derive(Debug, Clone)]
pub struct Launchd;

#[async_trait]
impl ResourceType for Launchd {
    const ID: &'static str = "launchd";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Macos];

    type Params = LaunchdParams;
    type Resource = LaunchdResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let LaunchdParams { name, plist, user } = params;
        let job = Job { name, user };
        let atom = match plist {
            Some(plist) => LaunchdResource::Loaded { job, plist },
            None => LaunchdResource::NotLoaded { job },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), atom)]
    }

    /// `launchctl` asks the launchd of a booted Mac.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// A job is loaded from what the machine holds.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        First::thing(
            Self::change(resource, state).is_none(),
            state.nothing_there(),
        )
    }

    /// A job lusid loaded is taken out of its domain, by the atom that
    /// wants it not loaded. The key's scope says whose the job is, and
    /// its name is the label. A job lusid found loaded is never asked
    /// for, and stays loaded.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if made.key.aspect().is_some() || !made.first.made() {
            return Undo::Wait;
        }
        Undo::Remove(LaunchdResource::NotLoaded {
            job: Job {
                name: made.key.name().to_owned(),
                user: made.key.scope() == Scope::User,
            },
        })
    }

    /// A job that is taken out of its domain stops, and may write as it
    /// goes.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The label, in the user's scope for a user's job and in the
    /// machine's for the machine's: one label in the two domains is two
    /// jobs, and so two keys.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let Job { name, user } = resource.job();
        AtomKey::new(Self::ID, name).in_scope(Scope::of_user(*user))
    }

    type State = LaunchdState;
    type StateError = LaunchdStateError;

    /// The probe starts `launchctl`, which every Mac holds. Where it is
    /// not there the atom cannot be probed yet, as any program's. A
    /// login domain that is not there is no such case: nothing a plan
    /// applies makes it.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, LaunchdStateError::Command(error) if error.program_not_found())
    }

    /// Ask `launchctl print` of the job's service target, and where
    /// that fails for a user's job, of the user's login domain, which
    /// tells a job that is not loaded from a domain that is not there.
    /// The system domain is always there, so it is not asked.
    ///
    /// Note(cc): no test of the suite holds that the probe leaves the
    /// machine as it was, since the suite runs on no Mac's launchd. The
    /// one check is the macos example (`examples/macos`), whose second
    /// apply on a Mac reads its job again and finds it as the first left
    /// it. Trigger: a suite with a launchd of its own.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let job = resource.job();
        let uid = worker_uid()?;
        let service = ServiceAnswer::read(&print(&job.service_target(uid)).await?);
        let domain = match (&service, job.domain(uid)) {
            (ServiceAnswer::Loaded { .. }, _) | (_, Domain::System) => DomainAnswer::There,
            (_, domain @ Domain::Gui(_)) => DomainAnswer::read(&print(&domain.to_string()).await?)?,
        };
        answer(resource, found(service, domain)?, uid)
    }

    type Change = LaunchdChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state.nothing_there()) {
            (LaunchdResource::Loaded { job, plist }, true) => Some(LaunchdChange::Load {
                job: job.clone(),
                plist: plist.clone(),
            }),
            (LaunchdResource::NotLoaded { job }, false) => {
                Some(LaunchdChange::Unload { job: job.clone() })
            }
            (LaunchdResource::Loaded { .. }, false) | (LaunchdResource::NotLoaded { .. }, true) => {
                None
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let operation = match change {
            LaunchdChange::Load { job, plist } => LaunchdOperation::Bootstrap { job, plist },
            LaunchdChange::Unload { job } => LaunchdOperation::Bootout { job },
        };
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Launchd(operation),
        )]
    }
}

/// Readings of `launchctl print`, for the tests.
///
/// Those named `MAC_` were taken on a Mac, macOS 26.6.2 on arm64, as a
/// user signed in at the desktop and reached over SSH. A print that
/// failed wrote its words on stderr, and exited 113 for a job that is not
/// loaded and 112 for a domain that is not there:
///
/// - `MAC_LOADED_AND_NOT_RUNNING`: a user's job that ran `/usr/bin/true`
///   once as it was loaded, whole but for the user's name, written `me`.
///   Its coalitions hold a `state` of their own, after the job's.
/// - `MAC_LOADED_AND_RUNNING`: the first lines of
///   `launchctl print system/com.apple.cfprefsd.xpc.daemon`.
/// - `MAC_NOT_LOADED_OF_A_USER` and `MAC_NOT_LOADED_OF_THE_SYSTEM`: a
///   label no job has, in `gui/501` and in `system`.
/// - `MAC_NO_DOMAIN`: `launchctl print gui/99999`, the login domain of a
///   uid no account has.
///
/// The rest were taken from no Mac. Each is copied from a page that
/// records one, or written from another tool's reading of the same
/// output, and the line ends are added:
///
/// - `NOT_LOADED`: what `launchctl print system/org.nixos.darwin-store`
///   printed on macOS Sonoma 14.6.1, whole, as
///   `https://discourse.nixos.org/t/macos-upgrade-breakage/50691`
///   records it. The page does not say which stream held it.
/// - `NOT_LOADED_IN_A_LOGIN_DOMAIN` and `NOT_LOADED_IN_A_USER_DOMAIN`:
///   what `sudo launchctl kill 15` printed for `gui/501/` and `user/501/`, in
///   a comment on
///   `https://gist.github.com/masklinn/a532dfe55bdeab3d60ab8e46ccc38a68`.
///   That is another verb's message for the same service target. What
///   `print` says for a login domain is `MAC_NOT_LOADED_OF_A_USER`.
/// - `LOADED_AND_RUNNING` and `LOADED_AND_NOT_RUNNING`: written by form.
///   The lines `state = running` and `pid = 4242` are those OpenClaw's
///   `src/daemon/launchd.test.ts` parses, `state = not running` is the
///   line stackless-daemon 0.1.6 (`src/launchd.rs`) names, and
///   service-manager 0.9.0 (`src/launchd.rs`) reads a line that holds
///   `state` for `running` and `not running`, and `runs = 1` and `last exit code =
///   78: EX_CONFIG` are from a transcript on macOS 26.6
///   (`https://hackernoon.com/debugging-macos-launchagent-failures-with-launchctl-and-exit-code-78`).
///   The first line, the braces and the other lines are as the two
///   `MAC_` readings of a loaded job have them.
/// - `NO_DOMAIN`: the words `Could not find domain for` are the title of
///   a Jamf forum thread, as a search gave it, about the legacy `load`
///   and `unload` over SSH. The thread did not open, so no agent read
///   it. What `print gui/<uid>` prints where the domain is not there,
///   and the rest of the line, are in `MAC_NO_DOMAIN`.
#[cfg(test)]
mod readings {
    pub const MAC_LOADED_AND_NOT_RUNNING: &str = "gui/501/lusid.example.agent = {\n\tactive count = 0\n\tpath = /Users/me/lusid-example/lusid.example.agent.plist\n\ttype = LaunchAgent\n\tstate = not running\n\n\tprogram = /usr/bin/true\n\targuments = {\n\t\t/usr/bin/true\n\t}\n\n\tinherited environment = {\n\t\tSSH_AUTH_SOCK => /var/run/com.apple.launchd.HveQvXj0zd/Listeners\n\t}\n\n\tdefault environment = {\n\t\tPATH => /usr/bin:/bin:/usr/sbin:/sbin\n\t}\n\n\tenvironment = {\n\t\tOSLogRateLimit => 64\n\t\tXPC_SERVICE_NAME => lusid.example.agent\n\t}\n\n\tdomain = gui/501 [100003]\n\tasid = 100003\n\tminimum runtime = 10\n\texit timeout = 5\n\truns = 1\n\tlast exit code = 0\n\n\tresource coalition = {\n\t\tID = 301062\n\t\ttype = resource\n\t\tstate = active\n\t\tactive count = 1\n\t\tname = lusid.example.agent\n\t}\n\n\tjetsam coalition = {\n\t\tID = 301063\n\t\ttype = jetsam\n\t\tstate = active\n\t\tactive count = 1\n\t\tname = lusid.example.agent\n\t}\n\n\tspawn type = daemon (3)\n\tjetsam priority = 40\n\tjetsam memory limit (active) = (unlimited)\n\tjetsam memory limit (inactive) = (unlimited)\n\tjetsamproperties category = daemon\n\tjetsam thread limit = 32\n\tcpumon = default\n\n\tproperties = runatload | inferred program\n}\n";

    pub const MAC_LOADED_AND_RUNNING: &str = "system/com.apple.cfprefsd.xpc.daemon = {\n\tactive count = 2\n\tpath = /System/Library/LaunchDaemons/com.apple.cfprefsd.xpc.daemon.plist\n\ttype = LaunchDaemon\n\tstate = running\n\n\tprogram = /usr/sbin/cfprefsd\n\targuments = {\n\t\t/usr/sbin/cfprefsd\n\t\tdaemon\n\t}\n";

    pub const MAC_NOT_LOADED_OF_A_USER: &str =
        "Bad request.\nCould not find service \"lusid.example.nope\" in domain for user gui: 501\n";

    pub const MAC_NOT_LOADED_OF_THE_SYSTEM: &str =
        "Bad request.\nCould not find service \"lusid.example.daemon\" in domain for system\n";

    pub const MAC_NO_DOMAIN: &str = "Bad request.\nCould not find domain for user gui: 99999\n";

    pub const NOT_LOADED: &str =
        "Bad request.\nCould not find service \"org.nixos.darwin-store\" in domain for system\n";

    pub const NOT_LOADED_IN_A_LOGIN_DOMAIN: &str =
        "Could not find service \"com.teamviewer.service\" in domain for login: 100009\n";

    pub const NOT_LOADED_IN_A_USER_DOMAIN: &str =
        "Could not find service \"com.teamviewer.service\" in domain for uid: 501\n";

    pub const LOADED_AND_RUNNING: &str = "gui/501/com.example.sync = {\n\tactive count = 1\n\tpath = /Users/me/Library/LaunchAgents/com.example.sync.plist\n\ttype = LaunchAgent\n\tstate = running\n\n\tprogram = /usr/local/bin/sync\n\tpid = 4242\n\truns = 1\n}\n";

    pub const LOADED_AND_NOT_RUNNING: &str = "gui/501/com.example.sync = {\n\tactive count = 0\n\tpath = /Users/me/Library/LaunchAgents/com.example.sync.plist\n\ttype = LaunchAgent\n\tstate = not running\n\n\tprogram = /usr/local/bin/sync\n\truns = 1\n\tlast exit code = 78: EX_CONFIG\n}\n";

    pub const NO_DOMAIN: &str = "Could not find domain for user gui: 501\n";
}

#[cfg(test)]
fn test_job(name: &str, user: bool) -> Job {
    Job {
        name: name.to_owned(),
        user,
    }
}

#[cfg(test)]
const PLIST: &str = "/Users/me/Library/LaunchAgents/com.example.sync.plist";

#[cfg(test)]
fn wants_loaded(user: bool) -> LaunchdResource {
    LaunchdResource::Loaded {
        job: test_job("com.example.sync", user),
        plist: PLIST.to_owned(),
    }
}

#[cfg(test)]
fn wants_not_loaded(user: bool) -> LaunchdResource {
    LaunchdResource::NotLoaded {
        job: test_job("com.example.sync", user),
    }
}

#[cfg(test)]
mod reading_tests {
    use super::*;

    fn ok(stdout: &str) -> Ran {
        Ran {
            ok: true,
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    fn failed(stderr: &str) -> Ran {
        Ran {
            ok: false,
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    /// The state of a user's job whose service target answered `service`
    /// and whose domain answered `domain`.
    fn read(service: &Ran, domain: &Ran) -> Result<LaunchdState, ReadingError> {
        found(ServiceAnswer::read(service), DomainAnswer::read(domain)?)
    }

    /// Each recorded reading parses to its state: a job that is not
    /// loaded, one loaded and running, one loaded and not running, and a
    /// job whose domain is not there.
    #[test]
    fn the_recorded_reading_of_each_state_of_a_job_parses_to_that_state() {
        use readings::*;
        let domain = ok("gui/501 = {\n}\n");
        for not_loaded in [
            NOT_LOADED,
            NOT_LOADED_IN_A_LOGIN_DOMAIN,
            NOT_LOADED_IN_A_USER_DOMAIN,
        ] {
            assert_eq!(
                ServiceAnswer::read(&failed(not_loaded)),
                ServiceAnswer::NoService,
                "{not_loaded}"
            );
            assert_eq!(
                read(&failed(not_loaded), &domain),
                Ok(LaunchdState::NotLoaded),
                "{not_loaded}"
            );
        }
        // The words are read from the stdout too, as the page that
        // records them does not say which stream held them.
        let on_stdout = Ran {
            ok: false,
            stdout: NOT_LOADED.as_bytes().to_vec(),
            stderr: Vec::new(),
        };
        assert_eq!(read(&on_stdout, &domain), Ok(LaunchdState::NotLoaded));

        assert_eq!(
            read(&ok(LOADED_AND_RUNNING), &domain),
            Ok(LaunchdState::Loaded {
                running: Some(true)
            })
        );
        assert_eq!(
            read(&ok(LOADED_AND_NOT_RUNNING), &domain),
            Ok(LaunchdState::Loaded {
                running: Some(false)
            })
        );

        assert_eq!(
            DomainAnswer::read(&failed(NO_DOMAIN)),
            Ok(DomainAnswer::NotThere)
        );
        assert_eq!(
            read(&failed(NOT_LOADED_IN_A_LOGIN_DOMAIN), &failed(NO_DOMAIN)),
            Ok(LaunchdState::NoDomain)
        );
        // Whatever a print of the service failed with, a domain that is
        // not there is what the job's state is.
        assert_eq!(
            read(&failed("Bad request.\n"), &failed(NO_DOMAIN)),
            Ok(LaunchdState::NoDomain)
        );
    }

    /// Each reading taken on a Mac parses to its state, a job's own
    /// `state` read ahead of its coalitions'.
    #[test]
    fn each_reading_a_mac_printed_parses_to_its_state() {
        use readings::*;
        let domain = ok("gui/501 = {\n\ttype = login\n");
        assert_eq!(
            read(&ok(MAC_LOADED_AND_NOT_RUNNING), &domain),
            Ok(LaunchdState::Loaded {
                running: Some(false)
            })
        );
        assert_eq!(
            ServiceAnswer::read(&ok(MAC_LOADED_AND_RUNNING)),
            ServiceAnswer::Loaded {
                running: Some(true)
            }
        );
        for not_loaded in [MAC_NOT_LOADED_OF_A_USER, MAC_NOT_LOADED_OF_THE_SYSTEM] {
            assert_eq!(
                read(&failed(not_loaded), &domain),
                Ok(LaunchdState::NotLoaded),
                "{not_loaded}"
            );
        }
        assert_eq!(
            DomainAnswer::read(&failed(MAC_NO_DOMAIN)),
            Ok(DomainAnswer::NotThere)
        );
        assert_eq!(
            read(&failed(MAC_NOT_LOADED_OF_A_USER), &failed(MAC_NO_DOMAIN)),
            Ok(LaunchdState::NoDomain)
        );
    }

    /// That a job is loaded is read from the exit alone: the output is
    /// no API, so a print that says nothing of the job's state, or says
    /// it in a word this type does not know, is still a loaded job.
    #[test]
    fn a_print_that_exits_zero_is_a_loaded_job_whatever_it_prints() {
        for (stdout, running) in [
            ("", None),
            (
                "gui/501/com.example.sync = {\n\ttype = LaunchAgent\n}\n",
                None,
            ),
            ("\tstate = waiting\n", Some(false)),
            ("\tstate = running\n\tstate = not running\n", Some(true)),
        ] {
            assert_eq!(
                ServiceAnswer::read(&ok(stdout)),
                ServiceAnswer::Loaded { running },
                "{stdout:?}"
            );
        }
    }

    /// A print that failed with other words is the probe's failure, with
    /// what it said, and never a job that is not loaded.
    #[test]
    fn a_print_that_failed_with_other_words_fails_the_probe_and_is_never_a_job_not_loaded() {
        let domain = ok("gui/501 = {\n}\n");
        for stderr in [
            "",
            "Unrecognized target specifier.\n",
            "Could not find domain\n",
        ] {
            assert_eq!(
                read(&failed(stderr), &domain),
                Err(ReadingError::Failed {
                    said: stderr.trim().to_owned()
                }),
                "{stderr:?}"
            );
            assert_eq!(
                DomainAnswer::read(&failed(stderr)),
                Err(ReadingError::Failed {
                    said: stderr.trim().to_owned()
                }),
                "{stderr:?}"
            );
        }
        // A failure that says why on its stdout alone is told with those
        // words.
        let on_stdout = Ran {
            ok: false,
            stdout: b"Usage: launchctl print\n".to_vec(),
            stderr: Vec::new(),
        };
        assert_eq!(
            DomainAnswer::read(&on_stdout),
            Err(ReadingError::Failed {
                said: "Usage: launchctl print".into()
            })
        );
    }

    /// Where the user's login domain is not there, a job wanted loaded
    /// is an error that names the job and the domain, and a job wanted
    /// not loaded is as wanted.
    #[test]
    fn a_user_s_job_wanted_loaded_where_the_login_domain_is_not_there_is_an_error_by_name() {
        match answer(&wants_loaded(true), LaunchdState::NoDomain, 501) {
            Err(LaunchdStateError::NoLoginDomain { name, domain }) => {
                assert_eq!(name, "com.example.sync");
                assert_eq!(domain, "gui/501");
            }
            other => panic!("expected NoLoginDomain, got {other:?}"),
        }
        let error = answer(&wants_loaded(true), LaunchdState::NoDomain, 501)
            .expect_err("no domain to load into");
        let message = error.to_string();
        assert!(message.contains("`gui/501`"), "{message}");
        assert!(message.contains("no desktop session"), "{message}");
        // It is a failed probe, and never one that waits on the plan.
        assert!(!Launchd::cannot_probe_yet(&error));

        let gone = answer(&wants_not_loaded(true), LaunchdState::NoDomain, 501)
            .expect("nothing is loaded there");
        assert_eq!(gone, LaunchdState::NoDomain);
        assert!(Launchd::change(&wants_not_loaded(true), &gone).is_none());

        // Every other state is the probe's answer as it is.
        for state in [
            LaunchdState::NotLoaded,
            LaunchdState::Loaded { running: None },
        ] {
            let answered = answer(&wants_loaded(true), state.clone(), 501).expect("an answer");
            assert_eq!(answered, state);
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    fn params(name: &str, plist: Option<&str>, user: bool) -> LaunchdParams {
        LaunchdParams {
            name: name.to_owned(),
            plist: plist.map(str::to_owned),
            user,
        }
    }

    /// The key is the label in the job's domain: a user's job and the
    /// machine's are two keys, and so one label in the two domains is
    /// two keys. What the item wants of the job is no part of it.
    #[test]
    fn a_launchd_atom_s_key_is_its_label_in_its_domain_and_one_label_in_the_two_domains_is_two_keys()
     {
        let keys = |name, plist, user| written_keys::<Launchd>(params(name, plist, user));
        let user = keys("com.example.sync", Some(PLIST), true);
        assert_eq!(user, ["launchd@user:com.example.sync"]);
        let machine = keys(
            "com.example.sync",
            Some("/Library/LaunchDaemons/com.example.sync.plist"),
            false,
        );
        assert_eq!(machine, ["launchd:com.example.sync"]);
        assert_ne!(user, machine);

        // What the item wants, and where its property list lies, are no
        // part of the key.
        assert_eq!(keys("com.example.sync", None, true), user);
        assert_eq!(keys("com.example.sync", None, false), machine);
        assert_eq!(
            keys("com.example.sync", Some("/tmp/other.plist"), true),
            user
        );
    }

    #[test]
    fn two_launchd_atoms_of_one_key_agree_where_they_want_one_thing_of_one_property_list() {
        let item = |plist| ResourceParams::Launchd(params("com.example.sync", plist, true));
        let key = "launchd@user:com.example.sync";
        assert_eq!(
            agreement(item(Some(PLIST)), item(Some(PLIST))),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(item(Some(PLIST)), item(Some("/tmp/other.plist"))),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(item(Some(PLIST)), item(None)),
            [format!("{key} differs")]
        );
        assert_eq!(agreement(item(None), item(None)), [format!("{key} agrees")]);
    }
}

#[cfg(test)]
mod word_tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn text(value: &str) -> Value {
        Value::String(value.into())
    }

    fn parsed(fields: &[(&str, Value)]) -> Result<LaunchdParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        LaunchdParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .map_err(Spanned::into_inner)
    }

    /// An item of `more` beside a name.
    fn item(more: &[(&str, Value)]) -> Result<LaunchdParams, ParseError> {
        let mut fields = vec![("name", text("com.example.sync"))];
        fields.extend(more.iter().cloned());
        parsed(&fields)
    }

    fn said(more: &[(&str, Value)]) -> String {
        item(more).expect("the item parses").to_string()
    }

    /// The field an item is refused at, and the refusal's words.
    fn refused_at(fields: &[(&str, Value)]) -> (String, String) {
        match parsed(fields).expect_err("the item is refused") {
            ParseError::Field { key, error } => (key, error.into_inner().to_string()),
            ParseError::MissingField { key } => (key, "missing".into()),
            other => panic!("{other}"),
        }
    }

    /// A job is the machine's and loaded where the item says neither,
    /// as a unit of `systemd` is the system's.
    #[test]
    fn a_launchd_item_names_its_job_and_its_property_list_and_is_the_machine_s_unless_it_says_user()
    {
        let plist = ("plist", text(PLIST));
        assert_eq!(
            said(std::slice::from_ref(&plist)),
            format!("Launchd(name = com.example.sync, plist = {PLIST})")
        );
        assert_eq!(
            said(&[plist.clone(), ("loaded", Value::Boolean(true))]),
            format!("Launchd(name = com.example.sync, plist = {PLIST})")
        );
        assert_eq!(
            said(&[plist.clone(), ("user", Value::Boolean(true))]),
            format!("Launchd(name = com.example.sync, plist = {PLIST}, user)")
        );
        assert_eq!(
            said(&[plist, ("user", Value::Boolean(false))]),
            format!("Launchd(name = com.example.sync, plist = {PLIST})")
        );
    }

    /// An item that wants its job not loaded says so and names no
    /// property list, and one that wants it loaded names one.
    #[test]
    fn a_launchd_item_that_wants_its_job_not_loaded_holds_no_plist_and_one_that_wants_it_loaded_holds_one()
     {
        let name = ("name", text("com.example.sync"));
        let plist = ("plist", text(PLIST));
        assert_eq!(
            said(&[("loaded", Value::Boolean(false))]),
            "Launchd(name = com.example.sync, loaded = false)"
        );
        assert_eq!(
            said(&[
                ("loaded", Value::Boolean(false)),
                ("user", Value::Boolean(true))
            ]),
            "Launchd(name = com.example.sync, loaded = false, user)"
        );

        let (field, why) = refused_at(&[name.clone(), plist, ("loaded", Value::Boolean(false))]);
        assert_eq!(field, "loaded");
        assert!(why.contains("holds no `plist`"), "{why}");

        let (field, why) = refused_at(&[name.clone(), ("loaded", Value::Boolean(true))]);
        assert_eq!(field, "loaded");
        assert!(why.contains("names its property list"), "{why}");

        assert_eq!(
            refused_at(std::slice::from_ref(&name)),
            ("plist".to_owned(), "missing".to_owned())
        );
        // A property list is a path on the machine, from its root.
        let (field, _) = refused_at(&[name, ("plist", text("Library/LaunchAgents/x.plist"))]);
        assert_eq!(field, "plist");
    }

    /// A label is one word of a service target.
    #[test]
    fn a_launchd_item_s_label_is_one_word_and_never_a_path_or_an_option() {
        for name in ["com.example.sync", "homebrew.mxcl.postgresql@16", "sync_1"] {
            let fields = [("name", text(name)), ("plist", text(PLIST))];
            assert_eq!(parsed(&fields).expect("a label").name, name);
        }
        for (name, word) in [
            ("", "one or more characters"),
            ("gui/501/com.example.sync", "holds no `/`"),
            (PLIST, "holds no `/`"),
            ("com.example sync", "no space"),
            ("com.example\nsync", "no space"),
            ("-k", "start with `-`"),
        ] {
            let (field, why) = refused_at(&[("name", text(name)), ("plist", text(PLIST))]);
            assert_eq!(field, "name", "{name:?}");
            assert!(why.contains(word), "{name:?}: {why}");
        }
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    fn operations(change: LaunchdChange) -> Vec<String> {
        crate::key::leaves(Launchd::operations(change))
            .iter()
            .map(Operation::to_string)
            .collect()
    }

    /// The change for each pair of wanted and found: a job wanted loaded
    /// is loaded where it is not, a job wanted not loaded is taken out
    /// where it is loaded, and a job as wanted has no change, so a
    /// second apply changes nothing. Whether a loaded job runs is no
    /// part of it.
    #[test]
    fn a_launchd_atom_s_change_is_a_load_an_unload_or_none_for_each_pair_of_wanted_and_found() {
        use LaunchdState::{Loaded, NoDomain, NotLoaded};
        let loaded = [
            Loaded {
                running: Some(true),
            },
            Loaded {
                running: Some(false),
            },
            Loaded { running: None },
        ];

        let wanted = wants_loaded(true);
        for state in &loaded {
            assert!(Launchd::change(&wanted, state).is_none(), "{state}");
        }
        let load = Launchd::change(&wanted, &NotLoaded).expect("a job not loaded is loaded");
        assert_eq!(load.kind(), ChangeKind::Added);
        assert_eq!(
            load.to_string(),
            format!("Launchd::Load(com.example.sync, user, plist = {PLIST})")
        );
        assert_eq!(
            operations(load),
            [format!(
                "Launchd::Bootstrap(com.example.sync, user, plist = {PLIST})"
            )]
        );

        let gone = wants_not_loaded(true);
        for state in [NotLoaded, NoDomain] {
            assert!(Launchd::change(&gone, &state).is_none(), "{state}");
        }
        for state in &loaded {
            let unload = Launchd::change(&gone, state).expect("a loaded job is taken out");
            assert_eq!(unload.kind(), ChangeKind::Removed, "{state}");
            assert_eq!(
                operations(unload),
                ["Launchd::Bootout(com.example.sync, user)"],
                "{state}"
            );
        }

        // The machine's job, by the same rule.
        let machine = wants_loaded(false);
        let load = Launchd::change(&machine, &NotLoaded).expect("a job not loaded is loaded");
        assert_eq!(
            operations(load),
            [format!(
                "Launchd::Bootstrap(com.example.sync, plist = {PLIST})"
            )]
        );
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;
    use crate::{Resource, UnderSudo};

    /// A user's job starts no `sudo`, for its probe or for its change.
    /// The machine's is probed with none, since anyone may read the
    /// system domain, and changed under it.
    #[test]
    fn a_user_s_job_starts_no_sudo_and_the_machine_s_is_changed_under_it() {
        for user in [true, false] {
            for (atom, state) in [
                (wants_loaded(user), LaunchdState::NotLoaded),
                (
                    wants_not_loaded(user),
                    LaunchdState::Loaded { running: None },
                ),
            ] {
                let change = Launchd::change(&atom, &state).expect("a change");
                for operation in crate::key::leaves(Launchd::operations(change)) {
                    assert_eq!(operation.under_sudo(), !user, "{operation}");
                }
                let atom = Resource::Launchd(atom);
                let UnderSudo { probe, change } = atom.under_sudo();
                assert_eq!((probe, change), (false, !user), "{atom}");
                assert!(!atom.never_as_root(), "{atom}");
            }
        }
    }

    #[tokio::test]
    async fn a_launchd_atom_cannot_be_probed_yet_where_launchctl_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Launchd::cannot_probe_yet(&error.into()))
            .await;
    }

    fn params(plist: Option<&str>) -> LaunchdParams {
        LaunchdParams {
            name: "com.example.sync".into(),
            plist: plist.map(str::to_owned),
            user: true,
        }
    }

    #[test]
    fn a_launchd_atom_is_a_plan_error_offline() {
        for plist in [Some(PLIST), None] {
            assert_eq!(
                crate::key::offline_answers::<Launchd>(params(plist)),
                [Offline::PlanError]
            );
        }
    }

    #[test]
    fn a_launchd_atom_fetches_nothing() {
        for plist in [Some(PLIST), None] {
            assert_eq!(
                crate::key::fetch_answers::<Launchd>(params(plist)),
                [crate::Fetch::Nothing]
            );
        }
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    /// A job that was not loaded reads as made, and one found loaded as
    /// found. An atom that wants the job not loaded is never made.
    #[test]
    fn a_job_that_was_not_loaded_reads_as_made_and_one_that_was_loaded_as_found() {
        use LaunchdState::{Loaded, NoDomain, NotLoaded};
        let running = Loaded {
            running: Some(true),
        };
        let wanted = wants_loaded(true);
        for (state, did) in [(NotLoaded, Did::Made), (running.clone(), Did::Found)] {
            assert_eq!(
                Launchd::first(&wanted, &state),
                First::Thing(did),
                "{state}"
            );
        }

        let gone = wants_not_loaded(true);
        for (state, did) in [
            (NotLoaded, Did::Found),
            (NoDomain, Did::Found),
            (running, Did::Changed),
        ] {
            assert_eq!(Launchd::first(&gone, &state), First::Thing(did), "{state}");
        }
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn undo_of(key: &AtomKey, did: Did) -> Undo<LaunchdResource> {
        Launchd::undo(&Made {
            key,
            sudo: key.scope() == Scope::System,
            first: First::Thing(did),
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    /// A job lusid loaded is taken out of its domain by the atom that
    /// wants it not loaded, of the entry's own key: the user's with no
    /// `sudo` and the machine's under it. A job lusid found loaded has
    /// no undo, and stays.
    #[test]
    fn the_undo_of_a_job_lusid_loaded_wants_it_not_loaded_and_a_job_lusid_found_has_none() {
        for (written, user) in [
            ("launchd@user:com.example.sync", true),
            ("launchd:com.example.backup", false),
        ] {
            let key: AtomKey = written.parse().expect("a key");
            let Undo::Remove(undo) = undo_of(&key, Did::Made) else {
                panic!("{written}: a job lusid loaded has an undo");
            };
            let job = test_job(key.name(), user);
            assert_eq!(undo, LaunchdResource::NotLoaded { job });
            assert_eq!(Launchd::key(&undo, &""), key);

            let loaded = LaunchdState::Loaded {
                running: Some(true),
            };
            let change = Launchd::change(&undo, &loaded).expect("a loaded job is taken out");
            assert_eq!(change.kind(), ChangeKind::Removed);
            let operations = crate::key::leaves(Launchd::operations(change));
            let [operation] = operations.as_slice() else {
                panic!("{written}: one operation");
            };
            assert!(operation.to_string().starts_with("Launchd::Bootout("));
            assert_eq!(operation.under_sudo(), !user);
            assert!(Launchd::change(&undo, &LaunchdState::NotLoaded).is_none());
            // Where the user's domain is not there the job is gone with
            // it, and the undo's probe answers so.
            let answered = answer(&undo, LaunchdState::NoDomain, 501).expect("an answer");
            assert!(Launchd::change(&undo, &answered).is_none());

            for did in [Did::Found, Did::Changed] {
                assert_eq!(undo_of(&key, did), Undo::Wait, "{written}");
            }
        }
        let aspect = AtomKey::new("launchd", "com.example.sync").with_aspect("plist");
        assert_eq!(undo_of(&aspect, Did::Made), Undo::Wait);
    }
}
