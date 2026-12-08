//! What the rehearsal tool does: apply a machine's plan in the machine's
//! dev VM, with nobody asked.
//!
//! The tool reaches a dev VM and nothing else. It is handed no way in: its
//! run goes through [`DevVms`], which gives a VM that is up and runs a
//! worker in it. [`Qemu`] is the VMs lusid keeps on this machine, and a
//! test hands the server a stand-in, with a session of its own and no VM.
//!
//! A VM that is not running is booted first, which can take minutes, and a
//! client may limit a call to less. So a boot runs on a task of the
//! session, which no call's end cuts, and a call waits on it for a bounded
//! time ([`BOOT_WAIT`]). Where the VM is up by then, the call starts the
//! run and returns its name. Where it is not, the call returns that the VM
//! is booting, with no run started, and a later call waits on the same
//! boot.
//!
//! What a run in the VM refuses before its first step, a plan whose `..`
//! follows a symlink and a secrets directory whose `..` does, is found
//! before the boot, as `lusid apply <machine> --dev` finds it, so that no
//! boot is spent on a run that cannot start.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::json;
use thiserror::Error;
use tokio::sync::Mutex;
use tokio::task::{JoinError, JoinHandle};

use lusid_apply_stdio::RunStart;
use lusid_plan::SelectionName;
use lusid_ssh::Ssh;

use super::{NoSelectionName, NotStarted, Server, said_its_name, selection_named, worker_end};
use crate::config::{Config, ConfigError};
use crate::reach::{Approval, Mode};
use crate::{AppError, DevVm, Renderer, boot_dev, run_in_dev_vm, stage, tui};

/// How long a call of the rehearsal tool waits for its dev VM to be ready
/// for a run. One client limits a call to 240 seconds, and what follows
/// the wait is the start of the run: lusid's own files copied into a VM on
/// this machine. The tool's description and `docs/reference/cli.md`,
/// "`plan_rehearse`", name the number.
pub(super) const BOOT_WAIT: Duration = Duration::from_secs(180);

/// The dev VMs the rehearsal tool reaches: how one is booted, and how a
/// worker is run in one that is up. The one road by which the tool's run
/// reaches anything, so that it reaches no machine itself.
///
/// Note(cc): `run` is every implementation's own call of
/// [`run_in_dev_vm`], where one call in the server would hold by type
/// that a rehearsal runs the dev way. The server starts the run on a task,
/// which takes a future that is `Send`, and the dev way's future is known
/// to be `Send` only where its session's type is named: `Session` and
/// `Way` (`lusid/src/reach.rs`) declare their methods as `async fn`.
/// Trigger: those two traits declare each method's future `Send`.
pub(super) trait DevVms: Send + Sync + 'static {
    /// A machine's dev VM that is up, with a session open into it.
    type Up: Send + 'static;

    /// Boot the dev VM of the machine `machine_id` names where it is not
    /// running, and wait until it is ready for a run.
    fn boot(
        &self,
        config: Config,
        machine_id: String,
    ) -> impl Future<Output = Result<Self::Up, AppError>> + Send + 'static;

    /// Run a worker in `vm`, the dev VM of the machine `machine_id` names,
    /// to the worker's end: the dev way, from the point where its VM is
    /// up ([`run_in_dev_vm`]).
    fn run(
        vm: Self::Up,
        config: Config,
        machine_id: String,
        secrets_dir: PathBuf,
        identity_path: Option<PathBuf>,
        mode: Mode,
        renderer: Renderer<'static, tokio::io::Sink>,
    ) -> impl Future<Output = Result<(), AppError>> + Send + 'static;
}

/// The dev VMs lusid keeps on this machine, each a QEMU VM (`lusid_vm`).
pub(super) struct Qemu;

impl DevVms for Qemu {
    type Up = DevVm<Ssh>;

    fn boot(
        &self,
        config: Config,
        machine_id: String,
    ) -> impl Future<Output = Result<Self::Up, AppError>> + Send + 'static {
        booted_and_ready(config, machine_id)
    }

    async fn run(
        vm: Self::Up,
        config: Config,
        machine_id: String,
        secrets_dir: PathBuf,
        identity_path: Option<PathBuf>,
        mode: Mode,
        renderer: Renderer<'static, tokio::io::Sink>,
    ) -> Result<(), AppError> {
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
}

/// Boot the dev VM lusid keeps for the machine `machine_id` names, and
/// wait out the guest's first boot. That wait is made here, and not left
/// to the run's start, so that the start of a run in a VM this gave is
/// short.
async fn booted_and_ready(config: Config, machine_id: String) -> Result<DevVm<Ssh>, AppError> {
    let mut vm = boot_dev(&config, &machine_id).await?;
    vm.ready().await?;
    Ok(vm)
}

/// The dev VMs the rehearsal tool reaches, and each boot of one it has
/// going.
pub(super) struct Rehearsals<V: DevVms> {
    vms: V,

    /// How long a call waits for a VM to be up.
    wait: Duration,

    /// The boot of each machine's dev VM that a call started and no call
    /// has seen the end of, by the machine's id. A boot is a task of the
    /// session, so a call that stops waiting takes nothing from it.
    ///
    /// The map is held for the length of a look, and never across an
    /// await. A machine's own boot is held while a call waits on it, so
    /// that one VM has one boot and the calls for it wait in turn, while
    /// a call for another machine waits on none of them. An entry stays
    /// once its boot has ended, empty: one for each machine a call named,
    /// of those `lusid.toml` holds.
    booting: std::sync::Mutex<BTreeMap<String, OneVm<V>>>,
}

/// A boot of a dev VM, on a task of the session.
type Boot<V> = JoinHandle<Result<<V as DevVms>::Up, AppError>>;

/// The boot of one machine's dev VM that is going, or none, which the
/// call that waits on it holds.
type OneVm<V> = Arc<Mutex<Option<Boot<V>>>>;

impl<V: DevVms> Rehearsals<V> {
    /// The rehearsals of a session that reaches its dev VMs through
    /// `vms`, where a call waits `wait` for a VM to be up.
    pub fn of(vms: V, wait: Duration) -> Self {
        Self {
            vms,
            wait,
            booting: std::sync::Mutex::default(),
        }
    }

    /// The dev VM of the machine `machine_id` names, up, or `None` where
    /// it is not up within the wait: it is booting still, and a later call
    /// waits on the same boot. A call that finds no boot going starts one,
    /// which holds `one_boot` to its end.
    ///
    /// A boot that has ended is handed to the one call that finds it, up
    /// or failed, and the next call boots anew.
    async fn up(
        &self,
        one_boot: &Arc<Mutex<()>>,
        config: &Config,
        machine_id: &str,
    ) -> Result<Option<V::Up>, NoRehearsal> {
        let of_this_machine = {
            // Nothing that holds the map can panic half way through a
            // change, so a lock a panic left is taken as it stands.
            let mut booting = self
                .booting
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            booting.entry(machine_id.to_owned()).or_default().clone()
        };
        let ended = async {
            let mut going = of_this_machine.lock().await;
            let boot = going.get_or_insert_with(|| {
                let boot = self.vms.boot(config.clone(), machine_id.to_owned());
                let one_boot = one_boot.clone();
                let machine = machine_id.to_owned();
                tokio::spawn(async move {
                    let _one_boot = one_boot.lock_owned().await;
                    tracing::info!(machine, "a rehearsal's dev VM is booting");
                    let booted = boot.await;
                    // A call may never come back for a boot that failed.
                    match &booted {
                        Ok(_) => tracing::info!(machine, "a rehearsal's dev VM is up"),
                        Err(error) => {
                            tracing::warn!(machine, %error, "a rehearsal's dev VM did not come up");
                        }
                    }
                    booted
                })
            });
            // A wait that is cut here leaves the boot where it stands.
            let ended = boot.await;
            *going = None;
            ended
        };
        let machine = machine_id.to_owned();
        match tokio::time::timeout(self.wait, ended).await {
            Err(_still_booting) => Ok(None),
            Ok(Err(error)) => Err(NoRehearsal::BootTask { machine, error }),
            Ok(Ok(Err(error))) => Err(NoRehearsal::NotUp {
                machine,
                error: Box::new(error),
            }),
            Ok(Ok(Ok(vm))) => Ok(Some(vm)),
        }
    }
}

/// Why a call of the rehearsal tool starts no run. Its message is a tool
/// error's text. A VM that is booting still is none: the call returns
/// that as its result.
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

    /// What the run stages could not be read before the boot, for another
    /// cause than those two: the machine's `params` in `lusid.toml` do not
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

    /// The VM is up, and the run ended before it said what it is.
    #[error("the rehearsal did not start: {0}")]
    NotStarted(#[from] NotStarted),
}

impl NoRehearsal {
    /// A refusal of what the run would stage, found before the boot
    /// ([`stage::refused_before_the_reach`]). A refusal that function
    /// gains gets a variant of its own here, so that it is not called a
    /// fault of lusid's.
    fn before_the_boot(error: AppError) -> Self {
        match error {
            AppError::PlanRefused { error } => Self::PlanRefused { error },
            AppError::SecretsDir(error) => Self::SecretsDir(error),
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
    pub(super) async fn rehearse(
        &self,
        machine: &str,
        select: Vec<String>,
    ) -> Result<serde_json::Value, NoRehearsal> {
        let selection = selection_named(select)?;
        let config = self.project().await?;
        let entry = config.get_machine(machine)?;
        // Every mode that stages a plan reads it alike, so the read is made
        // as a parse's, and no mode that applies is made outside
        // `start_rehearsal`.
        let read_as = Mode::Parse;
        let refused =
            stage::refused_before_the_reach(config.root(), &entry, &self.secrets_dir, &read_as);
        refused.await.map_err(NoRehearsal::before_the_boot)?;
        let up = self.rehearsals.up(&self.one_boot, &config, machine);
        let Some(vm) = up.await? else {
            tracing::info!(
                machine,
                "a rehearsal's dev VM is booting still, and no run started"
            );
            return Ok(json!({
                "run": null,
                "machine": machine,
                "select": selection,
                "vm": "booting",
            }));
        };
        let started = self.start_rehearsal(vm, config, machine.to_owned(), selection.clone());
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
    /// the session reads its stream to its end, and
    /// [`Server::one_run`](super::Server::one_run) is held until the run
    /// has said its name.
    async fn start_rehearsal(
        &self,
        vm: V::Up,
        config: Config,
        machine_id: String,
        selection: Vec<SelectionName>,
    ) -> Result<RunStart, NotStarted> {
        let _one_start = self.one_run.lock().await;
        let approval = Approval::Yes { selection };
        let mode = Mode::Apply { approval };
        let (pass, passed) = tokio::sync::mpsc::unbounded_channel();
        let run = V::run(
            vm,
            config,
            machine_id.clone(),
            self.secrets_dir.clone(),
            self.identity_path.clone(),
            mode,
            Renderer::Passed(pass),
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rmcp::handler::server::wrapper::Parameters;
    use rmcp::model::CallToolResult;
    use tokio::sync::watch;

    use lusid_apply_stdio::STREAM_VERSION;
    use lusid_ssh::SshKeypair;

    use super::super::RehearseArgs;
    use super::*;
    use crate::reach::stand_in::{StandIn, Steps};
    use crate::test_stream::version_line;
    use crate::tests::STAND_IN_BUDGET;
    use crate::worker::WorkerEnd;

    /// The name the stand-in worker's run says it has.
    const RUN: &str = "20261206-023643-123-apply";

    /// Dev VMs with no VM. A boot is up once the test says so, and gives
    /// the one session the test made, a stand-in's. The run in it is the
    /// dev way's own, from the point where its VM is up.
    struct StandInVms {
        /// How many boots were started.
        boots: Arc<AtomicUsize>,

        /// Whether the VM is up: a boot waits until it is.
        up: watch::Receiver<bool>,

        /// Set once a boot is under way: its task runs, so it holds the
        /// lock a boot holds.
        under_way: watch::Sender<bool>,

        session: std::sync::Mutex<Option<StandIn>>,
    }

    impl DevVms for StandInVms {
        type Up = DevVm<StandIn>;

        fn boot(
            &self,
            _config: Config,
            _machine_id: String,
        ) -> impl Future<Output = Result<Self::Up, AppError>> + Send + 'static {
            self.boots.fetch_add(1, Ordering::Relaxed);
            let mut up = self.up.clone();
            let under_way = self.under_way.clone();
            let session = self.session.lock().unwrap().take();
            async move {
                under_way.send_replace(true);
                up.wait_for(|up| *up).await.expect("the test says when");
                Ok(DevVm {
                    session: session.expect("the test boots its VM once"),
                    user: "debian".to_owned(),
                    ready_check: None,
                    worker: b"worker",
                    keypair: SshKeypair::create()?,
                })
            }
        }

        async fn run(
            vm: Self::Up,
            config: Config,
            machine_id: String,
            secrets_dir: PathBuf,
            identity_path: Option<PathBuf>,
            mode: Mode,
            renderer: Renderer<'static, tokio::io::Sink>,
        ) -> Result<(), AppError> {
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
    }

    /// A test's server and what the test reads of it: the project's
    /// directory, the steps its one session takes, how many boots were
    /// started, what says the VM is up, and what keeps the worker in
    /// flight until it is dropped.
    struct Rehearsed {
        server: Server<StandInVms>,
        project: tempfile::TempDir,
        steps: Steps,
        boots: Arc<AtomicUsize>,
        up: watch::Sender<bool>,
        under_way: watch::Receiver<bool>,
        _in_flight: watch::Sender<()>,
    }

    /// A server over a project of one machine, `web`, which is reached
    /// over SSH, and over a stand-in for its dev VM, which is up where `up`
    /// says so. A call waits `wait` for the VM. The VM's worker says its
    /// run's name, and stays in flight.
    async fn server(up: bool, wait: Duration) -> Rehearsed {
        let project = tempfile::TempDir::new().expect("create the scratch project");
        let toml = r#"[machines.web]
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
remote = { host = "web-a.lan" }
plan = "./plans/web.lusid"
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
        let vms = StandInVms {
            boots: boots.clone(),
            up: is_up,
            under_way,
            session: std::sync::Mutex::new(Some(session)),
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
            one_boot: Arc::default(),
            rehearsals: Rehearsals::of(vms, wait),
        };
        Rehearsed {
            server,
            project,
            steps,
            boots,
            up,
            under_way: is_under_way,
            _in_flight: in_flight,
        }
    }

    /// Call the rehearsal tool of `server` for the machine `web` and the
    /// part of its plan that `select` names.
    async fn rehearse(server: &Server<StandInVms>, select: &[&str]) -> CallToolResult {
        let call = RehearseArgs {
            machine: "web".to_owned(),
            select: select.iter().map(|name| (*name).to_owned()).collect(),
        };
        let called = server.plan_rehearse(Parameters(call));
        let called = tokio::time::timeout(STAND_IN_BUDGET, called).await;
        called
            .expect("the tool returned")
            .expect("a tool answers with a result")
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

    #[test]
    fn the_tool_s_description_names_the_wait_a_call_makes_on_a_boot() {
        let tool = Server::<Qemu>::plan_rehearse_tool_attr();
        let description = tool.description.unwrap_or_default();
        let wait = format!("waits up to {} seconds", BOOT_WAIT.as_secs());

        assert!(description.contains(&wait), "{description:?}");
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
                "start sudo -n /var/lib/lusid/lusid-apply --root /var/lib/lusid/stage/runs/"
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

        // Once the boot is under way it holds the lock of the calls that
        // reach a dev VM, and a call that reaches none takes no lock.
        let under_way = rehearsed.under_way.wait_for(|under_way| *under_way);
        let under_way = tokio::time::timeout(STAND_IN_BUDGET, under_way).await;
        under_way.expect("the boot began").expect("the boot lives");
        let server = &rehearsed.server;
        assert!(server.one_boot.try_lock().is_err(), "the boot holds it");
        assert!(server.no_boot_beside(false).await.is_none());

        // The VM comes up, and a call that waits finds it so.
        rehearsed.up.send_replace(true);
        rehearsed.server.rehearsals.wait = STAND_IN_BUDGET;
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
}
