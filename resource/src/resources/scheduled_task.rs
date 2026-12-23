use std::fmt::Display;

use async_trait::async_trait;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::scheduled_task::{
        Account, NOT_THERE, ReadError, Reading, Runs, ScheduledTaskOperation, Task, read, task_of,
        why_no_name, why_no_text,
    },
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use lusid_system::OsKind;

use crate::{
    AtomKey, ChangeKind, Did, First, Made, Offline, ResourceChangeTrait, ResourceType, Scope, Undo,
    UndoReach,
};

/// The params of a `scheduled-task` item: one task of the Task Scheduler
/// by its name, registered or not.
///
/// The item's mark says whose the task is, as a `winget` item's says its
/// package's scope: a task of an item marked `sudo: true` is the
/// machine's, which starts as the machine does, and any other is the
/// user's, which starts at that user's sign-in. So no item writes a
/// trigger.
///
/// Note(cc): a task lusid registers starts one program, at one of those
/// two moments. It has no schedule of days and hours, no delay, no
/// working directory, no second action and no setting but the three
/// lusid writes. Trigger: a description whose task needs one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledTaskParams {
    pub name: String,

    /// Whether the task is the machine's, by its item's mark.
    pub sudo: bool,

    /// What the task is to be, or `None` for one that is to be gone.
    pub task: Option<Task>,
}

impl DeclaredParams for ScheduledTaskParams {
    const MEANS: &'static str = "A task of a Windows machine's Task Scheduler, by its name: registered or not. A task of the user's starts one program at that user's sign-in, as that user. One of the machine's starts it as the machine starts, as an account of Windows's own. No password is stored for either.";

    const SHAPES: &'static [Shape] = {
        const NAME: Param = Param::new(
            "name",
            Kind::String,
            "The task's name, in the root folder of the Task Scheduler's tree, which every user of the machine shares: one name is one task there, the user's or the machine's. A name Windows takes for a file, with no `\\`.",
        );
        const SUDO: Param = Param::new(
            "sudo",
            Kind::Boolean,
            "True for a task of the machine's, which starts as the machine does and which an administrator's run applies. False, or left out, for a task of the run's user's own, which starts at that user's sign-in.",
        );
        &[
            Shape::of(
                &[
                    NAME,
                    Param::new(
                        "program",
                        Kind::String,
                        "The program the task starts: its path, or a name Windows finds, as the task holds it. lusid does not put the file there.",
                    ),
                ],
                &[
                    Param::new(
                        "state",
                        Kind::String,
                        "`\"present\"`, which it is where the word is left out: the task is registered.",
                    ),
                    Param::new(
                        "arguments",
                        Kind::String,
                        "What follows the program on its command line, as one string. Nothing where it is left out.",
                    ),
                    SUDO,
                    Param::new(
                        "account",
                        Kind::String,
                        "The account a task of the machine's runs as, which such an item must name: `\"LocalSystem\"`, which holds every right on the machine, `\"LocalService\"` or `\"NetworkService\"`. Each is an account of Windows's own that has no password. Any other account is refused: most sign in with a password, which lusid does not store. A task of the user's takes none: it runs as that user.",
                    ),
                ],
            ),
            Shape::when(
                "state",
                "absent",
                "The task is not registered. Such an item holds no `program`, no `arguments` and no `account`. lusid stops nothing the task started.",
                &[NAME],
                &[SUDO],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let name = fields.required("name", parse_name)?;
        let sudo = fields.optional_bool("sudo")?.unwrap_or(false);
        // An item with a `program` is a task to register. One with
        // neither a `program` nor a `state` lacks its `program`.
        if !fields.has("program") && fields.has("state") {
            fields.take_discriminator("state", &["absent"])?;
            return Ok(ScheduledTaskParams {
                name,
                sudo,
                task: None,
            });
        }
        let program = fields.required("program", |value| {
            let span = value.span().clone();
            let program = parse_text(value)?;
            match program.is_empty() {
                true => Err(refused(
                    "a task's `program` is one or more characters",
                    Value::String(program),
                    span,
                )),
                false => Ok(program),
            }
        })?;
        fields.optional("state", parse_present)?;
        let arguments = fields.optional("arguments", parse_text)?;
        let runs = match sudo {
            true => Runs::AtBoot {
                account: fields.required("account", parse_account)?,
            },
            false => {
                fields.optional("account", |value| -> Result<(), _> {
                    let (written, span) = value.take();
                    Err(refused(
                        "a task of the user's runs as the user whose run registers it, and takes no `account`: an `account` is for a task of the machine's, which its item marks `sudo: true`",
                        written,
                        span,
                    ))
                })?;
                Runs::AtSignIn
            }
        };
        Ok(ScheduledTaskParams {
            name,
            sudo,
            task: Some(Task {
                program,
                arguments: arguments.unwrap_or_default(),
                runs,
            }),
        })
    }
}

fn refused(reason: &'static str, got: Value, span: rimu::Span) -> Spanned<ParseError> {
    let got = QuotedValue::new(got);
    Spanned::new(ParseError::InvalidValue { reason, got }, span)
}

/// A name lusid takes for a task ([`why_no_name`]).
fn parse_name(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span().clone();
    let name = lusid_params::parse_string(value)?;
    match why_no_name(&name) {
        Some(why) => Err(refused(why, Value::String(name), span)),
        None => Ok(name),
    }
}

/// A text Windows takes whole ([`why_no_text`]).
fn parse_text(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span().clone();
    let text = lusid_params::parse_string(value)?;
    match why_no_text(&text) {
        Some(why) => Err(refused(why, Value::String(text), span)),
        None => Ok(text),
    }
}

/// The `state` of an item that names a `program`, which is `"present"`
/// alone: a task that is to be gone names none.
fn parse_present(value: Spanned<Value>) -> Result<(), Spanned<ParseError>> {
    let span = value.span().clone();
    let state = lusid_params::parse_string(value)?;
    match state.as_str() {
        "present" => Ok(()),
        "absent" => Err(refused(
            "an item whose task is to be gone names no `program`: it holds its `name`, and `sudo: true` for a task of the machine's",
            Value::String(state),
            span,
        )),
        _ => Err(refused(
            "a task's `state` is `\"present\"` or `\"absent\"`",
            Value::String(state),
            span,
        )),
    }
}

/// One of the three accounts lusid holds, each with no password. Any
/// other account is refused by name: most sign in with a password, and
/// lusid stores none.
fn parse_account(value: Spanned<Value>) -> Result<Account, Spanned<ParseError>> {
    let span = value.span().clone();
    let word = lusid_params::parse_string(value)?;
    Account::of_word(&word).ok_or_else(|| {
        refused(
            "a task of the machine's runs as `\"LocalSystem\"`, `\"LocalService\"` or `\"NetworkService\"`, each an account of Windows's own that has no password. lusid holds no other account: a task that runs as one whether or not its user is signed in needs that account's password stored, and lusid stores none",
            Value::String(word),
            span,
        )
    })
}

impl Display for ScheduledTaskParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let ScheduledTaskParams { name, sudo, task } = self;
        match task {
            Some(task) => write!(f, "ScheduledTask({name}, {task})"),
            None => write!(f, "ScheduledTask({name}, state = absent{})", whose(*sudo)),
        }
    }
}

/// The words that tell a task of the machine's that is to be gone from
/// one of the user's.
fn whose(sudo: bool) -> &'static str {
    match sudo {
        true => ", the machine's",
        false => "",
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduledTaskResource {
    /// The task is registered as `task` says.
    Present { name: String, task: Task },

    /// The task is not registered: an item's `state: "absent"`, and the
    /// undo of a task lusid registered. `sudo` says whose side the atom
    /// is.
    Absent { name: String, sudo: bool },
}

impl ScheduledTaskResource {
    pub fn name(&self) -> &str {
        match self {
            ScheduledTaskResource::Present { name, .. }
            | ScheduledTaskResource::Absent { name, .. } => name,
        }
    }

    /// Whether the atom is the machine's side's, which an item marks
    /// with `sudo: true`: a task that starts as the machine does.
    pub fn sudo(&self) -> bool {
        match self {
            ScheduledTaskResource::Present { task, .. } => task.runs.is_the_machine_s(),
            ScheduledTaskResource::Absent { sudo, .. } => *sudo,
        }
    }
}

impl Display for ScheduledTaskResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScheduledTaskResource::Present { name, task } => {
                write!(f, "ScheduledTask({name}, {task})")
            }
            ScheduledTaskResource::Absent { name, sudo } => {
                write!(f, "ScheduledTask::Absent({name}{})", whose(*sudo))
            }
        }
    }
}

/// What a probe found of a task's name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduledTaskState {
    /// No task has the name.
    NotRegistered,

    /// A task that reads back as one lusid registers
    /// ([`task_of`]).
    Registered { task: Task },

    /// A task of the name that is none lusid registers, and what tells
    /// it apart, in words for a person.
    Another { why: String },
}

impl Display for ScheduledTaskState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScheduledTaskState::NotRegistered => write!(f, "ScheduledTask::NotRegistered"),
            ScheduledTaskState::Registered { task } => write!(f, "ScheduledTask({task})"),
            ScheduledTaskState::Another { why } => write!(f, "ScheduledTask::Another({why})"),
        }
    }
}

#[derive(Error, Debug)]
pub enum ScheduledTaskStateError {
    /// The read failed, so nothing says whether the task is registered.
    #[error(transparent)]
    Read(#[from] ReadError),
}

/// The state of the task `name` that `reading` gives.
///
/// "Not there" from the call that opens the task is a name no task has.
/// Any other status of any call is a read that failed, and gives no
/// state: a task this run may not read is not one that is not
/// registered.
pub fn state_of(name: &str, reading: Reading) -> Result<ScheduledTaskState, ReadError> {
    let name = || name.to_owned();
    match reading {
        Reading::NoAccount(status) => Err(ReadError::Account {
            name: name(),
            status,
        }),
        Reading::NoScheduler(status) => Err(ReadError::Scheduler {
            name: name(),
            status,
        }),
        Reading::NoFolder(status) => Err(ReadError::Folder {
            name: name(),
            status,
        }),
        Reading::NoTask(NOT_THERE) => Ok(ScheduledTaskState::NotRegistered),
        Reading::NoTask(status) => Err(ReadError::Task {
            name: name(),
            status,
        }),
        Reading::NoDefinition(status) => Err(ReadError::Definition {
            name: name(),
            status,
        }),
        Reading::Task(found) => Ok(match task_of(&found) {
            Ok(task) => ScheduledTaskState::Registered { task },
            Err(why) => ScheduledTaskState::Another { why },
        }),
    }
}

/// What an apply is to do to a task. A change holds nothing of any other
/// thing on the machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduledTaskChange {
    /// Register the task, where none of its name is registered.
    Register { name: String, task: Task },

    /// Register the task in place of the one of its name, which is
    /// registered as something else.
    RegisterOver { name: String, task: Task },

    /// Remove the task.
    Remove { name: String, sudo: bool },
}

impl Display for ScheduledTaskChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ScheduledTaskChange::Register { name, task } => {
                write!(f, "ScheduledTask::Register({name}, {task})")
            }
            ScheduledTaskChange::RegisterOver { name, task } => {
                write!(f, "ScheduledTask::RegisterOver({name}, {task})")
            }
            ScheduledTaskChange::Remove { name, .. } => write!(f, "ScheduledTask::Remove({name})"),
        }
    }
}

impl ResourceChangeTrait for ScheduledTaskChange {
    fn kind(&self) -> ChangeKind {
        match self {
            ScheduledTaskChange::Register { .. } => ChangeKind::Added,
            ScheduledTaskChange::RegisterOver { .. } => ChangeKind::Modified,
            ScheduledTaskChange::Remove { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ScheduledTask;

#[async_trait]
impl ResourceType for ScheduledTask {
    const ID: &'static str = "scheduled-task";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Windows];

    type Params = ScheduledTaskParams;
    type Resource = ScheduledTaskResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let ScheduledTaskParams { name, sudo, task } = params;
        let atom = match task {
            Some(task) => ScheduledTaskResource::Present { name, task },
            None => ScheduledTaskResource::Absent { name, sudo },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), atom)]
    }

    /// A machine that is not booted has no Task Scheduler to ask.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// A task is registered from the plan alone.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: no task has the name.
        let nothing_there = matches!(state, ScheduledTaskState::NotRegistered);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A task lusid registered where none was is removed, by the atom
    /// that wants it gone, on the side its item was. One lusid found, or
    /// registered over another, stays: what it was is not kept. A key
    /// whose name is no task's is none this type made, and waits.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        let name = made.key.name();
        let is_a_task_s = made.key.aspect().is_none()
            && made.key.scope() == Scope::System
            && why_no_name(name).is_none();
        if !is_a_task_s || made.first != First::Thing(Did::Made) {
            return Undo::Wait;
        }
        Undo::Remove(ScheduledTaskResource::Absent {
            name: name.to_owned(),
            sudo: made.sudo,
        })
    }

    /// A removal takes the task's entry out of the Task Scheduler, which
    /// is more than a path.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The task's name, as the item writes it, and no scope: the Task
    /// Scheduler has one tree of names for the machine and each of its
    /// users, so a user's task and the machine's of one name are one
    /// task there, and two items that want both are a key conflict.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, resource.name())
    }

    type State = ScheduledTaskState;
    type StateError = ScheduledTaskStateError;

    /// The probe starts no program, and reads nothing another item
    /// brings: a read that failed has failed.
    fn cannot_probe_yet(_error: &Self::StateError) -> bool {
        false
    }

    /// Read the task with the Task Scheduler's own calls, which make
    /// nothing.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let name = resource.name();
        Ok(state_of(name, read(name).await?)?)
    }

    type Change = ScheduledTaskChange;

    /// A task that is registered as anything but what the item says is
    /// registered over, whoever registered it, where Windows lets the
    /// run: the program, its arguments, when it starts and as whom are
    /// each compared as text, in the case they are written.
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        let name = || resource.name().to_owned();
        match (resource, state) {
            (ScheduledTaskResource::Present { task, .. }, ScheduledTaskState::NotRegistered) => {
                Some(ScheduledTaskChange::Register {
                    name: name(),
                    task: task.clone(),
                })
            }
            (
                ScheduledTaskResource::Present { task, .. },
                ScheduledTaskState::Registered { task: found },
            ) if task == found => None,
            (ScheduledTaskResource::Present { task, .. }, _) => {
                Some(ScheduledTaskChange::RegisterOver {
                    name: name(),
                    task: task.clone(),
                })
            }
            (ScheduledTaskResource::Absent { .. }, ScheduledTaskState::NotRegistered) => None,
            (ScheduledTaskResource::Absent { sudo, .. }, _) => Some(ScheduledTaskChange::Remove {
                name: name(),
                sudo: *sudo,
            }),
        }
    }

    /// Each change is one call of the Task Scheduler's. A registration
    /// over a task is the same call as a first one.
    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let operation = match change {
            ScheduledTaskChange::Register { name, task }
            | ScheduledTaskChange::RegisterOver { name, task } => {
                ScheduledTaskOperation::Register { name, task }
            }
            ScheduledTaskChange::Remove { name, sudo } => {
                ScheduledTaskOperation::Delete { name, sudo }
            }
        };
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::ScheduledTask(operation),
        )]
    }
}

#[cfg(test)]
const TEST_PROGRAM: &str = "C:\\Windows\\System32\\cmd.exe";

#[cfg(test)]
fn task(arguments: &str, runs: Runs) -> Task {
    Task {
        program: TEST_PROGRAM.into(),
        arguments: arguments.into(),
        runs,
    }
}

#[cfg(test)]
fn at_boot(account: Account) -> Runs {
    Runs::AtBoot { account }
}

#[cfg(test)]
fn wants(task: Task) -> ScheduledTaskResource {
    ScheduledTaskResource::Present {
        name: "lusid-test-task".into(),
        task,
    }
}

#[cfg(test)]
fn gone(sudo: bool) -> ScheduledTaskResource {
    ScheduledTaskResource::Absent {
        name: "lusid-test-task".into(),
        sudo,
    }
}

/// What the probe's read gave on two machines of Windows 11, each as the
/// machine printed it: one in a standard user's session over SSH and one
/// in an administrator's. Each account's name and id are written as
/// others than its machine's, and so is its machine's name.
#[cfg(test)]
mod read_on {
    use lusid_operation::operations::scheduled_task::{Found, FoundAction, FoundTrigger, Who};

    use super::*;

    /// The SID of the account each read below was made as.
    pub const READER: &str = "S-1-5-21-1111111111-2222222222-3333333333-1003";

    fn who(written: &str, sid: &str) -> Who {
        Who {
            written: written.into(),
            sid: Some(sid.into()),
        }
    }

    fn program(program: &str, arguments: &str) -> FoundAction {
        FoundAction {
            kind: 0,
            program: program.into(),
            arguments: arguments.into(),
        }
    }

    /// A trigger at the sign-in of the account that read it, which the
    /// scheduler names by its machine and its name.
    fn at_the_reader_s_sign_in() -> FoundTrigger {
        FoundTrigger {
            kind: 9,
            enabled: true,
            user: Some(who("EXAMPLE-PC\\someone", READER)),
        }
    }

    /// The task lusid registered for the user in the standard user's
    /// session, as lusid's next probe read it: the scheduler names the
    /// account it runs as by its bare name, and the trigger's by its
    /// machine and its name, where lusid handed the SID for both.
    pub fn one_lusid_registered_for_the_user() -> Found {
        Found {
            principal: who("someone", READER),
            logon_type: 3,
            run_level: 0,
            triggers: vec![at_the_reader_s_sign_in()],
            actions: vec![program(TEST_PROGRAM, "/c exit 0")],
            enabled: true,
            execution_time_limit: "PT0S".into(),
            disallow_start_if_on_batteries: false,
            stop_if_going_on_batteries: false,
            read_as: READER.into(),
        }
    }

    /// The task lusid registered for the machine in the administrator's
    /// session, as `LocalService`, as lusid's next probe read it: the
    /// scheduler names the account by a name, where lusid handed its
    /// SID.
    pub fn one_lusid_registered_for_the_machine() -> Found {
        Found {
            principal: who("LOCAL SERVICE", "S-1-5-19"),
            logon_type: 5,
            run_level: 0,
            triggers: vec![FoundTrigger {
                kind: 8,
                enabled: true,
                user: None,
            }],
            actions: vec![program(TEST_PROGRAM, "/c exit 0")],
            enabled: true,
            execution_time_limit: "PT0S".into(),
            disallow_start_if_on_batteries: false,
            stop_if_going_on_batteries: false,
            read_as: READER.into(),
        }
    }

    /// A task of the user's that another program registered, in the
    /// standard user's session: `OneDrive Startup Task-<the user's SID>`,
    /// which is stopped after two hours and where the machine goes on
    /// batteries. Its program's path is written as another than the
    /// machine's.
    pub fn one_of_the_user_s_from_another_program() -> Found {
        Found {
            principal: who("someone", READER),
            logon_type: 3,
            run_level: 0,
            triggers: vec![at_the_reader_s_sign_in()],
            actions: vec![program(
                "C:\\Users\\someone\\AppData\\Local\\Microsoft\\OneDrive\\OneDriveLauncher.exe",
                "/startInstances",
            )],
            enabled: true,
            execution_time_limit: "PT2H".into(),
            disallow_start_if_on_batteries: false,
            stop_if_going_on_batteries: true,
            read_as: READER.into(),
        }
    }

    /// A task of Windows's own that starts as the machine does, as
    /// `LocalService`, in the standard user's session:
    /// `Microsoft\Windows\AppID\VerifiedPublisherCertStoreCheck`, with
    /// each setting as Windows leaves it where nothing is written.
    pub fn one_of_windows_s_own_at_boot() -> Found {
        Found {
            principal: who("LOCAL SERVICE", "S-1-5-19"),
            logon_type: 5,
            run_level: 0,
            triggers: vec![FoundTrigger {
                kind: 8,
                enabled: true,
                user: None,
            }],
            actions: vec![program("%windir%\\system32\\appidcertstorecheck.exe", "")],
            enabled: true,
            execution_time_limit: "PT72H".into(),
            disallow_start_if_on_batteries: true,
            stop_if_going_on_batteries: true,
            read_as: READER.into(),
        }
    }

    /// A task of Windows's own with no trigger, as the system's account
    /// with its highest rights, in the standard user's session:
    /// `Microsoft\Windows\Defrag\ScheduledDefrag`.
    pub fn one_of_windows_s_own_with_no_trigger() -> Found {
        Found {
            principal: who("SYSTEM", "S-1-5-18"),
            logon_type: 5,
            run_level: 1,
            triggers: vec![],
            actions: vec![program("%windir%\\system32\\defrag.exe", "-c -h -o -$")],
            enabled: true,
            execution_time_limit: "PT72H".into(),
            disallow_start_if_on_batteries: true,
            stop_if_going_on_batteries: true,
            read_as: READER.into(),
        }
    }

    /// A name no task has, in either session, and a path whose folder is
    /// not there either.
    pub fn not_there() -> Reading {
        Reading::NoTask(0x8007_0002)
    }

    /// `lusid:test`, a name the scheduler does not take, in the standard
    /// user's session.
    pub fn a_name_the_scheduler_does_not_take() -> Reading {
        Reading::NoTask(0x8007_007B)
    }
}

#[cfg(test)]
mod reading_tests {
    use lusid_operation::operations::scheduled_task::{Found, FoundAction, FoundTrigger, Who};

    use super::*;

    fn state(reading: Reading) -> Result<ScheduledTaskState, String> {
        state_of("lusid-test-task", reading).map_err(|error| error.to_string())
    }

    fn another(found: Found) -> String {
        match state(Reading::Task(found)) {
            Ok(ScheduledTaskState::Another { why }) => why,
            other => panic!("the task is none lusid registers: {other:?}"),
        }
    }

    /// A task that is registered parses to what lusid would have
    /// registered for it, a name no task has to a task that is not
    /// registered, and any other status of any call to the read's error,
    /// which names the call and never says that the task is not there.
    #[test]
    fn the_recorded_reading_of_a_registered_task_of_one_that_is_not_there_and_of_a_failed_read_parses_to_its_state_or_to_the_read_s_error()
     {
        assert_eq!(
            state(Reading::Task(read_on::one_lusid_registered_for_the_user())),
            Ok(ScheduledTaskState::Registered {
                task: task("/c exit 0", Runs::AtSignIn)
            })
        );
        assert_eq!(
            state(Reading::Task(
                read_on::one_lusid_registered_for_the_machine()
            )),
            Ok(ScheduledTaskState::Registered {
                task: task("/c exit 0", at_boot(Account::LocalService))
            })
        );
        assert_eq!(
            state(read_on::not_there()),
            Ok(ScheduledTaskState::NotRegistered)
        );
        assert_eq!(
            state(read_on::a_name_the_scheduler_does_not_take()),
            Err(
                "could not open the task `lusid-test-task` to read it: the name is not valid (Windows's error 0x8007007B)"
                    .to_owned()
            )
        );

        // Each status below is made up, to hold the line of its call's
        // error: no machine gave it.
        for (reading, said) in [
            (
                Reading::NoTask(0x8007_0005),
                "could not open the task `lusid-test-task` to read it: access is denied (Windows's error 0x80070005)",
            ),
            (
                Reading::NoAccount(0x8007_0005),
                "could not read which account this run is of, to read the task `lusid-test-task`: access is denied (Windows's error 0x80070005)",
            ),
            (
                Reading::NoScheduler(0x8004_1315),
                "could not reach the Task Scheduler to read the task `lusid-test-task`: the Task Scheduler service is not running (Windows's error 0x80041315)",
            ),
            (
                Reading::NoFolder(0x8007_0003),
                "could not open the root folder of the Task Scheduler to read the task `lusid-test-task`: its folder is not there (Windows's error 0x80070003)",
            ),
            (
                Reading::NoDefinition(0x8000_4005),
                "could not read what the task `lusid-test-task` is registered as: Windows's error 0x80004005",
            ),
        ] {
            assert_eq!(state(reading), Err(said.to_owned()));
        }
        // No read's error says that the atom cannot be probed yet.
        let error = ReadError::Task {
            name: "lusid-test-task".into(),
            status: 0x8007_0005,
        };
        assert!(!ScheduledTask::cannot_probe_yet(&error.into()));
    }

    /// A task another program registered, or Windows itself, reads as
    /// another than lusid's, by the first thing that tells it apart.
    #[test]
    fn a_recorded_reading_of_a_task_that_is_none_lusid_registers_says_what_tells_it_apart() {
        assert_eq!(
            another(read_on::one_of_the_user_s_from_another_program()),
            "it is stopped once it has run for `PT2H`"
        );
        assert_eq!(
            another(read_on::one_of_windows_s_own_at_boot()),
            "it is stopped once it has run for `PT72H`"
        );
        assert_eq!(
            another(read_on::one_of_windows_s_own_with_no_trigger()),
            "it has 0 triggers"
        );
    }

    /// Everything lusid writes of a task is compared: one that differs
    /// from lusid's own in any one of them is another.
    #[test]
    fn a_task_that_differs_from_one_lusid_registers_in_any_one_thing_lusid_writes_is_another() {
        let lusid_s = read_on::one_lusid_registered_for_the_user;
        let other = "S-1-5-21-1111111111-2222222222-3333333333-1001";
        let someone_else = || Who {
            written: "EXAMPLE-PC\\another".into(),
            sid: Some(other.into()),
        };
        let nobody = || Who {
            written: String::new(),
            sid: None,
        };
        let unknown = || Who {
            written: "gone".into(),
            sid: None,
        };
        let second = || FoundAction {
            kind: 0,
            program: "notepad.exe".into(),
            arguments: String::new(),
        };
        /// One thing of a task set to another than lusid writes.
        type Differ = fn(&mut Found);
        let each: [(Differ, &str); 16] = [
            (|found| found.enabled = false, "it is disabled"),
            (|found| found.actions.clear(), "it has 0 actions"),
            (
                |found| found.actions[0].kind = 5,
                "its action starts no program",
            ),
            (
                |found| found.triggers[0].enabled = false,
                "its trigger is disabled",
            ),
            (
                |found| found.execution_time_limit = "PT72H".into(),
                "it is stopped once it has run for `PT72H`",
            ),
            (
                |found| found.execution_time_limit = String::new(),
                "it is stopped once it has run for ``",
            ),
            (
                |found| found.disallow_start_if_on_batteries = true,
                "it does not start on batteries",
            ),
            (
                |found| found.stop_if_going_on_batteries = true,
                "it is stopped where the machine goes on batteries",
            ),
            (
                |found| found.logon_type = 2,
                "it starts at a sign-in and does not run in the session of its user's own sign-in",
            ),
            (
                |found| found.run_level = 1,
                "it runs with the highest rights of its account",
            ),
            (
                |found| found.triggers[0].kind = 2,
                "it starts at neither a sign-in nor the machine's start",
            ),
            (
                |found| found.triggers[0].user = None,
                "its trigger names no sign-in",
            ),
            // A trigger at the machine's start, of a task that runs as a
            // user.
            (
                |found| found.triggers[0].kind = 8,
                "it starts as the machine does and runs as `someone`, which is none of `LocalSystem`, `LocalService` and `NetworkService` run as an account of Windows's own",
            ),
            (
                |found| found.read_as = "S-1-5-21-1111111111-2222222222-3333333333-1001".into(),
                "it runs as `someone`, another account than this run's",
            ),
            (
                |found| found.principal.sid = None,
                "it runs as `someone`, another account than this run's",
            ),
            // A task that names no account has none found for it.
            (
                |found| {
                    found.principal = Who {
                        written: String::new(),
                        sid: None,
                    }
                },
                "it runs as no account, another account than this run's",
            ),
        ];
        for (differ, said) in each {
            let mut found = lusid_s();
            differ(&mut found);
            assert_eq!(another(found), said);
        }

        let mut found = lusid_s();
        found.actions.push(second());
        assert_eq!(another(found), "it has 2 actions");
        let mut found = lusid_s();
        found.triggers.push(FoundTrigger {
            kind: 8,
            enabled: true,
            user: None,
        });
        assert_eq!(another(found), "it has 2 triggers");
        for (user, said) in [
            (
                someone_else(),
                "it starts at the sign-in of `EXAMPLE-PC\\another`, another account than this run's",
            ),
            (nobody(), "it starts at any user's sign-in"),
            (
                unknown(),
                "it starts at the sign-in of `gone`, another account than this run's",
            ),
        ] {
            let mut found = lusid_s();
            found.triggers[0].user = Some(user);
            assert_eq!(another(found), said);
        }

        // What the task starts is no part of what tells a task of
        // lusid's from another: it is the task's own to differ in.
        let mut found = lusid_s();
        found.actions[0] = second();
        assert_eq!(
            state(Reading::Task(found)),
            Ok(ScheduledTaskState::Registered {
                task: Task {
                    program: "notepad.exe".into(),
                    arguments: String::new(),
                    runs: Runs::AtSignIn,
                }
            })
        );
    }

    /// A task of the machine's reads back as each of the three accounts
    /// by its SID, in any case, whatever its run level, and as no
    /// other account's.
    #[test]
    fn a_task_at_the_machine_s_start_reads_as_lusid_s_for_each_of_the_three_accounts_alone() {
        let at_boot_as = |written: &str, sid: Option<&str>, run_level| {
            let mut found = read_on::one_lusid_registered_for_the_machine();
            found.principal = Who {
                written: written.into(),
                sid: sid.map(Into::into),
            };
            found.run_level = run_level;
            found
        };
        for (written, sid, account) in [
            ("SYSTEM", "S-1-5-18", Account::LocalSystem),
            ("LOCAL SERVICE", "S-1-5-19", Account::LocalService),
            ("NETWORK SERVICE", "s-1-5-20", Account::NetworkService),
        ] {
            for run_level in [0, 1] {
                assert_eq!(
                    state(Reading::Task(at_boot_as(written, Some(sid), run_level))),
                    Ok(ScheduledTaskState::Registered {
                        task: task("/c exit 0", at_boot(account))
                    })
                );
            }
        }
        for (written, sid) in [
            ("someone", Some(read_on::READER)),
            ("Administrators", Some("S-1-5-32-544")),
            ("gone", None),
        ] {
            assert_eq!(
                another(at_boot_as(written, sid, 0)),
                format!(
                    "it starts as the machine does and runs as `{written}`, which is none of `LocalSystem`, `LocalService` and `NetworkService` run as an account of Windows's own"
                )
            );
        }
        // One of the three accounts, run by a password or in a user's
        // session, is none lusid registers.
        let mut found = at_boot_as("SYSTEM", Some("S-1-5-18"), 0);
        found.logon_type = 1;
        assert!(another(found).starts_with("it starts as the machine does and runs as `SYSTEM`"));
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    fn params(name: &str, sudo: bool, task: Option<Task>) -> ScheduledTaskParams {
        ScheduledTaskParams {
            name: name.into(),
            sudo,
            task,
        }
    }

    /// The key holds the task's name, and nothing the item asks of it:
    /// neither what it starts nor whose it is. The Task Scheduler has
    /// one tree of names, so a user's task and the machine's of one
    /// name are one key. A name is kept as it is written.
    #[test]
    fn a_scheduled_task_atom_s_key_is_its_task_s_name_and_a_user_s_task_and_the_machine_s_of_one_name_are_one_key()
     {
        let keys = |name, sudo, task| written_keys::<ScheduledTask>(params(name, sudo, task));
        let own = keys(
            "lusid-test-task",
            false,
            Some(task("/c exit 0", Runs::AtSignIn)),
        );
        assert_eq!(own, ["scheduled-task:lusid-test-task"]);
        let machine = keys(
            "lusid-test-task",
            true,
            Some(task("", at_boot(Account::LocalService))),
        );
        assert_eq!(machine, own);
        assert_eq!(keys("lusid-test-task", false, None), own);
        assert_eq!(keys("lusid-test-task", true, None), own);
        assert_eq!(
            keys("Lusid Test Task", false, None),
            ["scheduled-task:Lusid Test Task"]
        );
    }

    /// Two items of one name agree where they want the same task, and
    /// are a key conflict where they do not: a user's and the machine's
    /// among them, since one name is one task on the machine.
    #[test]
    fn two_scheduled_task_atoms_of_one_key_agree_where_they_want_the_same_task_and_differ_where_they_do_not_as_a_user_s_and_the_machine_s_do()
     {
        let item =
            |sudo, task| ResourceParams::ScheduledTask(params("lusid-test-task", sudo, task));
        let key = "scheduled-task:lusid-test-task";
        let own = || Some(task("/c exit 0", Runs::AtSignIn));
        assert_eq!(
            agreement(item(false, own()), item(false, own())),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(item(false, None), item(false, None)),
            [format!("{key} agrees")]
        );
        for (sudo, other) in [
            (
                true,
                Some(task("/c exit 0", at_boot(Account::LocalService))),
            ),
            (false, Some(task("/c exit 1", Runs::AtSignIn))),
            (false, None),
            (true, None),
        ] {
            assert_eq!(
                agreement(item(false, own()), item(sudo, other)),
                [format!("{key} differs")]
            );
        }
        assert_eq!(
            agreement(
                item(true, Some(task("", at_boot(Account::LocalService)))),
                item(true, Some(task("", at_boot(Account::LocalSystem))))
            ),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(item(false, None), item(true, None)),
            [format!("{key} differs")]
        );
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

    fn item(fields: &[(&str, Value)]) -> Result<ScheduledTaskParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        map.insert("name".into(), s(text("lusid-test-task")));
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        ScheduledTaskParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("C:\\project", OsKind::Windows),
        )
        .map_err(Spanned::into_inner)
    }

    fn said(fields: &[(&str, Value)]) -> String {
        let params = item(fields).unwrap_or_else(|error| panic!("{fields:?}: {error}"));
        let atoms = crate::key::leaves(ScheduledTask::resources(params.clone()));
        assert_eq!(atoms.len(), 1);
        match &params.task {
            Some(_) => assert_eq!(atoms[0].to_string(), params.to_string()),
            None => assert!(matches!(atoms[0], ScheduledTaskResource::Absent { .. })),
        }
        assert_eq!(atoms[0].sudo(), params.sudo);
        params.to_string()
    }

    /// The key an item is refused at, and what the refusal says.
    fn refused_at(fields: &[(&str, Value)]) -> (String, String) {
        match item(fields).expect_err("the item is refused") {
            ParseError::Field { key, error } => (key, error.into_inner().to_string()),
            other => (String::new(), other.to_string()),
        }
    }

    fn program() -> (&'static str, Value) {
        ("program", text(TEST_PROGRAM))
    }

    fn sudo(sudo: bool) -> (&'static str, Value) {
        ("sudo", Value::Boolean(sudo))
    }

    /// The mark says whose the task is and so when it starts: an item
    /// with no `sudo` names a task of the user's, at that user's
    /// sign-in, and one marked `sudo: true` a task of the machine's, as
    /// the machine starts, as the account it names. An item that wants
    /// its task gone holds its name, and its mark.
    #[test]
    fn a_scheduled_task_item_s_mark_says_whose_the_task_is_and_when_it_starts_and_an_item_that_wants_it_gone_names_no_program()
     {
        for own in [
            vec![program()],
            vec![program(), sudo(false), ("state", text("present"))],
        ] {
            assert_eq!(
                said(&own),
                "ScheduledTask(lusid-test-task, program = C:\\Windows\\System32\\cmd.exe, at the user's sign-in)"
            );
        }
        assert_eq!(
            said(&[program(), ("arguments", text("/c \"exit 0\""))]),
            "ScheduledTask(lusid-test-task, program = C:\\Windows\\System32\\cmd.exe, arguments = /c \"exit 0\", at the user's sign-in)"
        );
        for account in ["LocalSystem", "LocalService", "NetworkService"] {
            assert_eq!(
                said(&[program(), sudo(true), ("account", text(account))]),
                format!(
                    "ScheduledTask(lusid-test-task, program = C:\\Windows\\System32\\cmd.exe, at the machine's start, as {account})"
                )
            );
        }
        assert_eq!(
            said(&[("state", text("absent"))]),
            "ScheduledTask(lusid-test-task, state = absent)"
        );
        assert_eq!(
            said(&[("state", text("absent")), sudo(true)]),
            "ScheduledTask(lusid-test-task, state = absent, the machine's)"
        );

        // An item with neither a program nor a state lacks its program,
        // and one that is to be gone takes none.
        assert_eq!(
            item(&[]).expect_err("no program").to_string(),
            "Missing required field \"program\""
        );
        let (key, why) = refused_at(&[program(), ("state", text("absent"))]);
        assert_eq!(key, "state");
        assert!(
            why.contains("an item whose task is to be gone names no `program`"),
            "{why}"
        );
        for more in [("arguments", text("x")), ("account", text("LocalSystem"))] {
            let name = more.0;
            let error = item(&[("state", text("absent")), more]).expect_err("refused");
            assert_eq!(error.to_string(), format!("Unknown field \"{name}\""));
        }
        let (key, why) = refused_at(&[program(), ("state", text("zapped"))]);
        assert_eq!(key, "state");
        assert!(
            why.contains("a task's `state` is `\"present\"` or `\"absent\"`"),
            "{why}"
        );
        // No item writes a trigger.
        let error = item(&[program(), ("trigger", text("logon"))]).expect_err("refused");
        assert_eq!(error.to_string(), "Unknown field \"trigger\"");
    }

    /// No password is stored. A task of the machine's runs as one of the
    /// three accounts that have none, and names it. Any other account is
    /// refused at the account, as the plan is read: a task that runs as
    /// one needs its password stored. A task of the user's runs as that
    /// user in that user's own session, and an item that names an
    /// account for it is refused too.
    #[test]
    fn a_scheduled_task_item_that_names_an_account_that_needs_a_stored_password_is_refused_as_the_plan_is_read()
     {
        for account in [
            "Administrator",
            "EXAMPLE-PC\\someone",
            ".\\someone",
            "someone@example.com",
            "localsystem",
            "SYSTEM",
            "S-1-5-18",
            "Administrators",
            "",
        ] {
            let (key, why) = refused_at(&[program(), sudo(true), ("account", text(account))]);
            assert_eq!(key, "account", "{account}");
            assert!(
                why.contains("needs that account's password stored, and lusid stores none"),
                "{account}: {why}"
            );
        }
        // A task of the machine's that names no account is refused: none
        // is the default, since one of the three holds every right.
        assert_eq!(
            item(&[program(), sudo(true)])
                .expect_err("no account")
                .to_string(),
            "Missing required field \"account\""
        );
        for sudo in [vec![], vec![sudo(false)]] {
            let mut fields = vec![program(), ("account", text("LocalService"))];
            fields.extend(sudo);
            let (key, why) = refused_at(&fields);
            assert_eq!(key, "account");
            assert!(
                why.contains("a task of the user's runs as the user whose run registers it, and takes no `account`"),
                "{why}"
            );
        }
    }

    /// A name is one of the root folder that Windows takes for a file,
    /// and a program and its arguments hold no control character.
    #[test]
    fn a_scheduled_task_item_s_name_its_program_and_its_arguments_are_texts_windows_takes() {
        let named = |name: &str| {
            let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
            map.insert("name".into(), s(text(name)));
            map.insert("program".into(), s(text(TEST_PROGRAM)));
            ScheduledTaskParams::parse_params(
                s(Value::Object(map)),
                &ParamsContext::new("C:\\project", OsKind::Windows),
            )
            .map_err(Spanned::into_inner)
        };
        for name in ["lusid-test-task", "Lusid Test Task 2", "a"] {
            named(name).unwrap_or_else(|error| panic!("{name}: {error}"));
        }
        for name in [
            "",
            "folder\\task",
            "\\task",
            "a/b",
            "a:b",
            "task.",
            " task",
            "a\0b",
        ] {
            let error = named(name).expect_err(name);
            let ParseError::Field { key, .. } = error else {
                panic!("{name:?}: the error is the field's: {error}");
            };
            assert_eq!(key, "name", "{name:?}");
        }
        for (fields, at) in [
            ([("program", text("")), ("arguments", text(""))], "program"),
            (
                [("program", text("a\0b")), ("arguments", text(""))],
                "program",
            ),
            (
                [("program", text("x.exe")), ("arguments", text("a\0b"))],
                "arguments",
            ),
            (
                [("program", text("x.exe")), ("arguments", text("a\nb"))],
                "arguments",
            ),
        ] {
            assert_eq!(refused_at(&fields).0, at, "{fields:?}");
        }
        // Arguments of nothing are no arguments.
        assert_eq!(
            said(&[program(), ("arguments", text(""))]),
            "ScheduledTask(lusid-test-task, program = C:\\Windows\\System32\\cmd.exe, at the user's sign-in)"
        );
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;
    use crate::{Resource, UnderSudo};

    fn operations(change: ScheduledTaskChange) -> Vec<String> {
        let operations = crate::key::leaves(ScheduledTask::operations(change));
        operations.iter().map(Operation::to_string).collect()
    }

    fn registered(task: Task) -> ScheduledTaskState {
        ScheduledTaskState::Registered { task }
    }

    fn another() -> ScheduledTaskState {
        ScheduledTaskState::Another {
            why: "it is disabled".into(),
        }
    }

    /// Each pair of wanted and found, for a task of each side. A task
    /// that is not registered is registered. One that is registered as
    /// the item says is no change. One that is registered as anything
    /// else is registered over, in one call: with other arguments, with
    /// another program, as the other side's, as another account, or as
    /// a task that is none lusid registers. A task wanted gone is
    /// removed where any task has its name.
    #[test]
    fn a_scheduled_task_atom_s_change_is_a_register_a_register_over_a_remove_or_none_for_each_pair_of_wanted_and_found()
     {
        let own = || task("/c exit 0", Runs::AtSignIn);
        let machine = || task("/c exit 0", at_boot(Account::LocalService));
        for (wanted, word) in [
            (own(), "at the user's sign-in"),
            (machine(), "at the machine's start, as LocalService"),
        ] {
            let said = format!(
                "lusid-test-task, program = C:\\Windows\\System32\\cmd.exe, arguments = /c exit 0, {word}"
            );
            let change =
                |state: ScheduledTaskState| ScheduledTask::change(&wants(wanted.clone()), &state);

            assert_eq!(change(registered(wanted.clone())), None);

            let register = change(ScheduledTaskState::NotRegistered).expect("a registration");
            assert_eq!(register.kind(), ChangeKind::Added);
            assert_eq!(
                register.to_string(),
                format!("ScheduledTask::Register({said})")
            );
            assert_eq!(
                operations(register),
                [format!("ScheduledTask::Register({said})")]
            );

            let other_side = if wanted == own() { machine() } else { own() };
            for found in [
                // A changed definition: other arguments, and another
                // program.
                registered(task("/c exit 1", wanted.runs)),
                registered(task("", wanted.runs)),
                registered(Task {
                    program: "c:\\windows\\system32\\cmd.exe".into(),
                    ..wanted.clone()
                }),
                registered(other_side),
                registered(task("/c exit 0", at_boot(Account::LocalSystem))),
                another(),
            ] {
                let over = change(found.clone()).unwrap_or_else(|| panic!("{found}: a change"));
                assert_eq!(over.kind(), ChangeKind::Modified, "{found}");
                assert_eq!(
                    over.to_string(),
                    format!("ScheduledTask::RegisterOver({said})"),
                    "{found}"
                );
                // The same call as a first registration.
                assert_eq!(
                    operations(over),
                    [format!("ScheduledTask::Register({said})")],
                    "{found}"
                );
            }
        }

        for sudo in [false, true] {
            let change = |state: ScheduledTaskState| ScheduledTask::change(&gone(sudo), &state);
            assert_eq!(change(ScheduledTaskState::NotRegistered), None);
            for found in [registered(own()), registered(machine()), another()] {
                let remove = change(found).expect("a removal");
                assert_eq!(remove.kind(), ChangeKind::Removed);
                assert_eq!(remove.to_string(), "ScheduledTask::Remove(lusid-test-task)");
                assert_eq!(
                    remove,
                    ScheduledTaskChange::Remove {
                        name: "lusid-test-task".into(),
                        sudo
                    }
                );
                assert_eq!(
                    operations(remove),
                    ["ScheduledTask::Delete(lusid-test-task)"]
                );
            }
        }
    }

    /// A task of the user's is the user's side's, for its probe and its
    /// change, and one of the machine's the machine's side's, and so is
    /// each one's operation.
    #[test]
    fn a_task_of_the_user_s_is_the_user_s_side_s_and_one_of_the_machine_s_the_machine_s() {
        for (atom, state, machine_s) in [
            (
                wants(task("", Runs::AtSignIn)),
                ScheduledTaskState::NotRegistered,
                false,
            ),
            (
                wants(task("", at_boot(Account::LocalSystem))),
                ScheduledTaskState::NotRegistered,
                true,
            ),
            (gone(false), another(), false),
            (gone(true), another(), true),
        ] {
            let change = ScheduledTask::change(&atom, &state).expect("a change");
            for operation in crate::key::leaves(ScheduledTask::operations(change)) {
                assert_eq!(operation.under_sudo(), machine_s, "{operation}");
            }
            assert_eq!(atom.sudo(), machine_s, "{atom}");
            let atom = Resource::ScheduledTask(atom);
            let UnderSudo { probe, change } = atom.under_sudo();
            assert_eq!((probe, change), (machine_s, machine_s), "{atom}");
            assert!(!atom.never_as_root(), "{atom}");
        }
    }

    fn each_item() -> [ScheduledTaskParams; 3] {
        let params = |sudo, task| ScheduledTaskParams {
            name: "lusid-test-task".into(),
            sudo,
            task,
        };
        [
            params(false, Some(task("", Runs::AtSignIn))),
            params(true, Some(task("", at_boot(Account::NetworkService)))),
            params(false, None),
        ]
    }

    #[test]
    fn a_scheduled_task_atom_is_a_plan_error_offline() {
        for params in each_item() {
            assert_eq!(
                crate::key::offline_answers::<ScheduledTask>(params),
                [Offline::PlanError]
            );
        }
    }

    #[test]
    fn a_scheduled_task_atom_fetches_nothing() {
        for params in each_item() {
            for atom in crate::key::leaves(ScheduledTask::resources(params)) {
                assert_eq!(ScheduledTask::fetch(&atom), crate::Fetch::Nothing);
            }
        }
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;

    /// A task that was not registered reads as made. One that was
    /// registered as wanted reads as found, and one registered as
    /// anything else as changed: lusid registered over it. An atom that
    /// wants the task gone is never made.
    #[test]
    fn a_task_that_was_not_registered_reads_as_made_and_one_lusid_registered_over_as_changed() {
        let wanted = wants(task("/c exit 0", Runs::AtSignIn));
        let first = |atom: &ScheduledTaskResource, state| ScheduledTask::first(atom, &state);
        assert_eq!(
            first(&wanted, ScheduledTaskState::NotRegistered),
            First::Thing(Did::Made)
        );
        assert_eq!(
            first(
                &wanted,
                ScheduledTaskState::Registered {
                    task: task("/c exit 0", Runs::AtSignIn)
                }
            ),
            First::Thing(Did::Found)
        );
        for found in [
            ScheduledTaskState::Registered {
                task: task("/c exit 1", Runs::AtSignIn),
            },
            ScheduledTaskState::Another {
                why: "it has 2 actions".into(),
            },
        ] {
            assert_eq!(first(&wanted, found), First::Thing(Did::Changed));
        }

        assert_eq!(
            first(
                &gone(false),
                ScheduledTaskState::Registered {
                    task: task("", Runs::AtSignIn)
                }
            ),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            first(&gone(false), ScheduledTaskState::NotRegistered),
            First::Thing(Did::Found)
        );
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;

    fn undo_of(key: &AtomKey, sudo: bool, first: First) -> Undo<ScheduledTaskResource> {
        ScheduledTask::undo(&Made {
            key,
            sudo,
            first,
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    /// A task lusid registered where none was is removed by the atom
    /// that wants it gone, on the side its item was, and that removal
    /// stops nothing: its one operation is the task's removal. A task
    /// lusid found, or registered over another, has no undo, and neither
    /// has a key that is no task's.
    #[test]
    fn the_undo_of_a_task_lusid_registered_removes_it_on_its_item_s_side_and_one_lusid_found_or_registered_over_stays()
     {
        let key = AtomKey::new("scheduled-task", "lusid-test-task");
        for sudo in [false, true] {
            let Undo::Remove(undo) = undo_of(&key, sudo, First::Thing(Did::Made)) else {
                panic!("a task lusid registered has an undo");
            };
            assert_eq!(undo, gone(sudo));
            assert_eq!(ScheduledTask::key(&undo, &""), key);
            assert_eq!(undo.sudo(), sudo);
            let found = ScheduledTaskState::Registered {
                task: task("", Runs::AtSignIn),
            };
            let change = ScheduledTask::change(&undo, &found).expect("a registered one goes");
            assert_eq!(change.kind(), ChangeKind::Removed);
            let operations = crate::key::leaves(ScheduledTask::operations(change));
            let said: Vec<String> = operations.iter().map(Operation::to_string).collect();
            assert_eq!(said, ["ScheduledTask::Delete(lusid-test-task)"]);
            assert_eq!(operations[0].under_sudo(), sudo);
            assert!(ScheduledTask::change(&undo, &ScheduledTaskState::NotRegistered).is_none());

            for did in [Did::Found, Did::Changed] {
                assert_eq!(undo_of(&key, sudo, First::Thing(did)), Undo::Wait);
            }
            let unit = First::Unit {
                enabling: Did::Made,
                starting: Some(Did::Made),
            };
            assert_eq!(undo_of(&key, sudo, unit), Undo::Wait);
        }
        for name in ["", "folder\\task", "a:b"] {
            let key = AtomKey::new("scheduled-task", name);
            assert_eq!(
                undo_of(&key, false, First::Thing(Did::Made)),
                Undo::Wait,
                "{name:?}"
            );
        }
        let aspect = key.clone().with_aspect("trigger");
        assert_eq!(undo_of(&aspect, false, First::Thing(Did::Made)), Undo::Wait);
        let scoped = key.in_scope(Scope::User);
        assert_eq!(undo_of(&scoped, false, First::Thing(Did::Made)), Undo::Wait);
        assert_eq!(ScheduledTask::undo_reach(), UndoReach::Beyond);
    }
}
