//! The worker's binary, run over a scratch plan file.

use std::{
    fmt, fs,
    path::Path,
    process::{Output, Stdio},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{process::Command, runtime, time::timeout};

use lusid_apply_stdio::STREAM_VERSION;

/// How long the worker may take before the test ends it and fails. A run
/// here takes under a second, so only a run that hangs meets it.
const RUN_BUDGET: Duration = Duration::from_secs(300);

/// How a run of the worker ended and what it wrote. Its `Display` is the
/// whole of it, for an assertion's message.
pub(crate) struct Run {
    pub(crate) code: Option<i32>,
    /// The events on stdout in order, each without the envelope that
    /// numbers it. The first is the version.
    pub(crate) events: Vec<Value>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl fmt::Display for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "lusid-apply exited with {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

impl Run {
    /// The events of `name`, each as its payload.
    pub(crate) fn events_named(&self, name: &str) -> Vec<&Value> {
        self.events
            .iter()
            .filter_map(|event| event.get(name))
            .collect()
    }
}

/// Run the built worker over `plan` in `dir`, with `args` after the root
/// and the plan, to its end. Stdin is closed, and everything the worker
/// writes stays inside `dir`. One `dir` takes any number of runs.
fn worker_output(dir: &Path, plan: &str, args: &[&str]) -> Output {
    for name in ["project", "home", "cache", "data", "runtime"] {
        fs::create_dir_all(dir.join(name)).expect("create a scratch directory");
    }
    let plan_path = dir.join("project/plan.lusid");
    fs::write(&plan_path, plan).expect("write the plan file");

    let mut command = Command::new(env!("CARGO_BIN_EXE_lusid-apply"));
    command
        .arg("--root")
        .arg(dir.join("project"))
        .arg("--plan")
        .arg(&plan_path)
        .args(args)
        .env_clear()
        .env("HOME", dir.join("home"))
        .env("XDG_CACHE_HOME", dir.join("cache"))
        .env("XDG_DATA_HOME", dir.join("data"))
        .env("XDG_RUNTIME_DIR", dir.join("runtime"))
        .stdin(Stdio::null())
        .kill_on_drop(true);
    for name in ["PATH", "USER"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a runtime to wait on the worker")
        .block_on(async { timeout(RUN_BUDGET, command.output()).await })
        .unwrap_or_else(|_| panic!("`lusid-apply` had not ended after {RUN_BUDGET:?}"))
        .expect("start the lusid-apply binary")
}

/// Run the worker as [`run_worker`] does, with a command line it refuses,
/// and return its exit code and what it wrote to stdout.
pub(crate) fn run_refused(dir: &Path, plan: &str, args: &[&str]) -> (Option<i32>, String) {
    let output = worker_output(dir, plan, args);
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// Run the built worker over `plan` in `dir`, with `args` after the root
/// and the plan, to its end.
///
/// Panics unless stdout is a stream as every run writes it: each line an
/// event in its envelope, the first the version, and the sequence numbers
/// counting the lines from 0. So each test here holds that for its ending.
pub(crate) fn run_worker(dir: &Path, plan: &str, args: &[&str]) -> Run {
    let output = worker_output(dir, plan, args);
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let events: Vec<Value> = stdout
        .lines()
        .enumerate()
        .map(|(number, line)| {
            let mut line: Value =
                serde_json::from_str(line).expect("each line of stdout is one JSON value");
            assert_eq!(
                line["seq"],
                json!(number),
                "line {number} carries its number:\n{stdout}"
            );
            line["event"].take()
        })
        .collect();
    assert_eq!(
        events.first(),
        Some(&json!({ "StreamVersion": { "version": STREAM_VERSION } })),
        "the stream opens with the version:\n{stdout}\n{stderr}"
    );
    Run {
        code: output.status.code(),
        events,
        stdout,
        stderr,
    }
}
