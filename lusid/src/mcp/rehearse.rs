//! The dev VMs of a session, and what the rehearsal tool does: apply a
//! machine's plan in the machine's dev VM, with nobody asked.
//!
//! Every tool that reaches a dev VM gets its VM here, through [`Boots`],
//! and runs its worker in it through [`run_in`], the server's one call of
//! the dev way. [`Qemu`] is the VMs lusid keeps on this machine, and a
//! test hands the server a stand-in, with sessions of its own and no VM.
//!
//! A VM that is not running is booted first, which can take minutes, and a
//! client may limit a call to less. So a boot runs on a task of the
//! session, which no call's end cuts, and a call waits on it for a bounded
//! time ([`BOOT_WAIT`]). Where the VM is up by then, the call starts its
//! worker. Where it is not, the call says so ([`NotUp`]), with nothing
//! started, and a later call waits on the same boot. One VM boots at a
//! time, and no call boots one inside its own start.
//!
//! A call of a tool that starts an apply, which its client canceled,
//! starts no run: it stops waiting, on its VM and on its turn to start
//! ([`Server::turn`](super::Server::turn)), and the boot goes on. A
//! rehearsal's one wait bounds both, so that a client that only gave up
//! on the call finds no run started long after.
//!
//! The rehearsal tool reaches a dev VM and nothing else. It is handed no
//! way in: its run is handed a VM that is up.
//!
//! What a run in the VM refuses before its first step, a plan whose `..`
//! follows a symlink and a secrets directory whose `..` does, is found
//! before the boot, as `lusid apply <machine> --dev` finds it, so that no
//! boot is spent on a run that cannot start.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde::Serialize;
use serde_json::json;
use thiserror::Error;
use tokio::sync::{Mutex, MutexGuard};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use lusid_apply_stdio::RunStart;
use lusid_plan::SelectionName;
#[cfg(target_os = "linux")]
use lusid_ssh::Ssh;
#[cfg(any(test, not(target_os = "linux")))]
use lusid_system::OsKind;

use super::{NoSelectionName, NotStarted, Server, said_its_name, selection_named, worker_end};
#[cfg(target_os = "linux")]
use crate::boot_dev;
use crate::config::{Config, ConfigError, OtherWay};
use crate::reach::{self, Approval, Mode, Session};
use crate::tui::PassedTo;
use crate::{AppError, DevVm, Renderer, run_in_dev_vm, stage, tui};

/// How long a call waits for its dev VM to be ready for a worker. One
/// client limits a call to 240 seconds, and what follows the wait is the
/// start of the worker: lusid's own files copied into a VM on this
/// machine. The description of each tool that reaches a dev VM and
/// `docs/reference/cli.md`, "A call that reaches a dev VM", name the
/// number.
pub(super) const BOOT_WAIT: Duration = Duration::from_secs(180);

/// The dev VMs a session reaches: how one is booted. What runs in one
/// that is up is [`run_in`], whatever the VMs are.
pub(super) trait DevVms: Send + Sync + 'static {
    /// The session into a VM that is up.
    type Session: Session + 'static;

    /// Boot the dev VM of the machine `machine_id` names where it is not
    /// running, and wait until it is ready for a run.
    fn boot(
        &self,
        config: Config,
        machine_id: String,
    ) -> impl Future<Output = Result<DevVm<Self::Session>, AppError>> + Send + 'static;
}

/// The dev VMs lusid keeps on this machine, each a QEMU VM (`lusid_vm`).
#[cfg(target_os = "linux")]
pub(super) struct Qemu {
    /// The identity the server reads to open the project's secrets. A VM
    /// that mounts the project is not booted where it lies there.
    pub identity_path: Option<PathBuf>,
}

#[cfg(target_os = "linux")]
impl DevVms for Qemu {
    type Session = Ssh;

    fn boot(
        &self,
        config: Config,
        machine_id: String,
    ) -> impl Future<Output = Result<DevVm<Ssh>, AppError>> + Send + 'static {
        booted_and_ready(config, machine_id, self.identity_path.clone())
    }
}

/// The dev VMs of a build for `os` that holds none ([`holds`](crate::holds)):
/// a boot is refused by name, and starts nothing. A tool's call is
/// refused before it asks for a boot, where its way is picked, so this
/// stands behind those refusals: a new road that makes none still boots
/// no VM. Built for a test on every system, and for the server of a
/// build that is not for Linux.
#[cfg(any(test, not(target_os = "linux")))]
pub(super) struct NoVms {
    pub os: OsKind,
}

#[cfg(any(test, not(target_os = "linux")))]
impl DevVms for NoVms {
    type Session = NoSession;

    fn boot(
        &self,
        _config: Config,
        machine_id: String,
    ) -> impl Future<Output = Result<DevVm<NoSession>, AppError>> + Send + 'static {
        let (way, os) = (OtherWay::DevVm, self.os);
        std::future::ready(Err(AppError::Config(ConfigError::NotInThisBuild {
            machine_id,
            way,
            os,
        })))
    }
}

/// The session into a dev VM of [`NoVms`]. There is none, so it has no
/// value, and no step is taken over it.
#[cfg(any(test, not(target_os = "linux")))]
pub(super) enum NoSession {}

#[cfg(any(test, not(target_os = "linux")))]
impl Session for NoSession {
    async fn run(&mut self, _command: &str) -> Result<reach::Ran, AppError> {
        match *self {}
    }

    async fn put(&mut self, _volume: reach::Volume) -> Result<(), AppError> {
        match *self {}
    }

    async fn start(&mut self, _command: &reach::WorkerCommand) -> Result<reach::Worker, AppError> {
        match *self {}
    }

    async fn hold(&mut self, _command: &reach::WorkerCommand) -> Result<reach::Worker, AppError> {
        match *self {}
    }

    async fn close(&mut self) {
        match *self {}
    }
}

/// Boot the dev VM lusid keeps for the machine `machine_id` names, and
/// wait out the guest's first boot. That wait is made here, and not left
/// to the run's start, so that the start of a run in a VM this gave is
/// short.
///
/// The boot is handed `identity_path`, the server's identity, whatever
/// the call is: a VM that mounts the project is refused where the
/// identity lies there, for a read of the records too.
#[cfg(target_os = "linux")]
async fn booted_and_ready(
    config: Config,
    machine_id: String,
    identity_path: Option<PathBuf>,
) -> Result<DevVm<Ssh>, AppError> {
    let mut vm = boot_dev(&config, &machine_id, identity_path.as_deref()).await?;
    vm.ready().await?;
    Ok(vm)
}

/// Run a worker in `vm`, the dev VM of the machine `machine_id` names, to
/// the worker's end: the dev way, from the point where its VM is up
/// ([`run_in_dev_vm`]). The one call of it in the server, so every tool's
/// worker in a dev VM runs the dev way, whatever gave the VM.
///
/// The session was opened by the VM's boot, which may be some time ago. One
/// that has gone since starts nothing, and is refused by that name
/// ([`NoDevVm::SessionGone`]).
pub(super) async fn run_in<S, Out>(
    vm: DevVm<S>,
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    identity_path: Option<PathBuf>,
    mode: Mode,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    S: Session,
    Out: PassedTo + Send,
{
    if vm.session.gone() {
        let machine = machine_id;
        return Err(NoDevVm::SessionGone { machine }.into());
    }
    let run = run_in_dev_vm(
        vm,
        config,
        machine_id,
        secrets_dir,
        identity_path,
        mode,
        renderer,
    );
    run.await
}

/// How a dev VM stands where it is not up within a call's wait: what the
/// call's result holds as `vm`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum NotUp {
    /// The machine's VM is booting.
    Booting,

    /// Its boot has not begun, since another VM of the session is
    /// booting.
    Waiting,
}

impl NotUp {
    /// The state, as the words that follow the VM's name in a sentence.
    fn says(self) -> &'static str {
        match self {
            Self::Booting => "is booting still",
            Self::Waiting => "waits for its boot, since another dev VM of the session is booting",
        }
    }
}

/// Why a call was not given its machine's dev VM, or could start nothing
/// in the one it was given. Its message is part of a tool error's text,
/// but `NotUp`, which a reading tool returns as its result: nothing
/// failed.
#[derive(Error, Debug)]
pub enum NoDevVm {
    /// The VM was not up within the call's wait. The boot goes on.
    #[error(
        "the dev VM of machine {machine:?} {}. \
         Call again: the boot goes on, and a later call waits on the same one",
        vm.says()
    )]
    NotUp { machine: String, vm: NotUp },

    /// The boot of the machine's dev VM failed.
    #[error("the dev VM of machine {machine:?} did not come up: {error}")]
    BootFailed {
        machine: String,
        #[source]
        error: Box<AppError>,
    },

    /// The task that booted the VM panicked or was canceled. The log on
    /// stderr holds what it did last.
    #[error(
        "the task that booted the dev VM of machine {machine:?} did not run to its end: {error}"
    )]
    BootTask {
        machine: String,
        #[source]
        error: JoinError,
    },

    /// The session the VM's boot left has gone: the VM went down, or was
    /// started again, since. The next call boots anew.
    #[error(
        "the session into the dev VM of machine {machine:?} is gone: the VM went down, \
         or was started again, since the boot that opened it. \
         Call again, and the VM is booted anew"
    )]
    SessionGone { machine: String },
}

/// The dev VMs a session reaches, and each boot of one it has going. The
/// one thing in the server that boots a VM.
pub(super) struct Boots<V: DevVms> {
    vms: V,

    /// How long a call waits for a VM to be up.
    wait: Duration,

    /// Held by the one boot that is under way, to its end, so that one VM
    /// boots at a time in a session. A boot that finds it held waits its
    /// turn on its own task, and no call waits on this itself.
    one_boot: Arc<Mutex<()>>,

    /// Each machine a call named, of those `lusid.toml` holds, by its id.
    /// Held for the length of a look, and never across an await.
    machines: std::sync::Mutex<BTreeMap<String, Arc<OneVm<V>>>>,
}

/// A boot of a dev VM, on a task of the session.
type Boot<V> = JoinHandle<Result<DevVm<<V as DevVms>::Session>, AppError>>;

/// One machine's dev VM, as the session has it.
struct OneVm<V: DevVms> {
    /// The boot a call started and no call has seen the end of, or none.
    /// A boot is a task of the session, so a call that stops waiting takes
    /// nothing from it. It is held while a call waits on it, so that one
    /// VM has one boot and the calls for it wait in turn, while a call for
    /// another machine waits on none of them.
    boot: Mutex<Option<Boot<V>>>,

    /// Whether that boot has begun: it has had its turn of `one_boot`.
    begun: Arc<AtomicBool>,
}

impl<V: DevVms> Boots<V> {
    /// The boots of a session that reaches its dev VMs through `vms`,
    /// where a call waits `wait` for a VM to be up.
    pub fn of(vms: V, wait: Duration) -> Self {
        Self {
            vms,
            wait,
            one_boot: Arc::default(),
            machines: std::sync::Mutex::default(),
        }
    }

    /// What the session has of the dev VM of the machine `machine_id`
    /// names.
    fn of_machine(&self, machine_id: &str) -> Arc<OneVm<V>> {
        // Nothing that holds the map can panic half way through a change,
        // so a lock a panic left is taken as it stands.
        let mut machines = self
            .machines
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let one = machines.entry(machine_id.to_owned()).or_insert_with(|| {
            Arc::new(OneVm {
                boot: Mutex::new(None),
                begun: Arc::default(),
            })
        });
        one.clone()
    }

    /// Start the boot of the dev VM of the machine `machine_id` names, on
    /// a task of the session. It begins at once where no other VM is
    /// booting, and else once the boots before it have ended.
    fn start(&self, config: &Config, machine_id: &str, begun: &Arc<AtomicBool>) -> Boot<V> {
        let boot = self.vms.boot(config.clone(), machine_id.to_owned());
        // Taken here where it is free, and not on the task, so that a call
        // whose wait ends before the task first runs still says `booting`.
        let turn = self.one_boot.clone().try_lock_owned().ok();
        begun.store(turn.is_some(), Ordering::Relaxed);
        let (one_boot, begun) = (self.one_boot.clone(), begun.clone());
        let machine = machine_id.to_owned();
        tokio::spawn(async move {
            let _turn = match turn {
                Some(turn) => turn,
                None => {
                    let turn = one_boot.lock_owned().await;
                    begun.store(true, Ordering::Relaxed);
                    turn
                }
            };
            tracing::info!(machine, "a dev VM is booting");
            let booted = boot.await;
            // A call may never come back for a boot that failed.
            match &booted {
                Ok(_) => tracing::info!(machine, "a dev VM is up"),
                Err(error) => tracing::warn!(machine, %error, "a dev VM did not come up"),
            }
            booted
        })
    }

    /// When the wait of a call that begins to wait now is over.
    pub(super) fn wait_ends(&self) -> Instant {
        Instant::now() + self.wait
    }

    /// The dev VM of the machine `machine_id` names, up, for a call that
    /// begins its wait now ([`Boots::up_by`]).
    pub(super) async fn up(
        &self,
        config: &Config,
        machine_id: &str,
    ) -> Result<DevVm<V::Session>, NoDevVm> {
        let until = self.wait_ends();
        self.up_by(config, machine_id, until).await
    }

    /// The dev VM of the machine `machine_id` names, up. Where it is not
    /// up by `until`, when the call's wait is over, the call is refused
    /// with how the VM stands ([`NoDevVm::NotUp`]): the boot goes on, and a
    /// later call waits on the same one. A call that finds no boot going
    /// starts one.
    ///
    /// A boot that has ended is handed to the one call that finds it, up
    /// or failed, and the next call boots anew. A call that is dropped as
    /// it waits here leaves the boot where it stands, as one whose wait is
    /// over does.
    pub(super) async fn up_by(
        &self,
        config: &Config,
        machine_id: &str,
        until: Instant,
    ) -> Result<DevVm<V::Session>, NoDevVm> {
        let one = self.of_machine(machine_id);
        let ended = async {
            let mut going = one.boot.lock().await;
            let boot = going.get_or_insert_with(|| self.start(config, machine_id, &one.begun));
            // A wait that is cut here leaves the boot where it stands.
            let ended = boot.await;
            *going = None;
            ended
        };
        let machine = machine_id.to_owned();
        match tokio::time::timeout_at(until, ended).await {
            Err(_not_up) => {
                let vm = match one.begun.load(Ordering::Relaxed) {
                    true => NotUp::Booting,
                    false => NotUp::Waiting,
                };
                tracing::info!(
                    machine,
                    ?vm,
                    "a call's dev VM is not up, and nothing started"
                );
                Err(NoDevVm::NotUp { machine, vm })
            }
            Ok(Err(error)) => Err(NoDevVm::BootTask { machine, error }),
            Ok(Ok(Err(error))) => Err(NoDevVm::BootFailed {
                machine,
                error: Box::new(error),
            }),
            Ok(Ok(Ok(vm))) => Ok(vm),
        }
    }

    /// Keep `vm`, the dev VM of the machine `machine_id` names, which a
    /// call was handed and started nothing in, for the next call for that
    /// machine: as a boot that has ended. For a call that only had to know
    /// the VM is up, as one that asks a person about an apply in it, and
    /// for one that was canceled, or whose turn to start did not come,
    /// once it had its VM. Where another call for the machine has come
    /// since, the VM is that call's to boot, and this one's session is let
    /// go: nothing here waits.
    pub(super) fn keep(&self, machine_id: &str, vm: DevVm<V::Session>) {
        let one = self.of_machine(machine_id);
        let Ok(mut going) = one.boot.try_lock() else {
            return;
        };
        if going.is_none() {
            *going = Some(tokio::spawn(std::future::ready(Ok(vm))));
        }
    }
}

/// Why a call of the rehearsal tool starts no run. Its message is a tool
/// error's text. A VM that is not up yet is none: the call returns that as
/// its result.
#[derive(Error, Debug)]
pub(super) enum NoRehearsal {
    /// A text the call was handed as a name of a selection is none.
    #[error("the call's `select` does not read: {0}")]
    NoName(#[from] NoSelectionName),

    /// `lusid.toml` does not load, or holds no machine the call names.
    #[error("the project gives no dev VM to rehearse in: {0}")]
    NoMachine(#[from] ConfigError),

    /// A path the plan reads holds a `..` that follows a symlink. The copy
    /// staged in the VM holds no symlink, so the run would read another
    /// file there. `error` is the mistake a check of the plan gives. Write
    /// the path so that no symlink comes before the `..`.
    #[error(
        "the plan has a mistake ({}): {}",
        tui::kind_word(&error.kind),
        tui::placed(&error.kind, &error.message)
    )]
    PlanRefused {
        /// Boxed, so that a mistake's fields do not size every error.
        error: Box<lusid_apply_stdio::RunError>,
    },

    /// The secrets directory the server was started with holds a `..`
    /// that follows a symlink, so the run would stage the secrets at
    /// another place in the project than the plan's text names. Start the
    /// server with a secrets directory named so that no symlink comes
    /// before the `..`.
    #[error("the secrets directory cannot be spelled one way: {0}")]
    SecretsDir(#[source] lusid_params::DotDotAfterSymlink),

    /// The entry has no `remote`, so its dev VM mounts the project and
    /// nothing else of this machine, and the plan reads a file that a
    /// symlink of the project leads to outside it. `read` is the file by
    /// its place in the project, and `leads_to` where this machine's disk
    /// leads from there. Keep the file in the project.
    #[error(
        "the rehearsal's plan reads {} of the project, which leads to {}, outside the project at {}: \
         the dev VM mounts the project and nothing else of this machine, so the run would not find the file",
        read.display(),
        leads_to.display(),
        project.display()
    )]
    OutsideTheMount {
        read: PathBuf,

        leads_to: PathBuf,

        project: PathBuf,
    },

    /// What the run stages could not be read before the boot, for another
    /// cause than those three: the machine's `params` in `lusid.toml` do not
    /// encode, or the read's thread panicked, which is a fault of lusid's.
    /// The error says which, and the log on stderr holds the rest.
    #[error("the rehearsal's plan could not be read before the boot: {0}")]
    NotRead(#[source] Box<AppError>),

    /// The boot of the machine's dev VM failed.
    #[error("the dev VM of machine {machine:?} did not come up: {error}")]
    NotUp {
        machine: String,
        #[source]
        error: Box<AppError>,
    },

    /// The machine's dev VM was not handed over for another cause, which
    /// the error says: the task that booted it did not run to its end.
    #[error("the rehearsal was given no dev VM: {0}")]
    NoVm(#[source] NoDevVm),

    /// The VM is up, and the run ended before it said what it is.
    #[error("the rehearsal did not start: {0}")]
    NotStarted(#[from] NotStarted),

    /// The client canceled the call as it waited, on its VM or on its
    /// turn to start. `rmcp` sends no answer to such a call, so the
    /// message is the log's.
    #[error("{CANCELED}")]
    Canceled,
}

/// What a call of a tool that starts an apply says where its client
/// canceled it as it waited, on its VM or on its turn.
pub(super) const CANCELED: &str = "the client canceled the call as it waited to start its run";

impl NoRehearsal {
    /// A refusal of what the run would stage, found before the boot
    /// ([`stage::refused_before_the_reach`]). A refusal that function
    /// gains gets a variant of its own here, so that it is not called a
    /// fault of lusid's.
    fn before_the_boot(error: AppError) -> Self {
        match error {
            AppError::PlanRefused { error } => Self::PlanRefused { error },
            AppError::SecretsDir(error) => Self::SecretsDir(error),
            AppError::OutsideTheMount {
                read,
                leads_to,
                project,
            } => Self::OutsideTheMount {
                read,
                leads_to,
                project,
            },
            other => Self::NotRead(Box::new(other)),
        }
    }
}

impl<V: DevVms> Server<V> {
    /// A call of the rehearsal tool, for the machine `machine` names and
    /// the part of its plan that `select` names: the tool's result. The
    /// machine is looked up, and the secrets directory spelled and the
    /// plan read for what a run in the VM refuses, before any VM is booted
    /// for it, as [`run_dev`](crate::run_dev) does. The run reads the plan
    /// again once the VM is up, as it then stands.
    ///
    /// `canceled` is the call's token, which its client's cancel cancels.
    /// A call canceled before its turn to start came starts no run: it stops
    /// waiting, on its VM and on its turn. One wait bounds both, so a call
    /// whose turn does not come in it starts no run either, and returns
    /// that its VM is up. A VM such a call was handed is kept for the next
    /// call.
    pub(super) async fn rehearse(
        &self,
        machine: &str,
        select: Vec<String>,
        canceled: &CancellationToken,
    ) -> Result<serde_json::Value, NoRehearsal> {
        let selection = selection_named(select)?;
        let config = self.project().await?;
        let entry = config.get_machine(machine)?;
        // The tool takes the dev VM's way whatever the entry holds, and
        // picks it by no `way_in`, so a build that holds no dev VM
        // refuses it here, and so is a Mac: before the plan is read and
        // before the call waits on any boot.
        crate::holds::refuses(lusid_system::OsKind::BUILT_FOR, machine, OtherWay::DevVm)?;
        reach::refuses_for_its_os(machine, &entry.machine, OtherWay::DevVm)?;
        reach::refuses_a_side(machine, entry.side, OtherWay::DevVm)?;
        // Every mode that stages a plan reads it alike, so the read is made
        // as a parse's, and no mode that applies is made outside
        // `start_rehearsal`.
        let read_as = Mode::Parse;
        let refused =
            stage::refused_before_the_reach(config.root(), &entry, &self.secrets_dir, &read_as);
        refused.await.map_err(NoRehearsal::before_the_boot)?;
        let until = self.dev_vms.wait_ends();
        let up = tokio::select! {
            // A cancel is read first, so that a VM that came up as the
            // call was canceled is left to the next call.
            biased;
            () = canceled.cancelled() => return Err(NoRehearsal::Canceled),
            up = self.dev_vms.up_by(&config, machine, until) => up,
        };
        let vm = match up {
            Ok(vm) => vm,
            Err(NoDevVm::NotUp { vm, .. }) => {
                return Ok(json!({
                    "run": null,
                    "machine": machine,
                    "select": selection,
                    "vm": vm,
                }));
            }
            Err(NoDevVm::BootFailed { machine, error }) => {
                return Err(NoRehearsal::NotUp { machine, error });
            }
            Err(error) => return Err(NoRehearsal::NoVm(error)),
        };
        let turn = match tokio::time::timeout_at(until, self.turn(canceled)).await {
            Ok(Some(turn)) => turn,
            Ok(None) => {
                self.dev_vms.keep(machine, vm);
                return Err(NoRehearsal::Canceled);
            }
            Err(_not_in_time) => {
                self.dev_vms.keep(machine, vm);
                tracing::info!(
                    machine,
                    "a rehearsal's turn to start did not come within its wait, and nothing started"
                );
                return Ok(json!({
                    "run": null,
                    "machine": machine,
                    "select": selection,
                    "vm": "up",
                }));
            }
        };
        let started = self.start_rehearsal(turn, vm, config, machine.to_owned(), selection.clone());
        let start = started.await?;
        Ok(json!({
            "run": start.run,
            "machine": machine,
            "select": selection,
            "vm": "up",
        }))
    }

    /// Start an apply of the part of the plan `selection` names in `vm`,
    /// the dev VM of the machine `machine_id` names, approved as `--yes`
    /// approves one, and return what the run said it is, once it has said
    /// so. The one road by which the server applies with nobody asked,
    /// and it leads into a dev VM alone: it is handed the VM, and no way
    /// in.
    ///
    /// The run is its worker's own, as that of
    /// [`Server::start_apply`](super::Server::start_apply) is: a task of
    /// the session reads its stream to its end, and `turn`, the call's
    /// hold of [`Server::one_run`](super::Server::one_run), is kept until
    /// the run has said its name. Nothing here reads the call's token: a
    /// cancel that comes once the start is under way changes nothing.
    async fn start_rehearsal(
        &self,
        _turn: MutexGuard<'_, ()>,
        vm: DevVm<V::Session>,
        config: Config,
        machine_id: String,
        selection: Vec<SelectionName>,
    ) -> Result<RunStart, NotStarted> {
        // Nobody is asked, the password's ask among it: the run is read
        // by no front end that answers.
        let approval = Approval::Yes {
            selection,
            answers: false,
        };
        let mode = Mode::Apply { approval };
        let (pass, passed) = tokio::sync::mpsc::unbounded_channel();
        let run = run_in(
            vm,
            config,
            machine_id.clone(),
            self.secrets_dir.clone(),
            self.identity_path.clone(),
            mode,
            Renderer::<tokio::io::Sink>::Passed(pass),
        );
        let watching = tokio::spawn(async move {
            let ended = run.await;
            let worker = worker_end(ended.as_ref().err());
            tracing::info!(machine = machine_id, %worker, "the server stopped watching a rehearsal");
            ended
        });
        said_its_name(passed, watching).await
    }
}

/// The tests of a tool that reaches a dev VM, each over a stand-in for
/// the VMs. A test that reaches none is in [`no_vm_tests`].
// Rests on a build for Linux, which alone holds the dev VM: a build for
// macOS refuses each tool here before it asks the stand-in for a boot.
#[cfg(target_os = "linux")]
#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::AtomicUsize;

    use rmcp::ErrorData;
    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::{
        CallToolResponse, CallToolResult, ClientCapabilities, InputResponses, ProtocolVersion,
    };
    use tokio::sync::watch;

    use lusid_apply_stdio::{ChangeSet, STREAM_VERSION};

    use super::super::{
        ApplyArgs, CancelArgs, MachineArgs, NoRun, OperationOutputArgs, PreviewArgs, RehearseArgs,
        RunEventsArgs, RunsListArgs, apply,
    };
    use super::*;
    use crate::reach::stand_in::{StandIn, Steps};
    use crate::test_stream::{clean_stream, preview_stream, succeeded_line, version_line};
    use crate::tests::STAND_IN_BUDGET;
    use crate::worker::WorkerEnd;

    /// The name the stand-in worker's run says it has.
    const RUN: &str = "20261206-023643-123-apply";

    /// Dev VMs with no VM. A boot is up once the test says so, and gives
    /// the next of the sessions the test made, each a stand-in's.
    struct StandInVms {
        /// How many boots were started.
        boots: Arc<AtomicUsize>,

        /// Whether the VM is up: a boot waits until it is.
        up: watch::Receiver<bool>,

        /// Set once a boot is under way: its task runs, so it holds the
        /// lock a boot holds.
        under_way: watch::Sender<bool>,

        /// The session each boot that comes up gives, in order.
        sessions: Sessions,
    }

    type Sessions = Arc<std::sync::Mutex<VecDeque<StandIn>>>;

    impl DevVms for StandInVms {
        type Session = StandIn;

        fn boot(
            &self,
            _config: Config,
            _machine_id: String,
        ) -> impl Future<Output = Result<DevVm<StandIn>, AppError>> + Send + 'static {
            self.boots.fetch_add(1, Ordering::Relaxed);
            let mut up = self.up.clone();
            let under_way = self.under_way.clone();
            let sessions = self.sessions.clone();
            async move {
                under_way.send_replace(true);
                up.wait_for(|up| *up).await.expect("the test says when");
                let session = sessions.lock().unwrap().pop_front();
                Ok(DevVm {
                    session: session.expect("the test made a session for each boot"),
                    user: "debian".to_owned(),
                    ready_check: None,
                    worker: b"worker",
                    keys: crate::VmKeys::of_a_stand_in(),
                })
            }
        }
    }

    /// A test's server and what the test reads of it: the project's
    /// directory, the steps the first boot's session takes, how many boots
    /// were started, what says the VM is up, what keeps that session's
    /// worker in flight until it is dropped, and the sessions of the boots
    /// to come.
    struct Rehearsed {
        server: Server<StandInVms>,
        project: tempfile::TempDir,
        steps: Steps,
        boots: Arc<AtomicUsize>,
        up: watch::Sender<bool>,
        under_way: watch::Receiver<bool>,
        in_flight: watch::Sender<()>,
        sessions: Sessions,
    }

    impl Rehearsed {
        /// Make the session of the next boot that has none: its worker
        /// writes `stream` on its stdout and exits 0. Returns the steps it
        /// takes.
        fn next_session(&self, stream: &str) -> Steps {
            self.next(StandIn::new(stream, WorkerEnd::Channel(Some(0))))
        }

        /// Make `session` the session of the next boot that has none.
        fn next(&self, session: StandIn) -> Steps {
            let steps = session.steps();
            self.sessions.lock().unwrap().push_back(session);
            steps
        }
    }

    /// A server over a project of two machines, `web` and `db`, each
    /// reached over SSH, and over a stand-in for their dev VMs, which are
    /// up where `up` says so. A call waits `wait` for a VM. The worker of
    /// the first boot's session says its run's name, and stays in flight.
    async fn server(up: bool, wait: Duration) -> Rehearsed {
        let project = tempfile::TempDir::new().expect("create the scratch project");
        let toml = r#"[machines.web]
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
remote = { host = "web-a.lan" }
plan = "./plans/web.lusid"
set = "web"

[machines.db]
hostname = "db-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
remote = { host = "db-a.lan" }
plan = "./plans/web.lusid"
set = "web"
"#;
        let plan = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "tools"
    params:
      state: "present"
      path: "/opt/tools"
"#;
        std::fs::create_dir(project.path().join("plans")).expect("make the plan's directory");
        std::fs::write(project.path().join("lusid.toml"), toml).expect("write lusid.toml");
        std::fs::write(project.path().join("plans/web.lusid"), plan).expect("write the plan");

        // A stream that says the run's name and stops there.
        let named = format!(
            "{}\n\
             {{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunStarted\":{{\"run\":\"{RUN}\",\"kind\":\"Apply\",\"plan\":\"plans/web.lusid\",\"selection\":[],\"change_set\":null}}}}}}\n",
            version_line(STREAM_VERSION)
        );
        let (in_flight, let_go) = watch::channel(());
        let session = StandIn::new(&named, WorkerEnd::Channel(Some(0))).in_flight_until(let_go);
        let steps = session.steps();
        let boots = Arc::new(AtomicUsize::new(0));
        let (up, is_up) = watch::channel(up);
        let (under_way, is_under_way) = watch::channel(false);
        let sessions = Sessions::default();
        sessions.lock().unwrap().push_back(session);
        let vms = StandInVms {
            boots: boots.clone(),
            up: is_up,
            under_way,
            sessions: sessions.clone(),
        };
        let at_start = Config {
            path: project.path().join("lusid.toml"),
            machines: BTreeMap::new(),
            log: "info".to_owned(),
        };
        let server = Server {
            at_start,
            secrets_dir: project.path().join("secrets"),
            identity_path: None,
            reading: false,
            one_run: Mutex::new(()),
            previewed: std::sync::Mutex::default(),
            cancels: std::sync::Mutex::default(),
            dev_vms: Boots::of(vms, wait),
        };
        Rehearsed {
            server,
            project,
            steps,
            boots,
            up,
            under_way: is_under_way,
            in_flight,
            sessions,
        }
    }

    /// Call the rehearsal tool of `server` for the machine `web` and the
    /// part of its plan that `select` names, as a call no client cancels.
    async fn rehearse(server: &Server<StandInVms>, select: &[&str]) -> CallToolResult {
        let call = RehearseArgs {
            machine: "web".to_owned(),
            select: select.iter().map(|name| (*name).to_owned()).collect(),
        };
        rehearse_as(server, call, &CancellationToken::new()).await
    }

    /// Call the rehearsal tool of `server` with `call`, as a call whose
    /// token is `canceled`: the test plays the client that cancels it.
    async fn rehearse_as(
        server: &Server<StandInVms>,
        call: RehearseArgs,
        canceled: &CancellationToken,
    ) -> CallToolResult {
        answer(async { Ok(server.rehearsed(call, canceled).await) }).await
    }

    /// A call of the rehearsal tool for the whole plan of `web`.
    fn whole_plan() -> RehearseArgs {
        RehearseArgs {
            machine: "web".to_owned(),
            select: Vec::new(),
        }
    }

    /// Whether the session's boot of the dev VM of `web` stands as `stands`
    /// says of it, where no call holds it.
    fn boot_of_web(
        server: &Server<StandInVms>,
        stands: impl FnOnce(Option<&Boot<StandInVms>>) -> bool,
    ) -> bool {
        let one = server.dev_vms.of_machine("web");
        one.boot.try_lock().is_ok_and(|boot| stands(boot.as_ref()))
    }

    /// Wait until `holds`, with the runtime's other tasks run meanwhile
    /// and no wait on a clock, within the budget.
    async fn until(holds: impl Fn() -> bool) {
        let waited = async {
            while !holds() {
                tokio::task::yield_now().await;
            }
        };
        let waited = tokio::time::timeout(STAND_IN_BUDGET, waited).await;
        waited.expect("what the test waits on came");
    }

    /// Wait until the boot of the dev VM of `web` has ended, with no call
    /// handed it yet.
    async fn boot_ended(server: &Server<StandInVms>) {
        let ended = |boot: Option<&Boot<StandInVms>>| boot.is_some_and(JoinHandle::is_finished);
        until(|| boot_of_web(server, ended)).await;
    }

    /// What a call that was canceled as it waited says.
    const CANCELED_AND_NO_RUN: &str =
        "the client canceled the call as it waited to start its run. No run was started.";

    /// What a call of a tool is answered with, within the budget.
    async fn answer(
        called: impl Future<Output = Result<CallToolResult, ErrorData>>,
    ) -> CallToolResult {
        let called = tokio::time::timeout(STAND_IN_BUDGET, called).await;
        called
            .expect("the tool returned")
            .expect("a tool answers with a result")
    }

    /// Call `runs_list` of `server` for the dev VM of `machine`.
    async fn runs_list(server: &Server<StandInVms>, machine: &str) -> CallToolResult {
        let call = RunsListArgs {
            machine: machine.to_owned(),
            dev: true,
            before: None,
        };
        answer(server.runs_list(Parameters(call))).await
    }

    /// A machine's listing of its runs, where it keeps none.
    const NO_RUNS: &str = "{\"runs\":[]}\n";

    /// A client that can be asked: its revision, and what it declares.
    fn asked_client() -> (ProtocolVersion, ClientCapabilities) {
        let declares = json!({ "elicitation": { "form": {} } });
        let capabilities = serde_json::from_value(declares).expect("the capabilities read");
        (ProtocolVersion::V_2026_07_28, capabilities)
    }

    /// A call of `change_set_apply` for the dev VM of `web`, with a change
    /// set kept for it as a preview keeps one.
    fn apply_call(server: &Server<StandInVms>) -> ApplyArgs {
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        let digest = change_set.digest().to_owned();
        server.previewed().keep("web", true, change_set);
        ApplyArgs {
            machine: "web".to_owned(),
            dev: true,
            change_set: digest,
        }
    }

    /// The step that started the worker, where one did.
    fn started(steps: &Steps) -> Option<String> {
        let taken = steps.taken();
        taken.into_iter().find(|step| step.starts_with("start "))
    }

    /// The text of a tool error.
    fn tool_text(result: &CallToolResult) -> String {
        let content = serde_json::to_value(&result.content).expect("the content encodes");
        let text = content[0]["text"].as_str().expect("a tool error's text");
        text.to_owned()
    }

    #[tokio::test]
    async fn the_rehearsal_tool_starts_an_apply_by_the_dev_way_approved_as_yes_is_with_the_names_of_its_selection_and_returns_the_run_s_name_before_the_worker_has_ended()
     {
        let rehearsed = server(true, STAND_IN_BUDGET).await;

        let result = rehearse(&rehearsed.server, &["apt:curl", "web/nginx"]).await;

        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert_eq!(
            result.structured_content,
            Some(json!({
                "run": RUN,
                "machine": "web",
                "select": ["apt:curl", "web/nginx"],
                "vm": "up",
            }))
        );
        let started = started(&rehearsed.steps).expect("a worker was started");
        // The dev way's worker, which is root for an entry with a
        // `remote`, over the copy of the project staged for this run.
        assert!(
            started.starts_with(
                "start sudo -n /var/lib/lusid/lusid-apply --root /var/lib/lusid/stage/debian/runs/"
            ),
            "{started}"
        );
        // Approved as `--yes` approves an apply, and by nothing else.
        assert!(
            started.contains(" --yes --select apt:curl --select web/nginx "),
            "{started}"
        );
        assert!(
            !started.contains("--change-set") && !started.contains("--answers"),
            "{started}"
        );
        assert!(started.ends_with(" --carry-on"), "{started}");
        let taken = rehearsed.steps.taken();
        assert!(
            !taken.contains(&"the worker ended".to_owned()),
            "the tool returned while its run was in flight: {taken:?}"
        );
        assert_eq!(rehearsed.boots.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_call_where_the_vm_is_not_up_returns_that_it_is_booting_with_no_run_started_and_a_later_call_waits_on_the_same_boot_and_starts_the_run()
     {
        // A call that waits no time at all: no test waits on a clock.
        let mut rehearsed = server(false, Duration::ZERO).await;
        let booting = json!({ "run": null, "machine": "web", "select": [], "vm": "booting" });

        for call in ["the first call", "a call while the VM boots"] {
            let result = rehearse(&rehearsed.server, &[]).await;

            assert_ne!(result.is_error, Some(true), "{call}: {result:?}");
            assert_eq!(result.structured_content, Some(booting.clone()), "{call}");
            assert_eq!(
                rehearsed.boots.load(Ordering::Relaxed),
                1,
                "{call}: the VM has one boot"
            );
            let taken = rehearsed.steps.taken();
            assert_eq!(taken, [""; 0], "{call}: nothing was staged or started");
        }

        // The VM comes up, and a call that waits finds it so.
        rehearsed.up.send_replace(true);
        rehearsed.server.dev_vms.wait = STAND_IN_BUDGET;
        let result = rehearse(&rehearsed.server, &[]).await;

        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert_eq!(
            result.structured_content,
            Some(json!({ "run": RUN, "machine": "web", "select": [], "vm": "up" }))
        );
        assert_eq!(
            rehearsed.boots.load(Ordering::Relaxed),
            1,
            "the VM was booted once"
        );
        let started = started(&rehearsed.steps).expect("a worker was started");
        assert!(started.contains(" --yes "), "{started}");
    }

    #[tokio::test]
    async fn runs_list_with_dev_set_where_the_vm_is_not_up_within_the_wait_returns_that_it_is_booting_and_starts_no_worker()
     {
        let rehearsed = server(false, Duration::ZERO).await;

        let result = runs_list(&rehearsed.server, "web").await;

        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert_eq!(
            result.structured_content,
            Some(json!({ "runs": null, "cut": null, "next": null, "vm": "booting" }))
        );
        assert_eq!(rehearsed.boots.load(Ordering::Relaxed), 1);
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "nothing was staged or started");
    }

    #[tokio::test]
    async fn plan_preview_with_dev_set_where_the_vm_is_not_up_within_the_wait_returns_that_it_is_booting_and_keeps_no_change_set()
     {
        let rehearsed = server(false, Duration::ZERO).await;
        let call = PreviewArgs {
            machine: "web".to_owned(),
            dev: true,
            select: Vec::new(),
        };

        let result = answer(rehearsed.server.plan_preview(Parameters(call))).await;

        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert_eq!(
            result.structured_content,
            Some(json!({
                "entries": null,
                "cut": null,
                "digest": null,
                "selection": null,
                "counts": null,
                "covers": null,
                "set_names_another_plan": null,
                "set_holds_unnamed": null,
                "would_be_left": null,
                "would_be_left_cut": null,
                "vm": "booting",
            }))
        );
        let previewed = rehearsed.server.previewed();
        let kept = previewed.named("web", true, "sha256:any");
        assert!(
            matches!(kept, Err(apply::Refused::NonePreviewed { .. })),
            "{kept:?}"
        );
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "nothing was staged or started");
    }

    #[tokio::test]
    async fn change_set_apply_with_dev_set_where_the_vm_is_not_up_within_the_wait_asks_nobody_and_starts_no_run_as_a_tool_error_that_ends_no_run_was_started()
     {
        let rehearsed = server(false, Duration::ZERO).await;
        let call = apply_call(&rehearsed.server);
        let (revision, capabilities) = asked_client();

        let asked = rehearsed
            .server
            .ask(&call, Some(&revision), Some(&capabilities));
        let refused = asked.await.expect_err("nobody is asked");

        assert!(matches!(refused, NoRun::NotAsked(_)), "{refused:?}");
        let answered = refused
            .answer()
            .expect("a tool error, and no protocol error");
        let CallToolResponse::Complete(result) = answered else {
            panic!("the call was answered with an ask: {answered:?}");
        };
        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        assert!(
            text.starts_with(
                "nobody was asked: nothing was started in the dev VM: the dev VM of machine \"web\" is booting still. Call again"
            ),
            "{text}"
        );
        assert!(text.ends_with("No run was started."), "{text}");
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "nothing was staged or started");
    }

    #[tokio::test]
    async fn a_call_for_a_second_machine_made_while_the_first_machine_s_vm_boots_returns_vm_as_waiting()
     {
        let rehearsed = server(false, Duration::ZERO).await;

        let first = runs_list(&rehearsed.server, "web").await;
        let second = runs_list(&rehearsed.server, "db").await;
        let call = RehearseArgs {
            machine: "db".to_owned(),
            select: Vec::new(),
        };
        let rehearsal = rehearse_as(&rehearsed.server, call, &CancellationToken::new()).await;
        let first_again = runs_list(&rehearsed.server, "web").await;

        let vm = |result: &CallToolResult| {
            assert_ne!(result.is_error, Some(true), "{result:?}");
            let result = result.structured_content.clone().expect("a result");
            result["vm"].clone()
        };
        assert_eq!(vm(&first), "booting");
        assert_eq!(vm(&second), "waiting");
        assert_eq!(
            rehearsal.structured_content,
            Some(json!({ "run": null, "machine": "db", "select": [], "vm": "waiting" }))
        );
        assert_eq!(vm(&first_again), "booting");
        assert_eq!(
            rehearsed.boots.load(Ordering::Relaxed),
            2,
            "each machine's VM has one boot"
        );
    }

    #[tokio::test]
    async fn a_call_of_a_tool_that_reaches_no_dev_vm_is_answered_while_a_vm_boots_and_a_call_waits_on_it()
     {
        let mut rehearsed = server(false, STAND_IN_BUDGET).await;
        let server = &rehearsed.server;
        let waiting = runs_list(server, "web");
        tokio::pin!(waiting);

        // The call waits on its VM's boot, which is under way.
        let under_way = rehearsed.under_way.wait_for(|under_way| *under_way);
        tokio::select! {
            // The call must not have returned, so it is polled first.
            biased;
            result = &mut waiting => panic!("the call returned with no VM up: {result:?}"),
            under_way = under_way => drop(under_way.expect("the boot lives")),
        }

        // What a start by any other way takes is free meanwhile.
        let lock = server.one_run.try_lock();
        assert!(lock.is_ok(), "no call holds the lock of the starts");
        drop(lock);
        let listed = answer(server.machines_list()).await;
        assert_ne!(listed.is_error, Some(true), "{listed:?}");

        // The VM comes up, and the call that waited reads its records.
        rehearsed.sessions.lock().unwrap().clear();
        let steps = rehearsed.next_session(NO_RUNS);
        rehearsed.up.send_replace(true);
        let result = waiting.await;
        assert_eq!(
            result.structured_content,
            Some(json!({ "runs": [], "cut": null, "next": null, "vm": "up" }))
        );
        let started = started(&steps).expect("a worker was started");
        assert!(started.contains(" --list-runs"), "{started}");
    }

    #[tokio::test]
    async fn a_start_over_a_session_that_has_gone_is_a_tool_error_that_says_the_session_is_gone_and_to_call_again()
     {
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        rehearsed.sessions.lock().unwrap().clear();
        let gone = StandIn::new(NO_RUNS, WorkerEnd::Channel(Some(0))).gone();
        let gone = rehearsed.next(gone);
        let anew = rehearsed.next_session(NO_RUNS);

        let result = runs_list(&rehearsed.server, "web").await;

        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        assert!(
            text.contains("the session into the dev VM of machine \"web\" is gone"),
            "{text}"
        );
        assert!(
            text.ends_with("Call again, and the VM is booted anew"),
            "{text}"
        );
        assert_eq!(gone.taken(), [""; 0], "the session took no step");

        // The next call boots anew, and reads over that boot's session.
        let result = runs_list(&rehearsed.server, "web").await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert_eq!(rehearsed.boots.load(Ordering::Relaxed), 2);
        assert!(started(&anew).is_some(), "{:?}", anew.taken());
    }

    #[tokio::test]
    async fn each_tool_that_takes_dev_reaches_the_stand_in_s_vm_where_dev_is_set_and_the_vm_is_up()
    {
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        let server = &rehearsed.server;
        // The session the fixture made is the apply's, the last boot here.
        let of_the_apply = rehearsed.sessions.lock().unwrap().pop_front();
        let machine = || "web".to_owned();
        let boots = || rehearsed.boots.load(Ordering::Relaxed);

        // `plan_tree`: the stand-in's stream holds no tree, so the tool
        // says so of a run that succeeded in the VM.
        let steps = rehearsed.next_session(&clean_stream());
        let call = MachineArgs {
            machine: machine(),
            dev: true,
        };
        let result = answer(server.plan_tree(Parameters(call))).await;
        let text = tool_text(&result);
        assert!(text.starts_with("the run succeeded"), "{text}");
        let line = started(&steps).expect("a worker was started");
        assert!(line.contains("/lusid-apply --root "), "{line}");

        // `plan_preview`.
        let change_set = ChangeSet::new(Vec::new(), Vec::new());
        let steps = rehearsed.next_session(&preview_stream(&change_set));
        let call = PreviewArgs {
            machine: machine(),
            dev: true,
            select: Vec::new(),
        };
        let result = answer(server.plan_preview(Parameters(call))).await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let result = result.structured_content.expect("a result");
        assert_eq!(result["vm"], "up");
        assert_eq!(result["digest"], json!(change_set.digest()));
        assert!(started(&steps).is_some(), "{:?}", steps.taken());

        // `runs_list`.
        let steps = rehearsed.next_session(NO_RUNS);
        let result = runs_list(server, "web").await;
        assert_eq!(
            result.structured_content,
            Some(json!({ "runs": [], "cut": null, "next": null, "vm": "up" }))
        );
        let line = started(&steps).expect("a worker was started");
        assert!(line.contains(" --list-runs"), "{line}");

        // `run_events`.
        let steps = rehearsed.next_session(&clean_stream());
        let call = RunEventsArgs {
            machine: machine(),
            dev: true,
            run: RUN.to_owned(),
            from: 0,
        };
        let result = answer(server.run_events(Parameters(call))).await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let result = result.structured_content.expect("a result");
        assert_eq!(result["vm"], "up");
        assert_eq!(result["ended"]["how"], "succeeded");
        let line = started(&steps).expect("a worker was started");
        assert!(line.contains(&format!(" --show-run {RUN}")), "{line}");

        // `operation_output`: what an operation of a run in the VM printed.
        let printed = format!(
            "{}\n\
             {{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"OperationApplyStderr\":{{\"index\":[0,0],\"stderr\":\"RTogbm8K\"}}}}}}\n\
             {{\"seq\":2,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"OperationApplyComplete\":{{\"index\":[0,0],\"error\":null}}}}}}\n\
             {}\n",
            version_line(STREAM_VERSION),
            succeeded_line(3)
        );
        let steps = rehearsed.next_session(&printed);
        let call = OperationOutputArgs {
            machine: machine(),
            dev: true,
            run: RUN.to_owned(),
            operation: "0.0".to_owned(),
            from: 0,
            matching: None,
        };
        let result = answer(server.operation_output(Parameters(call))).await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let result = result.structured_content.expect("a result");
        assert_eq!(result["vm"], "up");
        assert_eq!(result["output"][0]["text"], "E: no\n");
        assert_eq!(result["done"], true);
        let line = started(&steps).expect("a worker was started");
        assert!(line.contains(&format!(" --show-run {RUN}")), "{line}");

        // `dev_run_cancel`: the cancel is written in the VM, and the read
        // of the VM's listing after it finds no such run there.
        let cancel = rehearsed.next_session("");
        let listing = rehearsed.next_session(NO_RUNS);
        let call = CancelArgs {
            machine: machine(),
            run: RUN.to_owned(),
        };
        let result = answer(server.dev_run_cancel(Parameters(call))).await;
        let text = tool_text(&result);
        assert!(
            text.contains("was told to stop, and how it stands"),
            "{text}"
        );
        let line = started(&cancel).expect("a worker was started");
        assert!(line.contains(&format!(" --cancel-run {RUN}")), "{line}");
        assert!(started(&listing).is_some(), "{:?}", listing.taken());
        assert_eq!(boots(), 7, "each call's worker waited on a boot of its own");

        // `change_set_apply`: the ask waits on the VM and keeps it, and
        // the yes starts the run in that VM, with no boot more.
        let steps = rehearsed.next(of_the_apply.expect("the fixture's session"));
        let call = apply_call(server);
        let (revision, capabilities) = asked_client();
        let asked = server.ask(&call, Some(&revision), Some(&capabilities));
        let asked = asked.await.expect("a person is asked");
        assert_eq!(boots(), 8);
        assert_eq!(steps.taken(), [""; 0], "an ask starts nothing");
        let state = asked.request_state.expect("the ask's state");
        let yes = json!({ "action": "accept", "content": { "apply": true } });
        let yes = InputResponses::from([(apply::ASK.to_owned(), yes)]);
        let no_cancel = CancellationToken::new();
        let answered = server.answered(&call, &state, Some(&yes), &no_cancel);
        let result = answered.await.expect("the apply started");
        let result = result.structured_content.expect("a result");
        assert_eq!(result["run"], RUN);
        assert_eq!(boots(), 8, "the VM the ask waited on is the run's");
        let line = started(&steps).expect("a worker was started");
        assert!(line.contains(" --change-set "), "{line}");
    }

    /// A cancel tool's refusal, where a read that follows the cancel
    /// failed, says whether the run was told to stop. Where the cancel was
    /// written, it never says that no run was told: neither where the
    /// listing does not find the run, nor where what a run that has ended
    /// leaves owed is not read. Where the run was found over, it says that
    /// no run was told.
    #[tokio::test]
    async fn a_cancel_tool_s_refusal_after_a_read_that_failed_says_whether_the_run_was_told_to_stop()
     {
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        let server = &rehearsed.server;
        // The session the fixture made is an apply's, and no call here
        // takes one.
        rehearsed.sessions.lock().unwrap().pop_front();
        let cancel = async || {
            let call = CancelArgs {
                machine: "web".to_owned(),
                run: RUN.to_owned(),
            };
            let result = answer(server.dev_run_cancel(Parameters(call))).await;
            assert_eq!(result.is_error, Some(true), "{result:?}");
            tool_text(&result)
        };
        let not_found = format!("machine \"web\" keeps no record of the run {RUN}");

        // The worker writes the cancel, and the listing holds no run.
        rehearsed.next_session("");
        rehearsed.next_session(NO_RUNS);
        let told = cancel().await;
        // The worker finds the run over, and the listing holds no run.
        let over = WorkerEnd::Channel(Some(crate::EXIT_RUN_OVER as u32));
        rehearsed.next(StandIn::new("", over));
        rehearsed.next_session(NO_RUNS);
        let untold = cancel().await;
        // The worker writes the cancel, the listing holds the run as
        // ended, and the read of its record fails.
        let ended = lusid_apply_stdio::Runs {
            runs: vec![lusid_apply_stdio::ListedRun {
                run: RUN.parse().expect("a run's name"),
                began: None,
                started: None,
                ended: Some(lusid_apply_stdio::Ended {
                    at: "2026-12-06T02:36:44Z".parse().expect("a time"),
                    ending: lusid_apply_stdio::RunEnding::Aborted {
                        resource_epoch: 0,
                        at: lusid_apply_stdio::AbortedAt::Ask,
                        by: lusid_apply_stdio::AbortedBy::Cancel,
                    },
                }),
                in_flight: false,
                unread: None,
            }],
        };
        let listing = serde_json::to_string(&ended).expect("the listing encodes") + "\n";
        rehearsed.next_session("");
        rehearsed.next_session(&listing);
        rehearsed.next(StandIn::new("", WorkerEnd::Channel(Some(1))));
        let owed_unread = cancel().await;

        assert_eq!(
            told,
            format!("the run {RUN} was told to stop, and how it stands was not read: {not_found}.")
        );
        assert_eq!(
            untold,
            format!(
                "the run {RUN} is over, and how it ended was not read: {not_found}. \
                 No run was told to stop."
            )
        );
        let owed = format!(
            "the run {RUN} was told to stop and has ended, and what it leaves owed was not read: "
        );
        assert!(owed_unread.starts_with(&owed), "{owed_unread}");
        assert!(
            !owed_unread.contains("No run was told to stop."),
            "{owed_unread}"
        );
    }

    #[tokio::test]
    async fn a_rehearsal_its_client_canceled_while_its_vm_boots_starts_no_run_once_the_vm_is_up_and_the_boot_goes_on()
     {
        let mut rehearsed = server(false, STAND_IN_BUDGET).await;
        let server = &rehearsed.server;
        let canceled = CancellationToken::new();
        let waiting = rehearse_as(server, whole_plan(), &canceled);
        tokio::pin!(waiting);

        // The call waits on its VM's boot, which is under way.
        let under_way = rehearsed.under_way.wait_for(|under_way| *under_way);
        tokio::select! {
            biased;
            result = &mut waiting => panic!("the call returned with no VM up: {result:?}"),
            under_way = under_way => drop(under_way.expect("the boot lives")),
        }

        // Its client cancels it, and it stops waiting.
        canceled.cancel();
        let result = waiting.await;

        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert_eq!(tool_text(&result), CANCELED_AND_NO_RUN);

        // The boot goes on: the VM comes up, and nothing starts in it.
        rehearsed.up.send_replace(true);
        boot_ended(server).await;
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "nothing was staged or started");

        // The next call finds that boot's VM, and starts its run there.
        let result = rehearse(server, &[]).await;
        assert_eq!(
            result.structured_content,
            Some(json!({ "run": RUN, "machine": "web", "select": [], "vm": "up" }))
        );
        assert_eq!(
            rehearsed.boots.load(Ordering::Relaxed),
            1,
            "the VM was booted once"
        );
    }

    #[tokio::test]
    async fn a_rehearsal_its_client_canceled_while_it_waits_its_turn_to_start_starts_no_run_and_the_next_call_starts_its_run_in_that_vm()
     {
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        let server = &rehearsed.server;

        // Another call's worker has the turn, and the call waits behind
        // it, with its VM in hand.
        let turn = server.one_run.try_lock().expect("no call has the turn");
        let canceled = CancellationToken::new();
        let waiting = rehearse_as(server, whole_plan(), &canceled);
        tokio::pin!(waiting);
        let booted = || rehearsed.boots.load(Ordering::Relaxed) == 1;
        let vm_taken = until(|| booted() && boot_of_web(server, |boot| boot.is_none()));
        tokio::select! {
            biased;
            result = &mut waiting => panic!("the call returned without its turn: {result:?}"),
            () = vm_taken => {}
        }

        // Its client cancels it, and it stops waiting for its turn.
        canceled.cancel();
        let result = waiting.await;
        drop(turn);

        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert_eq!(tool_text(&result), CANCELED_AND_NO_RUN);
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "nothing was staged or started");

        // The VM the call was handed is the next call's to find.
        let result = rehearse(server, &[]).await;
        assert_eq!(
            result.structured_content,
            Some(json!({ "run": RUN, "machine": "web", "select": [], "vm": "up" }))
        );
        assert_eq!(
            rehearsed.boots.load(Ordering::Relaxed),
            1,
            "the VM was booted once"
        );
    }

    #[tokio::test]
    async fn an_apply_its_client_canceled_while_it_waits_its_turn_to_start_starts_no_run() {
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        let server = &rehearsed.server;
        let call = apply_call(server);
        let (revision, capabilities) = asked_client();
        let asked = server.ask(&call, Some(&revision), Some(&capabilities));
        let asked = asked.await.expect("a person is asked");
        let state = asked.request_state.expect("the ask's state");
        let yes = json!({ "action": "accept", "content": { "apply": true } });
        let yes = InputResponses::from([(apply::ASK.to_owned(), yes)]);

        // Another call's worker has the turn, and the call that brings the
        // yes waits behind it, with its VM in hand.
        let turn = server.one_run.try_lock().expect("no call has the turn");
        let canceled = CancellationToken::new();
        let answered = server.answered(&call, &state, Some(&yes), &canceled);
        tokio::pin!(answered);
        let vm_taken = until(|| boot_of_web(server, |boot| boot.is_none()));
        tokio::select! {
            biased;
            result = &mut answered => panic!("the call returned without its turn: {result:?}"),
            () = vm_taken => {}
        }

        // Its client cancels it, and it stops waiting for its turn.
        canceled.cancel();
        let refused = tokio::time::timeout(STAND_IN_BUDGET, answered).await;
        let refused = refused
            .expect("the call returned")
            .expect_err("no run started");
        drop(turn);

        assert!(matches!(refused, NoRun::Canceled), "{refused:?}");
        let answered = refused.answer().expect("a tool error");
        let CallToolResponse::Complete(result) = answered else {
            panic!("the call was answered with an ask: {answered:?}");
        };
        assert_eq!(
            tool_text(&result),
            format!("the apply was approved, and {CANCELED_AND_NO_RUN}")
        );
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "nothing was staged or started");
        // The VM the call was handed is the next call's to find.
        boot_ended(server).await;
        assert_eq!(rehearsed.boots.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn a_rehearsal_whose_turn_to_start_does_not_come_within_the_wait_starts_no_run_and_returns_run_as_null_with_vm_as_up_and_the_next_call_starts_its_run_in_that_vm()
     {
        // A call that waits no time at all: no test waits on a clock.
        let mut rehearsed = server(true, Duration::ZERO).await;
        let not_started =
            |vm: &str| json!({ "run": null, "machine": "web", "select": [], "vm": vm });

        // Another call's worker has the turn, so no call here starts a
        // run. A call made before the boot has ended says `booting`, and
        // one made after has its VM, and its wait is over before its turn
        // comes.
        let turn = rehearsed.server.one_run.try_lock();
        let turn = turn.expect("no call has the turn");
        let up = async {
            loop {
                let result = rehearse(&rehearsed.server, &[]).await;
                assert_ne!(result.is_error, Some(true), "{result:?}");
                if result.structured_content != Some(not_started("booting")) {
                    return result;
                }
            }
        };
        let result = tokio::time::timeout(STAND_IN_BUDGET, up).await;
        let result = result.expect("the boot ended");
        drop(turn);

        assert_eq!(result.structured_content, Some(not_started("up")));
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "nothing was staged or started");

        // The next call, whose turn comes, starts its run in that VM.
        rehearsed.server.dev_vms.wait = STAND_IN_BUDGET;
        let result = rehearse(&rehearsed.server, &[]).await;
        assert_eq!(
            result.structured_content,
            Some(json!({ "run": RUN, "machine": "web", "select": [], "vm": "up" }))
        );
        assert_eq!(
            rehearsed.boots.load(Ordering::Relaxed),
            1,
            "the VM was booted once"
        );
        assert!(
            started(&rehearsed.steps).is_some(),
            "{:?}",
            rehearsed.steps.taken()
        );
    }

    #[tokio::test]
    async fn a_cancel_that_comes_once_the_run_has_said_its_name_leaves_the_run_in_flight() {
        // A rehearsal.
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        let canceled = CancellationToken::new();
        let result = rehearse_as(&rehearsed.server, whole_plan(), &canceled).await;
        assert_eq!(result.structured_content.expect("a result")["run"], RUN);
        canceled.cancel();
        still_in_flight(&rehearsed).await;

        // An apply a person said yes to.
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        let server = &rehearsed.server;
        let call = apply_call(server);
        let (revision, capabilities) = asked_client();
        let asked = server.ask(&call, Some(&revision), Some(&capabilities));
        let state = asked.await.expect("a person is asked").request_state;
        let state = state.expect("the ask's state");
        let yes = json!({ "action": "accept", "content": { "apply": true } });
        let yes = InputResponses::from([(apply::ASK.to_owned(), yes)]);
        let canceled = CancellationToken::new();
        let answered = server.answered(&call, &state, Some(&yes), &canceled);
        let result = answered.await.expect("the apply started");
        assert_eq!(result.structured_content.expect("a result")["run"], RUN);
        canceled.cancel();
        still_in_flight(&rehearsed).await;
    }

    /// Hold that the run of the fixture's session is watched still: its
    /// worker was started and has not ended, and once the test lets it go,
    /// the task that watches the run sees it end. A run a cancel had cut
    /// would have nobody to see that.
    async fn still_in_flight(rehearsed: &Rehearsed) {
        let ended = || {
            let taken = rehearsed.steps.taken();
            taken.contains(&"the worker ended".to_owned())
        };
        assert!(started(&rehearsed.steps).is_some(), "a worker was started");
        assert!(!ended(), "the run was ended: {:?}", rehearsed.steps.taken());
        rehearsed.in_flight.send_replace(());
        until(ended).await;
    }

    /// Write `plan` as the machine `web`'s plan file in the project of
    /// `rehearsed`, and give the mistake a check of it gives, where it
    /// gives one.
    async fn with_plan(
        rehearsed: &Rehearsed,
        plan: &str,
    ) -> Result<(), lusid_apply_stdio::RunError> {
        let project = rehearsed.project.path();
        std::fs::write(project.join("plans/web.lusid"), plan).expect("write the plan");
        let config = rehearsed.server.project().await.expect("the project loads");
        let entry = config.get_machine("web").expect("the project holds web");
        let secrets_dir = &rehearsed.server.secrets_dir;
        let options = crate::check::check_options(project, &entry, secrets_dir)
            .expect("the entry's params encode");
        lusid_apply::check(options).await.map(drop)
    }

    /// By its text `./linked/../tools.lusid` is `plans/tools.lusid`, which
    /// is there. On disk it is the `tools.lusid` above where the symlink
    /// leads. The copy a rehearsal stages holds no symlink, so its worker
    /// would read the first.
    #[tokio::test]
    async fn a_rehearsal_of_a_plan_whose_module_holds_a_dot_dot_after_a_symlink_is_a_tool_error_with_the_plan_error_a_check_gives_and_boots_no_vm()
     {
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        let project = rehearsed.project.path();
        let tools = "name: \"tools\"\nversion: \"0.1.0\"\n\nsetup: (params, system) => []\n";
        std::fs::write(project.join("plans/tools.lusid"), tools).expect("write the nested plan");
        std::fs::create_dir_all(project.join("shared/real")).expect("make the symlink's target");
        std::os::unix::fs::symlink("../shared/real", project.join("plans/linked"))
            .expect("create the symlink");
        let web = "name: \"web\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n  \
                   - module: \"./linked/../tools.lusid\"\n    id: \"tools\"\n";
        let checked = with_plan(&rehearsed, web)
            .await
            .expect_err("a check calls the plan a mistake");
        let lusid_apply_stdio::RunErrorKind::Plan { file, span } = &checked.kind else {
            panic!("a plan error: {checked:?}");
        };
        assert_eq!(file, "plans/web.lusid");
        assert!(span.is_some(), "the mistake is placed: {checked:?}");

        let result = rehearse(&rehearsed.server, &[]).await;

        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        // The file, the place and the symlink's name, as a check gives them.
        let placed = crate::tui::placed(&checked.kind, &checked.message);
        assert!(text.contains(&placed), "{text}");
        assert!(
            text.contains(r#"follows the symlink "plans/linked""#),
            "{text}"
        );
        assert!(text.ends_with("No run was started."), "{text}");
        assert_eq!(
            rehearsed.boots.load(Ordering::Relaxed),
            0,
            "no boot was started"
        );
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "the session took no step");
    }

    /// Only a `..` that follows a symlink stops a rehearsal before its
    /// boot. Any other mistake a check finds is the worker's to say, as it
    /// is for a run at a terminal: here a read of `system.user` where the
    /// entry declares no user.
    #[tokio::test]
    async fn a_rehearsal_of_a_plan_a_check_calls_a_mistake_for_another_cause_still_boots_and_starts_its_run()
     {
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        let web = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "home"
    params:
      state: "present"
      path: system.user.home + "/.config"
"#;
        let checked = with_plan(&rehearsed, web).await;
        assert!(checked.is_err(), "a check calls the plan a mistake");

        let result = rehearse(&rehearsed.server, &[]).await;

        assert_ne!(result.is_error, Some(true), "{result:?}");
        assert_eq!(
            result.structured_content,
            Some(json!({ "run": RUN, "machine": "web", "select": [], "vm": "up" }))
        );
        assert_eq!(rehearsed.boots.load(Ordering::Relaxed), 1);
        assert!(
            started(&rehearsed.steps).is_some(),
            "a worker was started: {:?}",
            rehearsed.steps.taken()
        );
    }

    /// The secrets directory the server was started with is refused as it
    /// is for a run at a terminal, before any boot.
    #[tokio::test]
    async fn a_rehearsal_where_the_secrets_directory_holds_a_dot_dot_after_a_symlink_is_a_tool_error_and_boots_no_vm()
     {
        let mut rehearsed = server(true, STAND_IN_BUDGET).await;
        let project = rehearsed.project.path().to_path_buf();
        std::fs::create_dir_all(project.join("shared/real")).expect("make the symlink's target");
        std::os::unix::fs::symlink("shared/real", project.join("linked"))
            .expect("create the symlink");
        rehearsed.server.secrets_dir = project.join("linked/../secrets");

        let result = rehearse(&rehearsed.server, &[]).await;

        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        assert!(
            text.starts_with("the secrets directory cannot be spelled one way"),
            "{text}"
        );
        assert!(text.ends_with("No run was started."), "{text}");
        assert_eq!(
            rehearsed.boots.load(Ordering::Relaxed),
            0,
            "no boot was started"
        );
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "the session took no step");
    }

    /// The project of `rehearsed` with the entry of `web` as one with no
    /// `remote`: a machine `lusid` runs on, whose dev VM mounts the
    /// project.
    fn with_no_remote(rehearsed: &Rehearsed) {
        let path = rehearsed.project.path().join("lusid.toml");
        let toml = std::fs::read_to_string(&path).expect("read lusid.toml");
        let toml = toml.replacen("remote = { host = \"web-a.lan\" }\n", "", 1);
        std::fs::write(path, toml).expect("write lusid.toml");
    }

    /// A plan file whose one item sources the file at `files/motd`.
    const SOURCES_MOTD: &str = "name: \"web\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n  \
        - module: \"@resource/file\"\n    id: \"motd\"\n    params:\n      \
        state: \"sourced\"\n      source: \"../files/motd\"\n      path: \"/etc/motd\"\n";

    /// The MCP server's road into a dev VM is the commands': its worker
    /// reads the project where the VM mounts it, and nothing of the
    /// project is put.
    #[tokio::test]
    async fn a_rehearsal_of_an_entry_with_no_remote_puts_no_file_of_the_project_and_starts_its_worker_with_root_at_the_project_s_host_path()
     {
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        with_no_remote(&rehearsed);
        let project = rehearsed.project.path();
        std::fs::create_dir(project.join("files")).expect("make the directory");
        std::fs::write(project.join("files/motd"), "hello\n").expect("write the source");
        let checked = with_plan(&rehearsed, SOURCES_MOTD).await;
        assert!(checked.is_ok(), "a check calls the plan sound: {checked:?}");

        let result = rehearse(&rehearsed.server, &[]).await;

        assert_ne!(result.is_error, Some(true), "{result:?}");
        let taken = rehearsed.steps.taken();
        let of_the_project = taken.iter().filter(|step| step.starts_with("put the "));
        assert_eq!(of_the_project.count(), 0, "{taken:#?}");
        let started = started(&rehearsed.steps).expect("a worker was started");
        let here = project.display();
        assert!(
            started.contains(&format!(
                "lusid-apply --root {here} --plan {here}/plans/web.lusid "
            )),
            "{started}"
        );
        rehearsed.in_flight.send_replace(());
    }

    /// The VM of an entry with no `remote` mounts the project alone, so a
    /// source that a symlink leads to outside the project is refused by
    /// name, before any boot.
    #[tokio::test]
    async fn a_rehearsal_of_an_entry_with_no_remote_whose_plan_reads_a_source_outside_the_project_is_a_tool_error_that_names_it_and_boots_no_vm()
     {
        let rehearsed = server(true, STAND_IN_BUDGET).await;
        with_no_remote(&rehearsed);
        let project = rehearsed.project.path();
        let outside = tempfile::TempDir::new().expect("create a directory outside the project");
        std::fs::write(outside.path().join("motd"), "hello\n").expect("write the source");
        std::fs::create_dir(project.join("files")).expect("make the directory");
        std::os::unix::fs::symlink(outside.path().join("motd"), project.join("files/motd"))
            .expect("create the symlink");
        let checked = with_plan(&rehearsed, SOURCES_MOTD).await;
        assert!(checked.is_ok(), "a check calls the plan sound: {checked:?}");

        let result = rehearse(&rehearsed.server, &[]).await;

        assert_eq!(result.is_error, Some(true), "{result:?}");
        let text = tool_text(&result);
        assert!(
            text.starts_with(
                "the rehearsal's plan reads files/motd of the project, which leads to "
            ) && text.contains("outside the project")
                && !text.contains(".."),
            "{text}"
        );
        assert!(text.ends_with("No run was started."), "{text}");
        assert_eq!(
            rehearsed.boots.load(Ordering::Relaxed),
            0,
            "no boot was started"
        );
        let taken = rehearsed.steps.taken();
        assert_eq!(taken, [""; 0], "the session took no step");
    }
}

/// The tests that reach no dev VM. A build for every system runs each
/// that names nothing a build leaves out.
#[cfg(test)]
mod no_vm_tests {
    use super::*;

    #[test]
    fn the_description_of_each_tool_that_reaches_a_dev_vm_names_the_wait_a_call_makes_on_a_boot() {
        let tools = Server::<NoVms>::tool_router().list_all();
        let wait = format!("waits up to {} seconds", BOOT_WAIT.as_secs());
        let reach_a_dev_vm = [
            "plan_tree",
            "plan_preview",
            "change_set_apply",
            "plan_rehearse",
            "dev_run_cancel",
            "runs_list",
            "run_events",
            "operation_output",
        ];

        for name in reach_a_dev_vm {
            let tool = tools.iter().find(|tool| tool.name == name);
            let tool = tool.unwrap_or_else(|| panic!("the server has {name}"));
            let description = tool.description.as_deref().unwrap_or_default();
            assert!(description.contains(&wait), "{name}: {description:?}");
        }
    }

    #[tokio::test]
    async fn the_dev_vms_of_a_build_that_holds_none_refuse_a_boot_by_name_and_start_nothing() {
        let config = Config {
            path: PathBuf::from("/nowhere/lusid.toml"),
            machines: BTreeMap::new(),
            log: "info".to_owned(),
        };
        let vms = NoVms { os: OsKind::Macos };
        let refused = match vms.boot(config, "web".to_owned()).await {
            Err(refused) => refused,
            Ok(_) => panic!("a build that holds no dev VM gave one"),
        };
        assert!(
            matches!(
                &refused,
                AppError::Config(ConfigError::NotInThisBuild {
                    machine_id,
                    way: OtherWay::DevVm,
                    os: OsKind::Macos,
                }) if machine_id == "web"
            ),
            "{refused:?}"
        );
        let said = refused.to_string();
        assert!(
            said.starts_with(
                "machine \"web\" would be reached in its dev VM, which this build of lusid \
                 does not hold: it was built for macOS"
            ),
            "{said}"
        );
    }

    /// The server's boot is handed its identity, whatever the call that
    /// waits on it. The refusal is its first step: nothing of a VM is
    /// made, started or reached on this machine, where the test has none.
    // Rests on `booted_and_ready`, which a build for macOS leaves out.
    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn the_server_s_boot_of_the_dev_vm_of_an_entry_with_no_remote_whose_identity_lies_in_the_project_is_refused_before_a_vm_is_booted()
     {
        let project = tempfile::tempdir().expect("a scratch project");
        let identity = project.path().join("id_ed25519");
        std::fs::write(&identity, "a private key\n").expect("the key");
        let machine = toml::from_str(
            r#"
hostname = "desk"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
"#,
        )
        .expect("the test's entry is one");
        let entry = crate::config::MachineConfig {
            machine,
            plan: lusid_plan::PlanId::Path(PathBuf::from("plans/desk.lusid")),
            set: "desk".parse().expect("the test's set is a name"),
            side: None,
            lock: None,
            list: lusid_apply::EntryList::default(),
            params: None,
        };
        let config = Config {
            path: project.path().join("lusid.toml"),
            machines: BTreeMap::from([("desk".to_owned(), entry)]),
            log: "info".to_owned(),
        };

        let refused = match booted_and_ready(config, "desk".to_owned(), Some(identity)).await {
            Ok(_) => panic!("a VM was booted"),
            Err(refused) => refused,
        };

        assert!(
            matches!(refused, AppError::IdentityInTheShare { .. }),
            "{refused:?}"
        );
    }
}
