//! The worker's own stdout ends with the final event, on endings that
//! `lusid`'s plain log does not show whole or cannot reach without a
//! terminal.

use std::path::Path;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::harness::{Say, run_worker};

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

    // No `--yes`, and whoever started the worker answers: the worker asks
    // at the first epoch, and is told no, which is an abort.
    let run = run_worker(dir.path(), &plan, &["--answers"], &[Say::No]);

    assert_eq!(run.code, Some(130), "{run}");
    assert!(!target.exists(), "an aborted run made the target: {run}");
    let aborted =
        json!({ "RunEnded": { "Aborted": { "resource_epoch": 0, "at": "Ask", "by": "No" } } });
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

    let run = run_worker(dir.path(), &plan, &["--yes"], &[]);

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

/// A failed probe does not cut the epoch's other probes: the worker runs
/// each to its end before it exits, so no probe's command outlives it. The
/// final event names the probe that failed, and the stream holds no answer
/// for the other.
#[test]
fn a_failed_probe_waits_for_the_other_probes_of_its_epoch() {
    let dir = TempDir::new().expect("create the temp dir");
    let marker = dir.path().join("marker");
    // Two commands in one epoch. The first's probe writes the marker after
    // a sleep, and the second's names a program that is not there, so it
    // fails while the first is still out.
    let plan = format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "slow"
    params:
      status: "install"
      is_installed: "sh -c 'sleep 1; touch {}; true'"
      install: "true"
  - module: "@resource/command"
    id: "not-found"
    params:
      status: "install"
      is_installed: "lusid-test-no-such-program"
      install: "true"
"#,
        marker.display()
    );

    let run = run_worker(dir.path(), &plan, &["--yes"], &[]);

    assert!(
        marker.exists(),
        "the slow probe ended before the worker did: {run}"
    );
    assert_eq!(run.code, Some(1), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Probe", "{run}");
    assert_eq!(error["atom"], "command:not-found", "{run}");
    assert_eq!(
        run.events_named("ResourceStatesNodeStart").len(),
        2,
        "both probes started: {run}"
    );
    assert!(
        run.events_named("ResourceStatesNodeComplete").is_empty(),
        "no answer is sent of an epoch a probe failed in: {run}"
    );
}
