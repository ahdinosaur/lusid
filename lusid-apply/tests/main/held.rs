//! A run that a test holds: stopped at a named event, let go, and waited
//! on to its end, each with no wait on a clock. The hold is in the worker
//! as built, so every test here runs the real binary.
//!
//! What they hold with it: a run that was told to carry on goes to its end
//! once nobody reads its stdout, a listing tells a run in flight from one
//! that was killed with no worker's exit to read, and an apply does not
//! begin while an apply is in flight.

use std::{fs, path::Path};

use serde_json::{Value, json};

use crate::harness::{
    Gate, Scratch, read_with, records, records_dir, start_worker, wait_for, wait_until_over,
};

/// The event the tests here hold a run at: an apply has found its change
/// and approved it, and has not yet made it.
const BEFORE_THE_CHANGE: &str = "OperationApplyStart";

/// A plan that holds the directory `made` under `target` present.
fn one_directory_plan(target: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: "{}/made"
"#,
        target.display()
    )
}

/// The lines of a record, each as its event with no envelope.
fn events_of(record: &str) -> Vec<Value> {
    record
        .lines()
        .map(|line| {
            let mut line: Value =
                serde_json::from_str(line).expect("a record's line is one JSON value");
            line["event"].take()
        })
        .collect()
}

/// The listing a worker that reads the records of `scratch` writes: its
/// rows, newest first.
fn listed(scratch: &Scratch) -> Vec<Value> {
    let (code, stdout, stderr) = read_with(scratch.dir.path(), &["--list-runs"]);
    assert_eq!(code, Some(0), "{stderr}");
    let listing: Value = serde_json::from_str(&stdout).expect("the listing is one JSON value");
    listing["runs"].as_array().expect("a list of runs").clone()
}

/// The one record in `scratch`, as its file.
fn only_record_file(scratch: &Scratch) -> std::path::PathBuf {
    let kept = records(scratch.dir.path());
    assert_eq!(kept.len(), 1, "one record: {kept:?}");
    records_dir(scratch.dir.path()).join(format!("{}.jsonl", kept[0].0))
}

#[test]
fn a_run_is_held_at_a_named_event_writes_no_line_after_it_and_let_go_finishes() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();

    // The run stands at the event: it is the record's last line, and the
    // change it announces is not made.
    let (_, record) = records(scratch.dir.path()).remove(0);
    let last = events_of(&record).pop().expect("the record holds a line");
    assert_eq!(last, json!({ BEFORE_THE_CHANGE: { "index": [0, 0] } }));
    assert!(scratch.target_holds().is_empty(), "nothing is made yet");

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert_eq!(scratch.target_holds(), ["made"]);
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert_eq!(
        events_of(&record).pop(),
        Some(json!({ "RunEnded": { "Succeeded": { "had_changes": true } } }))
    );
    // The record's lines are stdout's, the held one among them.
    assert_eq!(record, stdout);
}

#[test]
fn a_run_told_to_carry_on_finishes_once_nobody_reads_its_stdout_and_its_record_holds_the_rest() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    let mut worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes", "--carry-on"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    // The watcher goes: nobody reads the run's stdout or its log, and its
    // stdin is closed.
    drop(worker.stdout.take());
    drop(worker.stderr.take());
    drop(worker.stdin.take());
    let record = only_record_file(&scratch);

    drop(held);
    wait_until_over(&record);

    // The run went to its end as it would have with a watcher.
    let status = worker.wait().expect("wait on the worker");
    assert_eq!(status.code(), Some(0));
    assert_eq!(scratch.target_holds(), ["made"]);
    let record = fs::read_to_string(&record).expect("read the record");
    assert_eq!(
        events_of(&record).pop(),
        Some(json!({ "RunEnded": { "Succeeded": { "had_changes": true } } })),
        "{record}"
    );
}

/// How a run ended is read from its record alone: the final event, and for
/// a record with none, whether its worker still holds it. The worker that
/// lists the records never saw the exit of the workers that wrote them.
#[test]
fn a_listing_says_how_each_run_ended_with_no_worker_s_exit_to_read_and_tells_a_run_in_flight_from_one_that_was_killed()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    // A run that ended, and one that failed.
    assert_eq!(scratch.run(&plan, &["--preview"]).code, Some(0));
    assert_eq!(
        scratch.run("no plan at all", &["--parse-only"]).code,
        Some(1)
    );
    // A run in flight.
    let mut worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();

    let rows = listed(&scratch);
    let said: Vec<(Value, Value)> = rows
        .iter()
        .map(|row| (row["in_flight"].clone(), row["ended"]["ending"].clone()))
        .collect();
    assert_eq!(said.len(), 3, "{rows:?}");
    assert_eq!(
        said[0],
        (json!(true), Value::Null),
        "the apply is in flight"
    );
    assert_eq!(said[1].0, json!(false));
    assert_eq!(said[1].1["Failed"]["error"]["kind"], "Plan", "{rows:?}");
    assert_eq!(
        said[2],
        (
            json!(false),
            json!({ "Succeeded": { "had_changes": false } })
        )
    );

    // The run is killed outright, where it stands.
    worker.kill().expect("kill the worker");
    worker.wait().expect("wait on the worker");
    drop(held);

    let rows = listed(&scratch);
    let killed = &rows[0];
    assert!(
        killed["run"]
            .as_str()
            .is_some_and(|run| run.ends_with("-apply"))
    );
    assert_eq!(killed["ended"], Value::Null, "{killed}");
    assert_eq!(killed["in_flight"], json!(false), "{killed}");
    // Its record ends where it was killed.
    let record = records(scratch.dir.path())
        .pop()
        .expect("the newest record")
        .1;
    let last = events_of(&record).pop().expect("the record holds a line");
    assert_eq!(last, json!({ BEFORE_THE_CHANGE: { "index": [0, 0] } }));
    assert!(scratch.target_holds().is_empty(), "nothing was made");
}

#[test]
fn an_apply_started_while_an_apply_is_held_is_refused_by_that_run_s_name_and_a_preview_beside_it_runs()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (first, _) = records(scratch.dir.path()).remove(0);

    let second = scratch.run(&plan, &["--yes"]);

    // The second apply read nothing of the plan, and says which run is in
    // its way.
    assert_eq!(second.code, Some(2), "{second}");
    assert_eq!(second.events.len(), 2, "{second}");
    let error = &second.events[1]["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], json!("Environment"), "{second}");
    let message = error["message"].as_str().expect("the error has a message");
    assert!(
        message.contains(&format!("the apply {first} is in flight")),
        "{message}"
    );
    // It kept no record, and the held run kept its own.
    let kept: Vec<String> = records(scratch.dir.path())
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(kept, std::slice::from_ref(&first));

    // A preview begins beside the apply in flight.
    let preview = scratch.preview(&plan);
    assert_eq!(preview.events_named("ChangeSet").len(), 1, "{preview}");

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    // Once the first is over, an apply begins.
    scratch.apply(&plan);
}

#[test]
fn a_hold_that_does_not_read_starts_no_run() {
    let scratch = Scratch::new();
    let plan = one_directory_plan(&scratch.target());

    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[(
            lusid_apply::Hold::VARIABLE,
            "OperationApplyStart".to_owned(),
        )],
    );
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "", "no stream is written");
    assert!(stderr.contains("which is no hold"), "{stderr}");
    assert!(
        !records_dir(scratch.dir.path()).exists(),
        "no record is kept"
    );
}
