//! The worker's own stdout ends with the final event, on endings that
//! `lusid`'s plain log does not show whole or cannot reach without a
//! terminal.

use std::{fmt, fs, path::Path, process::Stdio, time::Duration};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{process::Command, runtime, time::timeout};

use lusid_apply_stdio::STREAM_VERSION;

/// How long the worker may take before the test ends it and fails. A run
/// here takes under a second, so only a run that hangs meets it.
const RUN_BUDGET: Duration = Duration::from_secs(300);

/// How a run of the worker ended and what it wrote. Its `Display` is the
/// whole of it, for an assertion's message.
struct Run {
    code: Option<i32>,
    /// The events on stdout in order, each without the envelope that
    /// numbers it. The first is the version.
    events: Vec<Value>,
    stdout: String,
    stderr: String,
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
    fn events_named(&self, name: &str) -> Vec<&Value> {
        self.events
            .iter()
            .filter_map(|event| event.get(name))
            .collect()
    }
}

/// Run the built worker over `plan` in `dir`, with `args` after the root
/// and the plan, to its end. Stdin is closed, and everything the worker
/// writes stays inside `dir`.
///
/// Panics unless stdout is a stream as every run writes it: each line an
/// event in its envelope, the first the version, and the sequence numbers
/// counting the lines from 0. So each test here holds that for its ending.
fn run_worker(dir: &Path, plan: &str, args: &[&str]) -> Run {
    for name in ["project", "home", "cache", "data", "runtime"] {
        fs::create_dir(dir.join(name)).expect("create a scratch directory");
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
    let output = runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a runtime to wait on the worker")
        .block_on(async { timeout(RUN_BUDGET, command.output()).await })
        .unwrap_or_else(|_| panic!("`lusid-apply` had not ended after {RUN_BUDGET:?}"))
        .expect("start the lusid-apply binary");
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

/// A plan that holds the directory at `target` present, with `on_change`
/// appended to the item as it is.
fn directory_plan(target: &Path, on_change: &str) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "directory"
    params:
      state: "present"
      path: "{}"
{on_change}"#,
        target.display()
    )
}

#[test]
fn an_abort_at_a_confirm_ends_stdout_with_the_final_event_once() {
    let dir = TempDir::new().expect("create the temp dir");
    let target = dir.path().join("target");
    // A plan that would change something: the directory is not there yet.
    let plan = directory_plan(&target, "");

    // No `--yes`, and a closed stdin: the worker asks at the first epoch
    // and reads no answer, which is an abort.
    let run = run_worker(dir.path(), &plan, &[]);

    assert_eq!(run.code, Some(130), "{run}");
    assert!(!target.exists(), "an aborted run made the target: {run}");
    let aborted = json!({ "RunEnded": { "Aborted": { "resource_epoch": 0 } } });
    assert_eq!(run.events.last(), Some(&aborted), "{run}");
    assert_eq!(
        run.events_named("RunEnded").len(),
        1,
        "the final event is written once: {run}"
    );
}

/// An operation that cannot be started fails as one that starts and then
/// fails: the operation and its atom are reported failed before the final
/// event, which names the same atom.
#[test]
fn an_operation_that_cannot_start_fails_its_atom_and_the_run() {
    let dir = TempDir::new().expect("create the temp dir");
    let target = dir.path().join("target");
    // The handler names a program that is not there, and runs it with no
    // shell between, so starting it is what fails.
    let missing = dir.path().join("no-such-program");
    let on_change = format!(
        r#"    on_change:
      - module: "@operation/command"
        params:
          command: "{}"
          executor: "direct"
"#,
        missing.display()
    );
    let plan = directory_plan(&target, &on_change);

    let run = run_worker(dir.path(), &plan, &["--yes"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert!(target.is_dir(), "the change before the handler: {run}");

    let completes = run.events_named("OperationApplyComplete");
    let failed_op = completes.last().expect("an operation completed");
    let message = failed_op["error"].as_str().unwrap_or_default();
    assert!(message.contains("no-such-program"), "{run}");

    let failed_atoms: Vec<&Value> = run
        .events_named("ResourceApplyFailed")
        .iter()
        .map(|failed| &failed["atom"])
        .collect();
    // The atom is named by its key, as the tree holds it.
    let key = format!("directory:{}", target.display());
    assert_eq!(failed_atoms, [&json!(key)], "{run}");

    let ending = json!({ "RunEnded": { "Failed": { "error": {
        "kind": "Operation",
        "atoms": failed_atoms,
        "message": message,
    } } } });
    assert_eq!(run.events.last(), Some(&ending), "{run}");
    assert_eq!(run.events_named("RunEnded").len(), 1, "{run}");
}
