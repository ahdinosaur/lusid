use std::fmt::Display;

use async_trait::async_trait;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::windows_service::{
        A_PROGRAM_S, Account, NOT_THERE, RUNNING, ReadError, Reading, STOPPED, Start,
        WindowsServiceOperation, command_line, read, state_word, why_no_name,
    },
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use lusid_system::{OsKind, is_same_name};

use crate::{
    AtomKey, ChangeKind, Did, First, Made, Offline, ResourceChangeTrait, ResourceType, Scope, Undo,
    UndoReach,
};

/// What lusid makes a service from, where none of its name is there: one
/// program, in a process of its own, and the account it runs as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MadeFrom {
    /// Where the program is on the machine, as the plan spells it.
    pub program: String,

    pub account: Account,
}

/// The params of a `windows-service` item: one service by its name, there
/// or not, and where it is there how it starts and whether it runs.
///
/// Note(cc): a service lusid makes has no argument after its program, no
/// display name of its own, no description, no dependency and no recovery
/// action. Trigger: a description whose service needs one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowsServiceParams {
    pub name: String,

    /// What the service is to be, or `None` for one that is to be gone.
    pub present: Option<Present>,
}

/// What an item wants of a service that is to be there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Present {
    /// What to make the service from, for an item that names a `program`.
    /// `None` for an item that keeps a service something else installs.
    pub made_from: Option<MadeFrom>,

    pub start: Start,

    pub running: bool,
}

impl DeclaredParams for WindowsServiceParams {
    const MEANS: &'static str = "A service of a Windows machine: there or not, how it starts and whether it runs. Every service is the machine's, so an administrator's run applies the item and a standard user's leaves it, with no `sudo` on it.";

    const SHAPES: &'static [Shape] = {
        const NAME: Param = Param::new(
            "name",
            Kind::String,
            "The service's name, as `sc.exe query` gives it under `SERVICE_NAME`, and never its display name. Windows reads it in any case.",
        );
        const STATE: Param = Param::new(
            "state",
            Kind::String,
            "`\"present\"`, which it is where the word is left out. `\"absent\"` to have the service stopped and removed: such an item holds its `name` alone.",
        );
        const START: Param = Param::new(
            "start",
            Kind::String,
            "How the service starts: `\"auto\"`, with the machine, which it is where the word is left out; `\"demand\"`, when something asks for it; `\"disabled\"`, never.",
        );
        const RUNNING: Param = Param::new(
            "running",
            Kind::Boolean,
            "Whether the service runs now. True where it is left out, and false there for a service that is `\"disabled\"`, which cannot run.",
        );
        &[
            Shape::of(&[NAME], &[STATE, START, RUNNING]),
            Shape::of(
                &[
                    NAME,
                    Param::new(
                        "program",
                        Kind::TargetPath,
                        "The program lusid makes the service from where no service of the name is there: a program that speaks to the service manager, run in a process of its own with no argument. lusid does not put the file there. A service of the name that is there from another program, or as another account, is refused.",
                    ),
                    Param::new(
                        "account",
                        Kind::String,
                        "The account the service runs as: `\"LocalSystem\"`, which holds every right on the machine, `\"LocalService\"` or `\"NetworkService\"`. Each is an account of Windows's own that has no password. Any other account is refused: most sign in with a password, which lusid does not store.",
                    ),
                ],
                &[STATE, START, RUNNING],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let name = fields.required("name", parse_name)?;
        let absent = fields.optional("state", parse_state)?.unwrap_or(false);
        if absent {
            // A service that is to be gone is named, and nothing more.
            for key in ["program", "account", "start", "running"] {
                fields.optional(key, |value| -> Result<(), _> {
                    let (written, span) = value.take();
                    Err(refused(
                        "an item whose service is to be gone holds its `name` alone",
                        written,
                        span,
                    ))
                })?;
            }
            return Ok(WindowsServiceParams {
                name,
                present: None,
            });
        }
        let made_from = if fields.has("program") || fields.has("account") {
            let program = fields.required_target_path("program")?;
            let account = fields.required("account", parse_account)?;
            Some(MadeFrom { program, account })
        } else {
            None
        };
        let start = fields
            .optional("start", parse_start)?
            .unwrap_or(Start::Auto);
        let can_run = start != Start::Disabled;
        let running = fields.optional("running", |value| {
            let span = value.span().clone();
            match lusid_params::parse_bool(value)? {
                true if !can_run => Err(refused(
                    "a service that is `\"disabled\"` cannot be started: say `running: false`, or another `start`",
                    Value::Boolean(true),
                    span,
                )),
                running => Ok(running),
            }
        })?;
        Ok(WindowsServiceParams {
            name,
            present: Some(Present {
                made_from,
                start,
                running: running.unwrap_or(can_run),
            }),
        })
    }
}

fn refused(reason: &'static str, got: Value, span: rimu::Span) -> Spanned<ParseError> {
    let got = QuotedValue::new(got);
    Spanned::new(ParseError::InvalidValue { reason, got }, span)
}

/// A name Windows takes for a service ([`why_no_name`]).
fn parse_name(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span().clone();
    let name = lusid_params::parse_string(value)?;
    match why_no_name(&name) {
        Some(why) => Err(refused(why, Value::String(name), span)),
        None => Ok(name),
    }
}

/// Whether the item wants the service gone: `"absent"`, where
/// `"present"` wants it there.
fn parse_state(value: Spanned<Value>) -> Result<bool, Spanned<ParseError>> {
    let span = value.span().clone();
    let state = lusid_params::parse_string(value)?;
    match state.as_str() {
        "present" => Ok(false),
        "absent" => Ok(true),
        _ => Err(refused(
            "a service's `state` is `\"present\"` or `\"absent\"`",
            Value::String(state),
            span,
        )),
    }
}

fn parse_start(value: Spanned<Value>) -> Result<Start, Spanned<ParseError>> {
    let span = value.span().clone();
    let word = lusid_params::parse_string(value)?;
    Start::of_word(&word).ok_or_else(|| {
        refused(
            "a service's `start` is `\"auto\"`, `\"demand\"` or `\"disabled\"`",
            Value::String(word),
            span,
        )
    })
}

/// One of the three accounts lusid holds, each with no password. Any
/// other account is refused by name: most sign in with a password, and
/// lusid stores none.
fn parse_account(value: Spanned<Value>) -> Result<Account, Spanned<ParseError>> {
    let span = value.span().clone();
    let word = lusid_params::parse_string(value)?;
    Account::of_word(&word).ok_or_else(|| {
        refused(
            "a service lusid makes runs as `\"LocalSystem\"`, `\"LocalService\"` or `\"NetworkService\"`, each an account of Windows's own that has no password: lusid holds no other account: most sign in with a password, and lusid stores none",
            Value::String(word),
            span,
        )
    })
}

impl Display for WindowsServiceParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let WindowsServiceParams { name, present } = self;
        match present {
            Some(present) => write!(f, "WindowsService({name}, {present})"),
            None => write!(f, "WindowsService({name}, state = absent)"),
        }
    }
}

impl Display for Present {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Present {
            made_from,
            start,
            running,
        } = self;
        if let Some(MadeFrom { program, account }) = made_from {
            write!(f, "program = {program}, account = {account}, ")?;
        }
        write!(f, "start = {start}, running = {running}")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowsServiceResource {
    /// The service is there, starts as the item says and runs or not.
    Present { name: String, present: Present },

    /// The undo of a service lusid found and then enabled or started:
    /// each aspect lusid made is taken back, and nothing is wanted of the
    /// other. No item makes this atom.
    TakenBack {
        name: String,

        /// The service is to be disabled again.
        disabled: bool,

        /// The service is to be stopped again.
        stopped: bool,
    },

    /// The service is stopped and removed: an item's `state: "absent"`,
    /// and the undo of a service lusid made.
    Absent { name: String },
}

impl WindowsServiceResource {
    pub fn name(&self) -> &str {
        match self {
            WindowsServiceResource::Present { name, .. }
            | WindowsServiceResource::TakenBack { name, .. }
            | WindowsServiceResource::Absent { name } => name,
        }
    }

    /// Every service is the machine's side's: only an administrator
    /// changes one.
    pub fn sudo(&self) -> bool {
        true
    }
}

impl Display for WindowsServiceResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WindowsServiceResource::Present { name, present } => {
                write!(f, "WindowsService({name}, {present})")
            }
            WindowsServiceResource::TakenBack {
                name,
                disabled,
                stopped,
            } => write!(
                f,
                "WindowsService::TakenBack({name}, disabled = {disabled}, stopped = {stopped})"
            ),
            WindowsServiceResource::Absent { name } => write!(f, "WindowsService::Absent({name})"),
        }
    }
}

/// Whether a service runs, as a probe found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Runs {
    Stopped,

    Running,

    /// Neither: the service is on its way to one of the two, or paused.
    /// The number is its `dwCurrentState`.
    Between(u32),
}

impl Runs {
    fn of_state(current_state: u32) -> Self {
        match current_state {
            STOPPED => Runs::Stopped,
            RUNNING => Runs::Running,
            other => Runs::Between(other),
        }
    }

    /// Whether this is as an atom that wants the service `running`, or
    /// stopped, wants it.
    fn is(self, running: bool) -> bool {
        match running {
            true => self == Runs::Running,
            false => self == Runs::Stopped,
        }
    }
}

impl Display for Runs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Runs::Stopped => f.write_str("stopped"),
            Runs::Running => f.write_str("running"),
            Runs::Between(state) => f.write_str(&state_word(*state)),
        }
    }
}

/// What a probe found of a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowsServiceState {
    /// No service has the name.
    NotThere,

    /// The service, as its stored configuration and its status say.
    There { start: Start, runs: Runs },
}

impl Display for WindowsServiceState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WindowsServiceState::NotThere => write!(f, "WindowsService::NotThere"),
            WindowsServiceState::There { start, runs } => {
                write!(f, "WindowsService(start = {start}, {runs})")
            }
        }
    }
}

#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum WindowsServiceStateError {
    /// The read failed, so nothing says whether the service is there.
    #[error(transparent)]
    Read(#[from] ReadError),

    /// An item that names no `program` keeps a service that something
    /// else puts there, and none is there.
    #[error(
        "no service `{name}` is on the machine, and its item names no `program` to make one from"
    )]
    NotThere { name: String },

    /// The name is a driver's, which this type does not hold.
    #[error("`{name}` is a driver and no program's service, which lusid does not hold")]
    ADriver { name: String },

    /// The service starts at boot or with the system, as only a driver
    /// does.
    #[error(
        "the service `{name}` starts in a way lusid has no word for: Windows numbers it {start_type}"
    )]
    StartType { name: String, start_type: u32 },

    /// The item names a `program` and an `account`, and the service that
    /// is there is of another. lusid changes neither of a service.
    #[error(
        "a service `{name}` is there, and it is not the one the item describes: its command line is not the item's `program` in quotes, or it runs as another account than the item's. `sc.exe qc \"{name}\"` prints both. lusid changes neither: take `program` and `account` off the item to keep the service as it is, or name the service `state: \"absent\"` first"
    )]
    MadeFromAnother { name: String },
}

/// The state of the service `atom` manages that `reading` gives.
///
/// "Not there" from the call that opens the service is a name no service
/// has. For an item that names no `program` that is the probe's error:
/// the atom rests on something else putting the service there. Any other
/// status of any call is a read that failed, and gives no state.
///
/// A service that an item is to make is held to what the item makes it
/// from, in any case of the letters: lusid changes no service's program
/// and no service's account, so one that differs is refused by name and
/// never read as the item's.
pub fn state_of(
    atom: &WindowsServiceResource,
    reading: Reading,
) -> Result<WindowsServiceState, WindowsServiceStateError> {
    let name = || atom.name().to_owned();
    let made_from = match atom {
        WindowsServiceResource::Present { present, .. } => Some(present.made_from.as_ref()),
        _ => None,
    };
    match reading {
        Reading::NoManager(status) => Err(ReadError::Manager {
            name: name(),
            status,
        }
        .into()),
        Reading::NoService(NOT_THERE) => match made_from {
            Some(None) => Err(WindowsServiceStateError::NotThere { name: name() }),
            _ => Ok(WindowsServiceState::NotThere),
        },
        Reading::NoService(status) => Err(ReadError::Service {
            name: name(),
            status,
        }
        .into()),
        Reading::NoConfig(status) => Err(ReadError::Config {
            name: name(),
            status,
        }
        .into()),
        Reading::NoStatus(status) => Err(ReadError::Status {
            name: name(),
            status,
        }
        .into()),
        Reading::Service {
            service_type,
            start_type,
            command_line: found_command_line,
            start_name,
            current_state,
        } => {
            if service_type & A_PROGRAM_S == 0 {
                return Err(WindowsServiceStateError::ADriver { name: name() });
            }
            let Some(start) = Start::of_code(start_type) else {
                return Err(WindowsServiceStateError::StartType {
                    name: name(),
                    start_type,
                });
            };
            if let Some(Some(MadeFrom { program, account })) = made_from {
                let same_program =
                    is_same_name(OsKind::Windows, &found_command_line, &command_line(program));
                if !same_program || Account::of_start_name(&start_name) != Some(*account) {
                    return Err(WindowsServiceStateError::MadeFromAnother { name: name() });
                }
            }
            Ok(WindowsServiceState::There {
                start,
                runs: Runs::of_state(current_state),
            })
        }
    }
}

/// What an apply is to do to a service. A change holds nothing of any
/// other thing on the machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowsServiceChange {
    /// Make the service, and start it where `run` says so.
    Make {
        name: String,
        made_from: MadeFrom,
        start: Start,
        run: bool,
    },

    /// Set how the service starts, start it or stop it. One of the two
    /// is `Some`, or both.
    Set {
        name: String,
        start: Option<Start>,
        run: Option<bool>,
    },

    /// Stop the service and remove it.
    Remove { name: String },
}

impl Display for WindowsServiceChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            WindowsServiceChange::Make {
                name,
                made_from: MadeFrom { program, account },
                start,
                run,
            } => {
                let and_start = if *run { ", and start it" } else { "" };
                write!(
                    f,
                    "WindowsService::Make({name}, program = {program}, account = {account}, start = {start}{and_start})"
                )
            }
            WindowsServiceChange::Set { name, start, run } => {
                write!(f, "WindowsService::Set({name}")?;
                if let Some(start) = start {
                    write!(f, ", start = {start}")?;
                }
                match run {
                    Some(true) => write!(f, ", start it")?,
                    Some(false) => write!(f, ", stop it")?,
                    None => {}
                }
                write!(f, ")")
            }
            WindowsServiceChange::Remove { name } => write!(f, "WindowsService::Remove({name})"),
        }
    }
}

impl ResourceChangeTrait for WindowsServiceChange {
    fn kind(&self) -> ChangeKind {
        match self {
            WindowsServiceChange::Make { .. } => ChangeKind::Added,
            WindowsServiceChange::Set { .. } => ChangeKind::Modified,
            WindowsServiceChange::Remove { .. } => ChangeKind::Removed,
        }
    }
}

/// An operation on a service, named so that another of its change can
/// require it.
fn step(
    id: &str,
    requires: Option<&str>,
    operation: WindowsServiceOperation,
) -> CausalityTree<Operation> {
    CausalityTree::Leaf {
        node: Operation::WindowsService(operation),
        meta: CausalityMeta {
            id: Some(id.into()),
            requires: requires.into_iter().map(Into::into).collect(),
            ..CausalityMeta::default()
        },
    }
}

#[derive(Debug, Clone)]
pub struct WindowsService;

#[async_trait]
impl ResourceType for WindowsService {
    const ID: &'static str = "windows-service";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Windows];

    type Params = WindowsServiceParams;
    type Resource = WindowsServiceResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let WindowsServiceParams { name, present } = params;
        let atom = match present {
            Some(present) => WindowsServiceResource::Present { name, present },
            None => WindowsServiceResource::Absent { name },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), atom)]
    }

    /// A machine that is not booted has no service manager to ask.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// A service is made from the plan and a program the machine holds.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    /// A service that was not there is one thing lusid made. One that was
    /// there is read as a unit is, an aspect at a time: its enabling,
    /// where nothing there is a service that is disabled, and its
    /// starting, where nothing there is one that is stopped.
    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        let as_wanted = Self::change(resource, state).is_none();
        let (
            WindowsServiceResource::Present { present, .. },
            WindowsServiceState::There { start, runs },
        ) = (resource, state)
        else {
            // An atom that wants the service gone, or an aspect taken
            // back, never reads as made.
            let nothing_there = matches!(
                (resource, state),
                (
                    WindowsServiceResource::Present { .. },
                    WindowsServiceState::NotThere
                )
            );
            return First::thing(as_wanted, nothing_there);
        };
        let first = First::Unit {
            enabling: Did::read(*start == present.start, *start == Start::Disabled),
            starting: Some(Did::read(runs.is(present.running), *runs == Runs::Stopped)),
        };
        // Found is where `change` gives none, as for every type.
        debug_assert_eq!(
            as_wanted,
            matches!(
                first,
                First::Unit {
                    enabling: Did::Found,
                    starting: Some(Did::Found),
                }
            )
        );
        first
    }

    /// A service lusid made is stopped and removed, by the atom that
    /// wants it gone. One lusid found is never removed: each aspect of it
    /// that lusid made is taken back, so it is disabled again where lusid
    /// found it disabled, and stopped again where lusid found it stopped
    /// and started it. An aspect lusid changed stays: what it was is not
    /// kept.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        let name = made.key.name();
        let is_a_service_s = made.key.aspect().is_none()
            && made.key.scope() == Scope::System
            && why_no_name(name).is_none();
        if !is_a_service_s {
            return Undo::Wait;
        }
        let name = name.to_owned();
        match made.first {
            First::Thing(Did::Made) => Undo::Remove(WindowsServiceResource::Absent { name }),
            First::Thing(_) => Undo::Wait,
            First::Unit { enabling, starting } => {
                let (disabled, stopped) = (enabling == Did::Made, starting == Some(Did::Made));
                if !disabled && !stopped {
                    return Undo::Wait;
                }
                Undo::Remove(WindowsServiceResource::TakenBack {
                    name,
                    disabled,
                    stopped,
                })
            }
        }
    }

    /// A service that stops may write as it goes, and its removal takes
    /// its entry out of the service manager's database.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The service's name, as the item writes it. Windows reads a name in
    /// any case, so two spellings that differ by case alone are two keys
    /// of one service.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, resource.name())
    }

    type State = WindowsServiceState;
    type StateError = WindowsServiceStateError;

    /// A service that an item keeps and does not make may be one that
    /// something the atom requires installs. No other error says so: the
    /// probe starts no program.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, WindowsServiceStateError::NotThere { .. })
    }

    /// Read the service with the service manager's own calls, which make
    /// nothing: how it is configured, then whether it runs.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        state_of(resource, read(resource.name())?)
    }

    type Change = WindowsServiceChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        let name = || resource.name().to_owned();
        let set = |start: Option<Start>, run: Option<bool>| {
            (start.is_some() || run.is_some()).then(|| WindowsServiceChange::Set {
                name: name(),
                start,
                run,
            })
        };
        match (resource, state) {
            (WindowsServiceResource::Present { present, .. }, WindowsServiceState::NotThere) => {
                // The probe gives no such state for an item that names no
                // program: there is nothing to make one from.
                let made_from = present.made_from.clone()?;
                Some(WindowsServiceChange::Make {
                    name: name(),
                    made_from,
                    start: present.start,
                    run: present.running,
                })
            }
            (
                WindowsServiceResource::Present { present, .. },
                WindowsServiceState::There { start, runs },
            ) => set(
                (*start != present.start).then_some(present.start),
                (!runs.is(present.running)).then_some(present.running),
            ),
            (WindowsServiceResource::TakenBack { .. }, WindowsServiceState::NotThere)
            | (WindowsServiceResource::Absent { .. }, WindowsServiceState::NotThere) => None,
            (
                WindowsServiceResource::TakenBack {
                    disabled, stopped, ..
                },
                WindowsServiceState::There { start, runs },
            ) => set(
                (*disabled && *start != Start::Disabled).then_some(Start::Disabled),
                (*stopped && *runs != Runs::Stopped).then_some(false),
            ),
            (WindowsServiceResource::Absent { .. }, WindowsServiceState::There { .. }) => {
                Some(WindowsServiceChange::Remove { name: name() })
            }
        }
    }

    /// The operations of a change, each after the one it rests on: a
    /// service is made, and configured, before it is started, since one
    /// that is disabled does not start, and stopped before it is removed.
    /// A removal asks for the stop whatever the probe found: a stop of a
    /// service that is stopped is done.
    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        use WindowsServiceOperation::{Configure, Create, Delete, Start as StartIt, Stop};

        let run_it = |name: String, run: bool, after: Option<&str>| match run {
            true => step("start", after, StartIt { name }),
            false => step("stop", after, Stop { name }),
        };
        match change {
            WindowsServiceChange::Make {
                name,
                made_from: MadeFrom { program, account },
                start,
                run,
            } => {
                let create = Create {
                    name: name.clone(),
                    program,
                    account,
                    start,
                };
                let mut operations = vec![step("create", None, create)];
                if run {
                    operations.push(run_it(name, true, Some("create")));
                }
                operations
            }
            WindowsServiceChange::Set { name, start, run } => {
                let mut operations = Vec::new();
                let configured = start.map(|start| {
                    let configure = Configure {
                        name: name.clone(),
                        start,
                    };
                    operations.push(step("configure", None, configure));
                    "configure"
                });
                if let Some(run) = run {
                    operations.push(run_it(name, run, configured));
                }
                operations
            }
            WindowsServiceChange::Remove { name } => vec![
                step("stop", None, Stop { name: name.clone() }),
                step("delete", Some("stop"), Delete { name }),
            ],
        }
    }
}

/// What the probe's read gave on two machines of Windows 11, each as the
/// machine printed it: one in a standard user's session over SSH and one
/// in an administrator's.
#[cfg(test)]
mod read_on {
    use super::*;

    fn service(
        service_type: u32,
        start_type: u32,
        command_line: &str,
        start_name: &str,
        current_state: u32,
    ) -> Reading {
        Reading::Service {
            service_type,
            start_type,
            command_line: command_line.into(),
            start_name: start_name.into(),
            current_state,
        }
    }

    /// `EventLog` in the standard user's session: it starts with the
    /// machine and runs, in a process it shares.
    pub fn one_that_runs() -> Reading {
        service(
            32,
            2,
            "C:\\WINDOWS\\System32\\svchost.exe -k LocalServiceNetworkRestricted -p",
            "NT AUTHORITY\\LocalService",
            4,
        )
    }

    /// `msiserver` in the administrator's session: it starts on demand
    /// and is stopped, in a process of its own.
    pub fn one_that_is_stopped() -> Reading {
        service(
            16,
            3,
            "C:\\Windows\\system32\\msiexec.exe /V",
            "LocalSystem",
            1,
        )
    }

    /// `RemoteRegistry` in the administrator's session: disabled.
    pub fn one_that_is_disabled() -> Reading {
        service(
            32,
            4,
            "C:\\Windows\\system32\\svchost.exe -k localService -p",
            "NT AUTHORITY\\LocalService",
            1,
        )
    }

    /// `TrustedInstaller` in the administrator's session, whose account
    /// is the system's in another case than every other service's.
    pub fn one_whose_account_is_written_in_another_case() -> Reading {
        service(
            16,
            3,
            "C:\\Windows\\servicing\\TrustedInstaller.exe",
            "localSystem",
            1,
        )
    }

    /// `WinDefend` in the standard user's session, whose command line is
    /// its program's path in quotes.
    pub fn one_whose_program_is_in_quotes() -> Reading {
        service(
            16,
            2,
            "\"C:\\ProgramData\\Microsoft\\Windows Defender\\Platform\\4.18.26110.10-0\\MsMpEng.exe\"",
            "LocalSystem",
            4,
        )
    }

    /// The service lusid made from its test program, as `LocalService`,
    /// in the administrator's session, once it ran. Its program's path
    /// is written as another than the machine's.
    pub fn one_lusid_made() -> Reading {
        service(
            16,
            2,
            "\"C:\\Users\\me\\lusid test\\service.exe\"",
            "NT AUTHORITY\\LocalService",
            4,
        )
    }

    /// `Beep` in the administrator's session: a driver, which starts
    /// with the system and has no command line and no account.
    pub fn a_driver() -> Reading {
        service(1, 1, "", "", 4)
    }

    /// A name no service has, in either session.
    pub fn not_there() -> Reading {
        Reading::NoService(1060)
    }

    /// `msiserver` in the standard user's session over SSH, which is
    /// refused the service the administrator's session reads.
    pub fn one_the_session_may_not_read() -> Reading {
        Reading::NoService(5)
    }
}

#[cfg(test)]
const TEST_PROGRAM: &str = "C:\\Users\\me\\lusid test\\service.exe";

#[cfg(test)]
fn from_the_test_program() -> Option<MadeFrom> {
    Some(MadeFrom {
        program: TEST_PROGRAM.into(),
        account: Account::LocalService,
    })
}

#[cfg(test)]
fn wants(made_from: Option<MadeFrom>, start: Start, running: bool) -> WindowsServiceResource {
    WindowsServiceResource::Present {
        name: "lusid-test".into(),
        present: Present {
            made_from,
            start,
            running,
        },
    }
}

#[cfg(test)]
fn taken_back(disabled: bool, stopped: bool) -> WindowsServiceResource {
    WindowsServiceResource::TakenBack {
        name: "lusid-test".into(),
        disabled,
        stopped,
    }
}

#[cfg(test)]
fn gone() -> WindowsServiceResource {
    WindowsServiceResource::Absent {
        name: "lusid-test".into(),
    }
}

#[cfg(test)]
fn there(start: Start, runs: Runs) -> WindowsServiceState {
    WindowsServiceState::There { start, runs }
}

#[cfg(test)]
mod reading_tests {
    use super::*;

    /// Each recorded reading parses to how the service starts and
    /// whether it runs. A name no service has is told from a read that
    /// failed, which gives no state.
    #[test]
    fn the_recorded_reading_of_a_service_that_runs_of_one_that_is_stopped_and_of_one_that_is_not_there_parses_to_its_state_and_a_failed_read_to_none()
     {
        let kept = wants(None, Start::Auto, true);
        let state = |reading| state_of(&kept, reading).expect("the read answers");
        for (reading, found, said) in [
            (
                read_on::one_that_runs(),
                there(Start::Auto, Runs::Running),
                "WindowsService(start = auto, running)",
            ),
            (
                read_on::one_that_is_stopped(),
                there(Start::Demand, Runs::Stopped),
                "WindowsService(start = demand, stopped)",
            ),
            (
                read_on::one_that_is_disabled(),
                there(Start::Disabled, Runs::Stopped),
                "WindowsService(start = disabled, stopped)",
            ),
            (
                read_on::one_whose_account_is_written_in_another_case(),
                there(Start::Demand, Runs::Stopped),
                "WindowsService(start = demand, stopped)",
            ),
        ] {
            let state = state(reading);
            assert_eq!(state, found);
            assert_eq!(state.to_string(), said);
        }

        // A service on its way, which no machine gave: the state of one
        // that runs, with the number of a start that is pending.
        let Reading::Service {
            service_type,
            start_type,
            command_line,
            start_name,
            ..
        } = read_on::one_that_runs()
        else {
            panic!("a service");
        };
        let starting = Reading::Service {
            service_type,
            start_type,
            command_line,
            start_name,
            current_state: 2,
        };
        let state = state(starting);
        assert_eq!(state, there(Start::Auto, Runs::Between(2)));
        assert_eq!(state.to_string(), "WindowsService(start = auto, starting)");

        // A name no service has is a state for an atom that makes the
        // service, that wants it gone or that takes an aspect back.
        for atom in [
            wants(from_the_test_program(), Start::Auto, true),
            gone(),
            taken_back(true, true),
        ] {
            let state = state_of(&atom, read_on::not_there()).expect("the read answers");
            assert_eq!(state, WindowsServiceState::NotThere, "{atom}");
            assert_eq!(state.to_string(), "WindowsService::NotThere");
        }
        // For an item that keeps a service it is the probe's error.
        let no_service = state_of(&kept, read_on::not_there()).expect_err("nothing to keep");
        assert_eq!(
            no_service.to_string(),
            "no service `lusid-test` is on the machine, and its item names no `program` to make one from"
        );

        // A read that failed is no answer, for any atom.
        for atom in [
            kept.clone(),
            wants(from_the_test_program(), Start::Auto, true),
            gone(),
        ] {
            let failed = state_of(&atom, read_on::one_the_session_may_not_read());
            assert_eq!(
                failed.expect_err("no state").to_string(),
                "could not open the service `lusid-test` to read it: access is denied (Windows's error 5)"
            );
        }
        // No machine gave these three: a status of each other call, made
        // up to hold its line.
        for (reading, said) in [
            (
                Reading::NoManager(5),
                "could not reach the service manager to read the service `lusid-test`: access is denied (Windows's error 5)",
            ),
            (
                Reading::NoConfig(5),
                "could not read how the service `lusid-test` is configured: access is denied (Windows's error 5)",
            ),
            (
                Reading::NoStatus(5),
                "could not read whether the service `lusid-test` runs: access is denied (Windows's error 5)",
            ),
        ] {
            let failed = state_of(&kept, reading).expect_err("no state");
            assert_eq!(failed.to_string(), said);
        }

        // A driver is no program's service.
        let driver = state_of(&kept, read_on::a_driver()).expect_err("no state");
        assert_eq!(
            driver.to_string(),
            "`lusid-test` is a driver and no program's service, which lusid does not hold"
        );

        // A program's service that starts as only a driver does, which
        // no machine gave: the stopped one, with the number of a start
        // at boot and of one with the system.
        for start_type in [0, 1] {
            let Reading::Service {
                service_type,
                command_line,
                start_name,
                current_state,
                ..
            } = read_on::one_that_is_stopped()
            else {
                panic!("a service");
            };
            let reading = Reading::Service {
                service_type,
                start_type,
                command_line,
                start_name,
                current_state,
            };
            assert_eq!(
                state_of(&kept, reading).expect_err("no state").to_string(),
                format!(
                    "the service `lusid-test` starts in a way lusid has no word for: Windows numbers it {start_type}"
                )
            );
        }
    }

    /// An item that names a `program` reads a service that is there only
    /// where it is the one the item would make: its command line the
    /// program's path in quotes and its account the item's, each in any
    /// case. Any other is refused by name: lusid changes neither.
    #[test]
    fn a_service_that_is_there_from_another_program_or_as_another_account_than_its_item_s_is_refused_by_name()
     {
        let item = |program: &str, account| {
            let made_from = MadeFrom {
                program: program.into(),
                account,
            };
            wants(Some(made_from), Start::Auto, true)
        };
        let defender =
            "C:\\ProgramData\\Microsoft\\Windows Defender\\Platform\\4.18.26110.10-0\\MsMpEng.exe";
        // The service lusid made reads as its item's own.
        let made = wants(from_the_test_program(), Start::Auto, true);
        assert_eq!(
            state_of(&made, read_on::one_lusid_made()),
            Ok(there(Start::Auto, Runs::Running))
        );

        let same = item(defender, Account::LocalSystem);
        assert_eq!(
            state_of(&same, read_on::one_whose_program_is_in_quotes()),
            Ok(there(Start::Auto, Runs::Running))
        );
        let shouted = item(&defender.to_uppercase(), Account::LocalSystem);
        assert_eq!(
            state_of(&shouted, read_on::one_whose_program_is_in_quotes()),
            Ok(there(Start::Auto, Runs::Running))
        );

        for (atom, reading) in [
            // Another account.
            (
                item(defender, Account::LocalService),
                read_on::one_whose_program_is_in_quotes(),
            ),
            // Another program.
            (
                item("C:\\Program Files\\other.exe", Account::LocalSystem),
                read_on::one_whose_program_is_in_quotes(),
            ),
            // The same program with no quotes, and with an argument.
            (
                item("C:\\Windows\\system32\\msiexec.exe", Account::LocalSystem),
                read_on::one_that_is_stopped(),
            ),
        ] {
            let refused = state_of(&atom, reading).expect_err("another service");
            assert_eq!(
                refused,
                WindowsServiceStateError::MadeFromAnother {
                    name: "lusid-test".into()
                }
            );
            assert!(!WindowsService::cannot_probe_yet(&refused));
        }

        // The system's account reads back in more than one case.
        let installer = item(
            "C:\\Windows\\servicing\\TrustedInstaller.exe",
            Account::LocalSystem,
        );
        let unquoted = state_of(
            &installer,
            read_on::one_whose_account_is_written_in_another_case(),
        );
        assert!(matches!(
            unquoted,
            Err(WindowsServiceStateError::MadeFromAnother { .. })
        ));
        let Reading::Service {
            service_type,
            start_type,
            start_name,
            current_state,
            ..
        } = read_on::one_whose_account_is_written_in_another_case()
        else {
            panic!("a service");
        };
        // No machine gave this one: that reading, with its program in
        // quotes as lusid writes one.
        let quoted = Reading::Service {
            service_type,
            start_type,
            command_line: "\"C:\\Windows\\servicing\\TrustedInstaller.exe\"".into(),
            start_name,
            current_state,
        };
        assert_eq!(
            state_of(&installer, quoted),
            Ok(there(Start::Demand, Runs::Stopped))
        );
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    fn params(name: &str, present: Option<Present>) -> WindowsServiceParams {
        WindowsServiceParams {
            name: name.into(),
            present,
        }
    }

    fn present(made_from: Option<MadeFrom>, start: Start, running: bool) -> Option<Present> {
        Some(Present {
            made_from,
            start,
            running,
        })
    }

    /// The key holds the service's name and nothing the item asks of
    /// it. A name is kept as it is written, so two spellings that differ
    /// by case are two keys.
    #[test]
    fn a_windows_service_atom_s_key_is_its_service_s_name_as_the_item_writes_it() {
        let keys = |name, present| written_keys::<WindowsService>(params(name, present));
        let kept = keys("lusid-test", present(None, Start::Auto, true));
        assert_eq!(kept, ["windows-service:lusid-test"]);
        for other in [
            present(from_the_test_program(), Start::Demand, false),
            present(None, Start::Disabled, false),
            None,
        ] {
            assert_eq!(keys("lusid-test", other), kept);
        }
        assert_eq!(
            keys("Lusid-Test", present(None, Start::Auto, true)),
            ["windows-service:Lusid-Test"]
        );
        assert_eq!(
            keys("Print Spooler 2", None),
            ["windows-service:Print Spooler 2"]
        );
    }

    #[test]
    fn two_windows_service_atoms_of_one_key_agree_where_they_want_the_same_of_the_service_and_differ_where_they_do_not()
     {
        let item = |present| ResourceParams::WindowsService(params("lusid-test", present));
        let key = "windows-service:lusid-test";
        let kept = || present(None, Start::Auto, true);
        assert_eq!(
            agreement(item(kept()), item(kept())),
            [format!("{key} agrees")]
        );
        for other in [
            present(None, Start::Demand, true),
            present(None, Start::Auto, false),
            present(from_the_test_program(), Start::Auto, true),
            None,
        ] {
            assert_eq!(
                agreement(item(kept()), item(other)),
                [format!("{key} differs")]
            );
        }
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

    /// An item of a name and `more`, read for a Windows machine.
    fn item(more: &[(&str, Value)]) -> Result<WindowsServiceParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        map.insert("name".into(), s(text("lusid-test")));
        for (key, value) in more {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        WindowsServiceParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("C:\\project", OsKind::Windows),
        )
        .map_err(Spanned::into_inner)
    }

    fn said(more: &[(&str, Value)]) -> String {
        item(more).expect("the item parses").to_string()
    }

    /// The field an item is refused at, and the refusal's words.
    fn refused_at(result: Result<WindowsServiceParams, ParseError>) -> (String, String) {
        match result.expect_err("the item is refused") {
            ParseError::Field { key, error } => (key, error.into_inner().to_string()),
            ParseError::MissingField { key } => (key, "missing".into()),
            other => panic!("{other}"),
        }
    }

    fn made<'a>(more: &[(&'a str, Value)]) -> Vec<(&'a str, Value)> {
        let mut fields = vec![
            ("program", text(TEST_PROGRAM)),
            ("account", text("LocalService")),
        ];
        for (key, value) in more {
            fields.retain(|(held, _)| held != key);
            fields.push((*key, value.clone()));
        }
        fields
    }

    /// An item keeps a service that is there, or makes one from a
    /// program, and says how it starts and whether it runs. What it
    /// leaves out is a service that starts with the machine and runs.
    #[test]
    fn a_windows_service_item_keeps_a_service_or_makes_one_from_a_program_and_starts_with_the_machine_and_runs_where_it_says_no_more()
     {
        assert_eq!(
            said(&[]),
            "WindowsService(lusid-test, start = auto, running = true)"
        );
        assert_eq!(said(&[("state", text("present"))]), said(&[]));
        assert_eq!(
            said(&[
                ("start", text("demand")),
                ("running", Value::Boolean(false))
            ]),
            "WindowsService(lusid-test, start = demand, running = false)"
        );
        // A service that is disabled cannot run, so it is not to.
        assert_eq!(
            said(&[("start", text("disabled"))]),
            "WindowsService(lusid-test, start = disabled, running = false)"
        );
        assert_eq!(
            said(&made(&[])),
            "WindowsService(lusid-test, program = C:\\Users\\me\\lusid test\\service.exe, account = LocalService, start = auto, running = true)"
        );
        assert_eq!(
            said(&[("state", text("absent"))]),
            "WindowsService(lusid-test, state = absent)"
        );

        for (more, key, why) in [
            (
                vec![("start", text("manual"))],
                "start",
                "a service's `start` is `\"auto\"`, `\"demand\"` or `\"disabled\"`",
            ),
            (
                vec![
                    ("start", text("disabled")),
                    ("running", Value::Boolean(true)),
                ],
                "running",
                "a service that is `\"disabled\"` cannot be started: say `running: false`, or another `start`",
            ),
            (
                vec![("state", text("stopped"))],
                "state",
                "a service's `state` is `\"present\"` or `\"absent\"`",
            ),
            // A service that is to be gone is named, and nothing more.
            (
                vec![("state", text("absent")), ("start", text("auto"))],
                "start",
                "an item whose service is to be gone holds its `name` alone",
            ),
            (
                vec![("state", text("absent")), ("program", text(TEST_PROGRAM))],
                "program",
                "an item whose service is to be gone holds its `name` alone",
            ),
            // A program with no account, and an account with no program.
            (vec![("program", text(TEST_PROGRAM))], "account", "missing"),
            (vec![("account", text("LocalSystem"))], "program", "missing"),
        ] {
            let (at, said) = refused_at(item(&more));
            assert_eq!(at, key, "{more:?}");
            assert!(said.contains(why), "{more:?}: {said}");
        }

        // A program is an absolute path as Windows spells one.
        for program in ["service.exe", "/usr/bin/service", "C:\\x\\..\\service.exe"] {
            let (at, _) = refused_at(item(&made(&[("program", text(program))])));
            assert_eq!(at, "program", "{program}");
        }
        // Every item is the machine's, so none takes a mark.
        assert!(matches!(
            item(&[("sudo", Value::Boolean(true))]),
            Err(ParseError::UnknownField { key, .. }) if key == "sudo"
        ));
    }

    /// A service lusid makes runs as one of the three accounts of
    /// Windows's own that have no password. Any other account, as one
    /// that signs in with a password, is refused as the plan is read,
    /// by name, and so is a `password`.
    #[test]
    fn a_windows_service_item_that_names_an_account_with_a_password_is_refused_as_the_plan_is_read()
    {
        for account in ["LocalSystem", "LocalService", "NetworkService"] {
            let item = item(&made(&[("account", text(account))])).expect("the item parses");
            let made_from = item.present.expect("present").made_from.expect("made");
            assert_eq!(made_from.account.word(), account);
        }
        for account in [
            ".\\deploy",
            "deploy",
            "EXAMPLE\\deploy",
            "deploy@example.com",
            "NT SERVICE\\lusid-test",
            "NT AUTHORITY\\LocalService",
            "localsystem",
            "",
        ] {
            let (at, said) = refused_at(item(&made(&[("account", text(account))])));
            assert_eq!(at, "account", "{account}");
            assert!(
                said.contains("lusid holds no other account: most sign in with a password, and lusid stores none"),
                "{account}: {said}"
            );
        }
        let with_a_password = made(&[("password", text("hunter2"))]);
        assert!(matches!(
            item(&with_a_password),
            Err(ParseError::UnknownField { key, .. }) if key == "password"
        ));
    }

    #[test]
    fn a_windows_service_item_s_name_is_one_windows_takes_for_a_service() {
        let named = |name: &str| {
            let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
            map.insert("name".into(), s(text(name)));
            WindowsServiceParams::parse_params(
                s(Value::Object(map)),
                &ParamsContext::new("C:\\project", OsKind::Windows),
            )
            .map_err(Spanned::into_inner)
        };
        // The rule itself is `why_no_name`'s, with its own test: one
        // name it takes and one it does not hold the wiring.
        assert_eq!(
            named("Print Spooler 2").expect("a name").name,
            "Print Spooler 2"
        );
        let (at, said) = refused_at(named("a\\b"));
        assert_eq!(at, "name");
        assert!(said.contains("no `/` and no `\\`"), "{said}");
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;
    use crate::{Resource, UnderSudo};

    fn operations(change: WindowsServiceChange) -> Vec<String> {
        let operations = crate::key::leaves(WindowsService::operations(change));
        operations.iter().map(Operation::to_string).collect()
    }

    /// What `atom` does over `state`: its change in words, and the
    /// operations of it in their order.
    fn does(
        atom: &WindowsServiceResource,
        state: &WindowsServiceState,
    ) -> Option<(String, Vec<String>)> {
        let change = WindowsService::change(atom, state)?;
        Some((change.to_string(), operations(change)))
    }

    fn step(change: &str, operations: &[&str]) -> Option<(String, Vec<String>)> {
        let operations = operations.iter().map(|operation| (*operation).to_owned());
        Some((change.to_owned(), operations.collect()))
    }

    /// Each pair of wanted and found. A service that is not there is
    /// made from the item's program, and started where it is to run. One
    /// that is there is configured where it starts another way, then
    /// started or stopped where it does not run as wanted. One that is
    /// to be gone is stopped, whatever it was found as, and removed.
    #[test]
    fn a_windows_service_atom_s_change_is_a_make_a_set_a_remove_or_none_for_each_pair_of_wanted_and_found()
     {
        use Runs::{Between, Running, Stopped};
        use Start::{Auto, Demand, Disabled};
        let not_there = WindowsServiceState::NotThere;
        let create = "WindowsService::Create(lusid-test, program = C:\\Users\\me\\lusid test\\service.exe, account = LocalService, start = auto)";

        // A service to make.
        let made = wants(from_the_test_program(), Auto, true);
        assert_eq!(
            does(&made, &not_there),
            step(
                "WindowsService::Make(lusid-test, program = C:\\Users\\me\\lusid test\\service.exe, account = LocalService, start = auto, and start it)",
                &[create, "WindowsService::Start(lusid-test)"]
            )
        );
        let made_and_left = wants(from_the_test_program(), Demand, false);
        assert_eq!(
            does(&made_and_left, &not_there),
            step(
                "WindowsService::Make(lusid-test, program = C:\\Users\\me\\lusid test\\service.exe, account = LocalService, start = demand)",
                &[&create.replace("auto", "demand")]
            )
        );

        // A service that is there, for an item that makes it and for one
        // that keeps it alike.
        for made_from in [from_the_test_program(), None] {
            let wants = |start, running| wants(made_from.clone(), start, running);
            let auto_and_running = wants(Auto, true);
            assert_eq!(does(&auto_and_running, &there(Auto, Running)), None);
            assert_eq!(
                does(&auto_and_running, &there(Auto, Stopped)),
                step(
                    "WindowsService::Set(lusid-test, start it)",
                    &["WindowsService::Start(lusid-test)"]
                )
            );
            assert_eq!(
                does(&auto_and_running, &there(Demand, Running)),
                step(
                    "WindowsService::Set(lusid-test, start = auto)",
                    &["WindowsService::Configure(lusid-test, start = auto)"]
                )
            );
            // Configured first: a service that is disabled does not
            // start.
            assert_eq!(
                does(&auto_and_running, &there(Disabled, Stopped)),
                step(
                    "WindowsService::Set(lusid-test, start = auto, start it)",
                    &[
                        "WindowsService::Configure(lusid-test, start = auto)",
                        "WindowsService::Start(lusid-test)"
                    ]
                )
            );
            // A service on its way, or paused, does not run, so the
            // change is a start. What the start then does is the
            // operation's.
            for between in [2, 3, 7] {
                assert_eq!(
                    does(&auto_and_running, &there(Auto, Between(between))),
                    step(
                        "WindowsService::Set(lusid-test, start it)",
                        &["WindowsService::Start(lusid-test)"]
                    )
                );
            }

            let off = wants(Disabled, false);
            assert_eq!(does(&off, &there(Disabled, Stopped)), None);
            assert_eq!(
                does(&off, &there(Auto, Running)),
                step(
                    "WindowsService::Set(lusid-test, start = disabled, stop it)",
                    &[
                        "WindowsService::Configure(lusid-test, start = disabled)",
                        "WindowsService::Stop(lusid-test)"
                    ]
                )
            );
            let on_demand = wants(Demand, false);
            assert_eq!(does(&on_demand, &there(Demand, Stopped)), None);
            assert_eq!(
                does(&on_demand, &there(Demand, Between(2))),
                step(
                    "WindowsService::Set(lusid-test, stop it)",
                    &["WindowsService::Stop(lusid-test)"]
                )
            );
        }

        // An item that keeps a service has nothing to make one from: the
        // probe gives it no such state.
        assert_eq!(does(&wants(None, Auto, true), &not_there), None);

        // A service that is to be gone.
        assert_eq!(does(&gone(), &not_there), None);
        for state in [
            there(Auto, Running),
            there(Disabled, Stopped),
            there(Demand, Between(3)),
        ] {
            assert_eq!(
                does(&gone(), &state),
                step(
                    "WindowsService::Remove(lusid-test)",
                    &[
                        "WindowsService::Stop(lusid-test)",
                        "WindowsService::Delete(lusid-test)"
                    ]
                ),
                "{state}"
            );
        }

        // Each kind is what a list of kinds names.
        let kind = |atom: &WindowsServiceResource, state: &WindowsServiceState| {
            WindowsService::change(atom, state).map(|change| change.kind())
        };
        assert_eq!(kind(&made, &not_there), Some(ChangeKind::Added));
        assert_eq!(
            kind(&made, &there(Auto, Stopped)),
            Some(ChangeKind::Modified)
        );
        assert_eq!(
            kind(&gone(), &there(Auto, Stopped)),
            Some(ChangeKind::Removed)
        );
    }

    /// A step of a change requires the one it rests on: the start the
    /// making and the configuring, and the removal the stop.
    #[test]
    fn the_operations_of_a_windows_service_s_change_each_require_the_one_before() {
        let order = |change| {
            let ordered: Vec<(Option<String>, Vec<String>)> = WindowsService::operations(change)
                .into_iter()
                .map(|tree| match tree {
                    CausalityTree::Leaf { meta, .. } => (meta.id, meta.requires),
                    CausalityTree::Branch { .. } => panic!("a leaf"),
                })
                .collect();
            ordered
        };
        let id = |id: &str| Some(id.to_owned());
        let name = || "lusid-test".to_owned();
        assert_eq!(
            order(WindowsServiceChange::Make {
                name: name(),
                made_from: from_the_test_program().expect("a program"),
                start: Start::Auto,
                run: true,
            }),
            [(id("create"), vec![]), (id("start"), vec!["create".into()])]
        );
        assert_eq!(
            order(WindowsServiceChange::Set {
                name: name(),
                start: Some(Start::Auto),
                run: Some(true),
            }),
            [
                (id("configure"), vec![]),
                (id("start"), vec!["configure".into()])
            ]
        );
        assert_eq!(
            order(WindowsServiceChange::Set {
                name: name(),
                start: None,
                run: Some(false),
            }),
            [(id("stop"), vec![])]
        );
        assert_eq!(
            order(WindowsServiceChange::Remove { name: name() }),
            [(id("stop"), vec![]), (id("delete"), vec!["stop".into()])]
        );
    }

    /// Every service is the machine's, for its probe and its change, so
    /// a standard user's run leaves the item and an administrator's
    /// applies it, with no mark on it.
    #[test]
    fn a_windows_service_atom_is_the_machine_s_side_s_whatever_its_item_wants() {
        for (atom, state) in [
            (
                wants(from_the_test_program(), Start::Auto, true),
                WindowsServiceState::NotThere,
            ),
            (
                wants(None, Start::Auto, true),
                there(Start::Disabled, Runs::Stopped),
            ),
            (taken_back(true, true), there(Start::Auto, Runs::Running)),
            (gone(), there(Start::Auto, Runs::Running)),
        ] {
            let change = WindowsService::change(&atom, &state).expect("a change");
            for operation in crate::key::leaves(WindowsService::operations(change)) {
                assert!(operation.under_sudo(), "{operation}");
            }
            let atom = Resource::WindowsService(atom);
            let UnderSudo { probe, change } = atom.under_sudo();
            assert_eq!((probe, change), (true, true), "{atom}");
            assert!(!atom.never_as_root(), "{atom}");
        }
    }

    /// A service that an item keeps and does not make may be one that
    /// something the atom requires installs, so its probe cannot be made
    /// yet where no service is there. Every other error is a read that
    /// failed, or a service lusid does not take.
    #[test]
    fn a_windows_service_probe_cannot_be_made_yet_only_where_an_item_that_makes_no_service_finds_none()
     {
        let name = || "lusid-test".to_owned();
        assert!(WindowsService::cannot_probe_yet(
            &WindowsServiceStateError::NotThere { name: name() }
        ));
        for error in [
            WindowsServiceStateError::Read(ReadError::Service {
                name: name(),
                status: 5,
            }),
            WindowsServiceStateError::Read(ReadError::Manager {
                name: name(),
                status: 5,
            }),
            WindowsServiceStateError::Read(ReadError::NotBuiltForWindows),
            WindowsServiceStateError::ADriver { name: name() },
            WindowsServiceStateError::StartType {
                name: name(),
                start_type: 0,
            },
            WindowsServiceStateError::MadeFromAnother { name: name() },
        ] {
            assert!(!WindowsService::cannot_probe_yet(&error), "{error}");
        }
    }

    fn params(present: Option<Present>) -> WindowsServiceParams {
        WindowsServiceParams {
            name: "lusid-test".into(),
            present,
        }
    }

    fn each_item() -> [WindowsServiceParams; 3] {
        let present = |made_from| Present {
            made_from,
            start: Start::Auto,
            running: true,
        };
        [
            params(Some(present(None))),
            params(Some(present(from_the_test_program()))),
            params(None),
        ]
    }

    #[test]
    fn a_windows_service_atom_is_a_plan_error_offline() {
        for item in each_item() {
            assert_eq!(
                crate::key::offline_answers::<WindowsService>(item),
                [Offline::PlanError]
            );
        }
    }

    #[test]
    fn a_windows_service_atom_fetches_nothing() {
        for item in each_item() {
            assert_eq!(
                crate::key::fetch_answers::<WindowsService>(item),
                [crate::Fetch::Nothing]
            );
        }
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;

    fn unit(enabling: Did, starting: Did) -> First {
        First::Unit {
            enabling,
            starting: Some(starting),
        }
    }

    /// A service that was not there reads as made, as one thing. One
    /// that was there reads an aspect at a time: its enabling as made
    /// where it was disabled, and its starting as made where it was
    /// stopped. Any other state lusid moved a service from reads as
    /// changed.
    #[test]
    fn a_service_that_was_not_there_reads_as_made_and_one_that_was_there_reads_its_enabling_as_made_where_it_was_disabled_and_its_starting_where_it_was_stopped()
     {
        use Did::{Changed, Found, Made};
        use Runs::{Between, Running, Stopped};
        use Start::{Auto, Demand, Disabled};

        let made = wants(from_the_test_program(), Auto, true);
        assert_eq!(
            WindowsService::first(&made, &WindowsServiceState::NotThere),
            First::Thing(Made)
        );

        for made_from in [from_the_test_program(), None] {
            let wanted = wants(made_from.clone(), Auto, true);
            for (state, first) in [
                (there(Auto, Running), unit(Found, Found)),
                (there(Disabled, Stopped), unit(Made, Made)),
                (there(Demand, Stopped), unit(Changed, Made)),
                (there(Disabled, Running), unit(Made, Found)),
                (there(Auto, Stopped), unit(Found, Made)),
                (there(Auto, Between(7)), unit(Found, Changed)),
            ] {
                assert_eq!(WindowsService::first(&wanted, &state), first, "{state}");
            }

            // An atom that wants a service off never reads as having
            // made either aspect.
            let off = wants(made_from, Disabled, false);
            for (state, first) in [
                (there(Disabled, Stopped), unit(Found, Found)),
                (there(Auto, Running), unit(Changed, Changed)),
                (there(Demand, Stopped), unit(Changed, Found)),
            ] {
                assert_eq!(WindowsService::first(&off, &state), first, "{state}");
            }
        }

        // An atom that wants the service gone, or an aspect taken back,
        // is never made.
        for (atom, state, did) in [
            (gone(), WindowsServiceState::NotThere, Found),
            (gone(), there(Auto, Running), Changed),
            (taken_back(true, true), WindowsServiceState::NotThere, Found),
            (taken_back(true, true), there(Disabled, Stopped), Found),
            (taken_back(true, true), there(Auto, Running), Changed),
        ] {
            assert_eq!(
                WindowsService::first(&atom, &state),
                First::Thing(did),
                "{atom}: {state}"
            );
        }
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;

    fn undo_of(key: &AtomKey, first: First) -> Undo<WindowsServiceResource> {
        WindowsService::undo(&Made {
            key,
            sudo: true,
            first,
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    fn unit(enabling: Did, starting: Option<Did>) -> First {
        First::Unit { enabling, starting }
    }

    fn operations(atom: &WindowsServiceResource, state: &WindowsServiceState) -> Vec<String> {
        let Some(change) = WindowsService::change(atom, state) else {
            return Vec::new();
        };
        let operations = crate::key::leaves(WindowsService::operations(change));
        operations.iter().map(Operation::to_string).collect()
    }

    /// A service lusid made is stopped and removed, by the atom that
    /// wants it gone. One lusid found has each aspect lusid made taken
    /// back and no other: it is disabled again where lusid found it
    /// disabled, and stopped again where lusid found it stopped, and it
    /// is never removed. One lusid only found or changed has no undo.
    #[test]
    fn the_undo_of_a_service_lusid_made_stops_and_removes_it_and_of_one_lusid_found_takes_back_each_aspect_lusid_made_and_never_removes_it()
     {
        use Did::{Changed, Found, Made as DidMake};

        let key: AtomKey = "windows-service:lusid-test".parse().expect("a key");
        let running = there(Start::Auto, Runs::Running);

        let Undo::Remove(undo) = undo_of(&key, First::Thing(DidMake)) else {
            panic!("a service lusid made has an undo");
        };
        assert_eq!(undo, gone());
        assert_eq!(WindowsService::key(&undo, &""), key);
        assert_eq!(
            operations(&undo, &running),
            [
                "WindowsService::Stop(lusid-test)",
                "WindowsService::Delete(lusid-test)"
            ]
        );
        let change = WindowsService::change(&undo, &running).expect("a service that is there");
        assert_eq!(change.kind(), ChangeKind::Removed);
        // A service that is gone already is nothing there.
        assert!(WindowsService::change(&undo, &WindowsServiceState::NotThere).is_none());

        for (first, atom, takes_back) in [
            (
                unit(DidMake, Some(DidMake)),
                taken_back(true, true),
                vec![
                    "WindowsService::Configure(lusid-test, start = disabled)",
                    "WindowsService::Stop(lusid-test)",
                ],
            ),
            (
                unit(DidMake, Some(Found)),
                taken_back(true, false),
                vec!["WindowsService::Configure(lusid-test, start = disabled)"],
            ),
            (
                unit(Changed, Some(DidMake)),
                taken_back(false, true),
                vec!["WindowsService::Stop(lusid-test)"],
            ),
            (
                unit(DidMake, None),
                taken_back(true, false),
                vec!["WindowsService::Configure(lusid-test, start = disabled)"],
            ),
        ] {
            let Undo::Remove(undo) = undo_of(&key, first) else {
                panic!("{first:?}: an aspect lusid made has an undo");
            };
            assert_eq!(undo, atom, "{first:?}");
            assert_eq!(WindowsService::key(&undo, &""), key);
            assert_eq!(operations(&undo, &running), takes_back, "{first:?}");
            // Nothing is asked of an aspect that is as it was found, or
            // of a service that is gone.
            let as_found = there(Start::Disabled, Runs::Stopped);
            assert!(WindowsService::change(&undo, &as_found).is_none());
            assert!(WindowsService::change(&undo, &WindowsServiceState::NotThere).is_none());
        }

        for never_undone in [
            First::Thing(Found),
            First::Thing(Changed),
            unit(Found, Some(Found)),
            unit(Changed, Some(Changed)),
            unit(Found, None),
        ] {
            assert_eq!(undo_of(&key, never_undone), Undo::Wait, "{never_undone:?}");
        }
        for never_made in [
            AtomKey::new("windows-service", "lusid-test").with_aspect("start"),
            AtomKey::new("windows-service", "lusid-test").in_scope(Scope::User),
            AtomKey::new("windows-service", "a\\b"),
        ] {
            assert_eq!(undo_of(&never_made, First::Thing(DidMake)), Undo::Wait);
        }
    }
}
