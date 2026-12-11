use async_trait::async_trait;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use serde::{Deserialize, Serialize};
use std::{fmt::Display, io, path::Path, pin::Pin, process::ExitStatus};
use thiserror::Error;
use tokio::process::{ChildStderr, ChildStdout};
use tracing::info;

use crate::spawn::{spawn_checked, spawn_read};
use crate::{Offline, OperationType};

use crate::operations::file::FilePath;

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

/// The exit of [`END_PROCESSES_SCRIPT`] where a process outlived its kill.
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

# Leaves in $pids what still runs once it is gone or the time is up.
wait_for_the_end() {
    waited=0
    while pids=$(running) && [ -n "$pids" ] && [ "$waited" -lt "$within" ]; do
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
    /// The command's name, as the kernel's `comm` has it.
    pub command: String,
}

impl Display for Process {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.pid, self.command)
    }
}

/// The processes the account of `uid` runs on this machine, as `/proc` holds
/// them.
// Note(cc): a `/proc` mounted with `hidepid` keeps another user's processes
// from a worker that is not root: their directories are not listed, or
// their `status` cannot be read, which is read here as a process that is
// not the account's. So this finds none, and `userdel` refuses a busy
// account in its own words. Trigger: a machine that mounts `/proc` so.
pub fn processes_of(uid: u32) -> io::Result<Vec<Process>> {
    processes_in(Path::new("/proc"), uid)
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
    error.kind() == io::ErrorKind::NotFound || error.raw_os_error() == Some(nix::libc::ESRCH)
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
        source: nix::Error,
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

    /// A step ahead of the kill failed: `sudo`, or `loginctl`. The
    /// operation's stderr says which and why.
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

    /// A process outlived its kill, and `/proc` could not be read to name
    /// it.
    #[error("could not read the processes of the account `{name}`: {source}")]
    ReadProcesses {
        name: String,
        #[source]
        source: io::Error,
    },
}

/// The uid whose processes [`UserOperation::EndProcesses`] ends for `name`,
/// from what a lookup of the account said and the uids the run is as. Root's
/// and the run's own are refused: the script that ends them is one of them.
fn uid_to_end(
    name: &str,
    lookup: nix::Result<Option<u32>>,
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

/// What the exit of [`END_PROCESSES_SCRIPT`] says. `left` reads the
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
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        match operation {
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
                info!("[user] add: {}", name);
                let mut cmd = Command::new("useradd");
                if let Some(uid) = uid {
                    cmd.arg("-u").arg(uid.to_string());
                }
                if let Some(group) = primary_group {
                    cmd.arg("-g").arg(group);
                }
                if !append_groups.is_empty() {
                    cmd.arg("-G").arg(append_groups.join(","));
                }
                if let Some(comment) = comment {
                    cmd.arg("-c").arg(comment);
                }
                if let Some(home) = home {
                    cmd.arg("-d").arg(home.as_path());
                }
                if let Some(shell) = shell {
                    cmd.arg("-s").arg(shell);
                }
                if *system {
                    cmd.arg("-r");
                }
                if *create_home {
                    cmd.arg("-m");
                } else {
                    cmd.arg("-M");
                }
                cmd.arg("--").arg(name);
                spawn_checked(cmd.sudo()).await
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
                info!("[user] modify: {}", name);
                let mut cmd = Command::new("usermod");
                if let Some(uid) = uid {
                    cmd.arg("-u").arg(uid.to_string());
                }
                if let Some(group) = primary_group {
                    cmd.arg("-g").arg(group);
                }
                if let Some(groups) = append_groups {
                    // `-aG` appends rather than replacing: groups the user is already
                    // a member of are untouched, including ones not listed here.
                    cmd.arg("-aG").arg(groups.join(","));
                }
                if let Some(comment) = comment {
                    cmd.arg("-c").arg(comment);
                }
                if let Some(home) = home {
                    // Note(cc): we set the home path in /etc/passwd but don't pass `-m` to
                    // move the existing home contents - that would touch user data, which is
                    // out of scope for a declarative "this is the home dir" statement.
                    cmd.arg("-d").arg(home.as_path());
                }
                if let Some(shell) = shell {
                    cmd.arg("-s").arg(shell);
                }
                cmd.arg("--").arg(name);
                spawn_checked(cmd.sudo()).await
            }
            UserOperation::EndProcesses { name } => {
                info!("[user] end processes: {}", name);
                if lusid_cmd::is_told_offline() {
                    return Err(UserApplyError::EndProcessesOffline { name: name.clone() });
                }
                let uid = uid_to_end(
                    name,
                    nix::unistd::User::from_name(name)
                        .map(|user| user.map(|user| user.uid.as_raw())),
                    &the_run_s_uids(
                        nix::unistd::getuid().as_raw(),
                        std::env::var("SUDO_UID").ok().as_deref(),
                    ),
                )?;
                let mut cmd = Command::new("sh");
                cmd.args(["-c", END_PROCESSES_SCRIPT, "sh", name])
                    .arg(uid.to_string())
                    .arg(PROCESSES_END_WITHIN_SECONDS.to_string());
                let name = name.clone();
                spawn_read(cmd.sudo(), move |status| {
                    end_of_the_ending(&name, status, || processes_of(uid))
                })
                .await
            }
            UserOperation::Delete { name, remove_home } => {
                info!("[user] delete: {} (remove_home = {})", name, remove_home);
                let mut cmd = Command::new("userdel");
                if *remove_home {
                    cmd.arg("-r");
                }
                cmd.arg("--").arg(name);
                spawn_checked(cmd.sudo()).await
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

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

    #[test]
    fn a_process_that_outlives_its_kill_fails_the_operation_by_the_account_and_the_process() {
        assert!(END_PROCESSES_SCRIPT.contains(&format!("|| exit {OUTLIVED}\n")));
        let exit = |code: i32| ExitStatus::from_raw(code << 8);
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
}
