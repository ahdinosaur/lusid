//! A run that was staged a directory of its own gives it back itself: the
//! worker removes it at the run's end, however the run ended, and removes
//! nothing that is not a run's directory in the stage beside it.

use std::{fs, path::Path};

use serde_json::json;

use crate::harness::{Machine, Scratch};
use crate::preview::change_set;

/// A plan that holds the directory `made` under `target` present.
pub(crate) fn one_directory_plan(target: &Path) -> String {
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

/// The names of what stands in `dir`, in order.
pub(crate) fn holds(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read the directory")
        .map(|entry| entry.expect("read an entry").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn a_worker_told_what_was_staged_for_its_run_removes_it_at_the_run_s_end_however_the_run_ended() {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    // A run that succeeds reads its plan out of what was staged for it,
    // and the whole of it is gone at the run's end.
    let staged = machine.stage("succeeds", &plan);
    let run = machine.run("succeeds", &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(scratch.target_holds(), ["made"], "{run}");
    assert!(!staged.exists(), "{run}");

    // A run that fails: its plan does not read.
    let staged = machine.stage("fails", "no plan at all");
    let run = machine.run("fails", &["--yes"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.events_named("RunEnded").len(), 1, "{run}");
    assert!(!staged.exists(), "{run}");

    // A run that stops as not as approved: the directory its change set
    // approved the making of is there already.
    let other = Scratch::new();
    let plan = one_directory_plan(&other.target());
    let approved = change_set(&other.preview(&plan)).to_string();
    fs::create_dir(other.target().join("made")).expect("change the scratch target");
    let staged = machine.stage("stops", &plan);
    let staged_change_set = staged.join("change-set.json");
    fs::write(&staged_change_set, approved).expect("stage the change set");
    let run = machine.run(
        "stops",
        &["--change-set", &staged_change_set.to_string_lossy()],
    );
    assert_eq!(run.code, Some(3), "{run}");
    let ended = run.events_named("RunEnded")[0];
    assert_eq!(ended["Failed"]["error"]["kind"], "NotAsApproved", "{run}");
    assert!(!staged.exists(), "{run}");

    // The stage itself stays, for the next run.
    assert_eq!(holds(&machine.runs()), Vec::<String>::new());
}

#[test]
fn a_worker_told_to_remove_a_path_outside_its_staging_directory_refuses_and_removes_nothing() {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let staged = machine.stage("run", &plan);
    // A directory that is no run's, with a file in it, and a link in the
    // stage that leads to it.
    let elsewhere = scratch.dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).expect("make a directory outside the stage");
    fs::write(elsewhere.join("kept"), "kept").expect("write a file there");
    std::os::unix::fs::symlink(&elsewhere, machine.runs().join("link")).expect("make the link");

    let outside = [
        elsewhere.clone(),
        scratch.dir.path().to_owned(),
        scratch.dir.path().join("stage"),
        machine.runs(),
        staged.join("project"),
        staged.join(".."),
        machine.runs().join("link"),
        machine.runs().join("no-such-run"),
    ];
    for told in outside {
        let (code, stdout, stderr) = machine.run_told("run", &told);

        // Refused as a command line that does not read: no stream, and no
        // run, so nothing of the plan is made either.
        assert_eq!(code, Some(2), "{told:?}: {stderr}");
        assert_eq!(stdout, "", "{told:?}");
        assert!(
            stderr.contains("is no directory of one run in the stage beside this worker"),
            "{told:?}: {stderr}"
        );
        assert!(scratch.target_holds().is_empty(), "{told:?}");
    }

    assert_eq!(holds(&elsewhere), ["kept"]);
    assert_eq!(holds(&machine.runs()), ["link", "run"]);
    assert_eq!(holds(&staged), ["project", "secrets"]);
    assert_eq!(
        fs::read_to_string(staged.join("secrets").join("api_token.age")).unwrap(),
        "sealed"
    );
    // The same run, told its own directory, goes.
    let run = machine.run("run", &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": true } } }))
    );
    assert!(!staged.exists(), "{run}");
}

#[test]
fn a_read_of_the_records_is_told_of_nothing_staged() {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let staged = machine.stage("run", "no plan at all");

    let (code, _, stderr) = crate::harness::read_with(
        scratch.dir.path(),
        &["--list-runs", "--staged", &staged.to_string_lossy()],
    );

    assert_eq!(code, Some(2), "{stderr}");
    assert!(staged.exists(), "{stderr}");
}
