use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
    path::PathBuf,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, DuplexStream};
use tokio::sync::Mutex;
use tracing::{info, warn};

use lusid_cmd::{Command, CommandError};
use lusid_ctx::{Context, Locked};

use self::lock::{Held, LockError, WaitError};
use crate::spawn::spawn_checked;
use crate::{Offline, OperationType};

pub mod lock;
pub mod locked;
pub mod pin;
pub mod upgrade;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptOperation {
    /// Read apt's lists again ahead of an install, with `apt-get
    /// update`. A source that cannot be reached is no failure to apt:
    /// it warns, keeps the lists it has, and the install goes on from
    /// those.
    Update,
    /// Read apt's lists again as a change of its own, an `apt-refresh`
    /// item's: `apt-get update --error-on=any`, which fails where a
    /// fetch from any source failed ([`REFRESH`]). So a refresh that
    /// ends well kept no list for want of a fetch.
    Refresh,
    Install {
        packages: Vec<String>,
    },
    /// Remove each of `packages`, by name. Their configuration files
    /// stay: it is a remove and no purge.
    ///
    /// `takes` is every package the removal was approved to take: those
    /// it names and those apt was read to take with them. The operation
    /// simulates its command once more before it runs it, and runs
    /// nothing where apt would now remove another package or add one:
    /// the machine changed since the probe, or the command merges
    /// removals that were each read alone.
    Remove {
        packages: Vec<String>,
        takes: Vec<String>,
    },
    /// On a locked machine, the first of an install's three operations:
    /// read apt's lists again, then download the file of each of
    /// `packages`, each named at the version its lock holds, and of
    /// each package their install would pull in, at its lock's version
    /// too. Nothing is installed. `locked` has the three.
    Download {
        packages: Vec<String>,
    },
    /// On a locked machine, the second: hold each downloaded file to
    /// the SHA-256 its lock holds. One that differs fails the operation
    /// by its package's name, so the install never starts.
    Compare,
    /// On a locked machine, the third: install the files that were
    /// compared, each by its path, and fetch nothing. A package the
    /// install adds that is none of `packages` is marked as
    /// automatically installed.
    InstallCompared {
        packages: Vec<String>,
    },
    /// Upgrade every package apt holds, to the versions its lists hold:
    /// `apt-get upgrade --with-new-pkgs`, which removes no package
    /// (`upgrade`).
    ///
    /// `packages` are those the upgrade was approved to move, each with
    /// the version it comes to. The operation simulates its command once
    /// more before it runs it, and runs nothing where apt would now
    /// install another version of one, add a package they do not hold or
    /// remove one: apt's lists were read again since the probe, or the
    /// machine's packages changed.
    Upgrade {
        packages: Vec<upgrade::Waiting>,
    },
}

impl AptOperation {
    /// The command of an operation that runs one, before `sudo`: an
    /// update, a refresh, an install, a removal and an upgrade. A locked machine's
    /// operations each run more than one, and `locked` has them.
    pub fn command(&self) -> Option<Command> {
        let mut cmd = Command::new("apt-get");
        cmd.env("DEBIAN_FRONTEND", "noninteractive");
        match self {
            AptOperation::Update => {
                cmd.arg("update");
            }
            AptOperation::Refresh => {
                cmd.args(REFRESH);
            }
            AptOperation::Install { packages } => {
                cmd.arg("install").arg("-y").args(packages);
            }
            // Each flag says what the machine's own configuration could
            // say otherwise (`APT::Get::AutomaticRemove`,
            // `APT::Get::Purge`): the command takes the packages it
            // names and what needs them, and no package's configuration.
            AptOperation::Remove { packages, takes: _ } => {
                cmd.arg("remove")
                    .arg("-y")
                    .args(REMOVES_NO_MORE)
                    .args(packages);
            }
            AptOperation::Upgrade { .. } => return Some(upgrade::command()),
            AptOperation::Download { .. }
            | AptOperation::Compare
            | AptOperation::InstallCompared { .. } => return None,
        }
        Some(cmd)
    }

    /// The locks the operation's command takes, each of which it waits for
    /// another program to let go before it runs (`lock`).
    pub fn locks(&self) -> &'static [&'static str] {
        match self {
            AptOperation::Update | AptOperation::Refresh | AptOperation::Download { .. } => {
                &[lock::LISTS]
            }
            AptOperation::Install { .. }
            | AptOperation::Remove { .. }
            | AptOperation::Upgrade { .. }
            | AptOperation::InstallCompared { .. } => {
                &[lock::DPKG_FRONTEND, lock::DPKG, lock::ARCHIVES]
            }
            // The comparison reads the worker's own files.
            AptOperation::Compare => &[],
        }
    }
}

impl Display for AptOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptOperation::Update => write!(f, "Apt::Update"),
            AptOperation::Refresh => write!(f, "Apt::Refresh"),
            AptOperation::Install { packages } => {
                write!(f, "Apt::Install(packages = [{}])", packages.join(", "))
            }
            AptOperation::Remove { packages, takes: _ } => {
                write!(f, "Apt::Remove(packages = [{}])", packages.join(", "))
            }
            AptOperation::Download { packages } => {
                write!(f, "Apt::Download(packages = [{}])", packages.join(", "))
            }
            AptOperation::Compare => write!(f, "Apt::Compare"),
            // The change names each package: an operation's line counts
            // them.
            AptOperation::Upgrade { packages } => {
                write!(f, "Apt::Upgrade({} package(s))", packages.len())
            }
            AptOperation::InstallCompared { packages } => {
                write!(
                    f,
                    "Apt::InstallCompared(packages = [{}])",
                    packages.join(", ")
                )
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum AptApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// Another program held one of the command's locks for the whole of
    /// the wait. The run's message names the lock and who holds it: let
    /// that program finish, or end it, and apply again.
    #[error("{held}, after a wait of {bound:?} for apt's locks")]
    StillHeld { held: Held, bound: Duration },

    /// A removal would do more than was approved, by a simulation of
    /// its command made just before it: `removes` are the packages apt
    /// would remove that the approval did not hold, and `installs`
    /// those it would add. Nothing was removed.
    #[error("{}", format_does_more(removes, installs))]
    DoesMore {
        removes: Vec<String>,
        installs: Vec<String>,
    },

    /// An upgrade would do more than was approved, by a simulation of
    /// its command made just before it: `moved` are the packages apt
    /// would install at another version than the approval held, `added`
    /// those the approval did not hold, and `removes` those it would
    /// remove. Nothing was upgraded.
    #[error("{}", upgrade::format_does_more(moved, added, removes))]
    UpgradeDoesMore {
        moved: Vec<String>,
        added: Vec<String>,
        removes: Vec<String>,
    },

    /// A line of a simulated upgrade that is no step as apt writes one.
    #[error(
        "a line of apt's simulated upgrade could not be read, so what it would install cannot be \
         held to what was approved, and nothing was upgraded: {line:?}"
    )]
    UpgradeUnread { line: String },

    /// The locks could not be read off the machine, so the command was not run.
    #[error("failed to read who holds apt's locks: {0}")]
    Lock(#[source] LockError),

    /// A locked machine's operation was started by a worker that holds
    /// no lock.
    #[error("the operation is a locked machine's, and the worker was handed no lock")]
    NoLock,

    /// apt's lists do not hold `packages`, each a package and the
    /// version the lock holds it at. Nothing was downloaded.
    #[error(
        "apt's sources no longer hold {} package(s) at the version the machine's lock holds: {}. \
         Nothing was downloaded and nothing installed. A source with no snapshot service keeps a \
         version only until its vendor drops it. Write the lock again, so that it holds a version \
         the source has{}",
        packages.len(),
        packages.iter().map(|(package, version)| format!("{package} at {version}")).collect::<Vec<_>>().join(", "),
        format_apt_said(said)
    )]
    Gone {
        packages: Vec<(String, String)>,
        /// What `apt-cache` wrote on its stderr as it was asked, which
        /// says so where it failed for another reason.
        said: String,
    },

    /// The install would add `packages`, which the lock does not hold.
    #[error(
        "the install would add {} package(s) that the machine's lock does not hold: {}. A locked \
         machine installs a package only at the version its lock holds, so nothing was downloaded \
         and nothing installed. Write the lock again, so that it holds them",
        packages.len(),
        packages.join(", ")
    )]
    NotInLock { packages: Vec<String> },

    /// apt would install `packages` at another version than the lock
    /// holds, though each was named at the lock's.
    #[error(
        "apt would install {} at another version than the machine's lock holds, though each was \
         named at the lock's: {}. Nothing was downloaded and nothing installed",
        packages.len(),
        packages.join(", ")
    )]
    NotAtLock { packages: Vec<String> },

    /// A locked install would remove `packages`, which no approval
    /// covers.
    #[error(
        "the install would remove {}, which nothing approved, so nothing was installed. Remove \
         each with an item's `state: \"absent\"`, or by hand, and apply again",
        packages.join(", ")
    )]
    Removes { packages: Vec<String> },

    /// Downloaded files are not the ones the lock holds. No install
    /// started.
    #[error("{}", format_differs(files))]
    Differs { files: Vec<locked::Differs> },

    /// The install would unpack `packages`, which are no files of the
    /// comparison's.
    #[error(
        "the install would unpack {}, of which no file was compared with the machine's lock, so \
         nothing was installed",
        packages.join(", ")
    )]
    NotCompared { packages: Vec<String> },

    /// A file among the downloads is not named as apt names one.
    #[error(
        "the downloaded file {} is not named as apt names a package's file, so it cannot be held \
         to the machine's lock, and nothing was installed",
        path.display()
    )]
    Unnamed { path: std::path::PathBuf },

    /// A line of a simulated install that is no step as apt writes one.
    #[error(
        "a line of apt's simulated install could not be read, so what it would install cannot be \
         held to the machine's lock: {line:?}"
    )]
    Unread { line: String },

    /// A file or a directory of the downloads could not be read or
    /// written.
    #[error("failed to {what} {} for a locked install: {source}", path.display())]
    Files {
        what: &'static str,
        path: std::path::PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn format_apt_said(said: &str) -> String {
    match said.trim() {
        "" => String::new(),
        said => format!(". apt-cache said: {said}"),
    }
}

fn format_differs(files: &[locked::Differs]) -> String {
    let named: Vec<String> = files
        .iter()
        .map(|differs| {
            let locked::Downloaded {
                package,
                version,
                arch,
            } = &differs.file;
            match &differs.held {
                Some(held) => format!(
                    "{package} {version} ({arch}) has the sha256 {}, and the lock holds {held}",
                    differs.found
                ),
                None => format!(
                    "{package} {version} ({arch}), which the lock does not hold at that version"
                ),
            }
        })
        .collect();
    format!(
        "{} downloaded file(s) are not the files the machine's lock holds, so nothing was \
         installed: {}. A source that serves another file under a version the lock holds has \
         changed, or is not the source the lock was written from. Where the new file is the one \
         you want, write the lock again",
        files.len(),
        named.join("; ")
    )
}

/// What an `apt-get remove` is told so that it removes no more than it
/// names and what needs those: no package that is only unused, and no
/// package's configuration files. An upgrade is told it too, so that it
/// removes none.
pub const REMOVES_NO_MORE: [&str; 2] = ["--no-auto-remove", "--no-purge"];

/// What follows `apt-get` in a refresh that is a change of its own.
///
/// A plain `apt-get update` exits 0 where a source could not be
/// reached: over a scratch root whose one source refused the
/// connection, apt 3.0.4 printed "W: Some index files failed to
/// download. They have been ignored, or old ones used instead." and
/// exited 0. With `--error-on=any` the same run exited 100, each warning
/// an error: "Fail the update command if any error occured, even a
/// transient one" (`apt-get(8)`).
const REFRESH: [&str; 2] = ["update", "--error-on=any"];

/// What a simulated `apt-get` says it would do, read off its stdout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Simulated {
    /// The packages it would add, in apt's order.
    pub installs: Vec<String>,
    /// The packages it would remove, in apt's order, a purge among them.
    pub removes: Vec<String>,
}

impl Simulated {
    /// Read `stdout`, what `apt-get -s` printed. apt writes a line for
    /// each step, the step's word and then the package, as
    /// `Inst curl (8.14.1-2 Debian:13.1/stable [amd64])` and
    /// `Remv curl [8.14.1-2]`, and `Purg` where it would purge. Read in
    /// apt 3.0.4 of Debian 13 (`apt-get(8)`, `--simulate`: "Simulated
    /// runs print out a series of lines, each representing a dpkg
    /// operation: configure (Conf), remove (Remv) or unpack (Inst)").
    /// The step's words are not translated.
    ///
    /// An `Inst` of a package that is installed already, an upgrade or
    /// a reinstall, holds the version it replaces in brackets ahead of
    /// the new one, as `Inst curl [8.14.1-1] (8.14.1-2 ...)`. It adds
    /// no package, so it is none of `installs`.
    pub fn read(stdout: &str) -> Self {
        let mut simulated = Simulated::default();
        for line in stdout.lines() {
            let mut words = line.split(' ');
            let (Some(step), Some(package)) = (words.next(), words.next()) else {
                continue;
            };
            let replaces = words.next().is_some_and(|word| word.starts_with('['));
            let list = match step {
                "Inst" if replaces => continue,
                "Inst" => &mut simulated.installs,
                "Remv" | "Purg" => &mut simulated.removes,
                _ => continue,
            };
            if !package.is_empty() && !list.iter().any(|held| held == package) {
                list.push(package.to_owned());
            }
        }
        simulated
    }
}

/// An `apt-get` that only says what it would do, and writes nothing: it
/// takes no lock, and is told to keep no cache and no planner's log,
/// which apt keeps under `/var/cache/apt` and `/var/log/apt` where its
/// user may write there (read with apt 3.0.4 over a scratch root).
pub fn simulation() -> Command {
    let mut command = Command::new("apt-get");
    command.args(["-s", "-o", "Debug::NoLocking=true"]);
    for unwritten in [
        "Dir::Cache::pkgcache=",
        "Dir::Cache::srcpkgcache=",
        "Dir::Log::Planner=",
    ] {
        command.args(["-o", unwritten]);
    }
    command
}

/// What `simulated`, the simulation of a removal approved to take
/// `takes`, would do beyond that: the packages it would remove that
/// `takes` does not hold, and every package it would add. `None` where
/// it does no more.
fn does_more(simulated: &Simulated, takes: &[String]) -> Option<AptApplyError> {
    let removes: Vec<String> = simulated
        .removes
        .iter()
        .filter(|removed| !takes.contains(removed))
        .cloned()
        .collect();
    let installs = simulated.installs.clone();
    (!removes.is_empty() || !installs.is_empty())
        .then_some(AptApplyError::DoesMore { removes, installs })
}

fn format_does_more(removes: &[String], installs: &[String]) -> String {
    let mut more = Vec::new();
    if !removes.is_empty() {
        more.push(format!("remove {}", removes.join(", ")));
    }
    if !installs.is_empty() {
        more.push(format!("install {}", installs.join(", ")));
    }
    format!(
        "apt would now {} beside the packages this removal was approved to take, so nothing was \
         removed: the machine has changed since it was read, or removals that were each read \
         alone do more together. Preview again",
        more.join(" and ")
    )
}

/// How many bytes of a command's output wait for the worker to read them.
const PIPE: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct Apt;

#[async_trait]
impl OperationType for Apt {
    type Operation = AptOperation;

    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::AsLive
    }

    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        let mut update = false;
        let mut refresh = false;
        let mut install: BTreeSet<String> = BTreeSet::new();
        let mut remove: BTreeSet<String> = BTreeSet::new();
        let mut taken: BTreeSet<String> = BTreeSet::new();
        let mut download: BTreeSet<String> = BTreeSet::new();
        let mut compare = false;
        let mut install_compared: BTreeSet<String> = BTreeSet::new();
        let mut upgraded: BTreeMap<String, upgrade::Waiting> = BTreeMap::new();

        for operation in operations {
            match operation {
                AptOperation::Update => {
                    update = true;
                }
                AptOperation::Refresh => refresh = true,
                AptOperation::Install { packages } => {
                    for package in packages {
                        install.insert(package);
                    }
                }
                AptOperation::Remove { packages, takes } => {
                    remove.extend(packages);
                    taken.extend(takes);
                }
                AptOperation::Download { packages } => download.extend(packages),
                AptOperation::Compare => compare = true,
                AptOperation::InstallCompared { packages } => install_compared.extend(packages),
                AptOperation::Upgrade { packages } => {
                    for waiting in packages {
                        upgraded.insert(waiting.package.clone(), waiting);
                    }
                }
            }
        }

        let mut operations = Vec::new();
        // One command reads the lists for the operation epoch. Where a
        // refresh item asked, it is the one that fails on a source it
        // could not read, and an install's own update is that command.
        if refresh {
            operations.push(AptOperation::Refresh);
        } else if update {
            operations.push(AptOperation::Update);
        }
        // An upgrade comes after an update of the same operation epoch,
        // as a person runs the two, and before a removal or an install,
        // so that it meets the packages its probe read. Where the update
        // brought a newer version than was approved, the upgrade's own
        // check runs nothing.
        if !upgraded.is_empty() {
            operations.push(AptOperation::Upgrade {
                packages: upgraded.into_values().collect(),
            })
        }
        // A removal comes before an install of the same operation epoch.
        if !remove.is_empty() {
            operations.push(AptOperation::Remove {
                packages: remove.into_iter().collect(),
                takes: taken.into_iter().collect(),
            })
        }
        if !install.is_empty() {
            operations.push(AptOperation::Install {
                packages: install.into_iter().collect(),
            })
        }
        // A locked machine's three, each one operation for its epoch:
        // one download, one comparison of every file, one install.
        if !download.is_empty() {
            operations.push(AptOperation::Download {
                packages: download.into_iter().collect(),
            })
        }
        if compare {
            operations.push(AptOperation::Compare);
        }
        if !install_compared.is_empty() {
            operations.push(AptOperation::InstallCompared {
                packages: install_compared.into_iter().collect(),
            })
        }
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = AptApplyError;
    type ApplyStdout = DuplexStream;
    type ApplyStderr = DuplexStream;

    async fn apply(
        ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[apt] {operation}");
        let operation = operation.clone();
        let machine = Machine {
            locked: ctx.locked(),
            files: locked::dir(ctx.paths().cache_dir()),
        };
        let (stdout, stdout_in) = tokio::io::duplex(PIPE);
        let (stderr, stderr_in) = tokio::io::duplex(PIPE);
        let output = Box::pin(async move {
            let pipes = Mutex::new((stdout_in, stderr_in));
            let result = run_waiting(&operation, &machine, &pipes).await;
            close(pipes).await;
            result
        });
        Ok((output, stdout, stderr))
    }
}

/// The write ends of an operation's stdout and stderr.
type Pipes = Mutex<(DuplexStream, DuplexStream)>;

/// What a locked machine's operation reads of its run.
struct Machine {
    /// What the machine's lock holds, and `None` on one that floats.
    locked: Option<Arc<Locked>>,
    /// The directory a locked install's files pass through.
    files: PathBuf,
}

/// Run the operation's command once none of its locks is held (`lock`).
async fn run_waiting(
    operation: &AptOperation,
    machine: &Machine,
    pipes: &Pipes,
) -> Result<(), AptApplyError> {
    lock::run_when_let_go(
        || lock::look(operation.locks()),
        || async move {
            let (stdout_in, stderr_in) = &mut *pipes.lock().await;
            run_once(operation, machine, stdout_in, stderr_in).await
        },
        |held: Held| async move {
            warn!(%held, "[apt] waiting for a lock");
            let line = format!(
                "lusid: {held}, so this waits for it, for up to {:?} in all\n",
                lock::BOUND
            );
            // A stream the worker stopped reading is the worker's to report.
            let _ = pipes.lock().await.1.write_all(line.as_bytes()).await;
        },
        lock::BOUND,
        lock::INTERVAL,
    )
    .await
    .map_err(|error| match error {
        WaitError::Run(error) => error,
        WaitError::StillHeld { held, bound } => AptApplyError::StillHeld { held, bound },
        WaitError::Lock(error) => AptApplyError::Lock(error),
    })
}

/// End both streams, which the worker reads to their ends.
async fn close(pipes: Pipes) {
    let (mut stdout_in, mut stderr_in) = pipes.into_inner();
    // A stream the worker stopped reading is the worker's to report.
    let _ = stdout_in.shutdown().await;
    let _ = stderr_in.shutdown().await;
}

/// Run the operation's command once under `sudo`, its output passed on
/// into `stdout` and `stderr`, to its end.
async fn run_once(
    operation: &AptOperation,
    machine: &Machine,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), AptApplyError> {
    let locked = || machine.locked.as_deref().ok_or(AptApplyError::NoLock);
    let files = &machine.files;
    match operation {
        AptOperation::Download { packages } => {
            return locked::download(packages, locked()?, files, stdout, stderr).await;
        }
        AptOperation::Compare => return locked::compare_downloads(locked()?, files, stdout).await,
        AptOperation::InstallCompared { packages } => {
            return locked::install_compared(packages, files, stdout, stderr).await;
        }
        AptOperation::Remove { packages, takes } => {
            let mut simulated = simulation();
            simulated.args(REMOVES_NO_MORE).arg("remove").args(packages);
            let said = simulated.run().await?;
            let said = Simulated::read(&String::from_utf8_lossy(&said));
            if let Some(more) = does_more(&said, takes) {
                return Err(more);
            }
        }
        AptOperation::Upgrade { packages } => {
            let said = upgrade::simulated().run().await?;
            let now = upgrade::Steps::read(&String::from_utf8_lossy(&said))
                .map_err(|line| AptApplyError::UpgradeUnread { line })?;
            if let Some(more) = upgrade::does_more(packages, &now) {
                return Err(more);
            }
        }
        AptOperation::Update | AptOperation::Refresh | AptOperation::Install { .. } => {}
    }
    let command = operation
        .command()
        .expect("an update, a refresh, an install, a removal and an upgrade each run one command");
    streamed(command.sudo(), stdout, stderr).await
}

/// Run `command` to its end, its output passed on into `stdout` and
/// `stderr`. A command that does not exit successfully is an error.
async fn streamed(
    command: Command,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), AptApplyError> {
    let (status, child_stdout, child_stderr) = spawn_checked::<CommandError>(command).await?;
    let (status, _, _) = tokio::join!(
        status,
        pass_on(child_stdout, stdout),
        pass_on(child_stderr, stderr),
    );
    Ok(status?)
}

/// Pass a command's output on to the operation's stream. A stream the
/// worker stopped reading is the worker's to report: the command's pipe
/// is let go then, as it would be were the worker reading it directly,
/// so the command is never left blocked on a full one.
async fn pass_on(mut from: impl AsyncRead + Unpin, to: &mut (impl AsyncWrite + Unpin)) {
    let _ = tokio::io::copy(&mut from, to).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_operation_s_streams_end_once_it_closes_them() {
        use tokio::io::AsyncReadExt;

        let (mut stdout, stdout_in) = tokio::io::duplex(PIPE);
        let (mut stderr, stderr_in) = tokio::io::duplex(PIPE);
        let pipes = Mutex::new((stdout_in, stderr_in));
        pipes.lock().await.0.write_all(b"Hit:1").await.unwrap();
        close(pipes).await;

        let end = std::time::Duration::from_secs(5);
        let mut out = Vec::new();
        tokio::time::timeout(end, stdout.read_to_end(&mut out))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(out, b"Hit:1");
        let mut err = Vec::new();
        tokio::time::timeout(end, stderr.read_to_end(&mut err))
            .await
            .unwrap()
            .unwrap();
        assert!(err.is_empty());
    }

    #[tokio::test]
    async fn a_command_s_output_is_let_go_once_the_worker_stops_reading_its_stream() {
        let (stdout, mut stdout_in) = tokio::io::duplex(16);
        drop(stdout);
        let output = vec![b'x'; 1024 * 1024];
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            pass_on(&output[..], &mut stdout_in),
        )
        .await
        .unwrap();
    }

    #[test]
    fn an_operation_that_waited_out_its_bound_names_the_lock_and_who_holds_it() {
        let error = AptApplyError::StillHeld {
            held: Held {
                lock: lock::LISTS,
                by: lock::Holder::Process {
                    pid: 31438,
                    name: Some("packagekitd".into()),
                },
            },
            bound: lock::BOUND,
        };
        assert_eq!(
            error.to_string(),
            "/var/lib/apt/lists/lock is held by process 31438 (packagekitd), after a wait of 600s for apt's locks"
        );
    }

    /// Read with apt 3.0.4 in Debian 13, a lock held by another process
    /// at a time: `update` takes the lists' lock alone, and `install`
    /// and `remove` each dpkg's two and the archives'.
    #[test]
    fn each_apt_command_waits_for_every_lock_it_takes() {
        let update = AptOperation::Update;
        assert_eq!(update.command().unwrap().to_string(), "apt-get update");
        assert_eq!(update.locks(), [lock::LISTS]);

        // A refresh item's update takes the same lock, and is told to
        // fail where a source could not be read.
        let refresh = AptOperation::Refresh;
        assert_eq!(
            refresh.command().unwrap().to_string(),
            "apt-get update '--error-on=any'"
        );
        assert_eq!(refresh.locks(), [lock::LISTS]);

        let install = AptOperation::Install {
            packages: vec!["curl".into(), "git".into()],
        };
        assert_eq!(
            install.command().unwrap().to_string(),
            "apt-get install -y curl git"
        );
        assert_eq!(
            install.locks(),
            [lock::DPKG_FRONTEND, lock::DPKG, lock::ARCHIVES]
        );

        let remove = AptOperation::Remove {
            packages: vec!["curl".into()],
            takes: vec!["curl".into()],
        };
        assert_eq!(
            remove.locks(),
            [lock::DPKG_FRONTEND, lock::DPKG, lock::ARCHIVES]
        );

        // An upgrade installs, so it takes what an install takes, and
        // never the lists' lock: it reads the lists apt has.
        let upgrade = AptOperation::Upgrade {
            packages: Vec::new(),
        };
        assert_eq!(
            upgrade.locks(),
            [lock::DPKG_FRONTEND, lock::DPKG, lock::ARCHIVES]
        );
    }

    /// An upgrade is one command of its operation epoch. It runs after
    /// that epoch's update, which may bring apt's lists a newer version
    /// than the upgrade was approved for, and ahead of its removal and
    /// its install. Its line counts the packages, which its change
    /// names.
    #[test]
    fn an_upgrade_of_an_operation_epoch_is_one_command_that_runs_after_its_update_and_before_its_removal_and_its_install()
     {
        let waiting = |package: &str| upgrade::Waiting {
            package: package.into(),
            from: Some("1.0".into()),
            to: "2.0".into(),
        };
        let merged = Apt::merge(vec![
            AptOperation::Install {
                packages: vec!["git".into()],
            },
            AptOperation::Upgrade {
                packages: vec![waiting("lib-a:all"), waiting("app:all")],
            },
            AptOperation::Remove {
                packages: vec!["curl".into()],
                takes: vec!["curl".into()],
            },
            AptOperation::Upgrade {
                packages: vec![waiting("lib-a:all")],
            },
            AptOperation::Update,
        ]);
        let said: Vec<String> = merged.iter().map(AptOperation::to_string).collect();
        assert_eq!(
            said,
            [
                "Apt::Update",
                "Apt::Upgrade(2 package(s))",
                "Apt::Remove(packages = [curl])",
                "Apt::Install(packages = [git])",
            ]
        );
        assert!(matches!(
            &merged[1],
            AptOperation::Upgrade { packages } if *packages == [waiting("app:all"), waiting("lib-a:all")]
        ));
        assert_eq!(
            merged[1].command().expect("a command").to_string(),
            upgrade::command().to_string()
        );
    }

    /// The lists are read once for an operation epoch. A refresh item's
    /// update and an install's own are one command, the refresh's, which
    /// fails where a source could not be read. It runs first, as an
    /// update does.
    #[test]
    fn a_refresh_and_an_update_of_an_operation_epoch_are_one_command_which_is_the_refresh_s() {
        let said = |operations: Vec<AptOperation>| -> Vec<String> {
            let merged = Apt::merge(operations);
            merged.iter().map(AptOperation::to_string).collect()
        };
        let upgrade = || AptOperation::Upgrade {
            packages: vec![upgrade::Waiting {
                package: "lib-a:all".into(),
                from: Some("1.0".into()),
                to: "2.0".into(),
            }],
        };
        assert_eq!(
            said(vec![
                upgrade(),
                AptOperation::Update,
                AptOperation::Refresh,
                AptOperation::Refresh,
            ]),
            ["Apt::Refresh", "Apt::Upgrade(1 package(s))"]
        );
        assert_eq!(said(vec![AptOperation::Refresh]), ["Apt::Refresh"]);
        assert_eq!(
            said(vec![AptOperation::Update, AptOperation::Update]),
            ["Apt::Update"]
        );
    }

    /// The command names each package and is told to take no package
    /// that is only unused and no package's configuration, whatever the
    /// machine's own apt configuration says.
    #[test]
    fn a_removal_s_command_is_a_remove_of_the_packages_it_names_with_no_purge_and_no_autoremove() {
        let remove = AptOperation::Remove {
            packages: vec!["curl".into(), "libcurl4t64".into()],
            takes: vec!["curl".into(), "libcurl4t64".into(), "git".into()],
        };
        let command = remove.command().unwrap().to_string();
        assert_eq!(
            command,
            "apt-get remove -y --no-auto-remove --no-purge curl libcurl4t64"
        );
    }

    /// A locked machine's operations of one operation epoch are one of
    /// each: one download that names every package, so no download
    /// clears another's files, one comparison and one install.
    #[test]
    fn a_locked_machine_s_operations_of_an_operation_epoch_merge_into_one_of_each() {
        let download = |package: &str| AptOperation::Download {
            packages: vec![package.into()],
        };
        let merged = Apt::merge(vec![download("git=1:2.47-1"), download("curl=8.14.1-2")]);
        let said: Vec<String> = merged.iter().map(AptOperation::to_string).collect();
        assert_eq!(
            said,
            ["Apt::Download(packages = [curl=8.14.1-2, git=1:2.47-1])"]
        );
        assert_eq!(merged[0].locks(), [lock::LISTS]);

        let merged = Apt::merge(vec![AptOperation::Compare, AptOperation::Compare]);
        assert!(matches!(merged[..], [AptOperation::Compare]));
        assert!(merged[0].locks().is_empty());

        let install = |package: &str| AptOperation::InstallCompared {
            packages: vec![package.into()],
        };
        let merged = Apt::merge(vec![install("git=1:2.47-1"), install("curl=8.14.1-2")]);
        let said: Vec<String> = merged.iter().map(AptOperation::to_string).collect();
        assert_eq!(
            said,
            ["Apt::InstallCompared(packages = [curl=8.14.1-2, git=1:2.47-1])"]
        );
        assert_eq!(
            merged[0].locks(),
            [lock::DPKG_FRONTEND, lock::DPKG, lock::ARCHIVES]
        );
    }

    /// The removals of an operation epoch are one command, as its
    /// installs are, and it runs before the install.
    #[test]
    fn the_removals_of_an_operation_epoch_merge_into_one_that_runs_before_its_install() {
        let merged = Apt::merge(vec![
            AptOperation::Install {
                packages: vec!["git".into()],
            },
            AptOperation::Remove {
                packages: vec!["curl".into()],
                takes: vec!["curl".into(), "git-man".into()],
            },
            AptOperation::Remove {
                packages: vec!["ack".into(), "curl".into()],
                takes: vec!["ack".into(), "curl".into()],
            },
        ]);
        assert!(matches!(
            &merged[0],
            AptOperation::Remove { takes, .. } if takes == &["ack", "curl", "git-man"]
        ));
        let said: Vec<String> = merged.iter().map(AptOperation::to_string).collect();
        assert_eq!(
            said,
            [
                "Apt::Remove(packages = [ack, curl])",
                "Apt::Install(packages = [git])"
            ]
        );
    }

    /// What `apt-get -s --no-auto-remove --no-purge remove lib-shared`
    /// printed, with apt 3.0.4 of Debian 13, run as a user over a
    /// scratch archive in which `app` and `other` each depend on
    /// `lib-shared`: apt removes a package with every package that
    /// still needs it.
    const REMOVAL: &str = "\
NOTE: This is only a simulation!
      apt-get needs root privileges for real execution.
      Keep also in mind that locking is deactivated,
      so don't depend on the relevance to the real current situation!
Reading package lists...
Building dependency tree...
Reading state information...
The following package was automatically installed and is no longer required:
  lib-a
Use 'apt autoremove' to remove it.
The following packages will be REMOVED:
  app lib-shared other
0 upgraded, 0 newly installed, 3 to remove and 0 not upgraded.
Remv app [1.0]
Remv other [1.0]
Remv lib-shared [1.0]
";

    /// What `apt-get -s install app` printed there, with nothing
    /// installed.
    const INSTALL: &str = "\
Reading package lists...
Building dependency tree...
The following additional packages will be installed:
  lib-a lib-shared
The following NEW packages will be installed:
  app lib-a lib-shared
0 upgraded, 3 newly installed, 0 to remove and 0 not upgraded.
Inst lib-a (1.0 localhost [all])
Inst lib-shared (1.0 localhost [all])
Inst app (1.0 localhost [all])
Conf lib-a (1.0 localhost [all])
Conf lib-shared (1.0 localhost [all])
Conf app (1.0 localhost [all])
";

    /// The reading gives every package apt would remove, the ones that
    /// needed the named package among them, and none that apt only says
    /// is no longer required.
    #[test]
    fn the_reading_of_a_simulated_removal_gives_every_package_apt_would_remove() {
        let simulated = Simulated::read(REMOVAL);
        assert_eq!(simulated.removes, ["app", "other", "lib-shared"]);
        assert!(simulated.installs.is_empty());

        // A purge is a removal too, and a package is listed once.
        let simulated = Simulated::read("Purg app [1.0]\nRemv app [1.0]\nRemv\nRemoving it\n");
        assert_eq!(simulated.removes, ["app"]);
    }

    #[test]
    fn the_reading_of_a_simulated_install_gives_every_package_it_would_add() {
        let simulated = Simulated::read(INSTALL);
        assert_eq!(simulated.installs, ["lib-a", "lib-shared", "app"]);
        assert!(simulated.removes.is_empty());
        // An upgrade of a package that is installed adds none.
        let upgrade = "Inst lib-a [1.0] (1.1 localhost [all])\nInst app (1.0 localhost [all])\n";
        assert_eq!(Simulated::read(upgrade).installs, ["app"]);
        // apt that knows no such package prints no step.
        let unknown = "Reading package lists...\nBuilding dependency tree...\n";
        assert_eq!(Simulated::read(unknown), Simulated::default());
    }

    /// The simulation is told to take no lock and to write no cache and
    /// no log, so a probe that runs it leaves the machine as it was.
    #[test]
    fn a_simulation_takes_no_lock_and_writes_no_cache_and_no_log() {
        assert_eq!(
            simulation().arg("remove").arg("curl").to_string(),
            "apt-get -s -o 'Debug::NoLocking=true' -o 'Dir::Cache::pkgcache=' -o \
             'Dir::Cache::srcpkgcache=' -o 'Dir::Log::Planner=' remove curl"
        );
    }

    /// A removal runs only where a simulation of its command, made just
    /// before it, does no more than was approved: it removes no package
    /// the approval did not hold, and adds none. Two removals that were
    /// each read alone can do more as one command, as where a package
    /// needs either of two that go together.
    #[test]
    fn a_removal_that_would_now_take_or_install_a_package_beyond_what_was_approved_runs_nothing() {
        let takes = ["a".to_owned(), "b".to_owned()];
        let as_approved = Simulated::read("Remv a [1.0]\nRemv b [1.0]\n");
        assert!(does_more(&as_approved, &takes).is_none());

        let takes_another = Simulated::read("Remv c [1.0]\nRemv a [1.0]\nRemv b [1.0]\n");
        let error = does_more(&takes_another, &takes).expect("refused");
        let said = error.to_string();
        assert!(said.starts_with("apt would now remove c beside"), "{said}");

        let installs = Simulated::read("Remv b [1.0]\nInst a (1.0 localhost [all])\n");
        let error = does_more(&installs, &takes).expect("refused");
        let said = error.to_string();
        assert!(said.starts_with("apt would now install a beside"), "{said}");
    }
}
