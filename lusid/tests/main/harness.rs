//! The harness of the tests that run the built `lusid` binary: a scratch
//! project, a run of the binary over it, and what a test reads back.
//!
//! A run applies to the machine the test runs on, as the user running the
//! test, with no sudo. Everything it writes stays inside the project's temp
//! dir, lusid's own cache and data directories included, so a plan under
//! test manages only paths under [`ScratchProject::target`].
//!
//! The `lusid` under test must embed the worker `just test` builds first,
//! from the code as it stands. Any other build fails every test here by
//! name, see [`ScratchProject::new`].

use std::{
    fmt, fs,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use tempfile::TempDir;
use tokio::{process::Command, runtime, time::timeout};

use lusid_system::{Arch, Hostname};

/// How long one run of `lusid` may take before the harness ends it and
/// fails the test. A run here takes under a second, so only a run that
/// hangs meets it, on a loaded machine too.
const RUN_BUDGET: Duration = Duration::from_secs(300);

/// A lusid project in a temp dir, removed when dropped. Its `lusid.toml`
/// holds one machine, the machine the test runs on, so a `local` command
/// finds it.
pub struct ScratchProject {
    dir: TempDir,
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

        let dir = TempDir::new().expect("create the scratch project's temp dir");
        for name in ["project", "home", "cache", "data", "runtime"] {
            fs::create_dir(dir.path().join(name)).expect("create a scratch directory");
        }
        let hostname = Hostname::get().expect("read this machine's hostname");
        // `os` is required by the schema and read by no `local` command.
        let config = format!(
            r#"[machines.scratch]
hostname = "{hostname}"
arch = "{arch}"
os = {{ type = "linux", linux = "debian", debian = 13 }}
plan = "./plan.lusid"
"#,
            arch = Arch::get(),
        );
        let project = Self { dir };
        fs::write(project.config_file(), config).expect("write lusid.toml");
        project
    }

    /// Write `plan` as the project's plan file, replacing any before it.
    pub fn write_plan(&self, plan: &str) {
        fs::write(self.plan_file(), plan).expect("write the plan file");
    }

    /// The project's `lusid.toml`, as `lusid` names it in an error.
    pub fn config_file(&self) -> PathBuf {
        self.root().join("lusid.toml")
    }

    /// The project's plan file, as a local run's worker names it.
    pub fn plan_file(&self) -> PathBuf {
        self.root().join("plan.lusid")
    }

    /// A path inside the temp dir for a plan to manage. Nothing is there
    /// until a run makes it.
    pub fn target(&self) -> PathBuf {
        self.dir.path().join("target")
    }

    /// Run the `lusid` binary over this project with `args`, to its end.
    ///
    /// The environment is this one's `PATH` and `USER` alone, plus the four
    /// directories lusid and its worker write under, each inside the temp
    /// dir. Stdin is closed, so a run that asks for an answer stops. A run
    /// that has not ended within [`RUN_BUDGET`] is killed, and the test
    /// fails.
    ///
    /// For a plain `#[test]`: it blocks on a runtime of its own, which
    /// panics inside another runtime.
    pub fn lusid(&self, args: &[&str]) -> Run {
        let mut command = Command::new(env!("CARGO_BIN_EXE_lusid"));
        command
            .arg("--config")
            .arg(self.root())
            .args(args)
            .env_clear()
            .env("HOME", self.dir.path().join("home"))
            .env("XDG_CACHE_HOME", self.dir.path().join("cache"))
            .env("XDG_DATA_HOME", self.dir.path().join("data"))
            .env("XDG_RUNTIME_DIR", self.dir.path().join("runtime"))
            .stdin(Stdio::null())
            .kill_on_drop(true);
        for name in ["PATH", "USER"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let output = runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("build a runtime to wait on the run")
            .block_on(async { timeout(RUN_BUDGET, command.output()).await })
            .unwrap_or_else(|_| panic!("`lusid` with {args:?} had not ended after {RUN_BUDGET:?}"))
            .expect("start the lusid binary");
        Run {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("project")
    }
}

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

/// A plan that holds the directory at `path` present, and manages nothing
/// else.
pub fn directory_plan(path: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    params:
      state: "present"
      path: "{}"
"#,
        path.display()
    )
}
