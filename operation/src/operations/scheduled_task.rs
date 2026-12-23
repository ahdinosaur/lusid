//! One task of a Windows machine's Task Scheduler, in the root folder of
//! its tree: read, registered and removed by the scheduler's own COM
//! interface, with no program started and no printed table read.
//!
//! - The probe is `ITaskService::Connect`, `ITaskService::GetFolder` and
//!   `ITaskFolder::GetTask`, then the getters of the task's definition. A
//!   read makes nothing.
//! - A task is registered by `ITaskFolder::RegisterTaskDefinition`, from a
//!   definition lusid builds: one program to start, one trigger, who it
//!   runs as, and three settings. No definition is read from a file.
//! - A task registered over one of its name takes its place, in the same
//!   call (`TASK_CREATE_OR_UPDATE`).
//! - It is removed by `ITaskFolder::DeleteTask`.
//!
//! A task lusid registers is one of two kinds ([`Runs`]), and no password
//! is stored for either:
//!
//! - **A user's**, which starts at that user's sign-in and runs as that
//!   user, in the session the sign-in made
//!   (`TASK_LOGON_INTERACTIVE_TOKEN`), with a standard user's rights.
//! - **The machine's**, which starts as the machine does and runs as one
//!   of the three accounts of Windows's own that have no password
//!   (`TASK_LOGON_SERVICE_ACCOUNT`).
//!
//! Each account is handed to the scheduler as its SID, never as a name: a
//! name is looked up, and a SID is itself.
//!
//! The pages read are Microsoft's. `W` is
//! `https://learn.microsoft.com/en-us/windows/win32/`, and `TS` its
//! specification of the scheduler's service,
//! `https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-tsch/`,
//! which says what the service does and nothing of the COM calls: that a
//! call here meets the same rule is inferred. What they say that this
//! module rests on:
//!
//! - Of `TASK_LOGON_INTERACTIVE_TOKEN`: "User must already be logged on.
//!   The task will be run only in an existing interactive session." Of
//!   `TASK_LOGON_SERVICE_ACCOUNT`: "Indicates that a Local System, Local
//!   Service, or Network Service account is being used as a security
//!   context to run the task." (`W/api/taskschd/ne-taskschd-task_logon_type`)
//! - Of a registration with no account beside the definition's: "the
//!   credentials specified in the RegisterTaskDefinition method will
//!   overwrite the credentials in the principal", so none is handed
//!   there. Of a standard user's: "you do not need to specify a password
//!   when registering the task if you register the task to run under the
//!   security context of your account and you use the S4U or interactive
//!   logon type." Of a run level: "If a task is registered using the
//!   Builtin\Administrator account or the Local System or Local Service
//!   accounts, then the RunLevel property will be ignored."
//!   (`W/taskschd/security-contexts-for-running-tasks`)
//! - Of who may register what: "Return E_ACCESSDENIED if the caller does
//!   not have administrative privileges on the server and the task has
//!   one of the following triggers: Boot trigger", and a "Logon trigger
//!   for "everyone" or any user other than the caller" (`TS`,
//!   SchRpcRegisterTask). "Only a member of the Administrators group can
//!   create a task with a boot trigger."
//!   (`W/api/taskschd/nn-taskschd-iboottrigger`)
//! - Of an account as a SID: a logon trigger's user is a "User name or
//!   SID" (`W/taskschd/logontrigger-userid`), and a principal's is, among
//!   its forms, "The SID string for the user's account" (`TS`, the
//!   principal's `UserId`). No page gives `S-1-5-18` for the system's
//!   account: a Windows 11 machine's own tasks name the three accounts
//!   as `S-1-5-18`, `S-1-5-19` and `S-1-5-20`.
//! - Of `TASK_CREATE_OR_UPDATE`: "The Task Scheduler service either
//!   registers the task as a new task or as an updated version if the
//!   task already exists." Of `TASK_VALIDATE_ONLY`: "The Task Scheduler
//!   service checks the syntax of the XML that describes the task but
//!   does not register the task." (`W/api/taskschd/ne-taskschd-task_creation`)
//! - Of a task's time limit: "By default, a task will be stopped 72 hours
//!   after it starts to run", and "A value of PT0S will enable the task
//!   to run indefinitely."
//!   (`W/api/taskschd/nf-taskschd-itasksettings-get_executiontimelimit`)
//!   Of a start on batteries, "The default is True" for a task that is
//!   not started there (`W/taskschd/tasksettings-disallowstartifonbatteries`),
//!   and two pages give two defaults for one that is stopped there. So
//!   lusid writes each of the three.
//! - Of an item of a task's triggers and of its actions: "Collections
//!   are 1-based." (`W/api/taskschd/nf-taskschd-itriggercollection-get_item`)
//! - Of a name: "A task name cannot begin or end with a space character"
//!   (`W/api/taskschd/nf-taskschd-itaskfolder-registertaskdefinition`),
//!   and a task "must conform to the rules for file names, not exceeding
//!   238 characters"
//!   (`https://learn.microsoft.com/en-us/windows-server/administration/windows-commands/schtasks-create`).
//! - Of a removal, the page of `schtasks /delete` alone: "This command
//!   doesn't delete the program that the task runs or interrupt a running
//!   program." No page read says what a registration over a task does to
//!   a program that task started.
//!
//! What two machines of Windows 11 gave, in a standard user's session over
//! SSH and in an administrator's, is with the tests: each reading in the
//! `read_on` of `lusid-resource`'s `scheduled_task`.
//!
//! The calls themselves are in a build for Windows alone. A plain function
//! that only they call is built there and for the tests of every system,
//! and every other one on every system.
//!
//! Note(cc): a registration that the scheduler takes with a warning reads
//! here as done. `RegisterTaskDefinition` has two such answers,
//! `SCHED_S_SOME_TRIGGERS_FAILED`, "The task is registered, but not all
//! specified triggers will start the task", and
//! `SCHED_S_BATCH_LOGON_PROBLEM`, and `windows` 0.62.2 gives its caller
//! the registered task and no status for either. Trigger: a machine that
//! gives one for a task of the two kinds here.
//!
//! Note(cc): the thin calls that read the SID of this process's account
//! (`Local`, `text_of` and `this_account`) are near what `lusid-apply`
//! holds in `src/alone.rs` for a run's lock. Trigger: a third reader of
//! that SID, which is when one copy in this crate serves all.
//!
//! Note(cc): a registration hands the scheduler no account beside the
//! definition's own, which an administrator's session took on a machine
//! of Windows 11. The call's page says it "returns error 80070534 when
//! called by the System account with the user parameter equal to NULL,
//! the password parameter equal to NULL, and the logonType parameter equal
//! to TASK_LOGON_SERVICE_ACCOUNT", and Microsoft's own example of a task
//! at the machine's start hands the account there. So a worker that runs
//! as the system's account may be refused a machine's task, by that
//! status. Trigger: a run as the system's account.

use std::{
    fmt::{self, Display},
    pin::Pin,
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncRead;
use tracing::info;

use lusid_ctx::Context;

pub use super::windows_service::Account;
use crate::sudo::{empty_stderr, empty_stdout};
use crate::{Offline, OperationType};

/// The status of a call that did what it was asked (`S_OK`).
#[cfg(any(windows, test))]
const DONE: u32 = 0;

/// The status of `ITaskFolder::GetTask` and of `ITaskFolder::DeleteTask`
/// for a name no task has: the system's "file not found" as a COM call
/// gives it.
pub const NOT_THERE: u32 = 0x8007_0002;

/// The status of a call handed something it does not take
/// (`E_INVALIDARG`).
#[cfg(windows)]
const NOT_VALID: u32 = 0x8007_0057;

/// An action that starts a program, as `TASK_ACTION_TYPE` numbers it
/// (`TASK_ACTION_EXEC`).
const A_PROGRAM: i32 = 0;

/// A trigger at the machine's start, as `TASK_TRIGGER_TYPE2` numbers it
/// (`TASK_TRIGGER_BOOT`).
const AT_BOOT: i32 = 8;

/// A trigger at a sign-in (`TASK_TRIGGER_LOGON`).
const AT_SIGN_IN: i32 = 9;

/// A task that runs in the session its user signed in to, as
/// `TASK_LOGON_TYPE` numbers it (`TASK_LOGON_INTERACTIVE_TOKEN`).
const IN_THE_USER_S_SESSION: i32 = 3;

/// A task that runs as an account of Windows's own
/// (`TASK_LOGON_SERVICE_ACCOUNT`).
const AS_AN_ACCOUNT_OF_WINDOWS_S: i32 = 5;

/// A task that runs with the least of its account's rights, as
/// `TASK_RUNLEVEL_TYPE` numbers it (`TASK_RUNLEVEL_LUA`).
const LEAST_RIGHTS: i32 = 0;

/// The time limit of a task that is never stopped for the time it has
/// run, as a task's settings hold it.
const NO_LIMIT: &str = "PT0S";

/// What a status of one of the calls says, for a line of an error. Each
/// number is as `windows` 0.62.2 holds it, which a test on Windows holds
/// this to.
pub fn said(status: u32) -> String {
    let words = match status {
        NOT_THERE => "it is not there",
        0x8007_0003 => "its folder is not there",
        0x8007_0005 => "access is denied",
        0x8007_0057 => "a parameter is not valid",
        0x8007_007B => "the name is not valid",
        0x8004_1310 => "the Task Scheduler could not find the account it is to run as",
        0x8004_1315 => "the Task Scheduler service is not running",
        0x8004_1318 => "its definition holds a value that is out of range",
        _ => return format!("Windows's error {status:#010X}"),
    };
    format!("{words} (Windows's error {status:#010X})")
}

/// Why `name` is no name of a task lusid holds, or `None` for one that
/// is: a task in the root folder of the scheduler's tree, by a name
/// Windows takes for a file ([`lusid_system::is_windows_name`]).
///
/// A `\` would name a folder of the tree, which lusid neither makes nor
/// removes. The scheduler keeps a task as a file of its name, under
/// `C:\Windows\System32\Tasks` on a machine of Windows 11, so a name no
/// file has is refused, a device's among them.
pub fn why_no_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("a task's name is one or more characters");
    }
    if name.encode_utf16().count() > 238 {
        return Some("a task's name is 238 characters at most");
    }
    if name.contains('\\') {
        return Some(
            "a task's name holds no `\\`, which would put it in a folder of the Task Scheduler's tree: lusid keeps a task in the root folder",
        );
    }
    if name.starts_with(' ') {
        return Some("a task's name starts with no space");
    }
    if !lusid_system::is_windows_name(name) {
        return Some(
            "a task's name is one Windows takes for a file, since it keeps a task as a file of its name: it holds none of `/ : * ? \" < > |` and no control character, ends with no space and no `.`, and is no device's name, as `CON`",
        );
    }
    None
}

/// Why `text` is no program and no arguments of a task, or `None` for
/// one that is: a text with no control character. A call of Windows
/// ends a text at a zero. What the scheduler reads back for a line
/// break, a tab or another was not read on a machine, and a text that
/// reads back as another than lusid wrote is registered over at every
/// apply.
///
/// Note(cc): a text that starts or ends with a space is taken, and what
/// the scheduler reads back for one was not read on a machine either.
/// Trigger: a task that is registered over at every apply.
pub fn why_no_text(text: &str) -> Option<&'static str> {
    text.contains(char::is_control).then_some(
        "it holds a control character, as a line break, a tab or a zero: Windows ends a text at a zero, and what the Task Scheduler reads back for another was not read",
    )
}

/// The SID of each of the three accounts, as text, as a Windows 11
/// machine's own tasks name them.
fn sid_of(account: Account) -> &'static str {
    match account {
        Account::LocalSystem => "S-1-5-18",
        Account::LocalService => "S-1-5-19",
        Account::NetworkService => "S-1-5-20",
    }
}

/// The account of the three that `sid` names, or `None` for any other.
fn account_of(sid: &str) -> Option<Account> {
    [
        Account::LocalSystem,
        Account::LocalService,
        Account::NetworkService,
    ]
    .into_iter()
    .find(|account| sid_of(*account).eq_ignore_ascii_case(sid))
}

/// When a task lusid registers starts, and as whom. No kind needs a
/// password stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Runs {
    /// At the sign-in of the user whose run registers it, as that user,
    /// in the session the sign-in made.
    AtSignIn,

    /// As the machine starts, as one of the three accounts of Windows's
    /// own that have no password.
    AtBoot { account: Account },
}

impl Runs {
    /// Whether a task that runs so is the machine's side's, which is
    /// what its item's `sudo: true` says: the one place that reads the
    /// side off a task.
    pub fn is_the_machine_s(self) -> bool {
        matches!(self, Runs::AtBoot { .. })
    }
}

impl Display for Runs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Runs::AtSignIn => write!(f, "at the user's sign-in"),
            Runs::AtBoot { account } => write!(f, "at the machine's start, as {account}"),
        }
    }
}

/// A task as lusid registers one: the program it starts, the arguments
/// the program is handed, and when it starts and as whom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    /// The program, as the task's action holds it: a path, or a name
    /// Windows finds.
    pub program: String,

    /// What follows the program on its command line, as one text. Empty
    /// for none.
    pub arguments: String,

    pub runs: Runs,
}

impl Display for Task {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Task {
            program,
            arguments,
            runs,
        } = self;
        write!(f, "program = {program}")?;
        if !arguments.is_empty() {
            write!(f, ", arguments = {arguments}")?;
        }
        write!(f, ", {runs}")
    }
}

/// An account as a task names it, and the SID Windows gives for that
/// name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Who {
    /// The text the task holds: a SID or a name, or nothing.
    pub written: String,

    /// The SID of the account the text names, or `None` where Windows
    /// finds no account by it.
    pub sid: Option<String>,
}

/// One trigger of a task that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundTrigger {
    /// Its `TASK_TRIGGER_TYPE2`.
    pub kind: i32,

    pub enabled: bool,

    /// Whose sign-in starts the task, for a trigger at a sign-in. One
    /// that names nobody is for any user's.
    pub user: Option<Who>,
}

/// One action of a task that was read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundAction {
    /// Its `TASK_ACTION_TYPE`.
    pub kind: i32,

    /// The program and its arguments, for an action that starts one.
    /// Each is empty for any other action.
    pub program: String,
    pub arguments: String,
}

/// What a registered task's definition holds, of what lusid writes of
/// one. Nothing else of the task is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// The account the task runs as.
    pub principal: Who,

    /// Its `TASK_LOGON_TYPE`.
    pub logon_type: i32,

    /// Its `TASK_RUNLEVEL_TYPE`.
    pub run_level: i32,

    pub triggers: Vec<FoundTrigger>,
    pub actions: Vec<FoundAction>,

    /// Whether the task is enabled, by its settings.
    pub enabled: bool,

    /// The time after which the scheduler stops the task, as its
    /// settings hold it.
    pub execution_time_limit: String,

    pub disallow_start_if_on_batteries: bool,
    pub stop_if_going_on_batteries: bool,

    /// The SID of the account the read was made as.
    pub read_as: String,
}

/// The task lusid would have registered for `found` to read back so, or
/// why `found` is no such task, in words for a person.
///
/// What is compared is everything lusid writes of a task but a
/// machine's task's run level: that it is enabled, its one action, its
/// one trigger, the account it runs as and how, and the three settings.
/// A task's other settings, its description, its author and its dates
/// are not read, so a task that differs from lusid's in those alone
/// reads as lusid's.
///
/// A task of the user's is one of the account the read was made as: its
/// account and its trigger's are held to that account by their SIDs.
///
/// A machine's task is held to no run level, the one thing lusid writes
/// that is not compared. Microsoft's page says Windows ignores it for
/// the system's account and for `LocalService`, and what a read gives
/// back for a task of the system's account was not read on a machine: a
/// level compared and read back as another would register the task over
/// at every apply. The page does not name `NetworkService`, so a task as
/// that account with its highest rights reads as lusid's too.
///
/// Note(cc): the three accounts are held to one rule. Trigger: a read on
/// a machine of what a task of each reads back as, which lets the level
/// be compared.
pub fn task_of(found: &Found) -> Result<Task, String> {
    if !found.enabled {
        return Err("it is disabled".to_owned());
    }
    let action = match found.actions.as_slice() {
        [action] if action.kind == A_PROGRAM => action,
        [_] => return Err("its action starts no program".to_owned()),
        actions => return Err(format!("it has {} actions", actions.len())),
    };
    let trigger = match found.triggers.as_slice() {
        [trigger] if trigger.enabled => trigger,
        [_] => return Err("its trigger is disabled".to_owned()),
        triggers => return Err(format!("it has {} triggers", triggers.len())),
    };
    if found.execution_time_limit != NO_LIMIT {
        return Err(format!(
            "it is stopped once it has run for `{}`",
            found.execution_time_limit
        ));
    }
    if found.disallow_start_if_on_batteries {
        return Err("it does not start on batteries".to_owned());
    }
    if found.stop_if_going_on_batteries {
        return Err("it is stopped where the machine goes on batteries".to_owned());
    }
    let named = |who: &Who| match who.written.is_empty() {
        true => "no account".to_owned(),
        false => format!("`{}`", who.written),
    };
    let runs = match trigger.kind {
        AT_SIGN_IN => {
            let is_the_reader_s = |who: &Who| {
                who.sid
                    .as_deref()
                    .is_some_and(|sid| sid.eq_ignore_ascii_case(&found.read_as))
            };
            if found.logon_type != IN_THE_USER_S_SESSION {
                return Err(
                    "it starts at a sign-in and does not run in the session of its user's own sign-in"
                        .to_owned(),
                );
            }
            if found.run_level != LEAST_RIGHTS {
                return Err("it runs with the highest rights of its account".to_owned());
            }
            if !is_the_reader_s(&found.principal) {
                return Err(format!(
                    "it runs as {}, another account than this run's",
                    named(&found.principal)
                ));
            }
            match &trigger.user {
                Some(user) if is_the_reader_s(user) => Runs::AtSignIn,
                Some(user) if user.written.is_empty() => {
                    return Err("it starts at any user's sign-in".to_owned());
                }
                Some(user) => {
                    return Err(format!(
                        "it starts at the sign-in of {}, another account than this run's",
                        named(user)
                    ));
                }
                None => return Err("its trigger names no sign-in".to_owned()),
            }
        }
        AT_BOOT => {
            let account = found.principal.sid.as_deref().and_then(account_of);
            match account {
                Some(account) if found.logon_type == AS_AN_ACCOUNT_OF_WINDOWS_S => {
                    Runs::AtBoot { account }
                }
                _ => {
                    return Err(format!(
                        "it starts as the machine does and runs as {}, which is none of `LocalSystem`, `LocalService` and `NetworkService` run as an account of Windows's own",
                        named(&found.principal)
                    ));
                }
            }
        }
        _ => return Err("it starts at neither a sign-in nor the machine's start".to_owned()),
    };
    Ok(Task {
        program: action.program.clone(),
        arguments: action.arguments.clone(),
        runs,
    })
}

/// What the calls of the probe gave for one name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    /// The account this process runs as could not be read, with this
    /// status.
    NoAccount(u32),

    /// The Task Scheduler gave this status to the start of COM, to the
    /// making of its service object or to `ITaskService::Connect`.
    NoScheduler(u32),

    /// The scheduler was reached, and `ITaskService::GetFolder` gave this
    /// status for the root folder.
    NoFolder(u32),

    /// The folder opened, and `ITaskFolder::GetTask` gave this status,
    /// and no task.
    NoTask(u32),

    /// The task opened, and a read of its definition gave this status.
    NoDefinition(u32),

    /// The task.
    Task(Found),
}

/// A read of a task that failed, so nothing says whether the task is
/// registered. The cause is the machine's.
#[derive(Error, Debug)]
pub enum ReadError {
    /// The account the run is of could not be read.
    #[error("could not read which account this run is of, to read the task `{name}`: {}", said(*.status))]
    Account { name: String, status: u32 },

    /// The scheduler was not reached.
    #[error("could not reach the Task Scheduler to read the task `{name}`: {}", said(*.status))]
    Scheduler { name: String, status: u32 },

    /// The root folder of the scheduler's tree did not open.
    #[error("could not open the root folder of the Task Scheduler to read the task `{name}`: {}", said(*.status))]
    Folder { name: String, status: u32 },

    /// `ITaskFolder::GetTask` gave a status that is neither the task nor
    /// "not there".
    #[error("could not open the task `{name}` to read it: {}", said(*.status))]
    Task { name: String, status: u32 },

    /// A read of the task's definition failed.
    #[error("could not read what the task `{name}` is registered as: {}", said(*.status))]
    Definition { name: String, status: u32 },

    /// The task that made the calls ended with no answer: it panicked,
    /// or the worker is going down.
    #[error("the read of the task `{name}` ended with no answer: {source}")]
    CallLost {
        name: String,
        #[source]
        source: tokio::task::JoinError,
    },

    /// The build is for another system, where no plan reaches a
    /// scheduled task.
    #[error("a scheduled task is read in a build for Windows alone")]
    NotBuiltForWindows,
}

/// What the machine holds of the task `name`: the calls of the probe,
/// which make and change nothing, off the run's own task, since each is
/// a call to another program, the Task Scheduler's service.
#[cfg(windows)]
pub async fn read(name: &str) -> Result<Reading, ReadError> {
    let read = name.to_owned();
    tokio::task::spawn_blocking(move || calls::read(&read))
        .await
        .map_err(|source| ReadError::CallLost {
            name: name.to_owned(),
            source,
        })
}

/// Every other system's case: refused, by name.
#[cfg(not(windows))]
pub async fn read(_name: &str) -> Result<Reading, ReadError> {
    Err(ReadError::NotBuiltForWindows)
}

/// Operations against the Task Scheduler, each over one task.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScheduledTaskOperation {
    /// Register the task, in place of any of its name. lusid starts
    /// nothing, and stops nothing a task of the name started.
    Register { name: String, task: Task },

    /// Remove the task. One that is not there is as wanted. lusid stops
    /// nothing it started. `sudo` says whose side the removal is.
    Delete { name: String, sudo: bool },
}

impl ScheduledTaskOperation {
    /// The task the operation is on.
    pub fn name(&self) -> &str {
        match self {
            ScheduledTaskOperation::Register { name, .. }
            | ScheduledTaskOperation::Delete { name, .. } => name,
        }
    }

    /// Whether the operation is the machine's side's: a task that starts
    /// as the machine does is an administrator's to register and to
    /// remove. It starts no `sudo` on Windows, where an administrator's
    /// worker holds the rights from its start.
    pub fn under_sudo(&self) -> bool {
        match self {
            ScheduledTaskOperation::Register { task, .. } => task.runs.is_the_machine_s(),
            ScheduledTaskOperation::Delete { sudo, .. } => *sudo,
        }
    }
}

impl Display for ScheduledTaskOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ScheduledTaskOperation::Register { name, task } => {
                write!(f, "ScheduledTask::Register({name}, {task})")
            }
            ScheduledTaskOperation::Delete { name, .. } => {
                write!(f, "ScheduledTask::Delete({name})")
            }
        }
    }
}

/// What the calls of one operation gave: the status of the first call
/// that did not do what it was asked, or of the last where each did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(windows, test))]
enum Took {
    /// The account this process runs as could not be read.
    NoAccount(u32),

    /// The scheduler was not reached.
    NoScheduler(u32),

    /// The root folder did not open.
    NoFolder(u32),

    /// A call that builds the task's definition gave this status, and
    /// nothing was registered.
    NotDescribed(u32),

    /// The call that is the operation itself gave this status:
    /// `RegisterTaskDefinition` or `DeleteTask`.
    Called(u32),
}

#[derive(Error, Debug)]
pub enum ScheduledTaskApplyError {
    /// The account the run is of could not be read.
    #[error("could not read which account this run is of, to {did} the task `{name}`: {}", said(*.status))]
    Account {
        name: String,
        did: &'static str,
        status: u32,
    },

    /// The scheduler was not reached.
    #[error("could not reach the Task Scheduler to {did} the task `{name}`: {}", said(*.status))]
    Scheduler {
        name: String,
        did: &'static str,
        status: u32,
    },

    /// The root folder of the scheduler's tree did not open.
    #[error("could not open the root folder of the Task Scheduler to {did} the task `{name}`: {}", said(*.status))]
    Folder {
        name: String,
        did: &'static str,
        status: u32,
    },

    /// The scheduler refused a part of the definition lusid built.
    #[error("could not describe the task `{name}` to the Task Scheduler: {}", said(*.status))]
    Described { name: String, status: u32 },

    /// The scheduler refused the change itself. A status of
    /// `0x80070005` is a run with no right to it: a standard user's, of
    /// a task that is another account's or the machine's.
    #[error("could not {did} the task `{name}`: {}", said(*.status))]
    Refused {
        name: String,
        did: &'static str,
        status: u32,
    },

    /// The task that made the calls ended with no answer: it panicked,
    /// or the worker is going down.
    #[error("the call to {did} the task `{name}` ended with no answer: {source}")]
    CallLost {
        name: String,
        did: &'static str,
        #[source]
        source: tokio::task::JoinError,
    },

    /// The build is for another system, where no plan reaches a
    /// scheduled task.
    #[error("a scheduled task is changed in a build for Windows alone")]
    NotBuiltForWindows,
}

/// The word of what `operation` does to its task, for an error.
#[cfg(any(windows, test))]
fn did(operation: &ScheduledTaskOperation) -> &'static str {
    match operation {
        ScheduledTaskOperation::Register { .. } => "register",
        ScheduledTaskOperation::Delete { .. } => "remove",
    }
}

/// What became of `operation`, whose calls gave `took`: done, or the
/// error of the call that failed. A removal of a task that is not there
/// is done: it is the end the operation was for.
#[cfg(any(windows, test))]
fn came_of(operation: &ScheduledTaskOperation, took: Took) -> Result<(), ScheduledTaskApplyError> {
    let (name, did) = (operation.name().to_owned(), did(operation));
    match (operation, took) {
        (_, Took::Called(DONE)) => Ok(()),
        (ScheduledTaskOperation::Delete { .. }, Took::Called(NOT_THERE)) => Ok(()),
        (_, Took::NoAccount(status)) => Err(ScheduledTaskApplyError::Account { name, did, status }),
        (_, Took::NoScheduler(status)) => {
            Err(ScheduledTaskApplyError::Scheduler { name, did, status })
        }
        (_, Took::NoFolder(status)) => Err(ScheduledTaskApplyError::Folder { name, did, status }),
        (_, Took::NotDescribed(status)) => Err(ScheduledTaskApplyError::Described { name, status }),
        (_, Took::Called(status)) => Err(ScheduledTaskApplyError::Refused { name, did, status }),
    }
}

/// Make the calls of `operation`, off the run's own task: each is a call
/// to another program, the Task Scheduler's service, and on the run's
/// task nothing else of the run would move until it answers, a cancel's
/// line among it.
#[cfg(windows)]
async fn take(operation: ScheduledTaskOperation) -> Result<(), ScheduledTaskApplyError> {
    let called = operation.clone();
    let took = tokio::task::spawn_blocking(move || calls::take(&called, calls::Register::ForReal))
        .await
        .map_err(|source| ScheduledTaskApplyError::CallLost {
            name: operation.name().to_owned(),
            did: did(&operation),
            source,
        })?;
    came_of(&operation, took)
}

/// Every other system's case: refused, by name.
#[cfg(not(windows))]
async fn take(_operation: ScheduledTaskOperation) -> Result<(), ScheduledTaskApplyError> {
    Err(ScheduledTaskApplyError::NotBuiltForWindows)
}

#[derive(Debug, Clone)]
pub struct ScheduledTask;

#[async_trait]
impl OperationType for ScheduledTask {
    type Operation = ScheduledTaskOperation;

    /// A machine that is not booted has no Task Scheduler to ask.
    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    /// Each operation is one task's, so there is nothing to merge.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = ScheduledTaskApplyError;
    type ApplyStdout = Pin<Box<dyn AsyncRead + Send + 'static>>;
    type ApplyStderr = Pin<Box<dyn AsyncRead + Send + 'static>>;

    /// The worker's own calls, with no program started: the scheduler
    /// holds each caller to its own rights.
    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[scheduled-task] {operation}");
        Ok((
            Box::pin(take(operation.clone())),
            empty_stdout(),
            empty_stderr(),
        ))
    }
}

/// The calls themselves, each kept thin: what is decided from what one
/// gave is a plain function above.
#[cfg(windows)]
mod calls {
    use std::ptr::null_mut;

    use windows::{
        Win32::{
            Foundation::{VARIANT_BOOL, VARIANT_FALSE, VARIANT_TRUE},
            System::{
                Com::{
                    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
                    CoUninitialize,
                },
                TaskScheduler::{
                    IExecAction, ILogonTrigger, IRegisteredTask, ITaskDefinition, ITaskFolder,
                    ITaskService, TASK_ACTION_EXEC, TASK_ACTION_TYPE, TASK_CREATE_OR_UPDATE,
                    TASK_LOGON_INTERACTIVE_TOKEN, TASK_LOGON_SERVICE_ACCOUNT, TASK_LOGON_TYPE,
                    TASK_RUNLEVEL_LUA, TASK_RUNLEVEL_TYPE, TASK_TRIGGER_BOOT, TASK_TRIGGER_LOGON,
                    TASK_TRIGGER_TYPE2, TaskScheduler,
                },
                Variant::VARIANT,
            },
        },
        core::{BSTR, HRESULT, Interface},
    };
    use windows_sys::Win32::{
        Foundation::{CloseHandle, GetLastError, HANDLE, LocalFree},
        Security::{
            Authorization::{ConvertSidToStringSidW, ConvertStringSidToSidW},
            GetTokenInformation, LookupAccountNameW, PSID, TOKEN_QUERY, TOKEN_USER, TokenUser,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };

    use super::{
        DONE, Found, FoundAction, FoundTrigger, NO_LIMIT, NOT_VALID, Reading, Runs,
        ScheduledTaskOperation, Task, Took, Who, sid_of,
    };
    use crate::operations::wide;

    /// The status a failed call of the scheduler's gave.
    fn status(error: windows::core::Error) -> u32 {
        error.code().0.cast_unsigned()
    }

    /// This thread's last error, as a COM call would give it
    /// (`HRESULT_FROM_WIN32`).
    fn last_error() -> u32 {
        // SAFETY: the call reads this thread's last error and nothing
        // else.
        0x8007_0000 | (unsafe { GetLastError() } & 0xFFFF)
    }

    /// COM on this thread, from its start to this guard's drop. Every
    /// interface of the scheduler's is dropped before the guard is.
    struct Com;

    impl Com {
        fn start() -> Result<Com, u32> {
            // SAFETY: the call takes no pointer, and is undone on this
            // thread as the guard is dropped.
            let started = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
            match started.is_ok() {
                true => Ok(Com),
                false => Err(started.0.cast_unsigned()),
            }
        }
    }

    impl Drop for Com {
        fn drop(&mut self) {
            // SAFETY: the one `CoInitializeEx` of this guard succeeded on
            // this thread, and this is its one undoing.
            unsafe { CoUninitialize() };
        }
    }

    /// This machine's Task Scheduler, connected to as the process's own
    /// account.
    fn scheduler() -> Result<ITaskService, u32> {
        // SAFETY: COM is started on this thread, and the class and the
        // interface are the scheduler's own.
        let service: ITaskService =
            unsafe { CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER) }
                .map_err(status)?;
        let none = VARIANT::default;
        // SAFETY: each argument is an empty value, which names this
        // machine and this process's account.
        unsafe { service.Connect(&none(), &none(), &none(), &none()) }.map_err(status)?;
        Ok(service)
    }

    /// The root folder of the scheduler's tree.
    fn root(service: &ITaskService) -> Result<ITaskFolder, u32> {
        // SAFETY: the service is connected.
        unsafe { service.GetFolder(&BSTR::from("\\")) }.map_err(status)
    }

    /// Memory the system allocated for a call's answer, given back with
    /// `LocalFree` as this is dropped.
    struct Local(*mut core::ffi::c_void);

    impl Drop for Local {
        fn drop(&mut self) {
            // SAFETY: the pointer came from a call that says its answer
            // is freed with `LocalFree`, and is freed here once.
            unsafe { LocalFree(self.0) };
        }
    }

    /// `sid` as text.
    ///
    /// # Safety
    ///
    /// `sid` points to a valid SID that lives through the call.
    unsafe fn text_of(sid: PSID) -> Option<String> {
        let mut text = null_mut();
        // SAFETY: `sid` is a valid SID by this function's contract, and
        // `text` is where the call writes its answer's address.
        if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
            return None;
        }
        let _freed = Local(text.cast());
        // SAFETY: the call succeeded, so `text` is a string of 16-bit
        // units that ends in a zero, which is as far as this reads.
        let units = unsafe {
            let mut len = 0;
            while *text.add(len) != 0 {
                len += 1;
            }
            std::slice::from_raw_parts(text, len)
        };
        Some(String::from_utf16_lossy(units))
    }

    /// The SID of the account this process runs as, as text: the user of
    /// its token.
    fn this_account() -> Result<String, u32> {
        let mut token: HANDLE = null_mut();
        // SAFETY: the process's own handle needs no closing, and `token`
        // is where the call writes the token's handle.
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return Err(last_error());
        }
        let account = (|| {
            let mut len = 0;
            // SAFETY: a call with no buffer writes only the length it
            // needs, into `len`. It fails, and that length is what is
            // read.
            unsafe { GetTokenInformation(token, TokenUser, null_mut(), 0, &mut len) };
            // Of `u64`s, so that the buffer is aligned for the pointer a
            // `TOKEN_USER` begins with.
            let mut buffer = vec![0u64; (len as usize).div_ceil(size_of::<u64>())];
            // SAFETY: `buffer` holds at least `len` bytes, which the call
            // may write.
            let read = unsafe {
                GetTokenInformation(token, TokenUser, buffer.as_mut_ptr().cast(), len, &mut len)
            };
            if read == 0 || buffer.is_empty() {
                return Err(last_error());
            }
            // SAFETY: the call succeeded, so the buffer begins with a
            // `TOKEN_USER` whose SID lies in the buffer too, which lives
            // to the end of this closure.
            unsafe { text_of((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid) }
                .ok_or_else(last_error)
        })();
        // SAFETY: `token` is the open handle `OpenProcessToken` gave,
        // which nothing else owns and nothing uses after.
        unsafe { CloseHandle(token) };
        account
    }

    /// The status of `LookupAccountNameW` for a name no account has
    /// (`ERROR_NONE_MAPPED`), as a COM call would give it.
    const NO_SUCH_ACCOUNT: u32 = 0x8007_0534;

    /// The SID of the account `written` names, as text: `written` itself
    /// where it is a SID, and else what Windows finds by the name.
    /// `None` for no text, and for a name no account has. Any other
    /// answer of the lookup is its status: a lookup that failed says
    /// nothing of whose the task is.
    ///
    /// Only a text that starts as a SID does is read as one: Windows
    /// reads a SID from two letters too, as `BA`, which an account may
    /// be named.
    pub fn sid_of_the_account(written: &str) -> Result<Option<String>, u32> {
        let Some(name) = wide(written).filter(|_| !written.is_empty()) else {
            return Ok(None);
        };
        let starts_as_a_sid = written
            .get(..4)
            .is_some_and(|head| head.eq_ignore_ascii_case("S-1-"));
        if starts_as_a_sid {
            let mut sid: PSID = null_mut();
            // SAFETY: `name` ends in a zero and lives through the call,
            // and `sid` is where the call writes the address of what it
            // allocates.
            if unsafe { ConvertStringSidToSidW(name.as_ptr(), &mut sid) } != 0 {
                let _freed = Local(sid);
                // SAFETY: the call succeeded, so `sid` is a valid SID
                // until `_freed` is dropped.
                return unsafe { text_of(sid) }.map(Some).ok_or_else(last_error);
            }
        }
        // The most bytes of a SID, `SECURITY_MAX_SID_SIZE`, in whole
        // `u64`s, and a domain's name of any length Windows gives one.
        let mut sid = [0u64; 68usize.div_ceil(size_of::<u64>())];
        let mut sid_size = size_of_val(&sid) as u32;
        let mut domain = [0u16; 512];
        let mut domain_length = domain.len() as u32;
        let mut kind = 0;
        // SAFETY: no machine is named, which is this one. `name` ends in
        // a zero, and each buffer is as long as the call is told it may
        // write.
        let found = unsafe {
            LookupAccountNameW(
                std::ptr::null(),
                name.as_ptr(),
                sid.as_mut_ptr().cast(),
                &mut sid_size,
                domain.as_mut_ptr(),
                &mut domain_length,
                &mut kind,
            )
        };
        if found == 0 {
            return match last_error() {
                NO_SUCH_ACCOUNT => Ok(None),
                status => Err(status),
            };
        }
        // SAFETY: the call succeeded, so the buffer holds a valid SID.
        unsafe { text_of(sid.as_mut_ptr().cast()) }
            .map(Some)
            .ok_or_else(last_error)
    }

    /// The account a task names as `written`, with its SID, or the
    /// status of the lookup that failed, as an error of the read.
    fn who(written: &BSTR) -> windows::core::Result<Who> {
        let written = String::from_utf16_lossy(written);
        let sid = sid_of_the_account(&written)
            .map_err(|status| windows::core::Error::from_hresult(HRESULT(status.cast_signed())))?;
        Ok(Who { written, sid })
    }

    /// The scheduler and the root folder of its tree, with COM on this
    /// thread for as long as either is held: the fields are dropped in
    /// this order, so COM ends last.
    struct Reached {
        folder: ITaskFolder,
        service: ITaskService,
        _com: Com,
    }

    /// Why the scheduler's root folder was not reached.
    enum NotReached {
        /// COM did not start, or the scheduler did not answer.
        Scheduler(u32),

        /// The root folder did not open.
        Folder(u32),
    }

    fn reached() -> Result<Reached, NotReached> {
        let com = Com::start().map_err(NotReached::Scheduler)?;
        let service = scheduler().map_err(NotReached::Scheduler)?;
        let folder = root(&service).map_err(NotReached::Folder)?;
        Ok(Reached {
            folder,
            service,
            _com: com,
        })
    }

    /// [`super::read`]. A name that holds a zero is answered as Windows
    /// answers what it does not take, with no call made of the text
    /// before the zero, which may name another task.
    pub fn read(name: &str) -> Reading {
        if name.contains('\0') {
            return Reading::NoTask(NOT_VALID);
        }
        let read_as = match this_account() {
            Ok(read_as) => read_as,
            Err(status) => return Reading::NoAccount(status),
        };
        let reached = match reached() {
            Ok(reached) => reached,
            Err(NotReached::Scheduler(status)) => return Reading::NoScheduler(status),
            Err(NotReached::Folder(status)) => return Reading::NoFolder(status),
        };
        // SAFETY: the folder is open.
        let task = match unsafe { reached.folder.GetTask(&BSTR::from(name)) } {
            Ok(task) => task,
            Err(error) => return Reading::NoTask(status(error)),
        };
        match found(&task, read_as) {
            Ok(found) => Reading::Task(found),
            Err(error) => Reading::NoDefinition(status(error)),
        }
    }

    /// What `task`'s definition holds, by its getters. A collection's
    /// items are numbered from one.
    fn found(task: &IRegisteredTask, read_as: String) -> windows::core::Result<Found> {
        // SAFETY: the task is one the scheduler gave, each getter is
        // handed a place of its value's own type to write, and each
        // interface asked for is one its trigger's or its action's type
        // says it is.
        unsafe {
            let definition = task.Definition()?;

            let principal = definition.Principal()?;
            let mut user = BSTR::new();
            principal.UserId(&mut user)?;
            let mut logon_type = TASK_LOGON_TYPE::default();
            principal.LogonType(&mut logon_type)?;
            let mut run_level = TASK_RUNLEVEL_TYPE::default();
            principal.RunLevel(&mut run_level)?;

            let collection = definition.Triggers()?;
            let mut count = 0;
            collection.Count(&mut count)?;
            let mut triggers = Vec::new();
            for index in 1..=count {
                let trigger = collection.get_Item(index)?;
                let mut kind = TASK_TRIGGER_TYPE2::default();
                trigger.Type(&mut kind)?;
                let mut enabled = VARIANT_BOOL::default();
                trigger.Enabled(&mut enabled)?;
                let user = match kind == TASK_TRIGGER_LOGON {
                    true => {
                        let mut user = BSTR::new();
                        trigger.cast::<ILogonTrigger>()?.UserId(&mut user)?;
                        Some(who(&user)?)
                    }
                    false => None,
                };
                triggers.push(FoundTrigger {
                    kind: kind.0,
                    enabled: enabled.as_bool(),
                    user,
                });
            }

            let collection = definition.Actions()?;
            let mut count = 0;
            collection.Count(&mut count)?;
            let mut actions = Vec::new();
            for index in 1..=count {
                let action = collection.get_Item(index)?;
                let mut kind = TASK_ACTION_TYPE::default();
                action.Type(&mut kind)?;
                let (mut program, mut arguments) = (BSTR::new(), BSTR::new());
                if kind == TASK_ACTION_EXEC {
                    let exec = action.cast::<IExecAction>()?;
                    exec.Path(&mut program)?;
                    exec.Arguments(&mut arguments)?;
                }
                actions.push(FoundAction {
                    kind: kind.0,
                    program: String::from_utf16_lossy(&program),
                    arguments: String::from_utf16_lossy(&arguments),
                });
            }

            let settings = definition.Settings()?;
            let mut enabled = VARIANT_BOOL::default();
            settings.Enabled(&mut enabled)?;
            let mut limit = BSTR::new();
            settings.ExecutionTimeLimit(&mut limit)?;
            let mut disallow_start = VARIANT_BOOL::default();
            settings.DisallowStartIfOnBatteries(&mut disallow_start)?;
            let mut stop = VARIANT_BOOL::default();
            settings.StopIfGoingOnBatteries(&mut stop)?;

            Ok(Found {
                principal: who(&user)?,
                logon_type: logon_type.0,
                run_level: run_level.0,
                triggers,
                actions,
                enabled: enabled.as_bool(),
                execution_time_limit: String::from_utf16_lossy(&limit),
                disallow_start_if_on_batteries: disallow_start.as_bool(),
                stop_if_going_on_batteries: stop.as_bool(),
                read_as,
            })
        }
    }

    /// Whether a registration is made, or only held to what the
    /// scheduler takes.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Register {
        /// The task is registered.
        ForReal,

        /// The scheduler checks the definition and registers nothing
        /// (`TASK_VALIDATE_ONLY`).
        #[cfg(test)]
        CheckedAlone,
    }

    /// The calls of `operation`. A text that holds a zero is answered as
    /// Windows answers what it does not take, with no call made.
    pub fn take(operation: &ScheduledTaskOperation, register: Register) -> Took {
        let texts: &[&str] = match operation {
            ScheduledTaskOperation::Register { name, task } => {
                &[name, &task.program, &task.arguments]
            }
            ScheduledTaskOperation::Delete { name, .. } => &[name],
        };
        if texts.iter().any(|text| text.contains('\0')) {
            return Took::Called(NOT_VALID);
        }
        match operation {
            ScheduledTaskOperation::Register { name, task } => {
                // A user's task names the account this process runs as.
                let who = match task.runs {
                    Runs::AtSignIn => match this_account() {
                        Ok(sid) => sid,
                        Err(status) => return Took::NoAccount(status),
                    },
                    Runs::AtBoot { account } => sid_of(account).to_owned(),
                };
                let reached = match reached() {
                    Ok(reached) => reached,
                    Err(not_reached) => return not_reached.into(),
                };
                let definition = match described(&reached.service, task, &who) {
                    Ok(definition) => definition,
                    Err(error) => return Took::NotDescribed(status(error)),
                };
                let flags = match register {
                    Register::ForReal => TASK_CREATE_OR_UPDATE,
                    #[cfg(test)]
                    Register::CheckedAlone => {
                        windows::Win32::System::TaskScheduler::TASK_VALIDATE_ONLY
                    }
                };
                // SAFETY: the folder is open and the definition is one
                // this service made. No account and no password is
                // handed beside the definition's own, and an empty
                // access list, as Microsoft's examples hand one.
                let registered = unsafe {
                    reached.folder.RegisterTaskDefinition(
                        &BSTR::from(name.as_str()),
                        &definition,
                        flags.0,
                        &VARIANT::default(),
                        &VARIANT::default(),
                        logon_type_of(task.runs),
                        &VARIANT::from(""),
                    )
                };
                Took::Called(registered.map_or_else(status, |_| DONE))
            }
            ScheduledTaskOperation::Delete { name, .. } => {
                let reached = match reached() {
                    Ok(reached) => reached,
                    Err(not_reached) => return not_reached.into(),
                };
                // SAFETY: the folder is open, and the call takes no
                // flag.
                let deleted = unsafe { reached.folder.DeleteTask(&BSTR::from(name.as_str()), 0) };
                Took::Called(deleted.map_or_else(status, |()| DONE))
            }
        }
    }

    impl From<NotReached> for Took {
        fn from(not_reached: NotReached) -> Self {
            match not_reached {
                NotReached::Scheduler(status) => Took::NoScheduler(status),
                NotReached::Folder(status) => Took::NoFolder(status),
            }
        }
    }

    fn logon_type_of(runs: Runs) -> TASK_LOGON_TYPE {
        match runs {
            Runs::AtSignIn => TASK_LOGON_INTERACTIVE_TOKEN,
            Runs::AtBoot { .. } => TASK_LOGON_SERVICE_ACCOUNT,
        }
    }

    /// The definition of `task`, to run as the account whose SID is
    /// `who`: every part of it that [`super::task_of`] reads back.
    fn described(
        service: &ITaskService,
        task: &Task,
        who: &str,
    ) -> windows::core::Result<ITaskDefinition> {
        let who = BSTR::from(who);
        // SAFETY: the service is connected, each setter is handed a
        // value of its own type, and each interface asked for is the
        // one of the kind just made.
        unsafe {
            let definition = service.NewTask(0)?;

            let principal = definition.Principal()?;
            principal.SetUserId(&who)?;
            principal.SetLogonType(logon_type_of(task.runs))?;
            principal.SetRunLevel(TASK_RUNLEVEL_LUA)?;

            let triggers = definition.Triggers()?;
            match task.runs {
                Runs::AtSignIn => triggers
                    .Create(TASK_TRIGGER_LOGON)?
                    .cast::<ILogonTrigger>()?
                    .SetUserId(&who)?,
                Runs::AtBoot { .. } => {
                    triggers.Create(TASK_TRIGGER_BOOT)?;
                }
            }

            let action = definition
                .Actions()?
                .Create(TASK_ACTION_EXEC)?
                .cast::<IExecAction>()?;
            action.SetPath(&BSTR::from(task.program.as_str()))?;
            action.SetArguments(&BSTR::from(task.arguments.as_str()))?;

            let settings = definition.Settings()?;
            settings.SetEnabled(VARIANT_TRUE)?;
            settings.SetExecutionTimeLimit(&BSTR::from(NO_LIMIT))?;
            settings.SetDisallowStartIfOnBatteries(VARIANT_FALSE)?;
            settings.SetStopIfGoingOnBatteries(VARIANT_FALSE)?;

            Ok(definition)
        }
    }

    /// For a test on Windows: hold lusid's definition of `task` to what
    /// this machine's scheduler takes, and register nothing.
    #[cfg(test)]
    pub fn checked_alone(name: &str, task: Task) -> Took {
        let operation = ScheduledTaskOperation::Register {
            name: name.to_owned(),
            task,
        };
        take(&operation, Register::CheckedAlone)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn register(runs: Runs) -> ScheduledTaskOperation {
        ScheduledTaskOperation::Register {
            name: "lusid-test-task".to_owned(),
            task: Task {
                program: "C:\\Windows\\System32\\cmd.exe".to_owned(),
                arguments: "/c exit 0".to_owned(),
                runs,
            },
        }
    }

    fn delete(sudo: bool) -> ScheduledTaskOperation {
        ScheduledTaskOperation::Delete {
            name: "lusid-test-task".to_owned(),
            sudo,
        }
    }

    fn at_boot() -> Runs {
        Runs::AtBoot {
            account: Account::LocalService,
        }
    }

    #[test]
    fn a_task_s_name_is_one_of_the_root_folder_that_windows_takes_for_a_file() {
        for name in [
            "lusid-test-task",
            "OneDrive Startup Task-S-1-5-21-1-2-3-1003",
            "a",
            "x".repeat(238).as_str(),
            "üben",
        ] {
            assert_eq!(why_no_name(name), None, "{name}");
        }
        for name in [
            "",
            "x".repeat(239).as_str(),
            "\\lusid-test-task",
            "lusid\\test-task",
            "lusid/test-task",
            "lusid:test",
            "lusid*",
            "lusid?",
            "lusid\"task\"",
            "<lusid>",
            "lusid|task",
            "lusid\ttask",
            "lusid\0task",
            " lusid",
            "lusid ",
            "lusid.",
            "..",
            "CON",
            "nul.txt",
            "COM1",
        ] {
            assert!(why_no_name(name).is_some(), "{name:?}");
        }
        assert_eq!(why_no_text("C:\\Program Files\\x.exe --flag \"a b\""), None);
        for text in ["a\0b", "a\nb", "a\r\nb", "a\tb", "\u{7f}"] {
            assert!(why_no_text(text).is_some(), "{text:?}");
        }
    }

    #[test]
    fn each_of_the_three_accounts_has_its_sid_and_is_read_back_from_it_in_any_case() {
        assert_eq!(sid_of(Account::LocalSystem), "S-1-5-18");
        assert_eq!(sid_of(Account::LocalService), "S-1-5-19");
        assert_eq!(sid_of(Account::NetworkService), "S-1-5-20");
        assert_eq!(account_of("S-1-5-18"), Some(Account::LocalSystem));
        assert_eq!(account_of("s-1-5-19"), Some(Account::LocalService));
        assert_eq!(account_of("S-1-5-20"), Some(Account::NetworkService));
        // The administrators' group, and an account of a machine's own.
        assert_eq!(account_of("S-1-5-32-544"), None);
        assert_eq!(account_of("S-1-5-21-1-2-3-1003"), None);
        assert_eq!(account_of(""), None);
    }

    #[test]
    fn each_operation_ends_well_or_names_the_call_windows_refused() {
        let said = |operation: &ScheduledTaskOperation, took| {
            came_of(operation, took).map_err(|error| error.to_string())
        };
        for operation in [register(Runs::AtSignIn), register(at_boot()), delete(false)] {
            assert_eq!(said(&operation, Took::Called(DONE)), Ok(()));
        }
        // A removal of a task that is not there is done, and a
        // registration that says so is refused.
        assert_eq!(said(&delete(true), Took::Called(NOT_THERE)), Ok(()));
        assert_eq!(
            said(&register(Runs::AtSignIn), Took::Called(NOT_THERE)),
            Err(
                "could not register the task `lusid-test-task`: it is not there (Windows's error 0x80070002)"
                    .to_owned()
            )
        );
        assert_eq!(
            said(&register(at_boot()), Took::Called(0x8007_0005)),
            Err(
                "could not register the task `lusid-test-task`: access is denied (Windows's error 0x80070005)"
                    .to_owned()
            )
        );
        assert_eq!(
            said(&delete(false), Took::Called(0x8007_0005)),
            Err(
                "could not remove the task `lusid-test-task`: access is denied (Windows's error 0x80070005)"
                    .to_owned()
            )
        );
        assert_eq!(
            said(&register(Runs::AtSignIn), Took::NoAccount(0x8007_0005)),
            Err(
                "could not read which account this run is of, to register the task `lusid-test-task`: access is denied (Windows's error 0x80070005)"
                    .to_owned()
            )
        );
        assert_eq!(
            said(&delete(false), Took::NoScheduler(0x8004_1315)),
            Err(
                "could not reach the Task Scheduler to remove the task `lusid-test-task`: the Task Scheduler service is not running (Windows's error 0x80041315)"
                    .to_owned()
            )
        );
        assert_eq!(
            said(&delete(false), Took::NoFolder(0x8007_0003)),
            Err(
                "could not open the root folder of the Task Scheduler to remove the task `lusid-test-task`: its folder is not there (Windows's error 0x80070003)"
                    .to_owned()
            )
        );
        assert_eq!(
            said(&register(at_boot()), Took::NotDescribed(0x8004_1318)),
            Err(
                "could not describe the task `lusid-test-task` to the Task Scheduler: its definition holds a value that is out of range (Windows's error 0x80041318)"
                    .to_owned()
            )
        );
        // A status with no words of its own is said by its number.
        assert_eq!(
            said(&delete(false), Took::Called(0x8000_4005)),
            Err(
                "could not remove the task `lusid-test-task`: Windows's error 0x80004005"
                    .to_owned()
            )
        );
    }

    #[test]
    fn each_operation_on_a_task_says_what_it_does_and_whose_side_it_is() {
        assert_eq!(
            register(Runs::AtSignIn).to_string(),
            "ScheduledTask::Register(lusid-test-task, program = C:\\Windows\\System32\\cmd.exe, arguments = /c exit 0, at the user's sign-in)"
        );
        assert_eq!(
            register(at_boot()).to_string(),
            "ScheduledTask::Register(lusid-test-task, program = C:\\Windows\\System32\\cmd.exe, arguments = /c exit 0, at the machine's start, as LocalService)"
        );
        assert_eq!(
            ScheduledTaskOperation::Register {
                name: "lusid-test-task".to_owned(),
                task: Task {
                    program: "notepad.exe".to_owned(),
                    arguments: String::new(),
                    runs: Runs::AtSignIn,
                },
            }
            .to_string(),
            "ScheduledTask::Register(lusid-test-task, program = notepad.exe, at the user's sign-in)"
        );
        assert_eq!(
            delete(false).to_string(),
            "ScheduledTask::Delete(lusid-test-task)"
        );

        assert!(!register(Runs::AtSignIn).under_sudo());
        assert!(register(at_boot()).under_sudo());
        assert!(!delete(false).under_sudo());
        assert!(delete(true).under_sudo());
        for operation in [register(Runs::AtSignIn), register(at_boot()), delete(true)] {
            assert_eq!(operation.name(), "lusid-test-task");
            assert_eq!(ScheduledTask::offline(&operation), Offline::PlanError);
        }
    }

    /// Each number this module writes for itself, held to the constant
    /// of `windows` 0.62.2 it stands for.
    #[cfg(windows)]
    #[test]
    fn each_status_and_each_kind_is_numbered_as_windows_numbers_it() {
        use windows::Win32::{
            Foundation::{
                E_ACCESSDENIED, E_INVALIDARG, ERROR_FILE_NOT_FOUND, ERROR_INVALID_NAME,
                ERROR_PATH_NOT_FOUND, SCHED_E_ACCOUNT_NAME_NOT_FOUND, SCHED_E_INVALIDVALUE,
                SCHED_E_SERVICE_NOT_RUNNING,
            },
            System::TaskScheduler::{
                TASK_ACTION_EXEC, TASK_LOGON_INTERACTIVE_TOKEN, TASK_LOGON_SERVICE_ACCOUNT,
                TASK_RUNLEVEL_LUA, TASK_TRIGGER_BOOT, TASK_TRIGGER_LOGON,
            },
        };
        use windows::core::HRESULT;

        let of = |error: HRESULT| error.0.cast_unsigned();
        assert_eq!(NOT_THERE, of(ERROR_FILE_NOT_FOUND.to_hresult()));
        assert_eq!(0x8007_0003, of(ERROR_PATH_NOT_FOUND.to_hresult()));
        assert_eq!(0x8007_0005, of(E_ACCESSDENIED));
        assert_eq!(NOT_VALID, of(E_INVALIDARG));
        assert_eq!(0x8007_007B, of(ERROR_INVALID_NAME.to_hresult()));
        assert_eq!(0x8004_1310, of(SCHED_E_ACCOUNT_NAME_NOT_FOUND));
        assert_eq!(0x8004_1315, of(SCHED_E_SERVICE_NOT_RUNNING));
        assert_eq!(0x8004_1318, of(SCHED_E_INVALIDVALUE));

        assert_eq!(A_PROGRAM, TASK_ACTION_EXEC.0);
        assert_eq!(AT_BOOT, TASK_TRIGGER_BOOT.0);
        assert_eq!(AT_SIGN_IN, TASK_TRIGGER_LOGON.0);
        assert_eq!(IN_THE_USER_S_SESSION, TASK_LOGON_INTERACTIVE_TOKEN.0);
        assert_eq!(AS_AN_ACCOUNT_OF_WINDOWS_S, TASK_LOGON_SERVICE_ACCOUNT.0);
        assert_eq!(LEAST_RIGHTS, TASK_RUNLEVEL_LUA.0);
    }

    /// An account's SID is found by the names the scheduler reads an
    /// account back by, and by a SID as it is written. A name no account
    /// has is an answer, and no failed lookup. Two letters that Windows
    /// reads as a SID, as `BA` for the administrators, are a name here,
    /// which no account of this machine has.
    ///
    /// Rests on this machine's accounts.
    #[cfg(windows)]
    #[test]
    fn this_machine_finds_an_account_s_sid_by_its_name_or_its_sid_and_tells_a_name_no_account_has()
    {
        for (written, sid) in [
            ("SYSTEM", Some("S-1-5-18")),
            ("LOCAL SERVICE", Some("S-1-5-19")),
            ("NETWORK SERVICE", Some("S-1-5-20")),
            ("S-1-5-19", Some("S-1-5-19")),
            ("lusid-no-such-account", None),
            ("BA", None),
            ("", None),
        ] {
            assert_eq!(
                calls::sid_of_the_account(written),
                Ok(sid.map(str::to_owned)),
                "{written}"
            );
        }
    }

    /// Rests on this machine's Task Scheduler, and on a task Windows 11
    /// registers for itself.
    #[cfg(windows)]
    #[tokio::test]
    async fn this_machine_s_task_scheduler_reads_a_task_of_windows_s_own_and_tells_a_name_no_task_has()
     {
        // A read takes a path below the root folder, which no item's
        // name is.
        let own = "Microsoft\\Windows\\Defrag\\ScheduledDefrag";
        let read_of =
            |name: &'static str| async move { read(name).await.expect("the read is made") };
        let Reading::Task(found) = read_of(own).await else {
            panic!("the task of Windows's own is read");
        };
        // It runs as the system's account, which the scheduler names by
        // a name and Windows finds by its SID.
        assert_eq!(
            found.principal.sid.as_deref(),
            Some("S-1-5-18"),
            "{found:?}"
        );
        assert_eq!(found.logon_type, AS_AN_ACCOUNT_OF_WINDOWS_S, "{found:?}");
        let [action] = found.actions.as_slice() else {
            panic!("one action: {found:?}");
        };
        assert_eq!(action.kind, A_PROGRAM, "{found:?}");
        assert!(
            action.program.to_lowercase().ends_with("defrag.exe"),
            "{found:?}"
        );
        // The account this test runs as is read, and is no account of
        // Windows's own.
        assert!(found.read_as.starts_with("S-1-"), "{found:?}");
        assert_eq!(account_of(&found.read_as), None, "{found:?}");
        // No trigger: it is none lusid registers.
        assert!(task_of(&found).is_err(), "{found:?}");

        for none in [
            "lusid-no-such-task",
            "lusid-no-such-folder\\lusid-no-such-task",
        ] {
            assert_eq!(read_of(none).await, Reading::NoTask(NOT_THERE), "{none}");
        }
        // A name the scheduler does not take is no task that is not
        // there.
        assert_eq!(
            read_of("lusid:no-such-task").await,
            Reading::NoTask(0x8007_007B)
        );
        assert_eq!(
            read_of("lusid\0no-such-task").await,
            Reading::NoTask(NOT_VALID)
        );
    }

    /// The scheduler checks a definition and registers nothing, where it
    /// is asked to (`TASK_VALIDATE_ONLY`): so lusid's own definition of
    /// each kind is held to this machine's scheduler, in any session,
    /// and no test registers a task. A removal of a name no task has is
    /// done.
    ///
    /// Rests on this machine's Task Scheduler.
    #[cfg(windows)]
    #[tokio::test]
    async fn this_machine_s_task_scheduler_takes_lusid_s_definition_of_each_kind_and_registers_nothing_where_it_only_checks_it_and_a_removal_of_a_name_no_task_has_is_done()
     {
        let name = "lusid-no-such-task";
        let task = |runs| Task {
            program: "C:\\lusid-no-such-directory\\job.exe".to_owned(),
            arguments: "--quiet \"a b\"".to_owned(),
            runs,
        };
        for runs in [
            Runs::AtSignIn,
            Runs::AtBoot {
                account: Account::LocalSystem,
            },
            Runs::AtBoot {
                account: Account::LocalService,
            },
            Runs::AtBoot {
                account: Account::NetworkService,
            },
        ] {
            assert_eq!(
                calls::checked_alone(name, task(runs)),
                Took::Called(DONE),
                "{runs}"
            );
            let after = read(name).await.expect("the read is made");
            assert_eq!(after, Reading::NoTask(NOT_THERE), "{runs}");
        }

        for sudo in [false, true] {
            let delete = ScheduledTaskOperation::Delete {
                name: name.to_owned(),
                sudo,
            };
            let took = calls::take(&delete, calls::Register::ForReal);
            assert_eq!(took, Took::Called(NOT_THERE));
            assert!(came_of(&delete, took).is_ok());
            assert!(take(delete).await.is_ok());
        }
    }
}
