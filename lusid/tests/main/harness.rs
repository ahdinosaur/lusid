//! The harness of the tests that run the built `lusid` binary: a scratch
//! project, a run of the binary over it, and what a test reads back.
//!
//! A run applies to the machine the test runs on, as the user running the
//! test, with no sudo. Everything it writes stays inside the project's temp
//! dir, lusid's own cache, data and state directories included, and with
//! them the record its worker keeps of each run. So a plan under test
//! manages only paths under [`ScratchProject::target`].
//!
//! The `lusid` under test must embed the worker `just test` builds first,
//! from the code as it stands. Any other build fails every test here by
//! name, see [`ScratchProject::new`].
//!
//! Built on every system. A build for Windows leaves out some modules that
//! use this, and tests of others (`main.rs`), and with them the helpers
//! only they call, each under a mark of its own.

use std::{
    cell::RefCell,
    collections::BTreeMap,
    env::VarError,
    fmt, fs,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use rmcp::{
    ClientHandler, ClientServiceExt, ErrorData, RoleClient,
    model::{ClientConfig, ElicitRequestParams, ElicitResult, ProtocolVersion},
    service::{ClientLifecycleMode, RequestContext, RunningService},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    runtime,
    time::timeout,
};

use lusid_apply_stdio::{AppUpdate, RunEnding, Sequenced};
use lusid_ctx::Paths;
use lusid_system::{Arch, Hostname, Os, OsKind};

/// How long one run of `lusid` may take before the harness ends it and
/// fails the test. A run here takes under a second, so only a run that
/// hangs meets it, on a loaded machine too.
const RUN_BUDGET: Duration = Duration::from_secs(300);

/// How many of a record's last lines a wait that gave up says
/// ([`what_the_runs_did`]): the events a run wrote just before it stood
/// still, or its final event, which says why it failed.
const LINES_SAID: usize = 8;

/// How long a wait that gave up lets one thing it reads take: `ps`, as
/// it lists the machine's processes, and a stream of a `lusid` that has
/// ended ([`read_within`]). Each ends by itself, so only one that hangs
/// meets this, and the panic comes all the same.
const READ_BUDGET: Duration = Duration::from_secs(10);

/// How long [`Gate::held_beside`] waits at its gate between two looks at
/// its `lusid`. A run that is held ends the wait at once, whatever this
/// is: it bounds only how soon a `lusid` that ended is seen.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const BETWEEN_LOOKS: Duration = Duration::from_millis(50);

thread_local! {
    /// The scratch directory of each project this test's thread made, in
    /// the order they were made: what a wait that gives up reads to say
    /// what the runs it waited on did ([`what_the_runs_did`]). A test is
    /// a thread of its own, or under nextest a process, so one test reads
    /// nothing of another's.
    static PROJECTS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
}

/// The name of a scratch project's plan file, as `lusid` names it in an
/// error and in the tree's ids: its place in the project.
pub const PLAN_NAME: &str = "plan.lusid";

/// The id of a scratch project's machine in its `lusid.toml`: the machine
/// the test runs on, with no `remote`.
pub const MACHINE: &str = "scratch";

/// A lusid project in a temp dir, removed when dropped. Its `lusid.toml`
/// holds one machine, [`MACHINE`], the machine the test runs on, with no
/// `remote`, so a run of it runs here.
pub struct ScratchProject {
    dir: TempDir,
}

/// Windows removes no file a process runs from, and the project's
/// directory holds the worker `lusid` unpacked. A worker outlives the
/// test's last wait by an instant, and the reading worker of a `lusid`
/// that left its run lives until the run's end. So the directory is
/// removed again until it goes, and a test leaves nothing under the
/// user's own directory for temporary files. On Unix it is removed once,
/// as it is dropped.
// Rests on a running program's file, which Windows alone holds in place.
#[cfg(windows)]
impl Drop for ScratchProject {
    fn drop(&mut self) {
        let asked = std::time::Instant::now();
        while let Err(error) = fs::remove_dir_all(self.dir.path()) {
            // A test that failed is already unwinding, and may have left
            // a run held: it waits on none.
            if error.kind() == std::io::ErrorKind::NotFound || std::thread::panicking() {
                return;
            }
            assert!(
                asked.elapsed() < RUN_BUDGET,
                "the scratch project was not removed within {RUN_BUDGET:?}: {error}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl ScratchProject {
    /// A project with no plan file yet: write one with
    /// [`write_plan`](Self::write_plan) before a run.
    ///
    /// Panics unless this build of `lusid` embeds the worker `just test`
    /// builds (`embedded_apply_native` in `lusid/build.rs`). With no worker
    /// every run would stop before the plan is read, and a test that
    /// expects a failure would pass for the wrong reason. With one staged
    /// earlier in `embed/`, a test would pass over a worker older than the
    /// code.
    pub fn new() -> Self {
        if !cfg!(embedded_apply_native) {
            panic!(
                "this build of `lusid` does not embed a lusid-apply worker built for this run: \
                 run the suite with `just test`, which builds the worker first"
            );
        }

        Self::in_temp_dir(TempDir::new().expect("create the scratch project's temp dir"))
    }

    /// As [`new`](Self::new), in a temp dir a program can be run from: the
    /// system's, or cargo's own for these tests where the system's is
    /// mounted `noexec`. For a plan that writes a program and then runs it.
    ///
    /// Panics where a program runs from neither: a test that needs one
    /// would fail there for a reason that is not the code's.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub fn where_a_program_runs() -> Self {
        let project = Self::new();
        if runs_a_program(project.dir.path()) {
            return project;
        }
        let fallback = Path::new(env!("CARGO_TARGET_TMPDIR"));
        let dir = TempDir::new_in(fallback).expect("create the scratch project's temp dir");
        if runs_a_program(dir.path()) {
            return Self::in_temp_dir(dir);
        }
        panic!(
            "no scratch directory on this machine runs a program written into it: tried {} and \
             {}, and each is mounted `noexec` or cannot be written",
            std::env::temp_dir().display(),
            fallback.display(),
        );
    }

    fn in_temp_dir(dir: TempDir) -> Self {
        fs::create_dir(dir.path().join("project")).expect("create the project's directory");
        for (_, scratch) in directories_in(dir.path()) {
            fs::create_dir(scratch).expect("create a scratch directory");
        }
        let hostname = Hostname::get().expect("read this machine's hostname");
        // The worker of a run here holds the declared OS against this
        // machine's, so the entry declares this machine's.
        let config = format!(
            r#"[machines.{MACHINE}]
hostname = "{hostname}"
arch = "{arch}"
os = {os}
plan = "./plan.lusid"
set = "lusid-test"
"#,
            arch = Arch::get(),
            os = this_os_toml(),
        );
        PROJECTS.with_borrow_mut(|projects| projects.push(dir.path().to_owned()));
        let project = Self { dir };
        // A test may read the directory lusid's cache is made in before
        // any run: for a build for macOS it is in the home, and is made
        // here as `cache` above is for one for Linux.
        fs::create_dir_all(project.cache()).expect("create the directory lusid's cache is in");
        fs::write(project.config_file(), config).expect("write lusid.toml");
        project
    }

    /// As [`new`](Self::new), with `config` as the project's `lusid.toml`,
    /// whole: for a project whose machines are not the one the test runs
    /// on.
    pub fn with_config(config: &str) -> Self {
        let project = Self::new();
        fs::write(project.config_file(), config).expect("write lusid.toml");
        project
    }

    /// Write `plan` as the project's plan file, replacing any before it.
    pub fn write_plan(&self, plan: &str) {
        fs::write(self.plan_file(), plan).expect("write the plan file");
    }

    /// Write `plan` as the file `name` beside the project's plan file, for
    /// that plan to call as a nested plan.
    pub fn write_nested_plan(&self, name: &str, plan: &str) {
        fs::write(self.root().join(name), plan).expect("write the nested plan file");
    }

    /// Write `text` as the file `name` beside the project's plan file, for
    /// a plan to take as a `host-path` source.
    pub fn write_source(&self, name: &str, text: &str) {
        fs::write(self.root().join(name), text).expect("write the source file");
    }

    /// Write `text` as the file at `name` within the project, a path
    /// relative to its `lusid.toml`, with the directories above it.
    pub fn write_at(&self, name: &str, text: &str) {
        let file = self.root().join(name);
        fs::create_dir_all(file.parent().expect("a file is in a directory"))
            .expect("create the file's directory");
        fs::write(file, text).expect("write the file");
    }

    /// Have the project's machine take the plan file `plan`, as
    /// `lusid.toml` writes it, in place of [`PLAN_NAME`].
    pub fn plan_at(&self, plan: &str) {
        let config = fs::read_to_string(self.config_file()).expect("read lusid.toml");
        let line = format!("plan = \"./{PLAN_NAME}\"\n");
        assert!(
            config.contains(&line),
            "lusid.toml holds the plan: {config}"
        );
        // A JSON string is a TOML one too, with a Windows path's `\` escaped.
        let plan = Value::from(plan);
        fs::write(
            self.config_file(),
            config.replace(&line, &format!("plan = {plan}\n")),
        )
        .expect("write lusid.toml");
    }

    /// Add the machine `id` to `lusid.toml`, beside [`MACHINE`]: one of the
    /// test machine's architecture with the plan of [`MACHINE`], whose
    /// `hostname` is `hostname` and whose other keys are the lines of
    /// `keys`, as `remote = { host = "..." }`.
    pub fn add_machine(&self, id: &str, hostname: &str, keys: &str) {
        let config = fs::read_to_string(self.config_file()).expect("read lusid.toml");
        let entry = format!(
            r#"
[machines.{id}]
hostname = "{hostname}"
arch = "{arch}"
os = {os}
plan = "./{PLAN_NAME}"
set = "lusid-test"
{keys}
"#,
            arch = Arch::get(),
            os = this_os_toml(),
        );
        fs::write(self.config_file(), config + &entry).expect("write lusid.toml");
    }

    /// Give the project the secrets `secrets`, each a name and its
    /// plaintext, sealed to an identity made here, in the temp dir, and
    /// return that identity's file: what `--identity` takes, for a run to
    /// stage the secrets and read them.
    ///
    /// Each secret is sealed as an operator seals one, with `lusid secrets
    /// edit`, where `tee` stands in for the editor and writes what this
    /// hands it. The identity is an SSH key, so `ssh-keygen` must be on the
    /// path, and a machine with none fails the test by that name.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub fn seal_secrets(&self, secrets: &[(&str, &str)]) -> PathBuf {
        use std::io::Write;

        let identity = self.dir.path().join("identity");
        let mut keygen = std::process::Command::new("ssh-keygen");
        keygen
            .args(["-q", "-t", "ed25519", "-N", "", "-C", "lusid-test", "-f"])
            .arg(&identity)
            .stdin(Stdio::null());
        let made = within_budget("ssh-keygen to make the identity", move || {
            keygen
                .status()
                .expect("start ssh-keygen, which makes the identity a sealed secret is read with")
        });
        assert!(made.success(), "ssh-keygen made the identity");
        let public = fs::read_to_string(identity.with_extension("pub"))
            .expect("read the identity's public key");

        let dir = self.root().join("secrets");
        fs::create_dir(&dir).expect("create the secrets directory");
        let files: String = secrets
            .iter()
            .map(|(name, _)| format!("{name:?} = {{ recipients = [] }}\n"))
            .collect();
        let recipients = format!(
            "[operators]\ntester = \"{}\"\n\n[files]\n{files}",
            public.trim()
        );
        fs::write(dir.join("lusid-secrets.toml"), recipients).expect("write lusid-secrets.toml");

        let identity_flag = identity.display().to_string();
        for (name, plaintext) in secrets {
            let mut lusid = self.start(
                &["--identity", &identity_flag, "secrets", "edit", name],
                &[("EDITOR", "tee".to_owned())],
            );
            let mut stdin = lusid.stdin.take().expect("lusid's stdin is a pipe");
            stdin
                .write_all(plaintext.as_bytes())
                .expect("hand the editor the plaintext");
            drop(stdin);
            let sealed = wait_for(lusid);
            assert_eq!(
                sealed.code,
                Some(0),
                "the secret {name} is sealed: {sealed}"
            );
        }
        identity
    }

    /// Put the project's machine behind SSH: give its entry a `remote`,
    /// which says the box is strict where `strict` is set. No machine is
    /// at the address: a run of it is handed a [`StandInBox`].
    // Used by tests that rest on Linux alone.
    #[cfg(target_os = "linux")]
    pub fn behind_ssh(&self, strict: bool) {
        let config = fs::read_to_string(self.config_file()).expect("read lusid.toml");
        let strict = if strict { ", strict = true" } else { "" };
        let remote = format!("remote = {{ host = \"box.invalid\"{strict} }}\n");
        fs::write(self.config_file(), config + &remote).expect("write lusid.toml");
    }

    /// What stands here where a strict box's sshd stands: whatever a
    /// `lusid` over this project asks of the machine behind SSH, this
    /// machine starts the worker built for these tests in its place, as a
    /// forced command does, with the words a box's image would write.
    /// The worker keeps its sets and its sessions' files in the temp
    /// dir, and its records where a local worker here keeps them, so
    /// [`records`](Self::records) reads them.
    // Used by tests that rest on Linux alone.
    #[cfg(target_os = "linux")]
    pub fn strict_box(&self) -> StandInBox {
        use std::os::unix::fs::DirBuilderExt;

        let sessions = self.dir.path().join("run-lusid");
        // A worker that is not root finds the directory made, as its own
        // alone.
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&sessions)
            .expect("make the sessions' directory");
        let worker = format!(
            "exec {} --session --sets {}",
            shell_words::quote(&built_worker().to_string_lossy()),
            shell_words::quote(&self.sets_dir().to_string_lossy()),
        );
        self.box_that_runs(&worker)
            .with((lusid_apply::SESSIONS_VARIABLE, path_text(&sessions)))
    }

    /// As [`strict_box`](Self::strict_box), where the box's forced
    /// command is the shell script `script`.
    // Used by tests that rest on Linux alone.
    #[cfg(target_os = "linux")]
    pub fn box_that_runs(&self, script: &str) -> StandInBox {
        let starts = self.dir.path().join("box-starts");
        let forced = self.dir.path().join("forced-command.sh");
        let counted = format!(
            "echo start >> {}\n{script}\n",
            shell_words::quote(&starts.to_string_lossy())
        );
        fs::write(&forced, counted).expect("write the forced command");
        let line = format!("sh {}", shell_words::quote(&forced.to_string_lossy()));
        StandInBox {
            env: vec![("LUSID_FORCED_COMMAND", line)],
            starts,
            sessions: self.dir.path().join("run-lusid/sessions"),
        }
    }

    /// As [`lusid`](Self::lusid), with `env` added to the environment.
    // Used by tests that rest on Linux alone.
    #[cfg(target_os = "linux")]
    pub fn lusid_in(&self, env: &[(&str, String)], args: &[&str]) -> Run {
        let mut command = self.command(args);
        command.envs(env.iter().map(|(name, value)| (name, value)));
        self.run_to_its_end(command, args)
    }

    /// The project's directory: the one that holds `lusid.toml`.
    pub fn project_dir(&self) -> PathBuf {
        self.root()
    }

    /// The project's `lusid.toml`, as `lusid` names it in an error.
    pub fn config_file(&self) -> PathBuf {
        self.root().join("lusid.toml")
    }

    /// Where the project's plan file is. `lusid` names it [`PLAN_NAME`].
    pub fn plan_file(&self) -> PathBuf {
        self.root().join("plan.lusid")
    }

    /// The home a run of this project is started with, which is no
    /// person's: a test puts what it wants found there.
    pub fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// A path inside the temp dir for a plan to manage. Nothing is there
    /// until a run makes it.
    pub fn target(&self) -> PathBuf {
        self.dir.path().join("target")
    }

    /// Give `name` in the project, and all it holds where it is a
    /// directory, to another user than the one a run of
    /// [`lusid_as_root`](Self::lusid_as_root) is: what a project is that
    /// another user staged for a worker who is root. It is given back when
    /// what this returns is dropped, so that the temp dir can be removed.
    /// Panics, by name, where the machine gives the test no root, as
    /// `lusid_as_root` does.
    // Rests on a user namespace and on GNU's `chown --recursive`, which Linux
    // alone has.
    #[cfg(target_os = "linux")]
    #[must_use = "the path is given back as soon as this is dropped"]
    pub fn give_to_another_user(&self, name: &str) -> GivenAway {
        let path = self.root().join(name);
        change_owner_as_root(ANOTHER_USER, &path).expect("give the path to another user");
        GivenAway { path }
    }

    /// Write `text` as the file `name` in the temp dir, outside the project
    /// and outside what a plan manages, and return its path: where a test
    /// keeps what a run printed, to hand it to a later run.
    pub fn keep(&self, name: &str, text: &str) -> PathBuf {
        let path = self.dir.path().join(name);
        fs::write(&path, text).expect("write the kept file");
        path
    }

    /// The directory a run of `lusid` here makes lusid's cache in, where a
    /// local run stages lusid's own files: the one above that cache.
    pub fn cache(&self) -> PathBuf {
        let paths = self.paths();
        let cache = paths.cache_dir().parent();
        cache.expect("lusid's cache is in a directory").to_owned()
    }

    /// The records of the runs of a local worker here, oldest first: each
    /// run's name, and the text of its record. They are kept under the
    /// state directory a run is handed, which is inside the temp dir.
    pub fn records(&self) -> Vec<(String, String)> {
        records_in(&self.records_dir())
    }

    /// The directory a `lusid` here keeps the state of the builds of the
    /// entry `machine` in, under the state directory it is handed.
    // Used by tests that rest on Linux alone.
    #[cfg(target_os = "linux")]
    pub fn builds_of(&self, machine: &str) -> PathBuf {
        builds_in(self.dir.path()).join(machine)
    }

    /// The records of the builds of the entry `machine` into a root, as
    /// [`records`](Self::records) gives a local worker's.
    // Used by tests that rest on Linux alone.
    #[cfg(target_os = "linux")]
    pub fn build_records(&self, machine: &str) -> Vec<(String, String)> {
        records_in(&self.builds_of(machine).join(RUNS_OF_A_BUILD))
    }

    /// Write `text` as the record of the run `name`, where a worker here
    /// keeps its records: for a record no run of this machine would leave,
    /// as that of a run that was killed. A run has made the directory.
    pub fn write_record(&self, name: &str, text: &str) {
        fs::write(self.records_dir().join(format!("{name}.jsonl")), text)
            .expect("write the record");
    }

    /// Whether a worker has run here: the first makes the directory its
    /// record is kept in, and nothing else does.
    pub fn has_records_dir(&self) -> bool {
        self.records_dir().exists()
    }

    /// The directory a local run's worker here is handed for its sets,
    /// through `lusid`'s own door for a test (`LUSID_LOCAL_SETS`): inside
    /// the temp dir, so no run on the local way reads or writes the
    /// machine's own sets, `/var/lib/lusid/sets` on Linux and
    /// `/Library/Application Support/lusid/sets` on macOS. A run into a
    /// root is handed none, and keeps its set in the root.
    pub fn sets_dir(&self) -> PathBuf {
        self.dir.path().join("sets")
    }

    /// The directory a local run here keeps its set in: [`sets_dir`] on
    /// Linux and on a Mac, whose run is of both sides and keeps its set
    /// among the machine's. On Windows the harness starts the worker as a
    /// standard user ([`handed_rights`]), so the run keeps a set of the
    /// user's, under its state directory.
    ///
    /// [`sets_dir`]: Self::sets_dir
    pub fn sets_of_a_run(&self) -> PathBuf {
        match OsKind::BUILT_FOR {
            OsKind::Linux | OsKind::Macos => self.sets_dir(),
            OsKind::Windows => self.paths().state_dir().join("sets"),
        }
    }

    fn records_dir(&self) -> PathBuf {
        records_dir_in(self.dir.path())
    }

    /// The variables of the directories a `lusid` here is handed, each
    /// inside the temp dir ([`directories_in`]).
    fn directories(&self) -> Vec<(&'static str, PathBuf)> {
        directories_in(self.dir.path())
    }

    /// lusid's own directories, as a `lusid` here and its worker name them
    /// from [`directories`](Self::directories): by the rules of the system
    /// they and this test were built for.
    fn paths(&self) -> Paths {
        paths_in(self.dir.path())
    }

    /// Run the worker built for these tests over this project's plan as
    /// a run that only parses, by hand, with the directories a `lusid`
    /// here hands its worker, and return the run's name: a record a
    /// worker wrote, made with no `lusid`. Panics unless the run ends as
    /// succeeded.
    pub fn parse_by_hand(&self) -> String {
        // The first worker to run here makes the records' directory.
        let before = match self.has_records_dir() {
            true => self.records(),
            false => Vec::new(),
        };
        let system = json!({
            "hostname": Hostname::get().expect("read this machine's hostname"),
            "arch": Arch::get(),
            "os": this_os(),
        });
        let mut command = std::process::Command::new(built_worker());
        command
            .arg("--root")
            .arg(self.root())
            .arg("--plan")
            .arg(self.plan_file())
            .args(["--system", &system.to_string()])
            .args(["--set", "lusid-test", "--log", "warn", "--parse-only"])
            .arg("--sets")
            .arg(self.sets_dir())
            .env_clear()
            .envs(self.directories())
            .stdin(Stdio::null());
        for name in ["PATH", "USER"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let output = within_budget("the worker's parse to end", move || {
            command.output().expect("start the built worker")
        });
        assert!(
            output.status.success(),
            "the worker's parse: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let mut new = self.records();
        new.retain(|record| !before.contains(record));
        assert_eq!(new.len(), 1, "one parse leaves one record: {new:?}");
        new.remove(0).0
    }

    /// The file a worker here keeps the record of the run `run` in,
    /// whether or not it is there.
    pub fn record_path(&self, run: &str) -> PathBuf {
        self.records_dir().join(format!("{run}.jsonl"))
    }

    /// The directory a `lusid` here unpacks its worker into and stages
    /// lusid's own files in, under lusid's cache. A run of `lusid` that
    /// starts a worker makes it.
    pub fn workers_dir(&self) -> PathBuf {
        self.paths()
            .cache_dir()
            .join("lusid-apply")
            .join(env!("CARGO_PKG_VERSION"))
            .join(Arch::get().cfg_suffix())
    }

    /// Run the `lusid` binary over this project with `args`, to its end.
    ///
    /// The environment is this one's `PATH` and `USER` alone, plus the
    /// directories lusid and its worker write under, each inside the temp
    /// dir ([`directories`](Self::directories)), and the directory a local
    /// run's worker keeps its sets in ([`sets_dir`](Self::sets_dir)). So a
    /// local run's worker keeps its record and its set there too. Stdin
    /// is closed, so a run that asks for an answer stops. A run that has not
    /// ended within [`RUN_BUDGET`] is killed, and the test fails.
    ///
    /// For a plain `#[test]`: it blocks on a runtime of its own, which
    /// panics inside another runtime.
    pub fn lusid(&self, args: &[&str]) -> Run {
        self.lusid_without(&[], args)
    }

    /// As [`lusid`](Self::lusid), with `lusid` run as root, which a run
    /// that enters a root needs: as it is where the test is root, and
    /// else as root in a user namespace ([`AS_ROOT`]). Panics, by name,
    /// on a machine that gives the test neither: a test that enters a
    /// root fails there, and is never skipped.
    // Rests on a user namespace, which Linux alone has.
    #[cfg(target_os = "linux")]
    pub fn lusid_as_root(&self, args: &[&str]) -> Run {
        let wrapper = as_root();
        self.run_to_its_end(self.command_under(wrapper, args), args)
    }

    /// As [`lusid`](Self::lusid), with `lusid` run as a user that is not
    /// root, wherever the test runs: as it is where the test is no root,
    /// and else as another user in a user namespace.
    // Rests on a user namespace, which Linux alone has, where the test is root.
    #[cfg(target_os = "linux")]
    pub fn lusid_as_no_root(&self, args: &[&str]) -> Run {
        let wrapper: &[&str] = if this_user_id() == 0 {
            &["unshare", "--user", "--map-user=65534", "--"]
        } else {
            &[]
        };
        self.run_to_its_end(self.command_under(wrapper, args), args)
    }

    /// As [`lusid`](Self::lusid), with each variable in `unset` left out of
    /// the environment.
    pub fn lusid_without(&self, unset: &[&str], args: &[&str]) -> Run {
        let mut command = self.command(args);
        for name in unset {
            command.env_remove(name);
        }
        self.run_to_its_end(command, args)
    }

    /// As [`lusid`](Self::lusid), started in `dir` with `config` as its
    /// `--config`: for what must not change with how a person names the
    /// project.
    pub fn lusid_naming_the_project(&self, dir: &Path, config: &Path, args: &[&str]) -> Run {
        let mut command = self.command_naming(&[], config, args);
        command.current_dir(dir);
        self.run_to_its_end(command, args)
    }

    /// Run `command`, a `lusid` over this project with `args`, to its
    /// end, with its stdin closed.
    fn run_to_its_end(&self, mut command: Command, args: &[&str]) -> Run {
        command.stdin(Stdio::null());
        let output = block_on(async {
            // The run is killed as it is dropped, so it is held past the
            // panic's words, which list it where it stands still.
            let run = std::pin::pin!(command.output());
            match timeout(RUN_BUDGET, run).await {
                Ok(output) => output,
                Err(_) => panic!(
                    "`lusid` with {args:?} had not ended after {RUN_BUDGET:?}\n{}",
                    what_the_runs_did()
                ),
            }
        })
        .expect("start the lusid binary");
        Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    /// Start `lusid` with `args`, which end in `mcp`, connect an MCP client
    /// to its stdin and stdout, and hand the client to `drive`. Then close
    /// the client, which closes the server's stdin, and wait for the server
    /// to end. Returns what `drive` returned, and the run.
    ///
    /// [`Run::stdout`] is every byte the server wrote there, the bytes the
    /// client read: they are copied on their way to it.
    ///
    /// The client starts as the 2026-07-28 revision has it, with
    /// `server/discover` and no `initialize`. The environment and the
    /// budget are [`lusid`](Self::lusid)'s, and so is the runtime: for a
    /// plain `#[test]`.
    pub fn mcp<T>(&self, args: &[&str], drive: impl AsyncFnOnce(&McpClient) -> T) -> (T, Run) {
        self.mcp_without(&[], args, drive)
    }

    /// As [`mcp`](Self::mcp), with each variable in `unset` left out of the
    /// server's environment.
    pub fn mcp_without<T>(
        &self,
        unset: &[&str],
        args: &[&str],
        drive: impl AsyncFnOnce(&McpClient) -> T,
    ) -> (T, Run) {
        self.mcp_with(unset, &[], args, discover(), drive)
    }

    /// As [`mcp`](Self::mcp), with `env` added to the server's
    /// environment, which a worker the server starts on this machine
    /// inherits: for a run a test holds.
    pub fn mcp_in<T>(
        &self,
        env: &[(&str, String)],
        args: &[&str],
        drive: impl AsyncFnOnce(&McpClient) -> T,
    ) -> (T, Run) {
        self.mcp_with(&[], env, args, discover(), drive)
    }

    /// As [`mcp_without`](Self::mcp_without), with `env` added to the
    /// server's environment and a client that starts as `lifecycle` says.
    pub fn mcp_with<T>(
        &self,
        unset: &[&str],
        env: &[(&str, String)],
        args: &[&str],
        lifecycle: ClientLifecycleMode,
        drive: impl AsyncFnOnce(&McpClient) -> T,
    ) -> (T, Run) {
        self.mcp_as(Person::default(), unset, env, args, lifecycle, drive)
    }

    /// As [`mcp_in`](Self::mcp_in), with `person` at the client: for a
    /// tool that asks one.
    pub fn mcp_asking<T>(
        &self,
        person: &Person,
        env: &[(&str, String)],
        drive: impl AsyncFnOnce(&McpClient) -> T,
    ) -> (T, Run) {
        self.mcp_as(person.clone(), &[], env, &["mcp"], discover(), drive)
    }

    /// As [`mcp_with`](Self::mcp_with), with `person` at the client.
    pub fn mcp_as<T>(
        &self,
        person: Person,
        unset: &[&str],
        env: &[(&str, String)],
        args: &[&str],
        lifecycle: ClientLifecycleMode,
        drive: impl AsyncFnOnce(&McpClient) -> T,
    ) -> (T, Run) {
        let drive = async move |client: &McpClient, _: &ServerLog| drive(client).await;
        self.mcp_logged(person, unset, env, args, lifecycle, drive)
    }

    /// As [`mcp_as`](Self::mcp_as), with the server's log handed to
    /// `drive` as it is read: for a session that must not end before the
    /// server has logged a line.
    pub fn mcp_logged<T>(
        &self,
        person: Person,
        unset: &[&str],
        env: &[(&str, String)],
        args: &[&str],
        lifecycle: ClientLifecycleMode,
        drive: impl AsyncFnOnce(&McpClient, &ServerLog) -> T,
    ) -> (T, Run) {
        let mut command = self.command(args);
        for name in unset {
            command.env_remove(name);
        }
        command.envs(env.iter().map(|(name, value)| (name, value)));
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let session = async {
            let mut child = command.spawn().expect("start the lusid binary");
            let stdin = child.stdin.take().expect("the server's stdin is piped");
            let mut stdout = child.stdout.take().expect("the server's stdout is piped");
            let mut stderr = child.stderr.take().expect("the server's stderr is piped");
            let (mut to_client, from_server) = tokio::io::duplex(64 * 1024);
            let stdout = tokio::spawn(async move {
                let mut all = Vec::new();
                let mut chunk = [0; 8 * 1024];
                loop {
                    let read = stdout.read(&mut chunk).await.expect("read stdout");
                    if read == 0 {
                        return all;
                    }
                    all.extend_from_slice(&chunk[..read]);
                    // The client may have gone: what the server still
                    // writes is kept all the same.
                    let _ = to_client.write_all(&chunk[..read]).await;
                }
            });
            let (log, read) = tokio::sync::watch::channel(Vec::new());
            let stderr = tokio::spawn(async move {
                let mut chunk = [0; 8 * 1024];
                loop {
                    let read = stderr.read(&mut chunk).await.expect("read stderr");
                    if read == 0 {
                        return log.borrow().clone();
                    }
                    log.send_modify(|all| all.extend_from_slice(&chunk[..read]));
                }
            });

            let serving = person.serve_with_lifecycle((from_server, stdin), lifecycle);
            let driven = match serving.await {
                Ok(client) => {
                    let value = drive(&client, &ServerLog(read)).await;
                    client.cancel().await.expect("close the client");
                    Ok(value)
                }
                Err(error) => Err(error),
            };

            let status = child.wait().await.expect("wait for the server");
            let run = Run {
                code: status.code(),
                stdout: String::from_utf8_lossy(&stdout.await.expect("stdout's reader"))
                    .into_owned(),
                stderr: String::from_utf8_lossy(&stderr.await.expect("stderr's reader"))
                    .into_owned(),
            };
            match driven {
                Ok(value) => (value, run),
                Err(error) => panic!("no MCP client could start ({error}): {run}"),
            }
        };
        block_on(async {
            // As in `run_to_its_end`: the server is held past the panic's
            // words.
            let session = std::pin::pin!(session);
            match timeout(RUN_BUDGET, session).await {
                Ok(ended) => ended,
                Err(_) => panic!(
                    "the session with `lusid` {args:?} had not ended after {RUN_BUDGET:?}\n{}",
                    what_the_runs_did()
                ),
            }
        })
    }

    /// A gate in this project's temp dir, for a run a test holds.
    pub fn gate(&self) -> Gate {
        Gate::new(self.dir.path(), "gate")
    }

    /// A second gate there, for a plan's own command to wait at: a
    /// command that is [`Gate::wait_command`] waits until the test has
    /// it [`held`](Gate::held) and lets it go. So a test keeps a run in
    /// flight for as long as it needs, past the run's hold.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub fn command_gate(&self) -> Gate {
        Gate::new(self.dir.path(), "command-gate")
    }

    /// Start `lusid` with `args` and `env` added to its environment, and
    /// do not wait on it: its three streams are pipes the test holds. It
    /// leads a process group of its own, as a command a shell starts on a
    /// terminal does, so that a test can send that group what a terminal
    /// would. The environment is [`lusid`](Self::lusid)'s otherwise.
    ///
    /// On Windows it stays in the test's own group and on the test's own
    /// console: a test that sends it a Ctrl-C starts it by
    /// [`start_on_a_console_of_its_own`](Self::start_on_a_console_of_its_own).
    pub fn start(&self, args: &[&str], env: &[(&str, String)]) -> std::process::Child {
        let mut command = self.piped(args, env);
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command.spawn().expect("start the lusid binary")
    }

    /// As [`start`](Self::start), with `stream` of the two `lusid` writes
    /// on a pipe that nobody reads, from before its first byte: a reader
    /// that has gone. The test holds the other two.
    pub fn start_with_no_reader_of(
        &self,
        stream: Unread,
        args: &[&str],
        env: &[(&str, String)],
    ) -> std::process::Child {
        let mut command = self.piped(args, env);
        let (reader, writer) = std::io::pipe().expect("make a pipe");
        drop(reader);
        match stream {
            Unread::Stdout => command.stdout(writer),
            Unread::Stderr => command.stderr(writer),
        };
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(&mut command, 0);
        command.spawn().expect("start the lusid binary")
    }

    /// As [`start`](Self::start), with `lusid` on a console of its own,
    /// which has no window: a Ctrl-C a test sends there reaches `lusid`
    /// and what it started, and nothing of the suite's.
    // Rests on a console, which Windows alone has.
    #[cfg(windows)]
    pub fn start_on_a_console_of_its_own(
        &self,
        args: &[&str],
        env: &[(&str, String)],
    ) -> std::process::Child {
        use std::os::windows::process::CommandExt;

        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;

        let mut command = self.piped(args, env);
        command.creation_flags(CREATE_NO_WINDOW);
        command.spawn().expect("start the lusid binary")
    }

    /// The `lusid` binary over this project with `args` and `env` added
    /// to its environment, its three streams pipes, not yet started.
    fn piped(&self, args: &[&str], env: &[(&str, String)]) -> std::process::Command {
        let mut command = self.command(args).into_std();
        command
            .envs(env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    /// As [`start`](Self::start), with `lusid` run as root, as
    /// [`lusid_as_root`](Self::lusid_as_root) runs it.
    // Rests on a user namespace, which Linux alone has.
    #[cfg(target_os = "linux")]
    pub fn start_as_root(&self, args: &[&str]) -> std::process::Child {
        self.start_under(as_root(), args)
    }

    /// As [`start_as_root`](Self::start_as_root), with `lusid` in a mount
    /// space of its own, where a file system in memory is mounted on
    /// `place`, an empty directory of the test's machine: a mount of the
    /// machine `lusid` runs on, which the test takes out of every space by
    /// removing `place` (`mount_namespaces(7)`).
    // Rests on a user namespace, a mount namespace and util-linux's `mount`,
    // which Linux alone has.
    #[cfg(target_os = "linux")]
    pub fn start_as_root_with_a_mount_on(
        &self,
        place: &Path,
        args: &[&str],
    ) -> std::process::Child {
        let place = place.to_str().expect("a scratch path is UTF-8");
        let mounts = [r#"mount -t tmpfs tmpfs "$0" && exec "$@""#, place];
        let wrapper = [
            as_root(),
            &["unshare", "--mount", "--", "sh", "-c"],
            &mounts,
        ]
        .concat();
        self.start_under(&wrapper, args)
    }

    /// Start `lusid` with `args` under `wrapper`, as
    /// [`start`](Self::start) does.
    // Used by tests that rest on Linux alone.
    #[cfg(target_os = "linux")]
    fn start_under(&self, wrapper: &[&str], args: &[&str]) -> std::process::Child {
        use std::os::unix::process::CommandExt;

        let mut command = self.command_under(wrapper, args).into_std();
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        command.spawn().expect("start the lusid binary")
    }

    /// Attach to the run `run` of a local worker here as a front end that
    /// answers, in place of the terminal UI, which no test has a terminal
    /// for: start what such a front end's `lusid` starts, the worker
    /// `lusid` put on this machine, in its reading mode, following the run
    /// from its start with `--answers`. Its three streams are pipes the
    /// test holds: it writes an answer on the stdin, as the terminal UI
    /// does, and leaves by closing it.
    ///
    /// A run of `lusid` here has put the worker in the cache by then.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub fn attach_answering(&self, run: &str) -> std::process::Child {
        let mut command = std::process::Command::new(self.cached_worker());
        command
            .args(["--log", "info", "--show-run", run, "--follow", "--answers"])
            .env_clear()
            .env("HOME", self.dir.path().join("home"))
            .env("XDG_STATE_HOME", self.dir.path().join("state"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command.spawn().expect("start the cached worker")
    }

    /// The worker a local run here started: the one file named
    /// `lusid-apply` under lusid's cache.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn cached_worker(&self) -> PathBuf {
        fn find(dir: &Path, found: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).expect("read lusid's cache") {
                let path = entry.expect("read an entry of lusid's cache").path();
                if path.is_dir() {
                    find(&path, found);
                } else if path.file_name().is_some_and(|name| name == "lusid-apply") {
                    found.push(path);
                }
            }
        }
        let mut found = Vec::new();
        find(&self.cache(), &mut found);
        assert_eq!(found.len(), 1, "one worker in lusid's cache: {found:?}");
        found.remove(0)
    }

    /// The file a worker here keeps the record of the run `run` in.
    pub fn record_file(&self, run: &str) -> PathBuf {
        self.records_dir().join(format!("{run}.jsonl"))
    }

    /// The file of the one record a worker here has kept.
    pub fn only_record_file(&self) -> PathBuf {
        let kept = self.records();
        assert_eq!(kept.len(), 1, "one record: {kept:?}");
        self.records_dir().join(format!("{}.jsonl", kept[0].0))
    }

    /// The `lusid` binary over this project with `args`, not yet started.
    fn command(&self, args: &[&str]) -> Command {
        self.command_under(&[], args)
    }

    /// As [`command`](Self::command), with the binary started by the
    /// words of `wrapper`, a program and its arguments, where it holds
    /// any.
    fn command_under(&self, wrapper: &[&str], args: &[&str]) -> Command {
        self.command_naming(wrapper, &self.root(), args)
    }

    /// As [`command_under`](Self::command_under), with `config` as its
    /// `--config`.
    fn command_naming(&self, wrapper: &[&str], config: &Path, args: &[&str]) -> Command {
        let lusid = std::env::var_os("CARGO_BIN_EXE_lusid")
            .expect("CARGO_BIN_EXE_lusid is set: cargo and nextest name the binary to a test");
        let mut command = match wrapper.split_first() {
            Some((program, words)) => {
                let mut command = Command::new(program);
                command.args(words).arg(&lusid);
                command
            }
            None => Command::new(lusid),
        };
        command
            .arg("--config")
            .arg(config)
            .args(args)
            .env_clear()
            .envs(self.directories())
            .env("LUSID_LOCAL_SETS", self.sets_dir())
            .kill_on_drop(true);
        if let Some(rights) = handed_rights() {
            command.env("LUSID_LOCAL_RIGHTS", rights);
        }
        for name in ["PATH", "USER"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        command
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("project")
    }
}

/// lusid's own directories, as a `lusid` in the scratch directory `dir`
/// and its worker name them from [`directories_in`].
fn paths_in(dir: &Path) -> Paths {
    let directories = directories_in(dir);
    let var = |name: &str| {
        let found = directories.iter().find(|(named, _)| *named == name);
        found
            .map(|(_, dir)| path_text(dir))
            .ok_or(VarError::NotPresent)
    };
    let paths = match OsKind::BUILT_FOR {
        OsKind::Macos => Paths::macos(var, uid()),
        OsKind::Linux => Paths::linux(var, uid()),
        OsKind::Windows => Paths::windows(var),
    };
    paths.expect("name lusid's directories")
}

/// The directory a local worker of a `lusid` in the scratch directory
/// `dir` keeps the records of its runs in.
fn records_dir_in(dir: &Path) -> PathBuf {
    paths_in(dir).state_dir().join("runs")
}

/// The directory a `lusid` in the scratch directory `dir` keeps the state
/// of its builds into a root in, one directory for each entry.
fn builds_in(dir: &Path) -> PathBuf {
    paths_in(dir).state_dir().join("builds")
}

/// Where the records of an entry's builds into a root are kept, in that
/// entry's directory of [`builds_in`].
const RUNS_OF_A_BUILD: &str = "lusid/runs";

/// The variables of the directories a `lusid` in the scratch directory
/// `dir` is handed, each a directory inside `dir`, which a `lusid` and a
/// worker built for this system read their own directories from: the
/// home and the four XDG ones on Linux, of which a Mac reads the home
/// alone, and `LOCALAPPDATA` on Windows. A build for Windows is handed
/// the home too, which `lusid` looks for an identity under. So no test
/// writes under the directories of the user who runs the suite.
pub(crate) fn directories_in(dir: &Path) -> Vec<(&'static str, PathBuf)> {
    match OsKind::BUILT_FOR {
        OsKind::Linux | OsKind::Macos => vec![
            ("HOME", dir.join("home")),
            ("XDG_CACHE_HOME", dir.join("cache")),
            ("XDG_DATA_HOME", dir.join("data")),
            ("XDG_RUNTIME_DIR", dir.join("runtime")),
            ("XDG_STATE_HOME", dir.join("state")),
        ],
        OsKind::Windows => vec![
            ("HOME", dir.join("home")),
            ("LOCALAPPDATA", dir.join("local-app-data")),
        ],
    }
}

/// The rights a local run's worker here is handed, through `lusid`'s own
/// door for a test (`LUSID_LOCAL_RIGHTS`): a standard user's on Windows,
/// where a worker reads its rights for the side it applies, so the suite
/// reads the same in a standard user's session and in an administrator's.
/// None on Linux and on a Mac, whose worker is refused the word.
fn handed_rights() -> Option<&'static str> {
    match OsKind::BUILT_FOR {
        OsKind::Linux | OsKind::Macos => None,
        OsKind::Windows => Some("standard"),
    }
}

/// One of the two streams `lusid` writes on.
#[derive(Debug, Clone, Copy)]
pub enum Unread {
    Stdout,
    Stderr,
}

/// The uid of this process, which Linux's and a Mac's directories are
/// read with.
#[cfg(unix)]
fn uid() -> u32 {
    nix::unistd::getuid().as_raw()
}

/// Windows's case: never asked, since Windows's directories are read
/// with no uid.
#[cfg(windows)]
fn uid() -> u32 {
    unreachable!("Windows's directories are read with no uid")
}

/// The worker built for these tests, which `just test` builds first and
/// the `lusid` under test embeds: the file beside that `lusid`.
pub fn built_worker() -> PathBuf {
    let lusid = std::env::var_os("CARGO_BIN_EXE_lusid")
        .expect("CARGO_BIN_EXE_lusid is set: cargo and nextest name the binary to a test");
    let name = format!("lusid-apply{}", std::env::consts::EXE_SUFFIX);
    let worker = Path::new(&lusid).with_file_name(name);
    assert!(
        worker.is_file(),
        "the worker `just test` builds is at {}",
        worker.display()
    );
    worker
}

fn path_text(path: &Path) -> String {
    path.to_str().expect("a scratch path is UTF-8").to_owned()
}

/// A stand-in for a box behind SSH ([`ScratchProject::strict_box`]): the
/// environment that has a `lusid` start the box's forced command on this
/// machine, and what the box kept.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub struct StandInBox {
    env: Vec<(&'static str, String)>,
    starts: PathBuf,
    sessions: PathBuf,
}

// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
impl StandInBox {
    fn with(mut self, variable: (&'static str, String)) -> Self {
        self.env.push(variable);
        self
    }

    /// The environment a `lusid` reaches this box with.
    pub fn env(&self) -> Vec<(&'static str, String)> {
        self.env.clone()
    }

    /// How many times the box's forced command was started.
    pub fn starts(&self) -> usize {
        let starts = fs::read_to_string(&self.starts).unwrap_or_default();
        starts.lines().count()
    }

    /// The directories of the sessions the box holds files for now.
    pub fn sessions(&self) -> Vec<PathBuf> {
        let Ok(entries) = fs::read_dir(&self.sessions) else {
            return Vec::new();
        };
        entries
            .map(|entry| entry.expect("read a session's entry").path())
            .filter(|path| path.is_dir())
            .collect()
    }
}

/// The records kept in the records' directory `dir`, oldest first: each
/// run's name, and the text of its record.
fn records_in(dir: &Path) -> Vec<(String, String)> {
    let mut records: Vec<(String, String)> = fs::read_dir(dir)
        .expect("read the records' directory")
        .map(|entry| {
            entry
                .expect("read an entry of the records' directory")
                .path()
        })
        // The lock a run begins under is no record, and neither is
        // the road an apply in flight is answered on.
        .filter(|path| path.file_name().is_none_or(|name| name != "begin.lock"))
        .filter(|path| path.extension().is_none_or(|ends| ends != "answers"))
        .map(|path| {
            let name = path.file_name().expect("a record's file has a name");
            let name = name.to_string_lossy();
            let name = name
                .strip_suffix(".jsonl")
                .expect("a record is a .jsonl file");
            let text = fs::read_to_string(&path).expect("read a record");
            (name.to_owned(), text)
        })
        .collect();
    records.sort();
    records
}

/// What starts a program as root in a user namespace of its own, with
/// the user's range of other ids mapped in (`unshare(1)`, util-linux): the
/// privilege a test that enters a root has, on a machine where it is no
/// root.
// Rests on util-linux's `unshare`, which Linux alone has.
#[cfg(target_os = "linux")]
const AS_ROOT: [&str; 5] = ["unshare", "--user", "--map-root-user", "--map-auto", "--"];

/// The words that start a program as root: none where the test is root,
/// and else [`AS_ROOT`]. Panics, by name, on a machine that gives the
/// test neither ([`assert_root_in_a_user_namespace`]).
// Rests on a user namespace, which Linux alone has.
#[cfg(target_os = "linux")]
fn as_root() -> &'static [&'static str] {
    if this_user_id() == 0 {
        return &[];
    }
    assert_root_in_a_user_namespace();
    &AS_ROOT
}

/// A user other than root, as a program started by [`as_root`] names it:
/// in a user namespace the first of the user's range of other ids, and
/// where the test is root the machine's own user 1.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const ANOTHER_USER: &str = "1:1";

/// Give `path`, and all it holds, to `owner`, as root.
// Rests on GNU's `chown --recursive`, and on a user namespace, which Linux
// alone has.
#[cfg(target_os = "linux")]
fn change_owner_as_root(owner: &str, path: &Path) -> Result<(), String> {
    let words = [as_root(), &["chown", "--recursive", owner]].concat();
    let mut chown = std::process::Command::new(words[0]);
    chown.args(&words[1..]).arg(path).stdin(Stdio::null());
    let output = within_budget("chown as root", move || chown.output())
        .map_err(|error| error.to_string())?;
    if output.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&output.stderr).trim().to_owned())
    }
}

/// A path of a scratch project that another user owns
/// ([`ScratchProject::give_to_another_user`]), given back to the user a
/// program started as root is when this is dropped.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub struct GivenAway {
    path: PathBuf,
}

// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
impl Drop for GivenAway {
    fn drop(&mut self) {
        let given_back = change_owner_as_root("0:0", &self.path);
        // A test that failed is already unwinding, and a second panic
        // would lose its message.
        if !std::thread::panicking() {
            given_back.expect("give the path back");
        }
    }
}

/// The ids of the user and the group the test runs as.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub fn this_user_and_group() -> (u32, u32) {
    let user = nix::unistd::geteuid().as_raw();
    let group = nix::unistd::getegid().as_raw();
    (user, group)
}

/// The id of the user the test runs as.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
fn this_user_id() -> u32 {
    this_user_and_group().0
}

/// Panics, by name, unless this machine gives the test root in a user
/// namespace: what a test that enters a root runs `lusid` as.
// Rests on a user namespace, which Linux alone has.
#[cfg(target_os = "linux")]
fn assert_root_in_a_user_namespace() {
    static GIVEN: OnceLock<Result<(), String>> = OnceLock::new();
    let given = GIVEN.get_or_init(|| {
        let mut probe = std::process::Command::new(AS_ROOT[0]);
        probe.args(&AS_ROOT[1..]).arg("true").stdin(Stdio::null());
        let probed = within_budget("the probe of a user namespace", move || probe.output());
        match probed {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
            Err(error) => Err(error.to_string()),
        }
    });
    if let Err(why) = given {
        panic!(
            "this machine gives the test no root in a user namespace, which a test that enters \
             a root needs: `{}` failed ({why}). Run the suite as root, or give the user a range \
             in /etc/subuid and /etc/subgid on a kernel that lets a user make a user namespace",
            [&AS_ROOT[..], &["true"]].concat().join(" ")
        );
    }
}

/// What a [`ScratchRoot`] holds, by its place.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub type Listing = std::collections::BTreeMap<String, String>;

/// A root in a temp dir for a run to enter: a root file system no machine
/// is booted from, made with no network, of this machine's own files.
///
/// It holds a copy of each program of [`ScratchRoot::PROGRAMS`] in
/// `/usr/bin`, with `/bin` a link to it, and each library `ldd` says one
/// of them or the worker is linked against, the C library among them, at
/// the library's own path. It holds this machine's `/etc/os-release`, so that
/// it is of the OS the scratch project's entries declare, a user database
/// with root alone, whose home is [`ScratchRoot::HOME`], the empty
/// directories a run mounts over, and an `/etc/resolv.conf` that is a
/// link into `/run`, as in Debian's image. No package manager and no
/// `systemctl` is in it.
// Rests on `/etc/os-release` and `ldd`, which Linux alone has.
#[cfg(target_os = "linux")]
pub struct ScratchRoot {
    dir: TempDir,
}

// Rests on `/etc/os-release` and `ldd`, which Linux alone has.
#[cfg(target_os = "linux")]
impl ScratchRoot {
    /// Root's home in the root's user database, which is no home on the
    /// test's machine.
    pub const HOME: &str = "/var/lib/home-of-root";

    /// The root's own `/etc/resolv.conf`: a link into `/run`.
    pub const RESOLVER_LINK: &str = "../run/systemd/resolve/stub-resolv.conf";

    /// The programs the root holds: a shell, and what a plan's probes and
    /// its own commands start in the tests.
    const PROGRAMS: [&str; 19] = [
        "sh", "cat", "chmod", "chown", "env", "false", "find", "id", "install", "ln", "ls",
        "mkdir", "mount", "mv", "readlink", "sleep", "stat", "touch", "true",
    ];

    pub fn new() -> Self {
        // A program is run from the root, so it is made where one runs.
        // Its name holds a space, which /proc/self/mountinfo spells as an
        // escape, so the holder has to escape it too when it compares mounts.
        let mut dir = TempDir::with_prefix("a root ").expect("create the scratch root's temp dir");
        if !runs_a_program(dir.path()) {
            let fallback = Path::new(env!("CARGO_TARGET_TMPDIR"));
            dir = TempDir::with_prefix_in("a root ", fallback)
                .expect("create the scratch root's temp dir");
            assert!(
                runs_a_program(dir.path()),
                "no scratch directory on this machine runs a program written into it"
            );
        }
        let root = Self { dir };
        for place in [
            "dev", "etc", "proc", "run", "sys", "tmp", "usr/bin", "usr/sbin", "var/lib",
        ] {
            fs::create_dir_all(root.at(place)).expect("create a directory of the root");
        }
        std::os::unix::fs::symlink("usr/bin", root.at("bin")).expect("link /bin");
        std::os::unix::fs::symlink(Self::RESOLVER_LINK, root.at("etc/resolv.conf"))
            .expect("link the resolver file");
        fs::copy("/etc/os-release", root.at("etc/os-release")).expect("copy os-release");
        let users = format!("root:x:0:0:root:{}:/bin/sh\n", Self::HOME);
        fs::write(root.at("etc/passwd"), users).expect("write the user database");
        fs::write(root.at("etc/group"), "root:x:0:\n").expect("write the group database");
        for program in Self::PROGRAMS {
            root.copy_program(program);
        }
        // The worker `lusid` brings is linked against this machine's
        // libraries, as the one built beside the `lusid` under test is.
        let worker = Path::new(env!("CARGO_BIN_EXE_lusid")).with_file_name("lusid-apply");
        root.copy_libraries_of(&worker);
        root
    }

    /// Copy the program `name` of this machine's `PATH` into the root's
    /// `/usr/bin`, and each library it is linked against to its own path.
    fn copy_program(&self, name: &str) {
        let path = std::env::var_os("PATH").expect("the test has a PATH");
        let program = std::env::split_paths(&path)
            .map(|dir| dir.join(name))
            .find(|program| program.is_file())
            .unwrap_or_else(|| panic!("the program {name} is on this machine's PATH"));
        fs::copy(&program, self.at("usr/bin").join(name)).expect("copy a program into the root");
        self.copy_libraries_of(&program);
    }

    /// Copy each library `program` is linked against into the root, to
    /// the library's own path.
    fn copy_libraries_of(&self, program: &Path) {
        let mut ldd = std::process::Command::new("ldd");
        ldd.arg(program).stdin(Stdio::null());
        let linked = within_budget("ldd to say what a program is linked against", move || {
            ldd.output().expect("start ldd")
        });
        assert!(
            linked.status.success(),
            "ldd read {}: for the worker, run the suite with `just test`, which builds it",
            program.display()
        );
        // Each library is named by its path, after `=>` or alone on its
        // line, and the kernel's own has no path.
        for library in String::from_utf8_lossy(&linked.stdout)
            .split_whitespace()
            .filter(|word| word.starts_with('/'))
        {
            let place = self.at(library);
            if !place.exists() {
                fs::create_dir_all(place.parent().expect("a library is in a directory"))
                    .expect("create a library's directory");
                fs::copy(library, place).expect("copy a library into the root");
            }
        }
    }

    /// The root's directory on the test's machine: what `--root` takes.
    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    /// The root's directory as an argument.
    pub fn arg(&self) -> String {
        self.path().display().to_string()
    }

    /// Make a FIFO at `place` inside the root, for an operation there and
    /// the test to meet at, and return its path on the test's machine.
    pub fn fifo(&self, place: &str) -> PathBuf {
        let path = self.at(place);
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("start mkfifo");
        assert!(made.success(), "mkfifo made {}", path.display());
        path
    }

    /// The file of the test's machine that `place` names inside the root,
    /// a path with or without its leading `/`.
    pub fn at(&self, place: &str) -> PathBuf {
        self.path().join(place.trim_start_matches('/'))
    }

    /// What differs in the root since `before`, a [`listing`](Self::listing)
    /// of it: a line for each place that was added, is gone or holds
    /// another thing. Empty where the root is as it was.
    pub fn changed_since(&self, before: &Listing) -> Vec<String> {
        let after = self.listing();
        let mut changed = Vec::new();
        for (place, was) in before {
            match after.get(place) {
                None => changed.push(format!("gone: {place}")),
                Some(is) if is != was => changed.push(format!("changed: {place}")),
                Some(_) => {}
            }
        }
        for place in after.keys().filter(|place| !before.contains_key(*place)) {
            changed.push(format!("added: {place}"));
        }
        changed.sort();
        changed
    }

    /// Everything the root holds, by its place: each directory, each
    /// link with where it leads, and each file with its mode and a hash
    /// of its bytes. Two listings are equal where the root is as it was.
    pub fn listing(&self) -> Listing {
        use std::os::unix::fs::PermissionsExt;

        fn walk(root: &Path, dir: &Path, found: &mut Listing) {
            for entry in fs::read_dir(dir).expect("read a directory of the root") {
                let path = entry.expect("read an entry of the root").path();
                let place = path.strip_prefix(root).expect("an entry is in the root");
                let place = format!("/{}", place.display());
                let kind = fs::symlink_metadata(&path).expect("read an entry's kind");
                if kind.is_symlink() {
                    let leads = fs::read_link(&path).expect("read a link");
                    found.insert(place, format!("link to {}", leads.display()));
                } else if kind.is_dir() {
                    found.insert(place, "directory".to_owned());
                    walk(root, &path, found);
                } else if !kind.is_file() {
                    // Never read: a FIFO waits for its other end.
                    found.insert(place, "neither a file, a directory nor a link".to_owned());
                } else {
                    use std::hash::{Hash, Hasher};

                    let bytes = fs::read(&path).expect("read a file of the root");
                    let mode = kind.permissions().mode() & 0o7777;
                    // A hash stands for the bytes: a library is megabytes.
                    let mut hasher = std::hash::DefaultHasher::new();
                    bytes.hash(&mut hasher);
                    let hash = hasher.finish();
                    let what = format!("file, mode {mode:o}, {} byte(s), {hash:x}", bytes.len());
                    found.insert(place, what);
                }
            }
        }
        let mut found = Listing::new();
        walk(self.path(), self.path(), &mut found);
        found
    }
}

/// A gate a held run waits at: a FIFO in a scratch directory. A `lusid`
/// started with [`Gate::hold_at`] in its environment hands it on to the
/// worker it starts on this machine, which stops once it has written its
/// first event of that name, and writes no line after it, until the test
/// lets it go. `lusid-apply/README.md`, "The hold", has the whole of it.
#[cfg(unix)]
pub struct Gate {
    path: PathBuf,
}

/// A run that is held at its gate, or a plan's command that waits at one.
/// Dropping it lets that go.
#[cfg(unix)]
pub struct Held {
    /// The gate's end the test holds, until it lets go.
    gate: Option<fs::File>,
}

/// What a test writes into a gate to let go whoever waits there: one
/// line. A held run reads one byte of it, and a plan's command reads the
/// line ([`Gate::wait_command`]). The gate's end alone is not sure to let
/// anyone go: `lusid-apply/README.md`, "The hold", says why.
#[cfg(unix)]
const LET_GO: &[u8] = b"\n";

#[cfg(unix)]
impl Held {
    fn at(gate: fs::File) -> Self {
        Self { gate: Some(gate) }
    }

    /// Let go and keep the gate's end open, for the test that what waits
    /// at a gate waits for no end of it: it is let go by the line alone,
    /// for as long as what this returns is kept.
    pub fn let_go_and_keep_the_gate_open(mut self) -> fs::File {
        use std::io::Write;

        let mut gate = self.gate.take().expect("a held gate is open");
        gate.write_all(LET_GO).expect("write into the gate");
        gate
    }
}

#[cfg(unix)]
impl Drop for Held {
    fn drop(&mut self) {
        use std::io::Write;

        if let Some(mut gate) = self.gate.take() {
            // What waited there may have gone, and the write then fails:
            // there is nobody to let go.
            let _ = gate.write_all(LET_GO);
        }
    }
}

#[cfg(unix)]
impl Gate {
    fn new(dir: &Path, name: &str) -> Self {
        let path = dir.join(name);
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("start mkfifo");
        assert!(made.success(), "mkfifo made the gate at {path:?}");
        Self { path }
    }

    /// A shell command that waits at this gate until the test has it
    /// [`held`](Self::held) and lets it go, for a plan's command: it
    /// reads the one line a test writes to let go. It fails where the
    /// gate has gone, and at a gate's end with no line.
    pub fn wait_command(&self) -> String {
        format!("read -r let_go < {}", self.path.display())
    }

    /// The environment variable that asks a worker for a hold, and its
    /// value for a hold at the first event named `event`.
    pub fn hold_at(&self, event: &str) -> (&'static str, String) {
        (
            lusid_apply::Hold::VARIABLE,
            format!("{event}={}", self.path.display()),
        )
    }

    /// Wait until a run is held at this gate, with no wait on a clock: the
    /// open returns once the run has opened the gate's other end. A run
    /// that never gets there within [`RUN_BUDGET`] fails the test.
    pub fn held(&self) -> Held {
        let path = self.path.clone();
        let gate = within_budget("a run to be held at its gate", move || {
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("open the gate")
        });
        Held::at(gate)
    }

    /// As [`held`](Self::held), for a test that drives something else on
    /// its runtime meanwhile, as an MCP client's call: the wait is off the
    /// runtime's thread.
    pub async fn held_meanwhile(&self) -> Held {
        let path = self.path.clone();
        let gate = within_budget_meanwhile("a run to be held at its gate", move || {
            fs::OpenOptions::new()
                .write(true)
                .open(path)
                .expect("open the gate")
        })
        .await;
        Held::at(gate)
    }

    /// As [`held`](Self::held), for a run whose `lusid` is there until the
    /// run is held, and whose streams the test has not read: a `lusid`
    /// that ends first fails the test at once, with no wait for
    /// [`RUN_BUDGET`], and a wait that gives up ends it. Either panic
    /// holds what `lusid` wrote ([`wrote`]) after what the test's runs
    /// did ([`what_the_runs_did`]), so a `lusid` that failed before its
    /// run began says why.
    ///
    /// The wait looks at `lusid` every [`BETWEEN_LOOKS`], and a run that
    /// is held ends it at once.
    //
    // Note(cc): one test of a run waits so. The trigger to move another
    // held test to it: a red of that test whose words hold no record and
    // no `lusid`.
    pub fn held_beside(&self, lusid: &mut std::process::Child) -> Held {
        self.held_beside_within(RUN_BUDGET, lusid)
    }

    /// As [`held_beside`](Self::held_beside), with `budget` in place of
    /// [`RUN_BUDGET`]: for the test of a wait that gives up.
    pub fn held_beside_within(&self, budget: Duration, lusid: &mut std::process::Child) -> Held {
        let path = self.path.clone();
        let (done, waited) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(fs::OpenOptions::new().write(true).open(path));
        });
        let asked = std::time::Instant::now();
        loop {
            if let Ok(gate) = waited.recv_timeout(BETWEEN_LOOKS) {
                let gate = gate.expect("open the gate");
                return Held::at(gate);
            }
            if let Some(status) = lusid.try_wait().expect("look at lusid") {
                panic!(
                    "`lusid` ended before its run was held at its gate: {status}\n{}{}",
                    what_the_runs_did(),
                    wrote(lusid)
                );
            }
            if asked.elapsed() >= budget {
                // The processes are listed first, with `lusid` among
                // them. Its streams end once it has.
                let did = what_the_runs_did();
                let _ = lusid.kill();
                let _ = lusid.wait();
                panic!(
                    "waited for a run to be held at its gate for {budget:?}\n{did}{}",
                    wrote(lusid)
                );
            }
        }
    }
}

/// What `lusid`, which has ended, wrote on each of its two streams that
/// the test still holds, for the panic of a wait at a gate
/// ([`Gate::held_beside`]). Each is read to its end, which comes at once:
/// a worker `lusid` started writes to pipes of its own. One that is not
/// read to its end is said so, with nothing of what it held.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn wrote(lusid: &mut std::process::Child) -> String {
    type Stream = Box<dyn std::io::Read + Send>;
    let streams: [(&str, Option<Stream>); 2] = [
        (
            "stdout",
            lusid.stdout.take().map(|held| Box::new(held) as _),
        ),
        (
            "stderr",
            lusid.stderr.take().map(|held| Box::new(held) as _),
        ),
    ];
    let mut said = String::new();
    for (name, stream) in streams {
        let Some(stream) = stream else {
            said.push_str(&format!("the test had taken `lusid`'s {name}\n"));
            continue;
        };
        match read_within(stream) {
            Ok(text) => said.push_str(&format!(
                "`lusid` wrote {} byte(s) on its {name}:\n{}\n",
                text.len(),
                String::from_utf8_lossy(&text)
            )),
            Err(why) => said.push_str(&format!("`lusid`'s {name} is not read: {why}\n")),
        }
    }
    said
}

#[cfg(unix)]
impl Drop for Gate {
    /// Leave no run waiting at the gate, whatever became of the test: one
    /// that waits is let go, and one that comes later finds no gate, and
    /// ends there as failed.
    fn drop(&mut self) {
        // A FIFO opened to read and write waits for nobody, and counts as
        // the other end for a run that waits to open its own.
        let other_end = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path);
        let _ = fs::remove_file(&self.path);
        // What waits there is let go as by a held gate, by a line. With
        // nobody there to read it, it goes with the gate.
        if let Ok(mut other_end) = other_end {
            use std::io::Write;

            let _ = other_end.write_all(LET_GO);
        }
    }
}

/// Windows's case of a gate: a named pipe, which stands where Windows has
/// no FIFO. The test holds the pipe's server end and the run opens its
/// other end to read. The server's connect returns once the run has
/// opened it, so the run is held, and closing the server ends the run's
/// read, so the run is let go.
///
/// A server end holds one run. So once a run is held, the gate makes the
/// next end under the same name, and a run that comes after waits at that
/// one. On Unix a run that comes while another is held is let go with it.
#[cfg(windows)]
pub struct Gate {
    /// The pipe's name, as `\\.\pipe\lusid-test-gate-<scratch>`, which
    /// Windows reads as an absolute path.
    name: String,

    /// The server end the next run is held at. Dropped with the gate, it
    /// leaves no run waiting: one that waits reads its end, and one that
    /// comes later finds no free pipe, and ends there as failed.
    server: Mutex<Option<std::os::windows::io::OwnedHandle>>,
}

/// A run that is held at its gate. Dropping it lets the run go.
#[cfg(windows)]
pub struct Held {
    _gate: std::os::windows::io::OwnedHandle,
}

#[cfg(windows)]
impl Gate {
    /// A gate named for `dir`, a scratch directory of this test's alone,
    /// and for `name`.
    fn new(dir: &Path, name: &str) -> Self {
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_FIRST_PIPE_INSTANCE;

        let scratch = dir.file_name().expect("a scratch directory has a name");
        let scratch = scratch.to_string_lossy();
        let name = format!(r"\\.\pipe\lusid-test-{name}-{scratch}");
        let server = Self::server_end(&name, FILE_FLAG_FIRST_PIPE_INSTANCE);
        Self {
            name,
            server: Mutex::new(Some(server)),
        }
    }

    /// A server end of the pipe `name`, for one run, made with `first`:
    /// the flag that has the call fail where the pipe is there already, or
    /// none.
    fn server_end(name: &str, first: u32) -> std::os::windows::io::OwnedHandle {
        use std::os::windows::{
            ffi::OsStrExt,
            io::{FromRawHandle, OwnedHandle},
        };

        use windows_sys::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            Storage::FileSystem::PIPE_ACCESS_OUTBOUND,
            System::Pipes::{
                CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE,
                PIPE_UNLIMITED_INSTANCES,
            },
        };

        let wide: Vec<u16> = std::ffi::OsStr::new(name)
            .encode_wide()
            .chain([0])
            .collect();
        // SAFETY: `wide` is the name as 16-bit units with a zero at its
        // end, and lives through the call. The pipe takes the default
        // security, which a null pointer asks for.
        let server = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_OUTBOUND | first,
                PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                PIPE_UNLIMITED_INSTANCES,
                0,
                0,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(
            server,
            INVALID_HANDLE_VALUE,
            "make the gate's pipe {name}: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: the call succeeded, so `server` is an open handle that
        // nothing else owns.
        unsafe { OwnedHandle::from_raw_handle(server) }
    }

    /// The environment variable that asks a worker for a hold, and its
    /// value for a hold at the first event named `event`.
    pub fn hold_at(&self, event: &str) -> (&'static str, String) {
        (
            lusid_apply::Hold::VARIABLE,
            format!("{event}={}", self.name),
        )
    }

    /// Wait until a run is held at this gate, as Unix's case does, with
    /// no wait on a clock: the connect returns once the run has opened
    /// the pipe's other end. A run that never gets there within
    /// [`RUN_BUDGET`] fails the test. A test that holds a second run at
    /// this gate starts it once this has returned: until then the pipe has
    /// no other free end, and that run ends there as failed.
    pub fn held(&self) -> Held {
        let wait = self.connect();
        self.hold(within_budget("a run to be held at its gate", wait))
    }

    /// As [`held`](Self::held), for a test that drives something else on
    /// its runtime meanwhile, as Unix's case does.
    pub async fn held_meanwhile(&self) -> Held {
        let wait = self.connect();
        self.hold(within_budget_meanwhile("a run to be held at its gate", wait).await)
    }

    /// Hold the run that is connected to `server`, and stand the gate for
    /// the run after it.
    fn hold(&self, server: std::os::windows::io::OwnedHandle) -> Held {
        let next = Self::server_end(&self.name, 0);
        *self.server.lock().expect("lock the gate") = Some(next);
        Held { _gate: server }
    }

    /// Take the gate's server end, and give the wait for a run to open its
    /// other end, which returns the end it took.
    fn connect(&self) -> impl FnOnce() -> std::os::windows::io::OwnedHandle + Send + use<> {
        use std::os::windows::io::AsRawHandle;

        use windows_sys::Win32::{
            Foundation::{ERROR_PIPE_CONNECTED, GetLastError},
            System::Pipes::ConnectNamedPipe,
        };

        let server = self.server.lock().expect("lock the gate").take();
        let server = server.expect("one wait at a time stands at a gate");
        move || {
            // SAFETY: the handle is open, and this thread owns it. With
            // no overlapped structure the call waits for the other end.
            let connected =
                unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) } != 0;
            // A run that opened its end before this call is connected
            // already, which the call says as a failure of this code.
            // SAFETY: the call reads this thread's last error.
            let connected = connected || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            assert!(connected, "wait for the run at the gate");
            server
        }
    }
}

/// What `wait` returns, which blocks on something a run does. Panics where
/// it has not returned within [`RUN_BUDGET`], which only a run that hangs
/// meets: the budget bounds a test that broke, and no test waits it out.
/// The panic says which wait gave up and what the test's runs did
/// ([`what_the_runs_did`]).
pub fn within_budget<T: Send + 'static>(
    what: &str,
    wait: impl FnOnce() -> T + Send + 'static,
) -> T {
    within(RUN_BUDGET, what, wait)
}

/// As [`within_budget`], with `budget` in place of [`RUN_BUDGET`]: for
/// the test of what a wait that gives up says, which no test could wait
/// [`RUN_BUDGET`] for.
pub fn within<T: Send + 'static>(
    budget: Duration,
    what: &str,
    wait: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (done, waited) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(wait());
    });
    waited
        .recv_timeout(budget)
        .unwrap_or_else(|_| panic!("waited for {what} for {budget:?}\n{}", what_the_runs_did()))
}

/// What the runs of this test did, for the panic of a wait that gave up:
/// without it the panic names the wait, and the test's scratch directory
/// goes as the test unwinds, with every line that said why.
///
/// For each scratch project this thread made that is still there, in the
/// order they were made:
///
/// - **Each run's record**, by its last [`LINES_SAID`] lines: of a run on
///   this machine, and of a build into a root ([`builds_records_in`]). A run
///   that stands still ends on the last event it wrote, and one that
///   failed on its final event, which holds the error. Where no record
///   is there, no worker began one: it was not started, or ended first.
/// - **Each process on the machine that names the project's directory**,
///   as `ps` prints it with its state and its age: `lusid`, by its
///   `--config`, and a worker, by the path it was unpacked to. So a
///   `lusid` that has ended is told from one that stands still. Where
///   `ps` cannot be started, as on Windows, or has not ended within
///   [`READ_BUDGET`], the words say so.
///
/// What `lusid` wrote on a stream the test still holds is not here: only
/// a wait that is handed the `lusid` reads that ([`Gate::held_beside`]).
///
/// What cannot be read is said so, and fails nothing: this is read while
/// a panic's message is made. A project the test has removed is passed
/// over.
fn what_the_runs_did() -> String {
    let projects = PROJECTS.with_borrow(|projects| projects.clone());
    let mut said = String::new();
    for dir in &projects {
        match dir.try_exists() {
            Ok(true) => {}
            // The test removed it: none of its runs is waited on.
            Ok(false) => continue,
            Err(error) => {
                said.push_str(&format!(
                    "the scratch project at {} is not read ({error})\n",
                    dir.display()
                ));
                continue;
            }
        }
        said.push_str(&format!("the scratch project at {}:\n", dir.display()));
        said.push_str(&records_said(&records_dir_in(dir)));
        match builds_records_in(dir) {
            Ok(of_builds) => {
                for records in of_builds {
                    said.push_str(&records_said(&records));
                }
            }
            Err(error) => said.push_str(&format!(
                "  the records of its builds into a root are not read: {} ({error})\n",
                builds_in(dir).display()
            )),
        }
        said.push_str(&processes_said(dir));
    }
    if said.is_empty() {
        said.push_str("this thread holds no scratch project, so nothing of a run is read here\n");
    }
    said
}

/// The records' directory of each entry's builds into a root that a
/// `lusid` in the scratch directory `dir` has made, in the order of their
/// names. None where it has built into no root.
fn builds_records_in(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let entries = match fs::read_dir(builds_in(dir)) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut records = Vec::new();
    for entry in entries {
        let runs = entry?.path().join(RUNS_OF_A_BUILD);
        if runs.try_exists()? {
            records.push(runs);
        }
    }
    records.sort();
    Ok(records)
}

/// The records in the records' directory `dir`, each by its name, how
/// many lines it holds and its last [`LINES_SAID`], or why none is read.
fn records_said(dir: &Path) -> String {
    let entries = fs::read_dir(dir)
        .and_then(|entries| entries.collect::<std::io::Result<Vec<fs::DirEntry>>>());
    let entries = match entries {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return format!(
                "  no worker began a record: {} is not there\n",
                dir.display()
            );
        }
        Err(error) => {
            return format!(
                "  the records in {} are not read ({error})\n",
                dir.display()
            );
        }
    };
    let mut records: Vec<PathBuf> = entries
        .iter()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ends| ends == "jsonl"))
        .collect();
    records.sort();
    if records.is_empty() {
        return format!("  no worker began a record: {} holds none\n", dir.display());
    }
    let mut said = String::new();
    for record in records {
        let name = record.file_name().unwrap_or_default().to_string_lossy();
        match fs::read_to_string(&record) {
            Ok(text) => {
                let lines: Vec<&str> = text.lines().collect();
                let from = lines.len().saturating_sub(LINES_SAID);
                said.push_str(&format!(
                    "  the record {name} holds {} line(s), and ends:\n",
                    lines.len()
                ));
                for line in &lines[from..] {
                    said.push_str(&format!("    {line}\n"));
                }
            }
            Err(error) => said.push_str(&format!("  the record {name} is not read ({error})\n")),
        }
    }
    said
}

/// All of `stream`, or why it is not read whole, in words: its read
/// failed, or it has not ended within [`READ_BUDGET`]. It is read on a
/// thread of its own, so that one that never ends holds no panic back.
fn read_within(mut stream: impl std::io::Read + Send + 'static) -> Result<Vec<u8>, String> {
    let (done, read) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let _ = done.send(stream.read_to_end(&mut all).map(|_| all));
    });
    match read.recv_timeout(READ_BUDGET) {
        Ok(Ok(all)) => Ok(all),
        Ok(Err(error)) => Err(format!("its read failed ({error})")),
        Err(_) => Err(format!("it had not ended after {READ_BUDGET:?}")),
    }
}

/// Each process on the machine whose command line names the scratch
/// directory `dir`, as `ps` prints it under its heading, or why none is
/// listed.
fn processes_said(dir: &Path) -> String {
    // `-A` is every process and `-ww` a command line of any length, on
    // Linux's `ps` and on a Mac's alike.
    let started = std::process::Command::new("ps")
        .args(["-A", "-ww", "-o", "pid,ppid,stat,etime,command"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn();
    let mut ps = match started {
        Ok(ps) => ps,
        Err(error) => return format!("  its processes could not be listed: `ps`: {error}\n"),
    };
    let listed = match ps.stdout.take().map(read_within) {
        Some(Ok(listed)) => listed,
        Some(Err(why)) => {
            let _ = ps.kill();
            let _ = ps.wait();
            return format!("  its processes could not be listed: of what `ps` wrote, {why}\n");
        }
        None => return "  its processes could not be listed: `ps` has no stdout\n".to_owned(),
    };
    match ps.wait() {
        Ok(status) if status.success() => {}
        Ok(status) => {
            return format!("  its processes could not be listed: `ps` ended with {status}\n");
        }
        Err(error) => return format!("  its processes could not be listed: `ps`: {error}\n"),
    }
    let listed = String::from_utf8_lossy(&listed);
    let named = dir.to_string_lossy();
    let mut lines = listed.lines();
    let heading = lines.next().unwrap_or_default();
    let processes: Vec<&str> = lines.filter(|line| line.contains(named.as_ref())).collect();
    if processes.is_empty() {
        return "  no process names it: no `lusid` and no worker of it is left\n".to_owned();
    }
    let mut said = format!("  the processes that name it:\n    {heading}\n");
    for process in processes {
        said.push_str(&format!("    {process}\n"));
    }
    said
}

/// As [`within_budget`], for a wait beside something else a test drives on
/// its runtime.
///
/// The wait is on a thread of its own, and no blocking task of the
/// runtime's: a runtime waits for those as it is dropped, so a wait that
/// never returned would hold the test past its budget.
async fn within_budget_meanwhile<T: Send + 'static>(
    what: &str,
    wait: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (done, waited) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let _ = done.send(wait());
    });
    timeout(RUN_BUDGET, waited)
        .await
        .unwrap_or_else(|_| {
            panic!(
                "waited for {what} for {RUN_BUDGET:?}\n{}",
                what_the_runs_did()
            )
        })
        .unwrap_or_else(|_| panic!("the wait for {what} ended with no answer"))
}

/// Wait until the run whose record is at `record` is over, with no wait on
/// a clock: a worker holds the lock on its record to the end of its
/// process, so a lock on the record is given once the worker has gone.
pub fn wait_until_over(record: &Path) {
    let record = fs::File::open(record).expect("open the run's record");
    within_budget("a run to be over", move || {
        record.lock_shared().expect("lock the run's record");
    });
}

/// Wait on a `lusid` that [`ScratchProject::start`] started, to its end,
/// and return the run. What it wrote is read to the end of each stream the
/// test still holds, and is empty for one the test took.
pub fn wait_for(lusid: std::process::Child) -> Run {
    let output = within_budget("lusid to end", move || {
        lusid.wait_with_output().expect("wait on the lusid binary")
    });
    Run {
        code: output.status.code(),
        stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
    }
}

/// The stderr of the holder of the run in a root that `lusid` started and
/// that is entered, opened to read: a read to its end returns once the
/// holder has gone, whatever ended `lusid`, with no wait on a clock. The
/// holder is the one child of the `unshare` that `lusid` started.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
pub fn the_holder_s_stderr(lusid: &std::process::Child) -> fs::File {
    let children = |pid: u32| -> Vec<u32> {
        let tasks = fs::read_dir(format!("/proc/{pid}/task")).expect("list a process's threads");
        tasks
            .flatten()
            .filter_map(|task| fs::read_to_string(task.path().join("children")).ok())
            .flat_map(|list| {
                list.split_whitespace()
                    .flat_map(str::parse)
                    .collect::<Vec<u32>>()
            })
            .collect()
    };
    let is_unshare = |pid: &u32| {
        fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|comm| comm == "unshare\n")
    };
    let unshare = children(lusid.id())
        .into_iter()
        .find(is_unshare)
        .expect("lusid started unshare");
    let [holder] = children(unshare)[..] else {
        panic!("unshare started one holder");
    };
    fs::File::open(format!("/proc/{holder}/fd/2")).expect("open the holder's stderr")
}

/// Whether a program written into `dir` with mode `0755` can be run.
///
/// One `sh` writes the program and runs it, so no other process holds it
/// open for writing as it starts: a test thread that started a child of its
/// own meanwhile would, and the start would fail as "text file busy".
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn runs_a_program(dir: &Path) -> bool {
    let script = r#"printf '#!/bin/sh\nexit 0\n' > "$0" && chmod 0755 "$0" && "$0" && rm "$0""#;
    let mut command = Command::new("sh");
    command
        .arg("-c")
        .arg(script)
        .arg(dir.join("program"))
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    block_on(async { timeout(RUN_BUDGET, command.status()).await })
        .unwrap_or_else(|_| panic!("the program in {dir:?} had not ended after {RUN_BUDGET:?}"))
        .is_ok_and(|status| status.success())
}

/// How an MCP client starts as the 2026-07-28 revision has it.
pub fn discover() -> ClientLifecycleMode {
    ClientLifecycleMode::Discover {
        preferred_versions: vec![ProtocolVersion::V_2026_07_28],
    }
}

/// An MCP client connected to a `lusid mcp` under test, with whoever is at
/// it.
pub type McpClient = RunningService<RoleClient, Person>;

/// Who is at the client of a `lusid mcp` under test, to answer what a
/// server asks a person. The default is nobody: a client that declares no
/// way to ask one, as a client that knows no such ask does.
#[derive(Clone, Default)]
pub struct Person {
    /// What the person answers a form with, as the protocol's result of an
    /// elicitation. `None` for nobody.
    answer: Option<Value>,

    /// The message of each form the client was handed, in order.
    asked: Arc<Mutex<Vec<String>>>,
}

impl Person {
    /// A person who answers each form with `answer`, at a client that
    /// declares it shows one.
    pub fn who_answers(answer: Value) -> Self {
        Self {
            answer: Some(answer),
            asked: Arc::default(),
        }
    }

    /// The message of each form the person was shown, in order.
    pub fn asked(&self) -> Vec<String> {
        self.asked
            .lock()
            .expect("no test panics with it held")
            .clone()
    }
}

impl ClientHandler for Person {
    fn get_info(&self) -> ClientConfig {
        let mut config = ClientConfig::default();
        if self.answer.is_some() {
            config.capabilities = serde_json::from_value(json!({ "elicitation": { "form": {} } }))
                .expect("the capabilities read");
        }
        config
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        _context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        let ElicitRequestParams::FormElicitationParams { message, .. } = request else {
            panic!("the server asks with a form: {request:?}");
        };
        self.asked
            .lock()
            .expect("no test panics with it held")
            .push(message);
        let answer = self
            .answer
            .clone()
            .expect("a client with nobody at it is asked nothing");
        Ok(serde_json::from_value(answer).expect("the test's answer is one"))
    }
}

/// Block on `future` in a runtime of its own.
fn block_on<F: Future>(future: F) -> F::Output {
    runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a runtime to wait on the run")
        .block_on(future)
}

/// The log of a server that [`ScratchProject::mcp_logged`] started, its
/// stderr, as far as the harness has read it.
pub struct ServerLog(tokio::sync::watch::Receiver<Vec<u8>>);

impl ServerLog {
    /// Wait until the log holds `text`, until it has ended without it, or
    /// for [`LINE_BUDGET`], whichever comes first. It never fails: the test
    /// asserts on [`Run::stderr`] after the session, so a line that never
    /// came fails by name, with the server's whole output.
    pub async fn holds(&self, text: &str) {
        debug_assert!(!text.is_empty(), "a line to wait on has some text");
        let mut log = self.0.clone();
        let text = text.as_bytes();
        let held = log.wait_for(|log| log.windows(text.len()).any(|bytes| bytes == text));
        let _ = timeout(LINE_BUDGET, held).await;
    }
}

/// How long [`ServerLog::holds`] waits on a line. A line that a server
/// writes once it has seen a run end comes within a poll of the record, a
/// tenth of a second, so only a line that never comes meets this, on a
/// loaded machine too. It is well inside [`RUN_BUDGET`], so the session
/// still ends and shows what the server wrote.
const LINE_BUDGET: Duration = Duration::from_secs(30);

/// How a run of `lusid` ended and what it printed. Its `Display` is the
/// whole of it, for an assertion's message.
pub struct Run {
    /// The exit code, or `None` when a signal ended the run.
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}

impl fmt::Display for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "lusid exited with {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

/// The lines `run` wrote on stdout, in order. Panics unless stdout is whole
/// lines, each one JSON object that reads as an event with its sequence
/// number.
pub fn lines(run: &Run) -> Vec<Sequenced> {
    assert!(
        run.stdout.is_empty() || run.stdout.ends_with('\n'),
        "stdout ends with a whole line: {run}"
    );
    run.stdout
        .lines()
        .map(|line| {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("{line:?} is not JSON ({error}): {run}"));
            assert!(value.is_object(), "{line:?} is not a JSON object: {run}");
            serde_json::from_value(value)
                .unwrap_or_else(|error| panic!("{line:?} is not an event ({error}): {run}"))
        })
        .collect()
}

/// The line that opens the stream `run` wrote on stdout, as JSON, with the
/// time it was written taken out: what is left is the same from run to
/// run. Panics unless the line holds a time.
pub fn opening(run: &Run) -> Value {
    let line = run.stdout.lines().next().expect("the stream has a line");
    let mut line: Value = serde_json::from_str(line)
        .unwrap_or_else(|error| panic!("{line:?} is not JSON ({error}): {run}"));
    let at = line.as_object_mut().and_then(|line| line.remove("at"));
    assert!(
        at.is_some_and(|at| at.is_string()),
        "the opening line says when it was written: {run}"
    );
    line
}

/// The line that opens a stream of `version`, as [`opening`] gives it.
pub fn version_opening(version: u32) -> Value {
    json!({ "seq": 0, "event": { "StreamVersion": { "version": version } } })
}

/// The events `run` wrote on stdout, in order.
pub fn events(run: &Run) -> Vec<AppUpdate> {
    lines(run).into_iter().map(|line| line.event).collect()
}

/// How the stream of `run` says the run ended: its last event, which is the
/// only final event in it.
pub fn ending(run: &Run) -> RunEnding {
    let mut events = events(run);
    let Some(AppUpdate::RunEnded(ending)) = events.pop() else {
        panic!("the final event is the last line: {run}");
    };
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AppUpdate::RunEnded(_))),
        "one final event: {run}"
    );
    ending
}

/// The renderer's own line for the final event. Panics unless `run` printed
/// exactly one.
pub fn final_line(run: &Run) -> &str {
    let lines: Vec<&str> = run
        .stderr
        .lines()
        .filter(|line| line.starts_with("run "))
        .collect();
    assert_eq!(lines.len(), 1, "one line for the final event: {run}");
    lines[0]
}

/// This machine's OS, read once, on a thread of its own: the read needs a
/// runtime with more than one thread, which no test here is known to be
/// inside.
pub fn this_os() -> Os {
    static THIS_OS: OnceLock<Os> = OnceLock::new();
    THIS_OS
        .get_or_init(|| {
            let read = || {
                runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .build()
                    .expect("build a runtime")
                    .block_on(Os::get())
                    .expect("read this machine's OS")
            };
            std::thread::scope(|scope| scope.spawn(read).join().expect("read this machine's OS"))
        })
        .clone()
}

/// This machine's OS as an entry of `lusid.toml` writes its `os`.
pub fn this_os_toml() -> String {
    toml::Value::try_from(this_os())
        .expect("an OS is TOML")
        .to_string()
}

/// The refusal of the machine `machine_id`, an entry with no `remote`,
/// no `side` and no `vm` whose hostname is `hostname` and which declares
/// `arch` and `os`, where the test runs: every front end says it in
/// these words. The roads it offers are the ones that entry has in the
/// build under test: a `remote` for a Linux entry in a build for Linux,
/// the dev VM for one of those that lusid has an image for
/// ([`has_an_image`]), and this machine's hostname for an entry of the
/// build's own system.
pub fn not_this_machine(machine_id: &str, hostname: &str, arch: Arch, os: &Os) -> String {
    let this_hostname = Hostname::get().expect("read this machine's hostname");
    let set_hostname = format!("set its `hostname` to {this_hostname} if it is this machine");
    let declares = os.kind();
    let run_there = match declares {
        OsKind::Macos => "Run lusid on that Mac",
        OsKind::Linux | OsKind::Windows => "Run lusid on that machine",
    };
    let roads = match (OsKind::BUILT_FOR, declares) {
        (OsKind::Linux, OsKind::Linux) if has_an_image(arch, os) => format!(
            "Give its entry a `remote` to reach it from here, use its dev VM in its place, or \
             {set_hostname}"
        ),
        (OsKind::Linux, OsKind::Linux) => {
            format!("Give its entry a `remote` to reach it from here, or {set_hostname}")
        }
        (built_for, declares) if built_for == declares => format!("{run_there}, or {set_hostname}"),
        _ => run_there.to_owned(),
    };
    format!(
        "machine \"{machine_id}\" is not this machine: its entry has no `remote`, so lusid \
         takes it to be the machine lusid runs on, but its hostname is {hostname} and \
         this machine's is {this_hostname}. {roads}"
    )
}

/// Whether `vm/images.toml`, the list `lusid-vm` compiles in, holds an
/// image of `arch` and `os`. It is read from the file and not from
/// `lusid`, so a refusal is held to the images themselves.
fn has_an_image(arch: Arch, os: &Os) -> bool {
    #[derive(serde::Deserialize)]
    struct Listed {
        arch: Arch,
        os: Os,
    }
    let listed: BTreeMap<String, Listed> =
        toml::from_str(include_str!("../../../vm/images.toml")).expect("read vm/images.toml");
    listed
        .values()
        .any(|image| image.arch == arch && image.os == *os)
}

/// A plan that holds the directory at `path` present, and manages nothing
/// else.
pub fn directory_plan(path: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "directory"
    params:
      state: "present"
      path: {}
"#,
        in_a_plan(path)
    )
}

/// `path` as a plan's source writes a string: in quotes, with each `\`
/// and each `"` behind a `\`. A scratch path on Windows holds a `\`
/// between its parts, which a plan's string reads as the start of an
/// escape.
pub fn in_a_plan(path: &Path) -> String {
    text_in_a_plan(path.to_str().expect("a scratch path is UTF-8"))
}

/// `text` as a plan's source writes a string, as [`in_a_plan`] has a
/// path: for one that holds a path, as an atom's key does.
pub fn text_in_a_plan(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', r"\\").replace('"', "\\\""))
}

/// The key of the `kind`, `file` or `directory`, at `path`: the path as
/// the machine spells it, which is how the plan's string reads once its
/// escapes are taken.
pub fn key_of(kind: &str, path: &Path) -> String {
    format!("{kind}:{}", path.display())
}

/// The program that the probe of `a_command_s_probe_fails` names, which is
/// on no machine.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub const NO_SUCH_PROGRAM: &str = "lusid-test-no-such-program";

/// An item whose probe fails, and what a test reads of that failure.
pub struct ProbeFails {
    /// The item's lines in a plan. Its id is `fails`, and it requires
    /// nothing.
    pub item: String,

    /// The key of its atom.
    pub key: String,

    /// What the atom's label names: the path or the program its probe
    /// asks for.
    pub names: String,

    /// What the probe's message says of the thing it could not read or
    /// start.
    pub says: String,
}

/// An item whose probe fails on every system, with what makes it fail put
/// in place in `project`: a file that is to hold what the project's
/// `source` holds, at a path beside the target where a directory stands.
/// Its probe reads the bytes there, which no system gives of a directory.
pub fn a_file_s_probe_fails(project: &ScratchProject) -> ProbeFails {
    project.write_source("source", "wanted\n");
    let in_the_way = project.target().with_file_name("in-the-way");
    fs::create_dir(&in_the_way).expect("make the directory in the way");
    let item = format!(
        r#"  - module: "@resource/file"
    id: "fails"
    params:
      state: "sourced"
      source: "./source"
      path: {}
"#,
        in_a_plan(&in_the_way)
    );
    ProbeFails {
        item,
        key: key_of("file", &in_the_way),
        names: in_the_way.display().to_string(),
        says: format!("Cannot read file '{}'", in_the_way.display()),
    }
}

/// An item whose probe names a program that is on no machine. A probe may
/// meet such a failure before what its atom requires is applied, and this
/// item requires nothing, so its atom has failed.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub fn a_command_s_probe_fails() -> ProbeFails {
    ProbeFails {
        item: format!(
            r#"  - module: "@resource/command"
    id: "fails"
    params:
      status: "install"
      is_installed: "{NO_SUCH_PROGRAM}"
      install: "true"
"#
        ),
        key: "command:fails".to_owned(),
        names: NO_SUCH_PROGRAM.to_owned(),
        says: NO_SUCH_PROGRAM.to_owned(),
    }
}

/// The plan of [`directory_plan`] over the target of `project`, with the
/// item of `fails` after its own.
///
/// The two atoms are in one epoch, and the worker starts their probes in
/// the plan's order, each start written before the next. So the
/// directory's probe is started before the other fails. The worker runs it
/// to its end and sends no answer for it: it sends an epoch's answers only
/// where every probe of it has succeeded.
///
/// It serves a run after an apply of the directory's plan alone too,
/// which made the directory. A plan that named nothing lusid made on the
/// machine would be refused for that, before any probe.
pub fn failing_probe_plan_beside_directory(project: &ScratchProject, fails: &ProbeFails) -> String {
    format!("{}{}", directory_plan(&project.target()), fails.item)
}

/// The program of [`program_then_command_plan`], as the project's source
/// `tool`: it exits 0 once the file `installed` stands beside it, and
/// non-zero until then.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub const TOOL: &str = "#!/bin/sh\ntest -e \"$(dirname \"$0\")/installed\"\n";

/// A plan that puts a program in place and then manages something through
/// it, for a project from [`ScratchProject::where_a_program_runs`] that
/// holds [`TOOL`] as its source `tool`.
///
/// - `dir` holds the directory at `target` present.
/// - `tool` requires `dir`, and writes the program to `<target>/tool` with
///   mode `0755`.
/// - `check` requires `tool`. It is a `command` whose probe is
///   `is_installed`, and whose `install` makes the file
///   `<target>/installed`.
///
/// With `<target>/tool` as `is_installed`, the probe of `check` cannot be
/// started until `tool` is applied. Once it is, the probe answers: not
/// installed, until `install` has run.
///
/// `preview` and `root_apply` each run this plan. [`TOOL`] is `preview`'s
/// alone, and stands here beside the plan that runs it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub fn program_then_command_plan(target: &Path, is_installed: &str) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: "{target}"
  - module: "@resource/file"
    id: "tool"
    params:
      state: "sourced"
      source: "./tool"
      path: "{target}/tool"
      mode: 0o755
    requires: ["dir"]
  - module: "@resource/command"
    id: "check"
    params:
      status: "install"
      is_installed: "{is_installed}"
      install: "touch {target}/installed"
    requires: ["tool"]
"#
    )
}
