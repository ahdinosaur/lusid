//! A run that was staged a directory of its own gives it back itself: the
//! worker removes it at the run's end, however the run ended, and removes
//! nothing that is not a run's directory in the stage beside it. A start
//! holds the directory from its making, and one nobody holds is removed:
//! by what held it for the start, or by the next run to begin.

use std::{fs, path::Path};

use serde_json::json;

use crate::harness::{Machine, Scratch, records_dir};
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
fn a_worker_told_a_name_that_is_not_one_part_of_a_path_refuses_with_no_stream_and_removes_nothing()
{
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let staged = machine.stage("run", &plan);
    // A directory that is no run's, with a file in it, and a link that
    // stands where a run's directory would and leads to it.
    let elsewhere = scratch.dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).expect("make a directory outside the stage");
    fs::write(elsewhere.join("kept"), "kept").expect("write a file there");
    std::os::unix::fs::symlink(&elsewhere, machine.runs().join("link")).expect("make the link");

    const NOT_A_NAME: &str =
        "is not the one name of a user's stage beside this worker, or of a run's directory in it";
    const NOT_TAKEN: &str = "cannot be taken";
    let refused = [
        // A path, the run's own among them.
        (staged.to_string_lossy().into_owned(), NOT_A_NAME),
        (elsewhere.to_string_lossy().into_owned(), NOT_A_NAME),
        ("/".to_owned(), NOT_A_NAME),
        ("..".to_owned(), NOT_A_NAME),
        (".".to_owned(), NOT_A_NAME),
        (String::new(), NOT_A_NAME),
        // A name with a `/` in it.
        ("run/".to_owned(), NOT_A_NAME),
        ("run/project".to_owned(), NOT_A_NAME),
        ("run/..".to_owned(), NOT_A_NAME),
        ("../runs/run".to_owned(), NOT_A_NAME),
        // One name, under which a link stands, or nothing.
        ("link".to_owned(), NOT_TAKEN),
        ("no-such-run".to_owned(), NOT_TAKEN),
    ];
    for (told, why) in refused {
        let (code, stdout, stderr) = machine.run_told("run", &told);

        // Refused as a command line that does not read: no stream, and no
        // run, so nothing of the plan is made either.
        assert_eq!(code, Some(2), "{told:?}: {stderr}");
        assert_eq!(stdout, "", "{told:?}");
        assert!(stderr.contains(why), "{told:?}: {stderr}");
        assert!(scratch.target_holds().is_empty(), "{told:?}");
    }

    assert!(!records_dir(scratch.dir.path()).exists(), "no run began");
    assert_eq!(holds(&elsewhere), ["kept"]);
    assert_eq!(holds(&machine.runs()), ["link", "run"]);
    assert_eq!(holds(&staged), ["project", "secrets"]);
    assert_eq!(
        fs::read_to_string(staged.join("secrets").join("api_token.age")).unwrap(),
        "sealed"
    );
    // The same run, told its own directory by its name, goes.
    let run = machine.run("run", &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": true } } }))
    );
    assert!(!staged.exists(), "{run}");
}

/// A start is ended wherever its session closes: `lusid` killed, a
/// connection lost, a Ctrl-C in the middle of an upload. What held its
/// directory sees each as the end of its stdin, and removes the directory.
/// Where the holder was killed too, nobody holds the directory, and the
/// next run to begin removes it.
#[test]
fn a_directory_whose_start_was_ended_before_any_worker_began_is_removed_by_what_held_it_as_its_stdin_ends_and_by_the_next_run_to_begin_where_that_was_killed()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    // A start that was ended in the middle of its staging.
    let holder = machine.hold("ended");
    let ended = machine.stage("ended", &plan);
    assert_eq!(holds(&ended), ["project", "secrets"]);
    assert_eq!(holder.let_go(), Some(0));
    assert!(!ended.exists(), "what held it removed it");

    // One whose holder was killed outright: nothing removes it then.
    let holder = machine.hold("killed");
    let killed = machine.stage("killed", &plan);
    holder.kill();
    assert_eq!(holds(&killed), ["project", "secrets"]);
    // And a start that is still staging, beside the run that begins next.
    let staging = machine.hold("staging");
    let still_staged = machine.stage("staging", &plan);

    let holder = machine.hold("next");
    let next = machine.stage("next", &plan);
    let run = machine.run("next", &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");

    assert!(!killed.exists(), "the next run removed what nobody held");
    assert_eq!(holds(&still_staged), ["project", "secrets"], "{run}");
    assert!(!next.exists(), "and the run gave its own back");
    // The start of the run that ended lets go of nothing that is left.
    assert_eq!(holder.let_go(), Some(0));
    assert_eq!(holds(&machine.runs()), ["staging"]);
    assert_eq!(staging.let_go(), Some(0));
    assert_eq!(holds(&machine.runs()), Vec::<String>::new());
}

/// A start that is ended in the instant before its worker has taken the
/// directory: what held it removes it, and the worker comes second.
#[test]
fn a_worker_started_on_a_directory_that_what_held_it_for_the_start_has_removed_is_refused_with_exit_2_and_no_stream()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let holder = machine.hold("run");
    let staged = machine.stage("run", &plan);
    assert_eq!(holder.let_go(), Some(0));
    assert!(!staged.exists());

    let (code, stdout, stderr) = machine.run_told("run", "run");

    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "");
    assert!(stderr.contains("cannot be taken"), "{stderr}");
    assert!(!records_dir(scratch.dir.path()).exists(), "no run began");
    assert!(scratch.target_holds().is_empty());
    assert_eq!(holds(&machine.runs()), Vec::<String>::new());
}

#[test]
fn what_holds_a_directory_for_a_start_refuses_a_name_that_is_taken_or_is_not_one_with_exit_2_and_nothing_on_stdout()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let first = machine.hold("taken");
    let taken = machine.stage("taken", "no plan at all");

    for told in ["taken", "..", "taken/project", "/", ""] {
        let (code, stdout, stderr) = machine.hold_refused(told);

        assert_eq!(code, Some(2), "{told:?}: {stderr}");
        assert_eq!(stdout, "", "{told:?}");
    }

    // The first start's directory is as it staged it, and still its own.
    assert_eq!(holds(&machine.runs()), ["taken"]);
    assert_eq!(holds(&taken), ["project", "secrets"]);
    assert_eq!(first.let_go(), Some(0));
    assert_eq!(holds(&machine.runs()), Vec::<String>::new());
}

/// Each flag that names a directory needs the user whose stage it is in:
/// the worker never looks for a run's directory in a stage it was not told.
#[test]
fn a_worker_and_what_holds_a_directory_told_a_name_and_no_user_s_stage_are_refused_with_exit_2_and_nothing_made_or_removed()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let staged = machine.stage("run", "no plan at all");
    let plan = staged.join("project").join("plan.lusid");
    let plan = plan.to_string_lossy();
    let root = staged.join("project");
    let root = root.to_string_lossy();

    for args in [
        vec!["--root", &root, "--plan", &plan, "--yes", "--staged", "run"],
        vec!["--hold-staged", "held"],
    ] {
        let (code, stdout, stderr) = crate::harness::read_with(scratch.dir.path(), &args);

        assert_eq!(code, Some(2), "{args:?}: {stderr}");
        assert_eq!(stdout, "", "{args:?}");
        assert!(stderr.contains("--stage-of"), "{args:?}: {stderr}");
    }

    assert!(!records_dir(scratch.dir.path()).exists(), "no run began");
    assert_eq!(holds(&machine.runs()), ["run"]);
    assert_eq!(holds(&staged), ["project", "secrets"]);
}

/// A user's stage is told only beside a directory in it: alone, it is a
/// word the worker would drop with nothing said, so the command line does
/// not read, whatever the user's name is.
#[test]
fn a_worker_told_a_user_s_stage_and_no_directory_in_it_is_refused_with_exit_2_and_nothing_made_or_removed()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    // A plan that would make something, were it run, and a run's directory
    // that nobody holds, which a run that took its own would remove.
    let staged = machine.stage("run", &one_directory_plan(&scratch.target()));

    for user in ["deploy", "../x"] {
        let (code, stdout, stderr) = machine.run_of_stage_alone("run", user);

        assert_eq!(code, Some(2), "{user:?}: {stderr}");
        assert_eq!(stdout, "", "{user:?}");
        assert!(stderr.contains("--staged"), "{user:?}: {stderr}");
        assert!(stderr.contains("--hold-staged"), "{user:?}: {stderr}");
    }

    assert!(scratch.target_holds().is_empty(), "no plan ran");
    assert!(!records_dir(scratch.dir.path()).exists(), "no run began");
    assert_eq!(holds(&scratch.dir.path().join("stage")), ["deploy"]);
    assert_eq!(holds(&machine.runs()), ["run"]);
    assert_eq!(holds(&staged), ["project", "secrets"]);
}

#[test]
fn a_read_of_the_records_is_told_of_nothing_staged() {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let staged = machine.stage("run", "no plan at all");

    let (code, _, stderr) = crate::harness::read_with(
        scratch.dir.path(),
        &["--list-runs", "--stage-of", "deploy", "--staged", "run"],
    );

    assert_eq!(code, Some(2), "{stderr}");
    assert!(staged.exists(), "{stderr}");
}
