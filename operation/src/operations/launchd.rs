use std::{fmt::Display, pin::Pin};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::process::{ChildStderr, ChildStdout};
use tracing::info;

use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_system::NoWindowsCase;

use crate::spawn::spawn_checked;
use crate::{Offline, OperationType};

/// One job of launchd, named by its label: the user's, which starts at
/// sign-in, or the machine's.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    /// The job's label, the `Label` of its property list, which
    /// "uniquely identifies the job to launchd" (launchd.plist(5)).
    pub name: String,

    /// `true` for a job of the user the worker runs as, `false` for the
    /// machine's.
    pub user: bool,
}

impl Job {
    /// The domain the job is loaded into, where the worker runs as the
    /// user `uid`.
    pub fn domain(&self, uid: u32) -> Domain {
        match self.user {
            true => Domain::Gui(uid),
            false => Domain::System,
        }
    }

    /// The job's service target in that domain, as `gui/501/<label>`.
    pub fn service_target(&self, uid: u32) -> String {
        format!("{}/{}", self.domain(uid), self.name)
    }
}

impl Display for Job {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Job { name, user } = self;
        write!(f, "{name}")?;
        if *user {
            write!(f, ", user")?;
        }
        Ok(())
    }
}

/// A domain of launchd, written as `launchctl` takes a domain target
/// (launchctl(1), "SUBCOMMANDS"). The page read is the one dated "Darwin,
/// 1 October, 2014", as Xcode 27.3 RC 1 ships it
/// (`https://keith.github.io/xcode-man-pages/launchctl.1.html`).
///
/// A user's job that starts at sign-in is one of the user's login domain:
/// "A user-login domain is created when the user logs in at the GUI", and
/// `gui/<uid>` is "another form of the login specifier", which "targets
/// the domain based on which user it is associated with". So that domain
/// is not there for a user with no desktop session, as over SSH. The
/// user domain, `user/<uid>`, "may exist independently of a logged-in
/// user", and is not where a job that starts at sign-in is loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Domain {
    /// The system domain: "Anyone may read or query the system domain,
    /// but root privileges are required to make modifications."
    System,

    /// The login domain of the user with this uid.
    Gui(u32),
}

impl Display for Domain {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Domain::System => write!(f, "system"),
            Domain::Gui(uid) => write!(f, "gui/{uid}"),
        }
    }
}

/// The uid of the user the worker runs as, whose login domain a user's
/// job is loaded into. A worker built for Windows has none, and is
/// refused by name.
pub fn worker_uid() -> Result<u32, NoWindowsCase> {
    lusid_fs::real_uid()
}

/// A `launchctl` with `verb` over `words`, as the probe and each
/// operation start it. It is not yet under `sudo`: a caller wraps it
/// where it changes the machine's domain.
pub fn launchctl<'a>(verb: &str, words: impl IntoIterator<Item = &'a str>) -> Command {
    let mut cmd = Command::new("launchctl");
    cmd.arg(verb).args(words);
    cmd
}

/// Operations against launchd, each one `launchctl` verb that names a
/// domain (launchctl(1): `bootstrap | bootout domain-target
/// [service-path ...] | service-target`). The `load` and `unload` they
/// replace are that page's "LEGACY SUBCOMMANDS".
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LaunchdOperation {
    /// Load the job that the property list at `plist` defines into the
    /// job's domain.
    Bootstrap { job: Job, plist: String },

    /// Take the job out of its domain, which stops it.
    Bootout { job: Job },
}

impl LaunchdOperation {
    fn job(&self) -> &Job {
        let (LaunchdOperation::Bootstrap { job, .. } | LaunchdOperation::Bootout { job }) = self;
        job
    }

    /// Whether the operation starts `sudo`: where its job is the
    /// machine's, since the system domain is root's to change.
    pub fn under_sudo(&self) -> bool {
        !self.job().user
    }

    /// The command the operation runs where the worker runs as the user
    /// `uid`, under `sudo` where the job is the machine's.
    pub fn command(&self, uid: u32) -> Command {
        let cmd = match self {
            LaunchdOperation::Bootstrap { job, plist } => {
                let domain = job.domain(uid).to_string();
                launchctl("bootstrap", [domain.as_str(), plist.as_str()])
            }
            LaunchdOperation::Bootout { job } => {
                launchctl("bootout", [job.service_target(uid).as_str()])
            }
        };
        match self.under_sudo() {
            true => cmd.sudo(),
            false => cmd,
        }
    }
}

impl Display for LaunchdOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LaunchdOperation::Bootstrap { job, plist } => {
                write!(f, "Launchd::Bootstrap({job}, plist = {plist})")
            }
            LaunchdOperation::Bootout { job } => write!(f, "Launchd::Bootout({job})"),
        }
    }
}

/// Why a `launchctl` of an operation did not start.
#[derive(Error, Debug)]
pub enum LaunchdApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error(transparent)]
    NoWindowsCase(#[from] NoWindowsCase),
}

/// The operations of the `launchd` resource type.
#[derive(Debug, Clone)]
pub struct Launchd;

#[async_trait]
impl OperationType for Launchd {
    type Operation = LaunchdOperation;

    /// `launchctl` asks the launchd of a booted Mac.
    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    /// Each operation is one job's, so there is nothing to merge.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = LaunchdApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[launchd] {operation}");
        spawn_checked(operation.command(worker_uid()?)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn job(name: &str, user: bool) -> Job {
        Job {
            name: name.to_owned(),
            user,
        }
    }

    /// A user's job is named in the login domain of the worker's user,
    /// and the machine's in the system domain, whoever the worker is.
    #[test]
    fn a_job_s_target_is_its_label_in_the_user_s_login_domain_or_in_the_system_s() {
        let user = job("com.example.sync", true);
        let machine = job("com.example.sync", false);
        assert_eq!(user.domain(501), Domain::Gui(501));
        assert_eq!(user.service_target(501), "gui/501/com.example.sync");
        assert_eq!(user.service_target(502), "gui/502/com.example.sync");
        assert_eq!(machine.domain(501), Domain::System);
        assert_eq!(machine.service_target(501), "system/com.example.sync");
        assert_eq!(machine.service_target(0), "system/com.example.sync");
    }

    /// Each operation is one current verb that names the domain: a load
    /// names the domain and the property list, and an unload the job in
    /// its domain.
    #[test]
    fn each_launchd_operation_s_command_names_the_job_s_domain() {
        let plist = "/Users/me/Library/LaunchAgents/com.example.sync.plist";
        let load = LaunchdOperation::Bootstrap {
            job: job("com.example.sync", true),
            plist: plist.to_owned(),
        };
        assert_eq!(
            load.command(501).to_string(),
            format!("launchctl bootstrap gui/501 {plist}")
        );
        let unload = LaunchdOperation::Bootout {
            job: job("com.example.sync", true),
        };
        assert_eq!(
            unload.command(501).to_string(),
            "launchctl bootout gui/501/com.example.sync"
        );
    }

    /// A user's job starts no `sudo`. The machine's is changed under it,
    /// in the system domain.
    #[test]
    fn a_user_s_job_is_changed_with_no_sudo_and_the_machine_s_under_sudo_in_the_system_domain() {
        let plist = "/Library/LaunchDaemons/com.example.backup.plist";
        for (user, sudo) in [(true, false), (false, true)] {
            let job = job("com.example.backup", user);
            let load = LaunchdOperation::Bootstrap {
                job: job.clone(),
                plist: plist.to_owned(),
            };
            let unload = LaunchdOperation::Bootout { job };
            for operation in [load, unload] {
                assert_eq!(operation.under_sudo(), sudo, "{operation}");
                let command = operation.command(501).to_string();
                assert_eq!(command.starts_with("sudo "), sudo, "{command}");
                assert_eq!(command.contains(" system"), sudo, "{command}");
                assert_eq!(command.contains(" gui/501"), !sudo, "{command}");
            }
        }
    }

    #[test]
    fn a_launchd_operation_is_a_plan_error_offline() {
        let unload = LaunchdOperation::Bootout {
            job: job("com.example.sync", true),
        };
        assert_eq!(Launchd::offline(&unload), Offline::PlanError);
    }
}
