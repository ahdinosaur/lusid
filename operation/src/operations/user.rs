//! The operations of a user account, each with a case for Linux, one for
//! macOS and one for Windows. [`OsKind::BUILT_FOR`] picks the case in
//! [`User::apply`] and in [`processes_of`], and nowhere else: each case is a
//! plain function of its inputs, built and tested on every system, down to
//! the commands of Linux and macOS and the steps of Windows. The calls that
//! take a step of Windows's are in a build for Windows alone.
//!
//! On Linux an account is changed by shadow's `useradd`, `usermod` and
//! `userdel`. On macOS it is a record of the local directory node, changed by
//! Apple's `dscl`, with `dseditgroup` for a group's members and
//! `createhomedir` for the home ([`macos`]). On Windows it is an entry of
//! the machine's account database, changed by the system's own calls with
//! no program started ([`windows`]).

use async_trait::async_trait;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_fs::LookupError;
use lusid_system::OsKind;
use serde::{Deserialize, Serialize};
use std::{
    fmt::Display,
    io,
    path::{Path, PathBuf},
    pin::Pin,
    process::ExitStatus,
};
use thiserror::Error;
use tokio::io::AsyncRead;
use tracing::info;

use crate::spawn::{spawn_checked, spawn_read};
use crate::sudo::{empty_stderr, empty_stdout};
use crate::{Offline, OperationType};

use crate::operations::file::FilePath;

pub mod macos;
pub mod windows;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UserOperation {
    Add {
        name: String,
        uid: Option<u32>,
        primary_group: Option<String>,
        /// Supplementary groups to set at creation via `useradd -G`. Since the
        /// account doesn't exist yet there's nothing to preserve, so this is
        /// just the initial set.
        append_groups: Vec<String>,
        comment: Option<String>,
        home: Option<FilePath>,
        shell: Option<String>,
        system: bool,
        create_home: bool,
    },
    Modify {
        name: String,
        uid: Option<u32>,
        primary_group: Option<String>,
        /// Supplementary groups to append via `usermod -aG`, leaving any groups
        /// not listed here untouched. `None` skips the group flag entirely.
        append_groups: Option<Vec<String>>,
        comment: Option<String>,
        home: Option<FilePath>,
        shell: Option<String>,
    },
    /// End what the account runs, ahead of its [`Delete`](Self::Delete):
    /// `userdel` refuses an account that still runs a process.
    EndProcesses {
        name: String,
    },
    Delete {
        name: String,
        remove_home: bool,
    },
}

/// How long the processes of an account that is to be removed are given to
/// end, in seconds: once after they are asked to, and once more after they
/// are killed.
const PROCESSES_END_WITHIN_SECONDS: u32 = 10;

/// The exit of each system's script where a process outlived its kill.
const OUTLIVED: i32 = 3;

/// Ends what the account `$1`, of the uid `$2`, runs, and gives each step
/// `$3` seconds: the account's linger is turned off and its sessions are
/// ended, where the machine runs systemd's logind, then each process left is
/// asked to end, and killed where it does not.
///
/// A process is the account's where its real, effective or saved uid is, as
/// [`command_of`] reads it.
// Note(cc): a process that runs as one of the account's subordinate uids, as
// in a rootless container, is ended only where it belongs to one of the
// account's sessions or to its user manager. One that is left makes
// `userdel` refuse, in its own words. Trigger: an account that is removed
// while such a container runs outside its sessions.
//
// Note(cc): a process that starts another and ends, both as the list is
// read, is in that list by neither, so the wait can end with the new one
// left. `userdel` then refuses the account. Trigger: a removal refused so
// right after this script passed.
const END_PROCESSES_SCRIPT: &str = r#"
name=$1
uid=$2
within=$3

running() {
    for dir in /proc/[0-9]*; do
        {
            while read -r key real effective saved _; do
                [ "$key" = Uid: ] || continue
                if [ "$real" = "$uid" ] || [ "$effective" = "$uid" ] || [ "$saved" = "$uid" ]; then
                    echo "${dir#/proc/}"
                fi
                break
            done < "$dir/status"
        } 2> /dev/null
    done
}

# Leaves in $pids what still runs once it is gone or the time is up. The
# status of `running` is not read: it is a failure where the last process
# listed, of any account, ended before its read.
wait_for_the_end() {
    waited=0
    while pids=$(running); [ -n "$pids" ] && [ "$waited" -lt "$within" ]; do
        sleep 1
        waited=$((waited + 1))
    done
}

if [ -d /run/systemd/system ] && command -v loginctl > /dev/null; then
    loginctl disable-linger -- "$name" || exit 1
    # logind holds a user only while it has a session or a user manager.
    if loginctl show-user -- "$name" > /dev/null 2>&1; then
        loginctl terminate-user -- "$name" || exit 1
    fi
fi

pids=$(running)
[ -z "$pids" ] || kill -TERM $pids 2> /dev/null
wait_for_the_end
if [ -n "$pids" ]; then
    kill -KILL $pids 2> /dev/null
    wait_for_the_end
fi
[ -z "$pids" ] || exit 3
"#;

/// A process an account runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    /// The process's id.
    pub pid: u32,
    /// The command's name: the kernel's `comm` on Linux, and what `ps`
    /// lists as `comm` on macOS.
    pub command: String,
}

impl Display for Process {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.pid, self.command)
    }
}

/// The processes the account of `uid` runs on this machine: as `/proc` holds
/// them on Linux, and as `ps` lists them on macOS, which has no `/proc`.
// Note(cc): a `/proc` mounted with `hidepid` keeps another user's processes
// from a worker that is not root: their directories are not listed, or
// their `status` cannot be read, which is read here as a process that is
// not the account's. So this finds none, and `userdel` refuses a busy
// account in its own words. Trigger: a machine that mounts `/proc` so.
pub fn processes_of(uid: u32) -> io::Result<Vec<Process>> {
    match OsKind::BUILT_FOR {
        OsKind::Linux => processes_in(Path::new("/proc"), uid),
        OsKind::Macos => macos::processes_listed(uid),
        OsKind::Windows => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "lusid reads no account's processes on Windows",
        )),
    }
}

/// [`processes_of`], over a directory laid out as `/proc`. A process that
/// ends while it is read is not there, and one whose `status` this process
/// may not read is not counted.
fn processes_in(proc: &Path, uid: u32) -> io::Result<Vec<Process>> {
    let mut processes = Vec::new();
    for entry in std::fs::read_dir(proc)? {
        let entry = entry?;
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        let status = match std::fs::read_to_string(entry.path().join("status")) {
            Ok(status) => status,
            Err(error) if has_ended(&error) => continue,
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => continue,
            Err(error) => return Err(error),
        };
        if let Some(command) = command_of(&status, uid) {
            processes.push(Process { pid, command });
        }
    }
    processes.sort_by_key(|process| process.pid);
    Ok(processes)
}

/// Whether a read of a process's file failed because the process ended: its
/// directory is gone, or the read of an open file says there is no such
/// process.
fn has_ended(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::NotFound || is_no_such_process(error)
}

/// Whether `error` is the system's "no such process" (`ESRCH`).
#[cfg(unix)]
fn is_no_such_process(error: &io::Error) -> bool {
    error.raw_os_error() == Some(nix::libc::ESRCH)
}

/// No build for Windows reads a `/proc`, so no read there fails so.
#[cfg(windows)]
fn is_no_such_process(_error: &io::Error) -> bool {
    false
}

/// The command's name from a process's `status` file, where the process is
/// the account's: its real, effective or saved uid is `uid`, as `userdel`
/// reads a process before it refuses an account as in use.
fn command_of(status: &str, uid: u32) -> Option<String> {
    let field = |key: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix(':'))
    };
    let uid = uid.to_string();
    let is_the_account_s = field("Uid")?
        .split_whitespace()
        .take(3)
        .any(|written| written == uid);
    is_the_account_s.then(|| field("Name").unwrap_or_default().trim().to_string())
}

fn names(processes: &[Process]) -> String {
    let names: Vec<String> = processes.iter().map(Process::to_string).collect();
    names.join(", ")
}

impl Display for UserOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UserOperation::Add { name, .. } => write!(f, "User::Add(name = {name})"),
            UserOperation::Modify { name, .. } => write!(f, "User::Modify(name = {name})"),
            UserOperation::EndProcesses { name } => {
                write!(f, "User::EndProcesses(name = {name})")
            }
            UserOperation::Delete { name, remove_home } => {
                write!(
                    f,
                    "User::Delete(name = {name}, remove_home = {remove_home})"
                )
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum UserApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// A machine that is not booted runs nothing, and `/proc` in its root
    /// may be that of the machine the root is built on.
    #[error("the processes of the account `{name}` are not ended on a machine that is not booted")]
    EndProcessesOffline { name: String },

    /// The lookup in the passwd database failed, so nothing says whose
    /// processes to end. The cause is the machine's: its `nsswitch.conf`,
    /// or a service that file names.
    #[error("could not look up the account `{name}`: {source}")]
    LookupUser {
        name: String,
        #[source]
        source: LookupError,
    },

    /// The account went between the probe and the operation. The next
    /// apply finds it gone.
    #[error("no account `{name}` is there to end the processes of")]
    NoSuchUser { name: String },

    /// The plan wants root gone, or the account the run is as: the
    /// worker's, or the login whose `sudo` started it. Run as another
    /// account to remove the second. Root is never removed.
    #[error(
        "the account `{name}` is root or the one this run is as, so ending its processes would end the run"
    )]
    WouldEndTheRun { name: String },

    /// A step ahead of the kill failed: `sudo`, `loginctl` on Linux, or
    /// `ps` on macOS. The operation's stderr says which and why.
    #[error("could not end the processes of the account `{name}`: {status}")]
    EndProcesses { name: String, status: ExitStatus },

    /// A process of the account was still there when the wait after its
    /// kill was up, as one that something starts again is, or one the
    /// kernel cannot end yet. The account is left: end the process by
    /// hand, then apply again.
    #[error(
        "the account `{name}` still runs {processes}, {PROCESSES_END_WITHIN_SECONDS} seconds after each was killed"
    )]
    ProcessesOutlived { name: String, processes: String },

    /// A process outlived its kill, and the machine's processes could not
    /// be read to name it.
    #[error("could not read the processes of the account `{name}`: {source}")]
    ReadProcesses {
        name: String,
        #[source]
        source: io::Error,
    },

    /// On macOS the name is a part of the record's path, so lusid takes
    /// only a name of [`macos::is_record_name`]. A plan for a macOS entry
    /// is refused for an account's name as it is read.
    #[error("`{name}` is no name lusid writes into a record of macOS")]
    NotARecordName { name: String },

    /// On macOS `dscl` picks no id, so the item gives one. A plan for a
    /// macOS entry is refused for it as it is read.
    #[error("the account `{name}` has no `uid`, and on macOS nothing picks one")]
    NeedsUid { name: String },

    /// The item wants another uid than the account has. On macOS the
    /// record alone would take it, and every file of the account would
    /// keep the old one. Change the files' owner and the record by hand,
    /// or give the item the uid the account has.
    #[error(
        "the account `{name}` is not given the uid {uid}: on macOS its files would keep the uid it has"
    )]
    UidChangeOnMacos { name: String, uid: u32 },

    /// The lookup of the primary group failed, so nothing says which id
    /// to write into the record.
    #[error("could not look up the group `{group}`: {source}")]
    LookupGroup {
        group: String,
        #[source]
        source: LookupError,
    },

    /// The item's primary group is not on the machine. On macOS lusid
    /// makes no group.
    #[error("no group `{group}` is there to be the account's primary group")]
    NoSuchGroup { group: String },

    /// The account's home, as the machine holds it, is not plainly the
    /// account's own, so it is not removed, and neither is the account.
    /// Remove the account with `remove_home: false`.
    #[error(
        "the home `{home}` of the account `{name}` is not removed: its last part is not the account's name"
    )]
    HomeNotRemoved { name: String, home: String },

    /// On Windows an account is changed by the system's calls, so no
    /// operation there is a command, and lusid ends no account's
    /// processes. No plan reaches this: an account's processes are not
    /// read there.
    #[error("lusid starts no program for an account on Windows, and ends no account's processes")]
    NoProgramOnWindows,

    /// The operation holds what an account on Windows has nothing for. A
    /// plan for a Windows entry is refused it as it is read.
    #[error("the account `{name}` is given a `{param}`, which an account on Windows does not take")]
    ParamNotOnWindows { name: String, param: &'static str },

    /// On Windows nothing says which account a run is as but the system,
    /// and it did not say.
    #[error("could not read which account this run is as: {source}")]
    RunAs {
        #[source]
        source: io::Error,
    },

    /// The plan wants the account the run is as gone. Run as another
    /// administrator to remove it.
    #[error(
        "the account `{name}` is the one this run is as, and a run removes no account it is as"
    )]
    OwnAccountOnWindows { name: String },

    /// A call that changes an account on Windows was refused, or was not
    /// made.
    #[error(transparent)]
    Windows(#[from] windows::StepError),
}

impl UserOperation {
    /// The Linux case of an operation that is one start of a program of
    /// shadow's: the program, then its arguments. `None` for
    /// [`Self::EndProcesses`], which is a script.
    fn for_linux(&self) -> Option<(&'static str, Vec<String>)> {
        let mut args: Vec<String> = Vec::new();
        let mut flag = |flag: &str, value: String| args.extend([flag.to_string(), value]);
        let program = match self {
            UserOperation::Add {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
                system,
                create_home,
            } => {
                if let Some(uid) = uid {
                    flag("-u", uid.to_string());
                }
                if let Some(group) = primary_group {
                    flag("-g", group.clone());
                }
                if !append_groups.is_empty() {
                    flag("-G", append_groups.join(","));
                }
                if let Some(comment) = comment {
                    flag("-c", comment.clone());
                }
                if let Some(home) = home {
                    flag("-d", home.to_string());
                }
                if let Some(shell) = shell {
                    flag("-s", shell.clone());
                }
                if *system {
                    args.push("-r".into());
                }
                args.push(if *create_home { "-m" } else { "-M" }.into());
                args.extend(["--".to_string(), name.clone()]);
                "useradd"
            }
            UserOperation::Modify {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
            } => {
                if let Some(uid) = uid {
                    flag("-u", uid.to_string());
                }
                if let Some(group) = primary_group {
                    flag("-g", group.clone());
                }
                if let Some(groups) = append_groups {
                    // `-aG` appends rather than replacing: groups the user is already
                    // a member of are untouched, including ones not listed here.
                    flag("-aG", groups.join(","));
                }
                if let Some(comment) = comment {
                    flag("-c", comment.clone());
                }
                if let Some(home) = home {
                    // Note(cc): we set the home path in /etc/passwd but don't pass `-m` to
                    // move the existing home contents - that would touch user data, which is
                    // out of scope for a declarative "this is the home dir" statement.
                    flag("-d", home.to_string());
                }
                if let Some(shell) = shell {
                    flag("-s", shell.clone());
                }
                args.extend(["--".to_string(), name.clone()]);
                "usermod"
            }
            UserOperation::Delete { name, remove_home } => {
                if *remove_home {
                    args.push("-r".into());
                }
                args.extend(["--".to_string(), name.clone()]);
                "userdel"
            }
            UserOperation::EndProcesses { .. } => return None,
        };
        Some((program, args))
    }

    /// The macOS case of the same operations: the steps of
    /// [`macos`], in order. `gid_of` looks a group's id up and `home_of`
    /// an account's home, each asked only where a step needs it.
    fn for_macos(
        &self,
        gid_of: impl Fn(&str) -> Result<Option<u32>, LookupError>,
        home_of: impl Fn(&str) -> Result<Option<PathBuf>, LookupError>,
    ) -> Result<Vec<macos::Step>, UserApplyError> {
        let gid = |group: &str| macos::gid_of(group, gid_of(group));
        match self {
            UserOperation::Add {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
                system,
                create_home,
            } => {
                debug_assert!(!system, "a plan for a macOS entry is refused a `system`");
                macos::add_steps(&macos::Add {
                    name,
                    uid: *uid,
                    gid: gid(primary_group.as_deref().unwrap_or(macos::DEFAULT_GROUP))?,
                    append_groups,
                    comment: comment.as_deref(),
                    home: home.as_ref().map(FilePath::as_path),
                    shell: shell.as_deref(),
                    create_home: *create_home,
                })
            }
            UserOperation::Modify {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
            } => macos::modify_steps(&macos::Modify {
                name,
                uid: *uid,
                gid: primary_group.as_deref().map(gid).transpose()?,
                append_groups: append_groups.as_deref().unwrap_or_default(),
                comment: comment.as_deref(),
                home: home.as_ref().map(FilePath::as_path),
                shell: shell.as_deref(),
            }),
            UserOperation::Delete { name, remove_home } => {
                let home = if *remove_home {
                    macos::home_to_remove(name, home_of(name))?
                } else {
                    None
                };
                macos::delete_steps(name, home.as_deref())
            }
            UserOperation::EndProcesses { .. } => {
                unreachable!("an operation that ends processes builds its own command")
            }
        }
    }

    /// The Windows case of the same operations: the steps of
    /// [`windows`], in order. `run_as` gives the account the run is as,
    /// and is asked only by a removal.
    ///
    /// An account that is made is given no home: Windows makes its
    /// profile when it first signs in, so `create_home` says nothing
    /// here.
    fn for_windows(
        &self,
        run_as: impl FnOnce() -> io::Result<String>,
    ) -> Result<Vec<windows::Step>, UserApplyError> {
        let refuse = |name: &str, given: &[(&'static str, bool)]| match given
            .iter()
            .find(|(_, is_given)| *is_given)
        {
            Some((param, _)) => Err(UserApplyError::ParamNotOnWindows {
                name: name.to_string(),
                param,
            }),
            None => Ok(()),
        };
        match self {
            UserOperation::Add {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
                system,
                create_home: _,
            } => {
                refuse(
                    name,
                    &[
                        ("uid", uid.is_some()),
                        ("group", primary_group.is_some()),
                        ("home", home.is_some()),
                        ("shell", shell.is_some()),
                        ("system", *system),
                    ],
                )?;
                Ok(windows::add_steps(name, append_groups, comment.as_deref()))
            }
            UserOperation::Modify {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
            } => {
                refuse(
                    name,
                    &[
                        ("uid", uid.is_some()),
                        ("group", primary_group.is_some()),
                        ("home", home.is_some()),
                        ("shell", shell.is_some()),
                    ],
                )?;
                Ok(windows::modify_steps(
                    name,
                    append_groups.as_deref().unwrap_or_default(),
                    comment.as_deref(),
                ))
            }
            UserOperation::Delete { name, remove_home } => {
                refuse(name, &[("remove_home", *remove_home)])?;
                let run_as = run_as().map_err(|source| UserApplyError::RunAs { source })?;
                if windows::is_the_run_s_account(name, &run_as) {
                    return Err(UserApplyError::OwnAccountOnWindows { name: name.clone() });
                }
                Ok(vec![windows::Step::Delete { name: name.clone() }])
            }
            UserOperation::EndProcesses { .. } => Err(UserApplyError::NoProgramOnWindows),
        }
    }

    /// The command of an operation that is no script of its own, for `os`.
    fn command_on(&self, os: OsKind) -> Result<Command, UserApplyError> {
        match os {
            OsKind::Linux => {
                let (program, args) = self
                    .for_linux()
                    .expect("an operation that ends processes builds its own command");
                let mut cmd = Command::new(program);
                cmd.args(args);
                Ok(cmd)
            }
            OsKind::Macos => {
                let steps = self.for_macos(lusid_fs::gid_of_group, lusid_fs::home_of_user)?;
                let mut cmd = Command::new("sh");
                cmd.args(["-c", &macos::script_of(&steps)]);
                Ok(cmd)
            }
            OsKind::Windows => Err(UserApplyError::NoProgramOnWindows),
        }
    }
}

/// The script that ends an account's processes on `os`, which takes the
/// account's name, its uid and the seconds each step is given.
///
/// Windows: lusid ends no account's processes there. The case takes
/// neither of the others, and refuses by name.
fn end_processes_script(os: OsKind) -> Result<String, UserApplyError> {
    match os {
        OsKind::Linux => Ok(END_PROCESSES_SCRIPT.to_string()),
        OsKind::Macos => Ok(macos::end_processes_script()),
        OsKind::Windows => Err(UserApplyError::NoProgramOnWindows),
    }
}

/// The uid whose processes [`UserOperation::EndProcesses`] ends for `name`,
/// from what a lookup of the account said and the uids the run is as. Root's
/// and the run's own are refused: the script that ends them is one of them.
fn uid_to_end(
    name: &str,
    lookup: Result<Option<u32>, LookupError>,
    run_as: &[u32],
) -> Result<u32, UserApplyError> {
    let name = || name.to_string();
    let uid = lookup
        .map_err(|source| UserApplyError::LookupUser {
            name: name(),
            source,
        })?
        .ok_or_else(|| UserApplyError::NoSuchUser { name: name() })?;
    if uid == 0 || run_as.contains(&uid) {
        return Err(UserApplyError::WouldEndTheRun { name: name() });
    }
    Ok(uid)
}

/// The uids the run is as: the worker's own, and the one `sudo` says it
/// was started by, where the worker is root under a login's `sudo`, as it
/// is over SSH. That login's session holds the run.
fn the_run_s_uids(own: u32, sudo_uid: Option<&str>) -> Vec<u32> {
    let started_by = sudo_uid.and_then(|uid| uid.parse().ok());
    std::iter::once(own).chain(started_by).collect()
}

/// What the exit of the script that ends an account's processes says, on
/// either system. `left` reads the
/// processes the account still runs, and is asked only where one outlived
/// its kill.
fn end_of_the_ending(
    name: &str,
    status: ExitStatus,
    left: impl FnOnce() -> io::Result<Vec<Process>>,
) -> Result<(), UserApplyError> {
    let name = || name.to_string();
    if status.success() {
        return Ok(());
    }
    if status.code() != Some(OUTLIVED) {
        return Err(UserApplyError::EndProcesses {
            name: name(),
            status,
        });
    }
    let left = left().map_err(|source| UserApplyError::ReadProcesses {
        name: name(),
        source,
    })?;
    Err(UserApplyError::ProcessesOutlived {
        name: name(),
        processes: if left.is_empty() {
            "a process".to_string()
        } else {
            names(&left)
        },
    })
}

#[derive(Debug, Clone)]
pub struct User;

#[async_trait]
impl OperationType for User {
    type Operation = UserOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::AsLive
    }

    // Note(cc): user operations mutate a single named account per call. Merging across
    // operations would require reasoning about ordering of add/modify/delete for the same
    // name - not worth the complexity, so leave each operation standalone.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = UserApplyError;
    type ApplyStdout = Pin<Box<dyn AsyncRead + Send + 'static>>;
    type ApplyStderr = Pin<Box<dyn AsyncRead + Send + 'static>>;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        match operation {
            UserOperation::Add { name, .. } => info!("[user] add: {}", name),
            UserOperation::Modify { name, .. } => info!("[user] modify: {}", name),
            UserOperation::Delete { name, remove_home } => {
                info!("[user] delete: {} (remove_home = {})", name, remove_home)
            }
            UserOperation::EndProcesses { name } => {
                info!("[user] end processes: {}", name);
                if lusid_cmd::is_told_offline() {
                    return Err(UserApplyError::EndProcessesOffline { name: name.clone() });
                }
                let script = end_processes_script(OsKind::BUILT_FOR)?;
                let run_as =
                    lusid_fs::real_uid().map_err(|_| UserApplyError::NoProgramOnWindows)?;
                let uid = uid_to_end(
                    name,
                    lusid_fs::uid_of_user(name),
                    &the_run_s_uids(run_as, std::env::var("SUDO_UID").ok().as_deref()),
                )?;
                let mut cmd = Command::new("sh");
                cmd.args(["-c", &script, "sh", name])
                    .arg(uid.to_string())
                    .arg(PROCESSES_END_WITHIN_SECONDS.to_string());
                let name = name.clone();
                let (ended, stdout, stderr) = spawn_read(cmd.sudo(), move |status| {
                    end_of_the_ending(&name, status, || processes_of(uid))
                })
                .await?;
                return Ok((ended, Box::pin(stdout), Box::pin(stderr)));
            }
        }
        match OsKind::BUILT_FOR {
            // The worker's own calls: an administrator's worker holds the
            // rights from its start, and any other is refused by Windows.
            OsKind::Windows => {
                let steps = operation.for_windows(windows::this_account)?;
                Ok((
                    Box::pin(async move { Ok(windows::take_each(&steps)?) }),
                    empty_stdout(),
                    empty_stderr(),
                ))
            }
            os @ (OsKind::Linux | OsKind::Macos) => {
                let (changed, stdout, stderr) =
                    spawn_checked(operation.command_on(os)?.sudo()).await?;
                Ok((changed, Box::pin(stdout), Box::pin(stderr)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATUS: &str = "Name:\tsleep\nUmask:\t0022\nState:\tS (sleeping)\nPid:\t1309\nUid:\t1001\t1002\t1003\t1004\nGid:\t1001\t1001\t1001\t1001\n";

    #[test]
    fn a_process_is_an_account_s_by_its_real_effective_or_saved_uid() {
        for uid in [1001, 1002, 1003] {
            assert_eq!(command_of(STATUS, uid).as_deref(), Some("sleep"), "{uid}");
        }
        // The filesystem uid is not one `userdel` reads, nor is the pid.
        assert_eq!(command_of(STATUS, 1004), None);
        assert_eq!(command_of(STATUS, 1309), None);
        assert_eq!(command_of("Name:\tsleep\n", 1001), None);
    }

    fn process(proc: &Path, pid: &str, status: Option<&str>) {
        let dir = proc.join(pid);
        std::fs::create_dir(&dir).expect("the process's directory is made");
        if let Some(status) = status {
            std::fs::write(dir.join("status"), status).expect("its status is written");
        }
    }

    #[test]
    fn the_processes_of_an_account_are_those_of_its_uid_in_the_order_of_their_pids() {
        let proc = tempfile::tempdir().expect("a scratch directory is made");
        let of =
            |uid: u32, name: &str| format!("Name:\t{name}\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\n");
        process(proc.path(), "20", Some(&of(1001, "bash")));
        process(proc.path(), "3", Some(&of(1001, "systemd")));
        process(proc.path(), "4", Some(&of(0, "init")));
        // A process that ended between the listing and the read.
        process(proc.path(), "5", None);
        // What `/proc` holds beside the processes.
        process(proc.path(), "self", Some(&of(1001, "self")));
        std::fs::write(proc.path().join("uptime"), "1.0 1.0\n").expect("a file is written");

        let found = processes_in(proc.path(), 1001).expect("the directory reads");
        assert_eq!(names(&found), "3 (systemd), 20 (bash)");
        assert_eq!(processes_in(proc.path(), 1002).expect("it reads"), []);
    }

    /// The read the probe and the operation make, made for real: this
    /// machine's `/proc` holds the test's own process under its own uid.
    // Rests on `/proc`, which Linux alone has.
    #[cfg(target_os = "linux")]
    #[test]
    fn this_machine_s_proc_holds_the_test_s_own_process() {
        let found = processes_of(nix::unistd::getuid().as_raw()).expect("/proc reads");
        assert!(
            found
                .iter()
                .any(|process| process.pid == std::process::id()),
            "{found:?}"
        );
    }

    // Rests on a lookup's own error, `nix`'s errno, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_processes_of_root_and_of_the_run_s_own_account_are_never_ended() {
        assert!(matches!(
            uid_to_end("ada", Ok(Some(1001)), &[1000]),
            Ok(1001)
        ));
        // A worker that is root under the `sudo` of the login 1000.
        let under_sudo = the_run_s_uids(0, Some("1000"));
        assert_eq!(under_sudo, [0, 1000]);
        assert_eq!(the_run_s_uids(1000, None), [1000]);
        for (uid, run_as) in [(0, &[1000][..]), (1000, &[1000]), (1000, &under_sudo)] {
            let refused = uid_to_end("ada", Ok(Some(uid)), run_as);
            assert!(
                matches!(&refused, Err(UserApplyError::WouldEndTheRun { name }) if name == "ada"),
                "{refused:?}"
            );
        }
        let gone = uid_to_end("ada", Ok(None), &[1000]);
        assert!(
            matches!(&gone, Err(UserApplyError::NoSuchUser { name }) if name == "ada"),
            "{gone:?}"
        );
        let failed = uid_to_end("ada", Err(nix::errno::Errno::EIO), &[1000]);
        assert!(
            matches!(&failed, Err(UserApplyError::LookupUser { .. })),
            "{failed:?}"
        );
    }

    /// What the script that ends an account's processes does to ada, who
    /// runs the process 20 until the script has slept `ends_after` times: its
    /// exit, and each signal and sleep in turn. Each step is given 2 seconds,
    /// so a process that ends after `u32::MAX` sleeps outlives them all.
    ///
    /// A scratch directory stands in for `/proc`. Where `one_ended`, the last
    /// entry the script lists there is of a process that ended before its
    /// read. The programs that would reach this machine are functions here,
    /// so nothing is signaled and no time passes.
    // Rests on `sh`, which Unix alone has.
    #[cfg(unix)]
    fn ending_of_ada(ends_after: u32, one_ended: bool) -> (Option<i32>, String) {
        const STAND_INS: &str = r#"
loginctl() { :; }
kill() { echo "kill $*"; }
slept=0
sleep() {
    echo "sleep $*"
    slept=$((slept + 1))
    [ "$slept" -ne "$ENDS_AFTER" ] || rm -r ./20
    # A wait that never gives up ends the script here.
    [ "$slept" -lt 9 ] || exit 9
}
"#;
        let proc = tempfile::tempdir().expect("a scratch directory is made");
        process(proc.path(), "20", Some("Uid:\t1001\t1001\t1001\t1001\n"));
        process(proc.path(), "3", Some("Uid:\t0\t0\t0\t0\n"));
        if one_ended {
            process(proc.path(), "4", None);
        }
        let script = END_PROCESSES_SCRIPT.replace("/proc/", "./");
        let output = std::process::Command::new("sh")
            .args(["-c", &format!("{STAND_INS}{script}")])
            .args(["sh", "ada", "1001", "2"])
            .env("ENDS_AFTER", ends_after.to_string())
            .current_dir(proc.path())
            .output()
            .expect("sh starts");
        let steps = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), steps)
    }

    // Rests on `sh`, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_process_of_any_account_that_ends_as_the_list_is_read_does_not_end_the_wait() {
        assert_eq!(
            ending_of_ada(1, true),
            (Some(0), "kill -TERM 20\nsleep 1\n".into())
        );
        assert_eq!(
            ending_of_ada(3, true),
            (
                Some(0),
                "kill -TERM 20\nsleep 1\nsleep 1\nkill -KILL 20\nsleep 1\n".into()
            )
        );
    }

    // Rests on `sh`, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_wait_ends_once_no_process_of_the_account_is_left_and_gives_up_at_its_time() {
        assert_eq!(
            ending_of_ada(1, false),
            (Some(0), "kill -TERM 20\nsleep 1\n".into())
        );
        assert_eq!(
            ending_of_ada(u32::MAX, false),
            (
                Some(OUTLIVED),
                "kill -TERM 20\nsleep 1\nsleep 1\nkill -KILL 20\nsleep 1\nsleep 1\n".into()
            )
        );
    }

    #[test]
    fn a_process_that_outlives_its_kill_fails_the_operation_by_the_account_and_the_process() {
        assert!(END_PROCESSES_SCRIPT.contains(&format!("|| exit {OUTLIVED}\n")));
        let exit = lusid_cmd::exited_with;
        let left = || {
            Ok(vec![Process {
                pid: 1309,
                command: "sleep".into(),
            }])
        };
        let unread = || panic!("the processes are read only where one outlived its kill");
        assert!(end_of_the_ending("ada", exit(0), unread).is_ok());

        let outlived = end_of_the_ending("ada", exit(OUTLIVED), left)
            .expect_err("the operation fails")
            .to_string();
        assert_eq!(
            outlived,
            "the account `ada` still runs 1309 (sleep), 10 seconds after each was killed"
        );

        // A step that failed has said why on its stderr.
        let failed = end_of_the_ending("ada", exit(1), unread);
        assert!(
            matches!(&failed, Err(UserApplyError::EndProcesses { name, .. }) if name == "ada"),
            "{failed:?}"
        );
    }

    fn add() -> UserOperation {
        UserOperation::Add {
            name: "ada".into(),
            uid: Some(1500),
            primary_group: Some("staff".into()),
            append_groups: vec!["sudo".into(), "docker".into()],
            comment: Some("Ada Lovelace".into()),
            home: Some(FilePath::new("/srv/ada")),
            shell: Some("/bin/bash".into()),
            system: false,
            create_home: true,
        }
    }

    fn modify() -> UserOperation {
        UserOperation::Modify {
            name: "ada".into(),
            uid: None,
            primary_group: Some("staff".into()),
            append_groups: Some(vec!["admin".into()]),
            comment: None,
            home: None,
            shell: Some("/bin/sh".into()),
        }
    }

    fn delete(remove_home: bool) -> UserOperation {
        UserOperation::Delete {
            name: "ada".into(),
            remove_home,
        }
    }

    fn line(command: Option<(&'static str, Vec<String>)>) -> String {
        let (program, args) = command.expect("one program");
        format!("{program} {}", args.join(" "))
    }

    #[test]
    fn each_operation_of_a_user_for_linux_is_one_start_of_useradd_usermod_or_userdel() {
        assert_eq!(
            line(add().for_linux()),
            "useradd -u 1500 -g staff -G sudo,docker -c Ada Lovelace -d /srv/ada -s /bin/bash -m -- ada"
        );
        let system = UserOperation::Add {
            name: "svc".into(),
            uid: None,
            primary_group: None,
            append_groups: Vec::new(),
            comment: None,
            home: None,
            shell: None,
            system: true,
            create_home: false,
        };
        assert_eq!(line(system.for_linux()), "useradd -r -M -- svc");
        assert_eq!(
            line(modify().for_linux()),
            "usermod -g staff -aG admin -s /bin/sh -- ada"
        );
        assert_eq!(line(delete(true).for_linux()), "userdel -r -- ada");
        assert_eq!(line(delete(false).for_linux()), "userdel -- ada");
        let ends = UserOperation::EndProcesses { name: "ada".into() };
        assert!(ends.for_linux().is_none());
        assert_eq!(
            add()
                .command_on(OsKind::Linux)
                .expect("a command")
                .to_string(),
            "useradd -u 1500 -g staff -G sudo,docker -c 'Ada Lovelace' -d /srv/ada -s /bin/bash -m -- ada"
        );
    }

    #[test]
    fn each_operation_of_a_user_for_macos_is_the_steps_of_dscl_with_the_ids_and_the_home_looked_up()
    {
        let gids = |group: &str| {
            Ok(match group {
                "staff" => Some(20),
                "admin" => Some(80),
                _ => None,
            })
        };
        let home = |_: &str| Ok(Some(PathBuf::from("/Users/ada")));
        let unasked =
            |_: &str| -> Result<Option<PathBuf>, LookupError> { panic!("no home is looked up") };
        let lines = |steps: Vec<macos::Step>| -> Vec<String> {
            steps.iter().map(|step| step.join(" ")).collect()
        };

        let steps = add().for_macos(gids, unasked).expect("the steps");
        assert_eq!(
            steps[3].join(" "),
            "dscl . -create /Users/ada PrimaryGroupID 20"
        );
        assert_eq!(
            steps.last().expect("a step").join(" "),
            "createhomedir -c -u ada"
        );

        // An item that names no group is in `staff`.
        let UserOperation::Add { name, uid, .. } = add() else {
            unreachable!()
        };
        let bare = UserOperation::Add {
            name,
            uid,
            primary_group: None,
            append_groups: Vec::new(),
            comment: None,
            home: None,
            shell: None,
            system: false,
            create_home: false,
        };
        assert_eq!(
            lines(bare.for_macos(gids, unasked).expect("the steps"))[3],
            "dscl . -create /Users/ada PrimaryGroupID 20"
        );

        assert_eq!(
            lines(modify().for_macos(gids, unasked).expect("the steps")),
            [
                "dscl . -create /Users/ada PrimaryGroupID 20",
                "dseditgroup -o edit -n . -a ada -t user admin",
                "dscl . -create /Users/ada UserShell /bin/sh",
            ]
        );
        assert_eq!(
            lines(delete(true).for_macos(gids, home).expect("the steps")),
            ["rm -rf -- /Users/ada", "dscl . -delete /Users/ada"]
        );
        assert_eq!(
            lines(delete(false).for_macos(gids, unasked).expect("the steps")),
            ["dscl . -delete /Users/ada"]
        );

        // A primary group the machine does not hold is refused by name.
        let UserOperation::Modify { name, .. } = modify() else {
            unreachable!()
        };
        let crew = UserOperation::Modify {
            name,
            uid: None,
            primary_group: Some("crew".into()),
            append_groups: None,
            comment: None,
            home: None,
            shell: None,
        };
        let refused = crew.for_macos(gids, unasked);
        assert!(
            matches!(&refused, Err(UserApplyError::NoSuchGroup { group }) if group == "crew"),
            "{refused:?}"
        );
    }

    #[test]
    fn each_operation_of_a_user_for_windows_is_the_steps_of_the_system_s_calls_and_a_param_windows_has_nothing_for_is_refused()
     {
        let run_as = || Ok("grace".to_string());
        let unasked = || -> io::Result<String> { panic!("only a removal asks who the run is as") };
        let lines = |steps: Vec<windows::Step>| -> Vec<String> {
            steps.iter().map(windows::Step::to_string).collect()
        };
        let made = UserOperation::Add {
            name: "ada".into(),
            uid: None,
            primary_group: None,
            append_groups: vec!["Users".into()],
            comment: Some("Ada Lovelace".into()),
            home: None,
            shell: None,
            system: false,
            // What an atom holds where its item says nothing of a home.
            create_home: true,
        };
        assert_eq!(
            lines(made.for_windows(unasked).expect("the steps")),
            [
                "make the account `ada`",
                "give the account `ada` the full name `Ada Lovelace`",
                "add the account `ada` to the local group `Users`",
            ]
        );
        let changed = UserOperation::Modify {
            name: "ada".into(),
            uid: None,
            primary_group: None,
            append_groups: Some(vec!["Administrators".into()]),
            comment: None,
            home: None,
            shell: None,
        };
        assert_eq!(
            lines(changed.for_windows(unasked).expect("the steps")),
            ["add the account `ada` to the local group `Administrators`"]
        );
        assert_eq!(
            lines(delete(false).for_windows(run_as).expect("the steps")),
            ["remove the account `ada`"]
        );

        // The account the run is as is never removed, in any case of its
        // name.
        let own = delete(false).for_windows(|| Ok("ADA".to_string()));
        assert!(
            matches!(&own, Err(UserApplyError::OwnAccountOnWindows { name }) if name == "ada"),
            "{own:?}"
        );
        let unread = delete(false).for_windows(|| Err(io::Error::other("no name")));
        assert!(
            matches!(&unread, Err(UserApplyError::RunAs { .. })),
            "{unread:?}"
        );

        // What a plan for Windows is refused as it is read is refused
        // here too, by the param's name, and makes no step.
        let refused = |operation: UserOperation| match operation.for_windows(unasked) {
            Err(UserApplyError::ParamNotOnWindows { name, param }) => {
                assert_eq!(name, "ada");
                param
            }
            other => panic!("{other:?}"),
        };
        assert_eq!(refused(add()), "uid");
        assert_eq!(refused(modify()), "group");
        assert_eq!(refused(delete(true)), "remove_home");
        let ends = UserOperation::EndProcesses { name: "ada".into() };
        let ends = ends.for_windows(unasked);
        assert!(
            matches!(ends, Err(UserApplyError::NoProgramOnWindows)),
            "{ends:?}"
        );
        let no_command = delete(false).command_on(OsKind::Windows);
        assert!(
            matches!(no_command, Err(UserApplyError::NoProgramOnWindows)),
            "{no_command:?}"
        );
    }

    #[test]
    fn the_script_that_ends_an_account_s_processes_is_each_system_s_own() {
        let script = |os| end_processes_script(os).expect("the system has a script");
        assert_eq!(script(OsKind::Linux), END_PROCESSES_SCRIPT);
        let macos = script(OsKind::Macos);
        assert!(
            macos.contains("ps -A") && !macos.contains("/proc"),
            "{macos}"
        );
        assert!(!END_PROCESSES_SCRIPT.contains("ps -A"));
        let windows = end_processes_script(OsKind::Windows);
        assert!(
            matches!(windows, Err(UserApplyError::NoProgramOnWindows)),
            "{windows:?}"
        );
    }
}
