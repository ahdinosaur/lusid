//! One service of a Windows machine: an entry of its service control
//! manager, read and changed by the manager's own calls of `advapi32.dll`,
//! with no program started and no printed table read: `sc.exe` prints a
//! list alone.
//!
//! - The probe is `OpenSCManagerW`, `OpenServiceW`, `QueryServiceConfigW`
//!   and `QueryServiceStatusEx`. A read makes nothing.
//! - A service is made by `CreateServiceW`, of one program in a process of
//!   its own, as one of three accounts of Windows's own that have no
//!   password.
//! - How it starts is set by `ChangeServiceConfigW`, which is told to
//!   change nothing else.
//! - It is started by `StartServiceW` and stopped by `ControlService`, and
//!   each is waited on by reads of its status ([`Waiting::read`]).
//! - It is removed by `DeleteService`.
//!
//! The pages read are Microsoft's, each function's own under
//! `https://learn.microsoft.com/en-us/windows/win32/api/winsvc/`, with
//! `starting-a-service`, `stopping-a-service` and
//! `service-security-and-access-rights` under
//! `https://learn.microsoft.com/en-us/windows/win32/services/`. What they
//! say that this module rests on:
//!
//! - Of a service's name: "The maximum string length is 256 characters.
//!   The service control manager database preserves the case of the
//!   characters, but service name comparisons are always case insensitive.
//!   Forward-slash (/) and backslash (\) are not valid service name
//!   characters."
//! - Of its program: "If the path contains a space, it must be quoted so
//!   that it is correctly interpreted."
//! - Of its account: "If this parameter is NULL, CreateService uses the
//!   LocalSystem account. If this parameter is NT AUTHORITY\LocalService,
//!   CreateService uses the LocalService account. If the parameter is NT
//!   AUTHORITY\NetworkService, CreateService uses the NetworkService
//!   account." And of its password: "Specify an empty string if the
//!   account has no password or if the service runs in the LocalService,
//!   NetworkService, or LocalSystem account."
//! - Of a read of the configuration: it "will reflect the configuration of
//!   the service when it is next run".
//! - Of a start: "The StartService function does not wait for the first
//!   status update from the new service", and the manager sets the state
//!   to start pending, the check point to zero and "the WaitHint time" to
//!   "2 seconds". A program that is no service gives
//!   `ERROR_SERVICE_REQUEST_TIMEOUT`: "The process for the service was
//!   started, but it did not call StartServiceCtrlDispatcher".
//! - Of a stop of a service that is stopped: "The service is not active,
//!   so ControlService returns zero and GetLastError returns
//!   ERROR_SERVICE_NOT_ACTIVE."
//! - Of a removal: "The database entry is not removed until all open
//!   handles to the service have been closed by calls to the
//!   CloseServiceHandle function, and the service is not running."
//! - Of who may do what, by default: a local authenticated user may
//!   connect to the manager and read a service's configuration and
//!   status, and to a remote one those rights on a service are "Not
//!   granted by default". "Only processes with Administrator privileges
//!   are able to open handles to the SCM that can be used by the
//!   CreateService" function. To start and stop a service is the
//!   administrators' and the system's, and to change and delete one the
//!   administrators' alone.
//!
//! What two machines of Windows 11 gave, in a standard user's session over
//! SSH and in an administrator's, is with the tests: each reading in the
//! `read_on` of `lusid-resource`'s `windows_service`.
//!
//! The calls themselves are in a build for Windows alone. A plain function
//! that only they call is built there and for the tests of every system,
//! and every other one on every system.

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

use crate::sudo::{empty_stderr, empty_stdout};
use crate::{Offline, OperationType};

/// The status of a call that did what it was asked (`ERROR_SUCCESS`).
#[cfg(any(windows, test))]
const DONE: u32 = 0;

/// The status of a call handed something it does not take
/// (`ERROR_INVALID_PARAMETER`).
const NOT_VALID: u32 = 87;

/// The status of `OpenServiceW` for a name no service has
/// (`ERROR_SERVICE_DOES_NOT_EXIST`).
pub const NOT_THERE: u32 = 1060;

/// The status of `StartServiceW` for a service that runs
/// (`ERROR_SERVICE_ALREADY_RUNNING`).
#[cfg(any(windows, test))]
const RUNS_ALREADY: u32 = 1056;

/// The status of `ControlService` for a service that is stopped
/// (`ERROR_SERVICE_NOT_ACTIVE`).
const NOT_ACTIVE: u32 = 1062;

/// The status of a call on a service that is to be removed once its last
/// handle is closed (`ERROR_SERVICE_MARKED_FOR_DELETE`).
const MARKED_FOR_DELETE: u32 = 1072;

/// A service that is stopped, as `dwCurrentState` numbers it.
pub const STOPPED: u32 = 1;

/// A service that runs, as `dwCurrentState` numbers it.
pub const RUNNING: u32 = 4;

/// The bits of `dwServiceType` that say a service is a program's, and no
/// driver (`SERVICE_WIN32`).
pub const A_PROGRAM_S: u32 = 0x30;

/// What a status of one of the calls says, for a line of an error. Each
/// number is as `windows-sys` 0.61.2 holds it, which a test on Windows
/// holds this to.
pub fn said(status: u32) -> String {
    let words = match status {
        2 | 3 => "its program's file is not there",
        5 => "access is denied",
        NOT_VALID => "a parameter is not valid",
        123 => "the name is not valid",
        1051 => "other services that run depend on it",
        1052 => "it does not take that control",
        1053 => {
            "the service manager waited for an answer and got none, as from a program that is no service"
        }
        1055 => "the service manager's database is locked",
        1056 => "it runs already",
        1057 => "the account is not there",
        1058 => "it is disabled",
        NOT_THERE => "it is not there",
        1061 => "it takes no control while it starts or stops",
        NOT_ACTIVE => "it is not started",
        1068 => "a service it depends on did not start",
        1069 => "its account could not sign in",
        MARKED_FOR_DELETE => "it is to be removed once every program that holds it open lets go",
        1073 => "a service of that name is there",
        1075 => "a service it depends on is not there",
        1078 => "another service has that name as its name or its display name",
        _ => return format!("Windows's error {status}, which `net helpmsg {status}` names"),
    };
    format!("{words} (Windows's error {status})")
}

/// Why `name` is no service's name, or `None` for one Windows takes: one
/// to 256 characters, with no `/`, no `\` and no zero character, where a
/// call there ends a text.
pub fn why_no_name(name: &str) -> Option<&'static str> {
    if name.is_empty() {
        return Some("a service's name is one or more characters");
    }
    if name.encode_utf16().count() > 256 {
        return Some("a service's name is 256 characters at most");
    }
    if name.contains(['/', '\\']) {
        return Some("a service's name holds no `/` and no `\\`");
    }
    if name.contains('\0') {
        return Some("a service's name holds no zero character, where Windows ends a text");
    }
    None
}

/// How a service starts: one of the three ways a program's service does.
/// A start by a trigger and a delayed start are not held.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Start {
    /// With the machine (`SERVICE_AUTO_START`).
    Auto,

    /// When something asks for it (`SERVICE_DEMAND_START`).
    Demand,

    /// Never: a start of it is refused (`SERVICE_DISABLED`).
    Disabled,
}

impl Start {
    const EACH: [Start; 3] = [Start::Auto, Start::Demand, Start::Disabled];

    /// The way as an item writes it.
    pub fn word(self) -> &'static str {
        match self {
            Start::Auto => "auto",
            Start::Demand => "demand",
            Start::Disabled => "disabled",
        }
    }

    /// The way an item's word names.
    pub fn of_word(word: &str) -> Option<Self> {
        Self::EACH.into_iter().find(|start| start.word() == word)
    }

    /// The way as `dwStartType` numbers it.
    pub fn code(self) -> u32 {
        match self {
            Start::Auto => 2,
            Start::Demand => 3,
            Start::Disabled => 4,
        }
    }

    /// The way a `dwStartType` is, or `None` for one of a driver's two,
    /// at boot and with the system.
    pub fn of_code(code: u32) -> Option<Self> {
        Self::EACH.into_iter().find(|start| start.code() == code)
    }
}

impl Display for Start {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.word())
    }
}

/// The account a service lusid makes runs as: one of the three accounts
/// of Windows's own that have no password. Most other accounts sign in
/// with one, and lusid stores none.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Account {
    /// The system's own account, which holds every right on the machine.
    LocalSystem,

    /// An account with a user's rights on the machine, which is nobody
    /// to another machine.
    LocalService,

    /// An account with a user's rights on the machine, which is the
    /// machine itself to another.
    NetworkService,
}

impl Account {
    const EACH: [Account; 3] = [
        Account::LocalSystem,
        Account::LocalService,
        Account::NetworkService,
    ];

    /// The account as an item writes it.
    pub fn word(self) -> &'static str {
        match self {
            Account::LocalSystem => "LocalSystem",
            Account::LocalService => "LocalService",
            Account::NetworkService => "NetworkService",
        }
    }

    /// The account an item's word names.
    pub fn of_word(word: &str) -> Option<Self> {
        Self::EACH
            .into_iter()
            .find(|account| account.word() == word)
    }

    /// The account as a service's configuration reads back, which is how
    /// `CreateServiceW` is told it but for the system's, which that call
    /// takes as no name.
    pub fn start_name(self) -> &'static str {
        match self {
            Account::LocalSystem => "LocalSystem",
            Account::LocalService => "NT AUTHORITY\\LocalService",
            Account::NetworkService => "NT AUTHORITY\\NetworkService",
        }
    }

    /// The account a configuration's start name is, in any case, or
    /// `None` for any other account.
    pub fn of_start_name(found: &str) -> Option<Self> {
        Self::EACH
            .into_iter()
            .find(|account| account.start_name().eq_ignore_ascii_case(found))
    }
}

impl Display for Account {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.word())
    }
}

/// The command line of a service whose program is at `program`: the path
/// in quotes, so that a space in it ends nothing, and no argument. A path
/// lusid takes holds no quote.
pub fn command_line(program: &str) -> String {
    format!("\"{program}\"")
}

/// What the calls of the probe gave for one name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    /// `OpenSCManagerW` gave this status, and no manager.
    NoManager(u32),

    /// The manager opened, and `OpenServiceW` gave this status, and no
    /// service.
    NoService(u32),

    /// The service opened, and `QueryServiceConfigW` gave this status.
    NoConfig(u32),

    /// The configuration was read, and `QueryServiceStatusEx` gave this
    /// status.
    NoStatus(u32),

    /// The service.
    Service {
        /// Its `dwServiceType`.
        service_type: u32,

        /// Its `dwStartType`.
        start_type: u32,

        /// Its command line, `lpBinaryPathName`.
        command_line: String,

        /// The account it runs as, `lpServiceStartName`.
        start_name: String,

        /// Its `dwCurrentState`.
        current_state: u32,
    },
}

/// A read of a service that failed, so nothing says whether the service
/// is there. The cause is the machine's.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// `OpenSCManagerW` gave no manager.
    #[error("could not reach the service manager to read the service `{name}`: {}", said(*.status))]
    Manager { name: String, status: u32 },

    /// `OpenServiceW` gave a status that is neither the service nor "not
    /// there".
    #[error("could not open the service `{name}` to read it: {}", said(*.status))]
    Service { name: String, status: u32 },

    /// `QueryServiceConfigW` failed.
    #[error("could not read how the service `{name}` is configured: {}", said(*.status))]
    Config { name: String, status: u32 },

    /// `QueryServiceStatusEx` failed.
    #[error("could not read whether the service `{name}` runs: {}", said(*.status))]
    Status { name: String, status: u32 },

    /// The build is for another system, where no plan reaches a Windows
    /// service.
    #[error("a Windows service is read in a build for Windows alone")]
    NotBuiltForWindows,
}

/// What the machine holds of the service `name`: the calls of the probe,
/// which make and change nothing.
#[cfg(windows)]
pub fn read(name: &str) -> Result<Reading, ReadError> {
    Ok(calls::read(name))
}

/// Every other system's case: refused, by name.
#[cfg(not(windows))]
pub fn read(_name: &str) -> Result<Reading, ReadError> {
    Err(ReadError::NotBuiltForWindows)
}

/// The words for a `dwCurrentState`, for a state and an error.
pub fn state_word(state: u32) -> String {
    let word = match state {
        STOPPED => "stopped",
        2 => "starting",
        3 => "stopping",
        RUNNING => "running",
        5 => "continuing",
        6 => "pausing",
        7 => "paused",
        _ => return format!("in the state {state}"),
    };
    word.to_owned()
}

/// Operations against the service manager, each over one service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowsServiceOperation {
    /// Make the service, of the program at `program` in a process of its
    /// own, to run as `account` and to start as `start` says. It is not
    /// started.
    Create {
        name: String,
        program: String,
        account: Account,
        start: Start,
    },

    /// Set how the service starts, and nothing else of it.
    Configure { name: String, start: Start },

    /// Start the service, and wait until it runs.
    Start { name: String },

    /// Stop the service, and wait until it is stopped. One that is
    /// stopped, or not there, is as wanted.
    Stop { name: String },

    /// Remove the service. One that is not there is as wanted.
    Delete { name: String },
}

impl WindowsServiceOperation {
    /// The service the operation is on.
    pub fn name(&self) -> &str {
        match self {
            WindowsServiceOperation::Create { name, .. }
            | WindowsServiceOperation::Configure { name, .. }
            | WindowsServiceOperation::Start { name }
            | WindowsServiceOperation::Stop { name }
            | WindowsServiceOperation::Delete { name } => name,
        }
    }

    /// Every operation on a service is the machine's side's: only an
    /// administrator changes one. It starts no `sudo` on Windows, where
    /// an administrator's worker holds the rights from its start.
    pub fn under_sudo(&self) -> bool {
        true
    }
}

impl Display for WindowsServiceOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WindowsServiceOperation::Create {
                name,
                program,
                account,
                start,
            } => write!(
                f,
                "WindowsService::Create({name}, program = {program}, account = {account}, start = {start})"
            ),
            WindowsServiceOperation::Configure { name, start } => {
                write!(f, "WindowsService::Configure({name}, start = {start})")
            }
            WindowsServiceOperation::Start { name } => write!(f, "WindowsService::Start({name})"),
            WindowsServiceOperation::Stop { name } => write!(f, "WindowsService::Stop({name})"),
            WindowsServiceOperation::Delete { name } => {
                write!(f, "WindowsService::Delete({name})")
            }
        }
    }
}

/// What the calls of one operation gave: the status of the first call
/// that did not do what it was asked, or of the last where each did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(windows, test))]
enum Took {
    /// `OpenSCManagerW` gave this status, and no manager.
    NoManager(u32),

    /// The manager opened, and `OpenServiceW` gave this status, and no
    /// service.
    NoService(u32),

    /// The call that is the operation itself gave this status: on the
    /// open service, or `CreateServiceW` on the open manager.
    Called(u32),
}

/// How a wait on a service ended short of the state it was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ended {
    /// A service that was to run is stopped, with this `dwWin32ExitCode`.
    Stopped { exit_code: u32 },

    /// The service's check point did not rise within the time a wait
    /// gives it, and it stands in this `dwCurrentState`.
    NoProgress { state: u32 },

    /// A read of the service's status failed, with this status.
    NotRead { status: u32 },
}

impl Display for Ended {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Ended::Stopped { exit_code } => {
                write!(f, "it stopped again, with the exit code {exit_code}")
            }
            Ended::NoProgress { state } => write!(
                f,
                "it made no progress within {} seconds, or within the longer time it asked for, and is {}",
                PATIENCE / 1_000,
                state_word(*state)
            ),
            Ended::NotRead { status } => {
                write!(f, "its state could not be read: {}", said(*status))
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum WindowsServiceApplyError {
    /// Windows gave no handle to the service manager. A status of 5 is a
    /// run with no administrator's rights.
    #[error("could not reach the service manager to {did} the service `{name}`: {}", said(*.status))]
    Manager {
        name: String,
        did: &'static str,
        status: u32,
    },

    /// Windows refused to open the service for the change.
    #[error("could not open the service `{name}` to {did} it: {}", said(*.status))]
    Service {
        name: String,
        did: &'static str,
        status: u32,
    },

    /// Windows refused the change itself.
    #[error("could not {did} the service `{name}`: {}", said(*.status))]
    Refused {
        name: String,
        did: &'static str,
        status: u32,
    },

    /// The service took the start or the stop, and did not come to run
    /// or to be stopped.
    #[error("the service `{name}` did not {did}: {ended}")]
    DidNot {
        name: String,
        did: &'static str,
        ended: Ended,
    },

    /// The task that made a call ended with no answer: it panicked, or
    /// the worker is going down.
    #[error("the call to {did} the service `{name}` ended with no answer: {source}")]
    CallLost {
        name: String,
        did: &'static str,
        #[source]
        source: tokio::task::JoinError,
    },

    /// The build is for another system, where no plan reaches a Windows
    /// service.
    #[error("a Windows service is changed in a build for Windows alone")]
    NotBuiltForWindows,
}

/// What is left of an operation once its calls are made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(windows, test))]
enum Left {
    /// Nothing: the operation is done.
    Nothing,

    /// A wait until the service is in this `dwCurrentState`.
    WaitFor(u32),
}

/// The word of what `operation` does to its service, for an error.
#[cfg(any(windows, test))]
fn did(operation: &WindowsServiceOperation) -> &'static str {
    match operation {
        WindowsServiceOperation::Create { .. } => "make",
        WindowsServiceOperation::Configure { .. } => "configure",
        WindowsServiceOperation::Start { .. } => "start",
        WindowsServiceOperation::Stop { .. } => "stop",
        WindowsServiceOperation::Delete { .. } => "remove",
    }
}

/// What became of `operation`, whose calls gave `took`: what is left of
/// it, or the error of the call that failed.
///
/// A start of a service that runs already is waited on as any start. A
/// stop of a service that is stopped, or not there, is done, and so is a
/// removal of one that is not there or is marked to go: each is the end
/// the operation was for.
#[cfg(any(windows, test))]
fn came_of(
    operation: &WindowsServiceOperation,
    took: Took,
) -> Result<Left, WindowsServiceApplyError> {
    use WindowsServiceOperation::{Configure, Create, Delete, Start, Stop};

    let (name, did) = (operation.name().to_owned(), did(operation));
    Ok(match (operation, took) {
        (Create { .. } | Configure { .. }, Took::Called(DONE)) => Left::Nothing,
        (Start { .. }, Took::Called(DONE | RUNS_ALREADY)) => Left::WaitFor(RUNNING),
        (Stop { .. }, Took::Called(DONE)) => Left::WaitFor(STOPPED),
        (Stop { .. }, Took::Called(NOT_ACTIVE)) => Left::Nothing,
        (Delete { .. }, Took::Called(DONE | MARKED_FOR_DELETE)) => Left::Nothing,
        (Stop { .. } | Delete { .. }, Took::NoService(NOT_THERE)) => Left::Nothing,
        (_, Took::NoManager(status)) => {
            return Err(WindowsServiceApplyError::Manager { name, did, status });
        }
        (_, Took::NoService(status)) => {
            return Err(WindowsServiceApplyError::Service { name, did, status });
        }
        (_, Took::Called(status)) => {
            return Err(WindowsServiceApplyError::Refused { name, did, status });
        }
    })
}

/// What a service says of itself while it starts or stops: the parts of
/// its `SERVICE_STATUS_PROCESS` a wait reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(windows, test))]
struct Status {
    /// `dwCurrentState`.
    state: u32,

    /// `dwWin32ExitCode`.
    exit_code: u32,

    /// `dwCheckPoint`, which "the service increments periodically to
    /// report its progress".
    check_point: u32,

    /// `dwWaitHint`: "The estimated time required for a pending start,
    /// stop, pause, or continue operation, in milliseconds."
    wait_hint: u32,
}

/// What a wait does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(windows, test))]
enum Look {
    /// The wait is over.
    Over(Result<(), Ended>),

    /// Read the status again after this many milliseconds.
    Again { after: u32 },
}

/// The milliseconds a wait gives a service that says nothing of how long
/// it needs: the 30 seconds Microsoft's `stopping-a-service` sample waits
/// in all ("30-second time-out"), and the time a Windows 11 machine's
/// service manager gave a program that is no service to answer it.
///
/// A service that gives no wait hint and takes more than a second to
/// stop is an ordinary one, so the wait hint alone is too short a wait:
/// .NET's `ServiceBase` says stop pending with a wait hint of zero while
/// its `OnStop` runs (`dotnet/runtime` v9.0.0, `ServiceBase.cs`,
/// `DeferredStop`). A wait with no end would hold a run, and its
/// machine's one apply, on a service that hangs: a cancel cuts no
/// operation short.
const PATIENCE: u32 = 30_000;

/// A wait for a service to come to one state. The status is read again
/// as the loops of Microsoft's `starting-a-service` sample read it, after
/// a tenth of the service's own wait hint, "but no less than 1 second and
/// no more than 10 seconds". The wait gives up where the service's check
/// point has not risen within its wait hint, as that sample does, or
/// within [`PATIENCE`] where that is longer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(windows, test))]
struct Waiting {
    /// The `dwCurrentState` waited for.
    wanted: u32,

    /// The highest check point read.
    check_point: u32,

    /// The milliseconds slept since the check point last rose.
    waited: u32,
}

#[cfg(any(windows, test))]
impl Waiting {
    fn for_state(wanted: u32) -> Self {
        Waiting {
            wanted,
            check_point: 0,
            waited: 0,
        }
    }

    /// Take what a read of the status gave, `slept` milliseconds after
    /// the one before it, and say what the wait does next.
    ///
    /// A service that was to run and is stopped has failed to start, and
    /// is waited on no longer. One that was to stop and is not there any
    /// more is as wanted: a service marked to be removed goes as it
    /// stops. Any other read that failed ends the wait.
    fn read(&mut self, looked: Result<Status, u32>, slept: u32) -> Look {
        let status = match looked {
            Ok(status) => status,
            Err(NOT_THERE) if self.wanted == STOPPED => return Look::Over(Ok(())),
            Err(status) => return Look::Over(Err(Ended::NotRead { status })),
        };
        if status.state == self.wanted {
            return Look::Over(Ok(()));
        }
        if self.wanted == RUNNING && status.state == STOPPED {
            return Look::Over(Err(Ended::Stopped {
                exit_code: status.exit_code,
            }));
        }
        if status.check_point > self.check_point {
            self.check_point = status.check_point;
            self.waited = 0;
        } else {
            self.waited = self.waited.saturating_add(slept);
            if self.waited > status.wait_hint.max(PATIENCE) {
                return Look::Over(Err(Ended::NoProgress {
                    state: status.state,
                }));
            }
        }
        Look::Again {
            after: (status.wait_hint / 10).clamp(1_000, 10_000),
        }
    }
}

/// One piece of work on the service manager for `operation`, off the
/// run's own task.
///
/// `StartServiceW` returns only once the service's program has answered
/// the service manager, or the manager has given up on it, which a
/// Windows 11 machine's did after 30 seconds: on the run's task, nothing
/// else of the run would move for that long, a cancel's line among it.
/// The reads of a wait go the same way: each is three calls on a manager
/// that other programs lock.
#[cfg(windows)]
async fn off_the_run_s_task<T: Send + 'static>(
    operation: &WindowsServiceOperation,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, WindowsServiceApplyError> {
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|source| WindowsServiceApplyError::CallLost {
            name: operation.name().to_owned(),
            did: did(operation),
            source,
        })
}

/// Make the calls of `operation`, and wait where it is a start or a stop.
/// No handle is held across a wait: each read of the status opens the
/// service and closes it.
#[cfg(windows)]
async fn take(operation: WindowsServiceOperation) -> Result<(), WindowsServiceApplyError> {
    let called = operation.clone();
    let took = off_the_run_s_task(&operation, move || calls::take(&called)).await?;
    let left = came_of(&operation, took)?;
    let Left::WaitFor(wanted) = left else {
        return Ok(());
    };
    let (name, did) = (operation.name(), did(&operation));
    let mut waiting = Waiting::for_state(wanted);
    let mut slept = 0;
    loop {
        let read = name.to_owned();
        let looked = off_the_run_s_task(&operation, move || calls::status(&read)).await?;
        match waiting.read(looked, slept) {
            Look::Over(Ok(())) => return Ok(()),
            Look::Over(Err(ended)) => {
                return Err(WindowsServiceApplyError::DidNot {
                    name: name.to_owned(),
                    did,
                    ended,
                });
            }
            Look::Again { after } => {
                tokio::time::sleep(std::time::Duration::from_millis(after.into())).await;
                slept = after;
            }
        }
    }
}

/// Every other system's case: refused, by name.
#[cfg(not(windows))]
async fn take(_operation: WindowsServiceOperation) -> Result<(), WindowsServiceApplyError> {
    Err(WindowsServiceApplyError::NotBuiltForWindows)
}

#[derive(Debug, Clone)]
pub struct WindowsService;

#[async_trait]
impl OperationType for WindowsService {
    type Operation = WindowsServiceOperation;

    /// A machine that is not booted has no service manager to ask.
    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    /// Each operation is one service's, so there is nothing to merge.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = WindowsServiceApplyError;
    type ApplyStdout = Pin<Box<dyn AsyncRead + Send + 'static>>;
    type ApplyStderr = Pin<Box<dyn AsyncRead + Send + 'static>>;

    /// The worker's own calls, with no program started: an
    /// administrator's worker holds the rights from its start, and any
    /// other is refused by Windows.
    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[windows-service] {operation}");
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
    use std::ptr;

    use windows_sys::Win32::{
        Foundation::{ERROR_INSUFFICIENT_BUFFER, GetLastError},
        System::Services::{
            ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW,
            DeleteService, OpenSCManagerW, OpenServiceW, QUERY_SERVICE_CONFIGW,
            QueryServiceConfigW, QueryServiceStatusEx, SC_HANDLE, SC_MANAGER_CONNECT,
            SC_MANAGER_CREATE_SERVICE, SC_STATUS_PROCESS_INFO, SERVICE_CHANGE_CONFIG,
            SERVICE_CONTROL_STOP, SERVICE_ERROR_NORMAL, SERVICE_NO_CHANGE, SERVICE_QUERY_CONFIG,
            SERVICE_QUERY_STATUS, SERVICE_START, SERVICE_STATUS, SERVICE_STATUS_PROCESS,
            SERVICE_STOP, SERVICE_WIN32_OWN_PROCESS, StartServiceW,
        },
    };

    use super::{
        Account, DONE, NOT_VALID, Reading, Start, Status, Took, WindowsServiceOperation,
        command_line,
    };
    use crate::operations::wide;

    /// The right to delete a service, one of the standard rights of
    /// every object (`DELETE`).
    const DELETE: u32 = 0x0001_0000;

    /// A handle of the service manager's, closed as it is dropped.
    struct Handle(SC_HANDLE);

    impl Drop for Handle {
        fn drop(&mut self) {
            // SAFETY: the handle is one a call of this module opened, and
            // nothing uses it after.
            unsafe { CloseServiceHandle(self.0) };
        }
    }

    /// The handle a call gave, or the error it left where it gave none.
    fn opened(handle: SC_HANDLE) -> Result<Handle, u32> {
        match handle.is_null() {
            // SAFETY: the call reads this thread's last error and nothing
            // else.
            true => Err(unsafe { GetLastError() }),
            false => Ok(Handle(handle)),
        }
    }

    /// The status of a call that answers with a yes or a no.
    fn answered(yes: i32) -> u32 {
        match yes {
            // SAFETY: as in `opened`.
            0 => unsafe { GetLastError() },
            _ => DONE,
        }
    }

    /// This machine's service manager, opened with `rights`.
    fn manager(rights: u32) -> Result<Handle, u32> {
        // SAFETY: no machine and no database is named, which is this
        // machine's manager and its active database.
        opened(unsafe { OpenSCManagerW(ptr::null(), ptr::null(), rights) })
    }

    /// The service `name`, opened with `rights` and never made.
    fn service(manager: &Handle, name: &[u16], rights: u32) -> Result<Handle, u32> {
        // SAFETY: the manager is open, and `name` ends in a zero and lives
        // through the call.
        opened(unsafe { OpenServiceW(manager.0, name.as_ptr(), rights) })
    }

    /// The text at `at`, up to its zero. Empty for no pointer.
    ///
    /// # Safety
    ///
    /// `at` is null or points to UTF-16 that ends in a zero.
    unsafe fn text(at: *const u16) -> String {
        if at.is_null() {
            return String::new();
        }
        // SAFETY: the caller's promise: every unit up to the zero is
        // readable.
        let units = unsafe {
            let mut len = 0;
            while *at.add(len) != 0 {
                len += 1;
            }
            std::slice::from_raw_parts(at, len)
        };
        String::from_utf16_lossy(units)
    }

    /// The status of an open service, or the error of the read.
    fn status_of(service: &Handle) -> Result<SERVICE_STATUS_PROCESS, u32> {
        let mut status = SERVICE_STATUS_PROCESS::default();
        let mut needed = 0u32;
        // SAFETY: the service is open, and `status` is as many bytes as
        // the call is told it may write.
        let read = unsafe {
            QueryServiceStatusEx(
                service.0,
                SC_STATUS_PROCESS_INFO,
                (&raw mut status).cast(),
                size_of::<SERVICE_STATUS_PROCESS>() as u32,
                &raw mut needed,
            )
        };
        match answered(read) {
            DONE => Ok(status),
            error => Err(error),
        }
    }

    /// [`super::read`]. A name that holds a zero is answered as Windows
    /// answers what it does not take, with no call made of the text
    /// before the zero, which may name another service.
    pub fn read(name: &str) -> Reading {
        let Some(name) = wide(name) else {
            return Reading::NoService(NOT_VALID);
        };
        let manager = match manager(SC_MANAGER_CONNECT) {
            Ok(manager) => manager,
            Err(status) => return Reading::NoManager(status),
        };
        let service = match service(&manager, &name, SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS) {
            Ok(service) => service,
            Err(status) => return Reading::NoService(status),
        };

        // The size first, with no buffer: the call fails, and says how
        // many bytes the configuration is, 8K at most by its page.
        let mut needed = 0u32;
        // SAFETY: the service is open, and with no buffer the call writes
        // the size alone.
        let sized = unsafe { QueryServiceConfigW(service.0, ptr::null_mut(), 0, &raw mut needed) };
        match answered(sized) {
            ERROR_INSUFFICIENT_BUFFER => {}
            status => return Reading::NoConfig(status),
        }
        // Whole `u64`s, so that the struct at the buffer's start is
        // aligned.
        let mut buffer = vec![0u64; (needed as usize).div_ceil(size_of::<u64>())];
        let config: *mut QUERY_SERVICE_CONFIGW = buffer.as_mut_ptr().cast();
        // SAFETY: the buffer is `needed` bytes or more, which is what the
        // call is told it may write.
        let read = unsafe { QueryServiceConfigW(service.0, config, needed, &raw mut needed) };
        if let error @ 1.. = answered(read) {
            return Reading::NoConfig(error);
        }
        // SAFETY: the call wrote the struct, and each text it points to
        // lies in the buffer and ends in a zero.
        let (service_type, start_type, command_line, start_name) = unsafe {
            let config = &*config;
            (
                config.dwServiceType,
                config.dwStartType,
                text(config.lpBinaryPathName),
                text(config.lpServiceStartName),
            )
        };

        match status_of(&service) {
            Ok(status) => Reading::Service {
                service_type,
                start_type,
                command_line,
                start_name,
                current_state: status.dwCurrentState,
            },
            Err(status) => Reading::NoStatus(status),
        }
    }

    /// What the service `name` says of itself, for a wait, or the status
    /// of the call that failed.
    pub fn status(name: &str) -> Result<Status, u32> {
        let name = wide(name).ok_or(NOT_VALID)?;
        let manager = manager(SC_MANAGER_CONNECT)?;
        let service = service(&manager, &name, SERVICE_QUERY_STATUS)?;
        let status = status_of(&service)?;
        Ok(Status {
            state: status.dwCurrentState,
            exit_code: status.dwWin32ExitCode,
            check_point: status.dwCheckPoint,
            wait_hint: status.dwWaitHint,
        })
    }

    /// The calls of `operation`.
    pub fn take(operation: &WindowsServiceOperation) -> Took {
        match operation {
            WindowsServiceOperation::Create {
                name,
                program,
                account,
                start,
            } => create(name, program, *account, *start),
            WindowsServiceOperation::Configure { name, start } => {
                on(name, SERVICE_CHANGE_CONFIG, |service| {
                    // SAFETY: the service is open. The start type alone
                    // is given, and every text is none, which changes
                    // nothing of it.
                    answered(unsafe {
                        ChangeServiceConfigW(
                            service.0,
                            SERVICE_NO_CHANGE,
                            start.code(),
                            SERVICE_NO_CHANGE,
                            ptr::null(),
                            ptr::null(),
                            ptr::null_mut(),
                            ptr::null(),
                            ptr::null(),
                            ptr::null(),
                            ptr::null(),
                        )
                    })
                })
            }
            WindowsServiceOperation::Start { name } => on(name, SERVICE_START, |service| {
                // SAFETY: the service is open, and it is handed no
                // argument.
                answered(unsafe { StartServiceW(service.0, 0, ptr::null()) })
            }),
            WindowsServiceOperation::Stop { name } => on(name, SERVICE_STOP, |service| {
                let mut status = SERVICE_STATUS::default();
                // SAFETY: the service is open, and `status` is where the
                // call writes the service's last word.
                answered(unsafe {
                    ControlService(service.0, SERVICE_CONTROL_STOP, &raw mut status)
                })
            }),
            WindowsServiceOperation::Delete { name } => on(name, DELETE, |service| {
                // SAFETY: the service is open.
                answered(unsafe { DeleteService(service.0) })
            }),
        }
    }

    /// One call on the service `name`, opened with `rights` and never
    /// made. A name that holds a zero is answered as Windows answers
    /// what it does not take, with no call made.
    fn on(name: &str, rights: u32, call: impl FnOnce(&Handle) -> u32) -> Took {
        let Some(name) = wide(name) else {
            return Took::NoService(NOT_VALID);
        };
        let manager = match manager(SC_MANAGER_CONNECT) {
            Ok(manager) => manager,
            Err(status) => return Took::NoManager(status),
        };
        match service(&manager, &name, rights) {
            Ok(service) => Took::Called(call(&service)),
            Err(status) => Took::NoService(status),
        }
    }

    /// The call that makes a service: of one program in a process of its
    /// own, with its name as its display name, no group, no dependency
    /// and no password.
    fn create(name: &str, program: &str, account: Account, start: Start) -> Took {
        let (Some(name), Some(command_line)) = (wide(name), wide(&command_line(program))) else {
            return Took::Called(NOT_VALID);
        };
        // The system's own account is the one `CreateServiceW` takes as
        // no name.
        let start_name = match account {
            Account::LocalSystem => None,
            other => wide(other.start_name()),
        };
        let manager = match manager(SC_MANAGER_CREATE_SERVICE) {
            Ok(manager) => manager,
            Err(status) => return Took::NoManager(status),
        };
        // "Specify an empty string" for the password of each of the three
        // accounts, by the call's page.
        let no_password = [0u16];
        // SAFETY: the manager is open, each text ends in a zero and lives
        // through the call, and the handle asks for no right: it is
        // closed at once.
        let made = opened(unsafe {
            CreateServiceW(
                manager.0,
                name.as_ptr(),
                name.as_ptr(),
                0,
                SERVICE_WIN32_OWN_PROCESS,
                start.code(),
                SERVICE_ERROR_NORMAL,
                command_line.as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                start_name
                    .as_ref()
                    .map_or(ptr::null(), |name| name.as_ptr()),
                no_password.as_ptr(),
            )
        });
        Took::Called(made.err().unwrap_or(DONE))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(name: &str) -> String {
        name.to_owned()
    }

    fn create() -> WindowsServiceOperation {
        WindowsServiceOperation::Create {
            name: named("lusid-test"),
            program: named("C:\\Program Files\\lusid test\\service.exe"),
            account: Account::LocalService,
            start: Start::Auto,
        }
    }

    fn configure() -> WindowsServiceOperation {
        WindowsServiceOperation::Configure {
            name: named("lusid-test"),
            start: Start::Demand,
        }
    }

    fn start() -> WindowsServiceOperation {
        WindowsServiceOperation::Start {
            name: named("lusid-test"),
        }
    }

    fn stop() -> WindowsServiceOperation {
        WindowsServiceOperation::Stop {
            name: named("lusid-test"),
        }
    }

    fn delete() -> WindowsServiceOperation {
        WindowsServiceOperation::Delete {
            name: named("lusid-test"),
        }
    }

    #[test]
    fn a_service_s_name_is_one_to_256_characters_with_no_slash_no_backslash_and_no_zero() {
        for name in ["EventLog", "lusid-test", "a b", "é", &"x".repeat(256)] {
            assert_eq!(why_no_name(name), None, "{name}");
        }
        for (name, why) in [
            ("", "a service's name is one or more characters"),
            (
                &*"x".repeat(257),
                "a service's name is 256 characters at most",
            ),
            ("a/b", "a service's name holds no `/` and no `\\`"),
            ("a\\b", "a service's name holds no `/` and no `\\`"),
            (
                "a\0b",
                "a service's name holds no zero character, where Windows ends a text",
            ),
        ] {
            assert_eq!(why_no_name(name), Some(why), "{name:?}");
        }
    }

    #[test]
    fn each_way_a_service_starts_and_each_account_has_one_word_and_reads_back_from_what_windows_holds()
     {
        for (start, word, code) in [
            (Start::Auto, "auto", 2),
            (Start::Demand, "demand", 3),
            (Start::Disabled, "disabled", 4),
        ] {
            assert_eq!(start.word(), word);
            assert_eq!(Start::of_word(word), Some(start));
            assert_eq!(start.code(), code);
            assert_eq!(Start::of_code(code), Some(start));
        }
        // A driver's two, at boot and with the system, and a word of
        // another case.
        assert_eq!(Start::of_code(0), None);
        assert_eq!(Start::of_code(1), None);
        assert_eq!(Start::of_word("Auto"), None);

        for (account, word, start_name) in [
            (Account::LocalSystem, "LocalSystem", "LocalSystem"),
            (
                Account::LocalService,
                "LocalService",
                "NT AUTHORITY\\LocalService",
            ),
            (
                Account::NetworkService,
                "NetworkService",
                "NT AUTHORITY\\NetworkService",
            ),
        ] {
            assert_eq!(account.word(), word);
            assert_eq!(Account::of_word(word), Some(account));
            assert_eq!(account.start_name(), start_name);
            assert_eq!(Account::of_start_name(start_name), Some(account));
            assert_eq!(
                Account::of_start_name(&start_name.to_uppercase()),
                Some(account)
            );
        }
        // An account that signs in with a password is none of the three.
        assert_eq!(Account::of_word(".\\deploy"), None);
        assert_eq!(Account::of_start_name(".\\deploy"), None);
        assert_eq!(Account::of_word("localsystem"), None);
    }

    #[test]
    fn a_service_s_command_line_is_its_program_s_path_in_quotes() {
        assert_eq!(
            command_line("C:\\Program Files\\lusid test\\service.exe"),
            "\"C:\\Program Files\\lusid test\\service.exe\""
        );
    }

    #[test]
    fn each_operation_ends_well_waits_or_names_the_call_windows_refused() {
        for (operation, took, left) in [
            (create(), Took::Called(DONE), Left::Nothing),
            (configure(), Took::Called(DONE), Left::Nothing),
            (start(), Took::Called(DONE), Left::WaitFor(RUNNING)),
            // A service that runs already is waited on as any start.
            (start(), Took::Called(RUNS_ALREADY), Left::WaitFor(RUNNING)),
            (stop(), Took::Called(DONE), Left::WaitFor(STOPPED)),
            // A stop of a stopped service, and of one that is not there.
            (stop(), Took::Called(NOT_ACTIVE), Left::Nothing),
            (stop(), Took::NoService(NOT_THERE), Left::Nothing),
            (delete(), Took::Called(DONE), Left::Nothing),
            (delete(), Took::Called(MARKED_FOR_DELETE), Left::Nothing),
            (delete(), Took::NoService(NOT_THERE), Left::Nothing),
        ] {
            let came = came_of(&operation, took).map_err(|error| error.to_string());
            assert_eq!(came, Ok(left), "{operation}");
        }

        for (operation, took, said) in [
            (
                create(),
                Took::NoManager(5),
                "could not reach the service manager to make the service `lusid-test`: access is denied (Windows's error 5)",
            ),
            (
                create(),
                Took::Called(1073),
                "could not make the service `lusid-test`: a service of that name is there (Windows's error 1073)",
            ),
            (
                configure(),
                Took::NoService(NOT_THERE),
                "could not open the service `lusid-test` to configure it: it is not there (Windows's error 1060)",
            ),
            (
                configure(),
                Took::Called(MARKED_FOR_DELETE),
                "could not configure the service `lusid-test`: it is to be removed once every program that holds it open lets go (Windows's error 1072)",
            ),
            (
                start(),
                Took::NoService(5),
                "could not open the service `lusid-test` to start it: access is denied (Windows's error 5)",
            ),
            // A program that is no service.
            (
                start(),
                Took::Called(1053),
                "could not start the service `lusid-test`: the service manager waited for an answer and got none, as from a program that is no service (Windows's error 1053)",
            ),
            (
                start(),
                Took::Called(1058),
                "could not start the service `lusid-test`: it is disabled (Windows's error 1058)",
            ),
            (
                start(),
                Took::Called(2),
                "could not start the service `lusid-test`: its program's file is not there (Windows's error 2)",
            ),
            (
                stop(),
                Took::Called(1051),
                "could not stop the service `lusid-test`: other services that run depend on it (Windows's error 1051)",
            ),
            (
                delete(),
                Took::NoService(5),
                "could not open the service `lusid-test` to remove it: access is denied (Windows's error 5)",
            ),
            (
                delete(),
                Took::Called(9999),
                "could not remove the service `lusid-test`: Windows's error 9999, which `net helpmsg 9999` names",
            ),
        ] {
            let refused = came_of(&operation, took).expect_err("refused");
            assert_eq!(refused.to_string(), said, "{operation}");
        }
    }

    fn status(state: u32, check_point: u32, wait_hint: u32) -> Result<Status, u32> {
        Ok(Status {
            state,
            exit_code: 0,
            check_point,
            wait_hint,
        })
    }

    /// A start and a stop are each waited on by reads of the service's
    /// status: one each tenth of its wait hint, from one second to ten,
    /// until the service is as wanted, a start has stopped again, or its
    /// check point has not risen within its wait hint, or within 30
    /// seconds where that is longer.
    #[test]
    fn a_wait_on_a_start_or_a_stop_looks_again_by_the_service_s_wait_hint_and_gives_up_where_its_check_point_does_not_rise_within_the_hint_or_30_seconds()
     {
        let (starting, stopping, paused) = (2, 3, 7);

        // The manager's own first word: start pending, check point 0 and
        // a wait hint of two seconds. Then it runs.
        let mut waiting = Waiting::for_state(RUNNING);
        assert_eq!(
            waiting.read(status(starting, 0, 2_000), 0),
            Look::Again { after: 1_000 }
        );
        assert_eq!(
            waiting.read(status(RUNNING, 0, 0), 1_000),
            Look::Over(Ok(()))
        );

        // A service that already runs is waited on no longer.
        let mut waiting = Waiting::for_state(RUNNING);
        assert_eq!(waiting.read(status(RUNNING, 0, 0), 0), Look::Over(Ok(())));

        // A service that says nothing of how long it needs is given 30
        // seconds, whether it is to start or to stop: a look a second,
        // and the wait is over at the first one past them.
        for (wanted, pending) in [(RUNNING, starting), (STOPPED, stopping), (RUNNING, paused)] {
            for wait_hint in [0, 2_000] {
                let mut waiting = Waiting::for_state(wanted);
                let pending = status(pending, 0, wait_hint);
                assert_eq!(waiting.read(pending, 0), Look::Again { after: 1_000 });
                for _ in 0..30 {
                    assert_eq!(waiting.read(pending, 1_000), Look::Again { after: 1_000 });
                }
                let state = pending.expect("a status").state;
                assert_eq!(
                    waiting.read(pending, 1_000),
                    Look::Over(Err(Ended::NoProgress { state }))
                );
            }
        }
        // A service that takes a few seconds to stop, with no wait hint,
        // has stopped.
        let mut waiting = Waiting::for_state(STOPPED);
        assert_eq!(
            waiting.read(status(stopping, 0, 0), 0),
            Look::Again { after: 1_000 }
        );
        for _ in 0..5 {
            assert_eq!(
                waiting.read(status(stopping, 0, 0), 1_000),
                Look::Again { after: 1_000 }
            );
        }
        assert_eq!(
            waiting.read(status(STOPPED, 0, 0), 1_000),
            Look::Over(Ok(()))
        );

        // A longer wait hint is the service's own word, and is kept: a
        // look each tenth of it, and no progress only once it has passed.
        let mut waiting = Waiting::for_state(RUNNING);
        let slow = status(starting, 0, 60_000);
        assert_eq!(waiting.read(slow, 0), Look::Again { after: 6_000 });
        for _ in 0..10 {
            assert_eq!(waiting.read(slow, 6_000), Look::Again { after: 6_000 });
        }
        assert_eq!(
            waiting.read(slow, 6_000),
            Look::Over(Err(Ended::NoProgress { state: starting }))
        );

        // A check point that rises starts the wait over, and a look is
        // ten seconds apart at most.
        let mut waiting = Waiting::for_state(RUNNING);
        assert_eq!(
            waiting.read(status(starting, 1, 30_000), 0),
            Look::Again { after: 3_000 }
        );
        for check_point in 2..40 {
            assert_eq!(
                waiting.read(status(starting, check_point, 30_000), 3_000),
                Look::Again { after: 3_000 }
            );
        }
        assert_eq!(
            waiting.read(status(starting, 40, 600_000), 3_000),
            Look::Again { after: 10_000 }
        );

        // A service that was to run and is stopped has failed to start.
        let mut waiting = Waiting::for_state(RUNNING);
        let stopped = Status {
            state: STOPPED,
            exit_code: 1067,
            check_point: 0,
            wait_hint: 0,
        };
        assert_eq!(
            waiting.read(Ok(stopped), 0),
            Look::Over(Err(Ended::Stopped { exit_code: 1067 }))
        );

        // A service that was to stop and is not there any more is as
        // wanted: one marked to be removed goes as it stops. Any other
        // read that failed ends the wait, and so does that one for a
        // start.
        let mut waiting = Waiting::for_state(STOPPED);
        assert_eq!(waiting.read(Err(NOT_THERE), 1_000), Look::Over(Ok(())));
        assert_eq!(
            waiting.read(Err(5), 1_000),
            Look::Over(Err(Ended::NotRead { status: 5 }))
        );
        let mut waiting = Waiting::for_state(RUNNING);
        assert_eq!(
            waiting.read(Err(NOT_THERE), 1_000),
            Look::Over(Err(Ended::NotRead { status: NOT_THERE }))
        );

        for (did, ended, said) in [
            (
                "start",
                Ended::Stopped { exit_code: 1067 },
                "the service `lusid-test` did not start: it stopped again, with the exit code 1067",
            ),
            (
                "stop",
                Ended::NoProgress { state: stopping },
                "the service `lusid-test` did not stop: it made no progress within 30 seconds, or within the longer time it asked for, and is stopping",
            ),
            (
                "start",
                Ended::NoProgress { state: paused },
                "the service `lusid-test` did not start: it made no progress within 30 seconds, or within the longer time it asked for, and is paused",
            ),
            (
                "stop",
                Ended::NotRead { status: 5 },
                "the service `lusid-test` did not stop: its state could not be read: access is denied (Windows's error 5)",
            ),
        ] {
            let error = WindowsServiceApplyError::DidNot {
                name: named("lusid-test"),
                did,
                ended,
            };
            assert_eq!(error.to_string(), said);
        }
    }

    #[test]
    fn each_operation_on_a_service_says_what_it_does_and_is_the_machine_s_side_s() {
        for (operation, said) in [
            (
                create(),
                "WindowsService::Create(lusid-test, program = C:\\Program Files\\lusid test\\service.exe, account = LocalService, start = auto)",
            ),
            (
                configure(),
                "WindowsService::Configure(lusid-test, start = demand)",
            ),
            (start(), "WindowsService::Start(lusid-test)"),
            (stop(), "WindowsService::Stop(lusid-test)"),
            (delete(), "WindowsService::Delete(lusid-test)"),
        ] {
            assert_eq!(operation.to_string(), said);
            assert!(operation.under_sudo(), "{operation}");
            assert_eq!(WindowsService::offline(&operation), Offline::PlanError);
        }
    }

    #[test]
    fn each_state_of_a_service_has_its_word() {
        for (state, word) in [
            (STOPPED, "stopped"),
            (2, "starting"),
            (3, "stopping"),
            (RUNNING, "running"),
            (5, "continuing"),
            (6, "pausing"),
            (7, "paused"),
            (99, "in the state 99"),
        ] {
            assert_eq!(state_word(state), word);
        }
    }

    // Rests on Windows's own headers, as `windows-sys` holds them.
    #[cfg(windows)]
    #[test]
    fn each_status_and_each_state_is_numbered_as_windows_numbers_it() {
        use windows_sys::Win32::{Foundation as windows, System::Services as services};

        assert_eq!(NOT_VALID, windows::ERROR_INVALID_PARAMETER);
        assert_eq!(NOT_THERE, windows::ERROR_SERVICE_DOES_NOT_EXIST);
        assert_eq!(RUNS_ALREADY, windows::ERROR_SERVICE_ALREADY_RUNNING);
        assert_eq!(NOT_ACTIVE, windows::ERROR_SERVICE_NOT_ACTIVE);
        assert_eq!(MARKED_FOR_DELETE, windows::ERROR_SERVICE_MARKED_FOR_DELETE);
        for (status, word) in [
            (windows::ERROR_FILE_NOT_FOUND, "its program's file"),
            (windows::ERROR_PATH_NOT_FOUND, "its program's file"),
            (windows::ERROR_ACCESS_DENIED, "access is denied"),
            (windows::ERROR_INVALID_NAME, "the name is not valid"),
            (windows::ERROR_DEPENDENT_SERVICES_RUNNING, "depend on it"),
            (windows::ERROR_INVALID_SERVICE_CONTROL, "that control"),
            (windows::ERROR_SERVICE_REQUEST_TIMEOUT, "got none"),
            (windows::ERROR_SERVICE_DATABASE_LOCKED, "is locked"),
            (windows::ERROR_INVALID_SERVICE_ACCOUNT, "the account"),
            (windows::ERROR_SERVICE_DISABLED, "it is disabled"),
            (
                windows::ERROR_SERVICE_CANNOT_ACCEPT_CTRL,
                "takes no control",
            ),
            (windows::ERROR_SERVICE_DEPENDENCY_FAIL, "did not start"),
            (windows::ERROR_SERVICE_LOGON_FAILED, "could not sign in"),
            (windows::ERROR_SERVICE_EXISTS, "of that name is there"),
            (windows::ERROR_SERVICE_DEPENDENCY_DELETED, "is not there"),
            (windows::ERROR_DUPLICATE_SERVICE_NAME, "display name"),
        ] {
            assert!(said(status).contains(word), "{status}: {}", said(status));
        }

        assert_eq!(STOPPED, services::SERVICE_STOPPED);
        assert_eq!(RUNNING, services::SERVICE_RUNNING);
        assert_eq!(state_word(services::SERVICE_START_PENDING), "starting");
        assert_eq!(state_word(services::SERVICE_STOP_PENDING), "stopping");
        assert_eq!(state_word(services::SERVICE_CONTINUE_PENDING), "continuing");
        assert_eq!(state_word(services::SERVICE_PAUSE_PENDING), "pausing");
        assert_eq!(state_word(services::SERVICE_PAUSED), "paused");
        assert_eq!(A_PROGRAM_S, services::SERVICE_WIN32);
        assert_eq!(Start::Auto.code(), services::SERVICE_AUTO_START);
        assert_eq!(Start::Demand.code(), services::SERVICE_DEMAND_START);
        assert_eq!(Start::Disabled.code(), services::SERVICE_DISABLED);
    }

    /// The reads the probe makes, made for real on the machine the suite
    /// runs on, over a service every Windows holds and a name lusid
    /// never makes. Nothing is made and nothing is changed.
    // Rests on Windows's own service manager.
    #[cfg(windows)]
    #[test]
    fn this_machine_s_service_manager_reads_a_service_of_windows_s_own_and_tells_a_name_no_service_has()
     {
        let reading = read("EventLog").expect("a build for Windows");
        let Reading::Service {
            service_type,
            start_type,
            command_line,
            start_name,
            current_state,
        } = &reading
        else {
            panic!("{reading:?}");
        };
        assert_ne!(service_type & A_PROGRAM_S, 0, "{reading:?}");
        assert_eq!(
            Start::of_code(*start_type),
            Some(Start::Auto),
            "{reading:?}"
        );
        assert!(
            command_line.to_lowercase().contains("svchost.exe"),
            "{reading:?}"
        );
        assert_eq!(
            Account::of_start_name(start_name),
            Some(Account::LocalService),
            "{reading:?}"
        );
        assert_eq!(*current_state, RUNNING, "{reading:?}");

        // A name is read in any case.
        assert_eq!(read("EVENTLOG"), Ok(reading.clone()));

        // A read makes no service: the second finds none either.
        for _ in 0..2 {
            assert_eq!(
                read("lusid-no-such-service"),
                Ok(Reading::NoService(NOT_THERE))
            );
        }

        // A text that holds a zero is never read as the text before it.
        assert_eq!(read("EventLog\0x"), Ok(Reading::NoService(NOT_VALID)));
    }

    /// The road every change takes, walked for real on the machine the
    /// suite runs on, over a name lusid never makes: the calls, and what
    /// came of them. A stop and a removal of a service that is not there
    /// are done, and a start and a new start type are refused by name.
    /// Nothing is made and nothing is changed. That the calls are made
    /// off the run's task is held by no test: this one would pass with
    /// them on it.
    // Rests on Windows's own service manager.
    #[cfg(windows)]
    #[tokio::test]
    async fn this_machine_s_service_manager_takes_a_stop_and_a_removal_of_a_name_no_service_has_as_done_and_refuses_its_start()
     {
        let name = || named("lusid-no-such-service");
        for done in [
            WindowsServiceOperation::Stop { name: name() },
            WindowsServiceOperation::Delete { name: name() },
        ] {
            let took = take(done.clone()).await.map_err(|error| error.to_string());
            assert_eq!(took, Ok(()), "{done}");
        }
        for (refused, did) in [
            (WindowsServiceOperation::Start { name: name() }, "start"),
            (
                WindowsServiceOperation::Configure {
                    name: name(),
                    start: Start::Demand,
                },
                "configure",
            ),
        ] {
            let error = take(refused.clone()).await.expect_err("refused");
            assert!(
                matches!(
                    &error,
                    WindowsServiceApplyError::Service {
                        status: NOT_THERE,
                        ..
                    }
                ),
                "{refused}: {error}"
            );
            assert_eq!(
                error.to_string(),
                format!(
                    "could not open the service `lusid-no-such-service` to {did} it: it is not there (Windows's error 1060)"
                )
            );
        }
        assert_eq!(
            read("lusid-no-such-service"),
            Ok(Reading::NoService(NOT_THERE))
        );
    }
}
