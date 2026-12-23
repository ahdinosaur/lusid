//! A run that was staged a directory of its own gives it back itself: the
//! worker removes it at the run's end, however the run ended, and removes
//! nothing that is not a run's directory in the stage beside it. A start
//! holds the directory from its making, and one nobody holds is removed:
//! by what held it for the start, or by the next run to begin.
//!
//! A worker built for Windows refuses a staged directory by name, so a
//! test whose worker takes one, or holds one for a start, is Unix's, and
//! so is a test that makes a link. What every system builds is a command
//! line the worker refuses before it looks for any directory. Such a
//! test may still stage one, which is plain files a test writes.

use std::{fs, path::Path};

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use serde_json::json;

use crate::harness::{Machine, Scratch, in_a_plan, records_dir};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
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
      path: {}
"#,
        in_a_plan(&target.join("made"))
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

// Rests on a run's staged directory, which a worker built for Windows
// refuses by name.
#[cfg(unix)]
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
    // approved the making of is there already. The preview is of the
    // same plan, in a scratch directory of its own with no set: a plan
    // that named nothing the machine's set records as made would be
    // refused for that first.
    let other = Scratch::new();
    fs::remove_dir(scratch.target().join("made")).expect("change the scratch target");
    let approved = change_set(&other.preview(&plan)).to_string();
    fs::create_dir(scratch.target().join("made")).expect("change the scratch target");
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

/// Every file under `dir`, by its place there, with its bytes, or for a
/// symlink the link's text.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn files_under(dir: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &Path, top: &Path, found: &mut Vec<(String, Vec<u8>)>) {
        for entry in fs::read_dir(dir).expect("read the directory") {
            let path = entry.expect("read an entry").path();
            let place = path.strip_prefix(top).expect("under the top");
            let place = place.to_string_lossy().into_owned();
            let kind = fs::symlink_metadata(&path).expect("read the entry");
            if kind.is_symlink() {
                let text = fs::read_link(&path).expect("read the link");
                found.push((place, text.to_string_lossy().into_owned().into_bytes()));
            } else if kind.is_dir() {
                found.push((place, Vec::new()));
                walk(&path, top, found);
            } else {
                found.push((place, fs::read(&path).expect("read the file")));
            }
        }
    }
    let mut found = Vec::new();
    walk(dir, dir, &mut found);
    found.sort();
    found
}

/// A plan with one `linked` item for each of `modules`, `"file"` or
/// `"directory"`: its link is `target/<module>`, and its source the file
/// or the directory of the project that [`write_project`] writes. The
/// first item's `source` is on line 9.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn linked_plan(modules: &[&str], target: &Path) -> String {
    let mut plan =
        String::from("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n");
    for module in modules {
        let source = match *module {
            "file" => "./files/motd",
            _ => "./files/nvim",
        };
        plan.push_str(&format!(
            r#"  - module: "@resource/{module}"
    id: "{module}"
    params:
      state: "linked"
      source: "{source}"
      path: "{target}/{module}"
"#,
            target = target.display()
        ));
    }
    plan
}

/// Write a project at `project`: `plan` as its plan file, and the file
/// and the directory a [`linked_plan`] reads.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn write_project(project: &Path, plan: &str) {
    fs::create_dir_all(project.join("files/nvim")).expect("make the project");
    fs::write(project.join("files/motd"), "hello\n").expect("write a source");
    fs::write(project.join("files/nvim/init.lua"), "-- init\n").expect("write a source");
    fs::write(project.join("plan.lusid"), plan).expect("write the plan file");
}

/// A run in a dev VM that mounts the project is told the project where
/// it stands, as `--root`, and the directory that was staged for the run
/// alone, which holds its secrets and its change set and nothing of the
/// project. It removes that directory at its end, and no file under
/// `--root`. A `linked` item's link leads into `--root`, so it reads its
/// source once the run has ended, and a second run finds it as wanted.
// Rests on a run's staged directory, which a worker built for Windows
// refuses by name, and on a link.
#[cfg(unix)]
#[test]
fn a_worker_told_a_root_outside_its_run_s_directory_removes_that_directory_at_the_run_s_end_and_leaves_every_file_under_the_root()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let mount = scratch.dir.path().join("mount");
    let target = scratch.target();
    write_project(&mount, &linked_plan(&["file", "directory"], &target));
    let before = files_under(&mount);

    let staged = machine.stage_beside_a_mount("first");
    let run = machine.run_over_a_mount("first", &mount, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded = |had_changes: bool| json!({ "Succeeded": { "had_changes": had_changes } });
    assert_eq!(run.events_named("RunEnded"), [&succeeded(true)], "{run}");
    assert!(!staged.exists(), "{run}");
    assert_eq!(holds(&machine.runs()), [""; 0], "{run}");
    assert_eq!(files_under(&mount), before, "{run}");
    // Each link leads into the root, which is there after the run.
    let link = |name: &str| fs::read_link(target.join(name)).expect("read the link");
    assert_eq!(link("file"), mount.join("files/motd"), "{run}");
    assert_eq!(link("directory"), mount.join("files/nvim"), "{run}");
    let through = |place: &str| fs::read_to_string(target.join(place)).ok();
    assert_eq!(through("file").as_deref(), Some("hello\n"), "{run}");
    assert_eq!(through("directory/init.lua").as_deref(), Some("-- init\n"));

    let staged = machine.stage_beside_a_mount("second");
    let run = machine.run_over_a_mount("second", &mount, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(run.events_named("RunEnded"), [&succeeded(false)], "{run}");
    assert!(!staged.exists(), "{run}");
    assert_eq!(files_under(&mount), before, "{run}");
}

/// A run that was staged a copy of the project removes the copy at its
/// end, so a link into it would lead to nothing. Such a run ends at a
/// `linked` item as a mistake in the plan, before it probes or changes
/// anything, and its directory is given back as after any run.
// Rests on a run's staged directory, which a worker built for Windows
// refuses by name, and on a link.
#[cfg(unix)]
#[test]
fn a_staged_apply_of_a_plan_with_a_linked_file_ends_as_failed_with_an_error_that_names_the_item_s_path_and_sourced_and_makes_no_link()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let target = scratch.target();
    let staged = machine.stage("run", "");
    write_project(&staged.join("project"), &linked_plan(&["file"], &target));

    let run = machine.run("run", &["--yes"]);

    assert_eq!(run.code, Some(1), "{run}");
    let ended = run.events_named("RunEnded");
    let error = &ended[0]["Failed"]["error"];
    // Placed where the plan writes the source: line 9 of the plan file.
    assert_eq!(error["kind"], "HostPath", "{run}");
    assert_eq!(error["file"], "plan.lusid", "{run}");
    assert_eq!(error["span"]["start"]["line"], 9, "{run}");
    let message = error["message"].as_str().expect("the error has a message");
    let link = target.join("file");
    assert!(message.contains(&link.display().to_string()), "{run}");
    assert!(message.contains(r#"state: "sourced""#), "{run}");
    assert!(scratch.target_holds().is_empty(), "{run}");
    assert_eq!(
        run.events_named("ResourceStatesNodeStart"),
        [""; 0],
        "{run}"
    );
    assert!(!staged.exists(), "{run}");
}

// Rests on a run's staged directory, which a worker built for Windows
// refuses by name, and on a link.
#[cfg(unix)]
#[test]
fn a_staged_run_of_a_plan_with_a_linked_item_ends_as_failed_for_a_directory_as_for_a_file_and_in_a_preview_and_a_parse_as_in_an_apply()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let target = scratch.target();

    for module in ["file", "directory"] {
        for mode in ["--yes", "--preview", "--parse-only"] {
            let start = format!("{module}{mode}");
            let staged = machine.stage(&start, "");
            write_project(&staged.join("project"), &linked_plan(&[module], &target));

            let run = machine.run(&start, &[mode]);

            assert_eq!(run.code, Some(1), "{start}: {run}");
            let ended = run.events_named("RunEnded");
            let error = &ended[0]["Failed"]["error"];
            assert_eq!(error["kind"], "HostPath", "{start}: {run}");
            let message = error["message"].as_str().expect("the error has a message");
            let link = target.join(module).display().to_string();
            assert!(message.contains(&link), "{start}: {run}");
            assert!(
                message.contains(&format!("@resource/{module}")),
                "{start}: {run}"
            );
            assert!(message.contains(r#"state: "sourced""#), "{start}: {run}");
            assert!(scratch.target_holds().is_empty(), "{start}: {run}");
            assert_eq!(run.events_named("ChangeSet"), [""; 0], "{start}: {run}");
            assert_eq!(
                run.events_named("ResourceStatesNodeStart"),
                [""; 0],
                "{start}: {run}"
            );
            assert!(!staged.exists(), "{start}: {run}");
        }
    }
}

/// The same plan on the machine `lusid` runs on: the worker is told of
/// nothing staged, the project stays, and each link is made.
// Rests on a link, which a worker built for Windows makes none of.
#[cfg(unix)]
#[test]
fn a_run_of_a_plan_with_a_linked_file_and_a_linked_directory_that_is_told_of_nothing_staged_makes_each_link()
 {
    let scratch = Scratch::where_a_program_runs();
    let project = scratch.dir.path().join("project");
    let target = scratch.target();
    write_project(&project, &linked_plan(&["file", "directory"], &target));

    let run = crate::harness::run_worker_at(
        scratch.dir.path(),
        &project,
        &project.join("plan.lusid"),
        &["--yes"],
    );

    assert_eq!(run.code, Some(0), "{run}");
    let link = |name: &str| fs::read_link(target.join(name)).expect("read the link");
    assert_eq!(link("file"), project.join("files/motd"), "{run}");
    assert_eq!(link("directory"), project.join("files/nvim"), "{run}");
}

// Rests on a run's staged directory, which a worker built for Windows
// refuses by name, and on a link.
#[cfg(unix)]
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
// Rests on a run's staged directory and on what holds one for a start,
// each of which a worker built for Windows refuses by name.
#[cfg(unix)]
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
// Rests on a run's staged directory and on what holds one for a start,
// each of which a worker built for Windows refuses by name.
#[cfg(unix)]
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

// Rests on a run's staged directory and on what holds one for a start,
// each of which a worker built for Windows refuses by name.
#[cfg(unix)]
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
