//! A run is told the name of the managed set it keeps on its machine, as
//! `--set`, and takes no other name for it. An apply keeps the set as a
//! file in the sets' directory, which every run here is handed inside its
//! scratch directory.

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

use serde_json::{Value, json};

use crate::harness::{
    Run, SET, Scratch, declared, read_with, run_handed, run_keeping_sets_in, sets_dir,
};

/// The event a probe starts with: a run that sent none probed nothing.
pub(crate) const A_PROBE_STARTS: &str = "ResourceStatesNodeStart";

/// The file the set every run here is handed keeps, in `sets`.
pub(crate) fn set_file(sets: &Path) -> std::path::PathBuf {
    sets.join(format!("{SET}.json"))
}

/// What the set in `sets` holds, as JSON.
fn set_in(sets: &Path) -> Value {
    let text = fs::read_to_string(set_file(sets)).expect("read the set");
    serde_json::from_str(&text).expect("the set is JSON")
}

/// The names of what `dir` holds, in order.
pub(crate) fn names_in(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .expect("read the directory")
        .map(|entry| {
            entry
                .expect("read an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

/// The permission bits of what stands at `path`.
fn mode_of(path: &Path) -> u32 {
    fs::metadata(path).expect("look at the path").mode() & 0o7777
}

/// Assert that `run` was refused its set before any probe, by a message
/// that holds each of `named`, and that the plan made nothing.
pub(crate) fn assert_refused_before_any_probe(run: &Run, scratch: &Scratch, named: &[&str]) {
    assert_eq!(run.code, Some(2), "{run}");
    assert!(run.events_named(A_PROBE_STARTS).is_empty(), "{run}");
    let ended = run.events_named("RunEnded");
    let message = ended[0]["Failed"]["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("the run failed with a message: {run}"));
    for named in named {
        assert!(message.contains(named), "{named:?} is named: {message}");
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);
}

/// A plan that probes one directory under `target`.
pub(crate) fn probing_plan(target: &std::path::Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "made"
    params:
      state: "present"
      path: "{}/made"
"#,
        target.display()
    )
}

/// A run's set is told apart from another description's by its name
/// alone, so a worker handed none names `--set` and writes no stream, a
/// run that only parses among them.
#[test]
fn a_run_handed_no_set_is_refused_by_name() {
    let scratch = Scratch::new();
    let plan = probing_plan(&scratch.target());
    let dir = scratch.dir.path();
    let system: Value = serde_json::from_str(&declared()).expect("the facts are JSON");

    for args in [&["--parse-only"][..], &["--preview"][..], &["--yes"][..]] {
        let (code, stdout, stderr) = run_handed(dir, &plan, Some(&system), None, args);

        assert_eq!(code, Some(2), "{args:?}: {stderr}");
        assert_eq!(stdout, "", "{args:?}");
        assert!(
            stderr.contains("--set is not given, and every run takes it"),
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);

    // The same apply, handed a set, runs.
    let (code, _, stderr) = run_handed(dir, &plan, Some(&system), Some(SET), &["--yes"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(scratch.target_holds(), ["made"]);
}

/// A name that is not one word of an id's alphabet would be no one file's
/// name in the sets' directory: every run is refused it, with the name,
/// and writes no stream.
#[test]
fn a_run_handed_a_set_off_an_id_s_alphabet_is_refused_with_the_name() {
    let scratch = Scratch::new();
    let plan = probing_plan(&scratch.target());
    let dir = scratch.dir.path();
    let system: Value = serde_json::from_str(&declared()).expect("the facts are JSON");

    for name in ["../wormfarm", "Wormfarm", "worm.farm", ""] {
        for args in [&["--parse-only"][..], &["--preview"][..], &["--yes"][..]] {
            let (code, stdout, stderr) = run_handed(dir, &plan, Some(&system), Some(name), args);

            assert_eq!(code, Some(2), "{name:?} {args:?}: {stderr}");
            assert_eq!(stdout, "", "{name:?} {args:?}");
            assert!(
                stderr.contains(&format!("{name:?} is no set's name")),
                "{name:?} {args:?}: {stderr}"
            );
        }
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);
}

/// A read of the records is no run, and keeps no set: it takes no `--set`.
#[test]
fn a_read_of_the_records_takes_no_set() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();

    let (code, stdout, stderr) = read_with(dir, &["--list-runs", "--set", SET]);
    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "");
    assert!(stderr.contains("--set"), "{stderr}");
}

/// The harness hands every run it starts a directory inside its scratch
/// directory for its sets, so no test reads or writes the machine's own
/// `/var/lib/lusid/sets`: an apply's set is there.
#[test]
fn a_run_this_harness_starts_is_handed_a_scratch_directory_for_its_sets() {
    let scratch = Scratch::new();
    let sets = sets_dir(scratch.dir.path());
    assert!(!sets.exists());

    scratch.apply(&probing_plan(&scratch.target()));

    assert_eq!(names_in(&sets), [format!("{SET}.json")]);
}

/// A set opens with its version, says the name the run asked by and the
/// plan file that wrote it, and names no machine. The worker makes the
/// directory for its user to write and everyone to read, and the set so
/// too, whatever the umask.
#[test]
fn after_an_apply_the_set_says_its_version_the_name_it_was_asked_by_and_the_plan_file_s_name() {
    let scratch = Scratch::new();
    let sets = sets_dir(scratch.dir.path());

    let run = scratch.run_under_umask(&probing_plan(&scratch.target()), &["--yes"], "000");

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        set_in(&sets),
        json!({"version": 1, "name": SET, "plan": "plan.lusid"})
    );
    let text = fs::read_to_string(set_file(&sets)).expect("read the set");
    assert!(text.starts_with(r#"{"version":1,"#), "{text}");
    assert_eq!(mode_of(&sets), 0o755);
    assert_eq!(mode_of(&set_file(&sets)), 0o644);
    // The file the writer wrote the set into is gone, and it left no lock.
    assert_eq!(names_in(&sets), [format!("{SET}.json")]);
}

/// The plan file a set names is the one that last wrote it: an apply of
/// another plan file under the same name writes its own over it.
#[test]
fn an_apply_of_a_second_plan_file_under_the_same_name_leaves_the_set_holding_the_second_file_s_name()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let sets = sets_dir(dir);
    let plan = probing_plan(&scratch.target());
    scratch.apply(&plan);
    assert_eq!(set_in(&sets)["plan"], "plan.lusid");

    let run = run_keeping_sets_in(dir, &sets, "other.lusid", &plan, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        set_in(&sets),
        json!({"version": 1, "name": SET, "plan": "other.lusid"})
    );
}

/// A preview reads the set and makes nothing: no directory where there is
/// none, and no write of a set that is there.
#[test]
fn a_preview_writes_no_set_and_makes_no_directory() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let sets = sets_dir(dir);
    let plan = probing_plan(&scratch.target());

    scratch.preview(&plan);
    assert!(!sets.exists(), "a preview made {sets:?}");

    // Of another plan file than the one the set names: the set stays.
    scratch.apply(&plan);
    let run = run_keeping_sets_in(dir, &sets, "other.lusid", &plan, &["--preview"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(set_in(&sets)["plan"], "plan.lusid");
    assert_eq!(names_in(&sets), [format!("{SET}.json")]);
}

/// A set that does not read, one of a version this worker does not know
/// and one that says another name are each refused by name, by an apply
/// and by a preview, and never read as no set: nothing is probed, and the
/// file stays as it was.
#[test]
fn a_set_that_cannot_be_read_and_one_that_says_another_name_each_refuse_the_run_before_any_probe() {
    let another = json!({"version": 1, "name": "another", "plan": "plan.lusid"}).to_string();
    let newer = json!({"version": 2, "name": SET, "plan": "plan.lusid", "more": []}).to_string();
    let cases = [
        ("not a set", "does not read as a set"),
        (another.as_str(), r#"says it is the set "another""#),
        (newer.as_str(), "is of version 2"),
    ];
    for (text, why) in cases {
        for args in [&["--yes"][..], &["--preview"][..]] {
            let scratch = Scratch::new();
            let sets = sets_dir(scratch.dir.path());
            fs::create_dir(&sets).expect("make the sets' directory");
            fs::set_permissions(&sets, fs::Permissions::from_mode(0o755)).expect("set its mode");
            fs::write(set_file(&sets), text).expect("write the set");
            fs::set_permissions(set_file(&sets), fs::Permissions::from_mode(0o644))
                .expect("set its mode");

            let run = scratch.run(&probing_plan(&scratch.target()), args);

            let path = set_file(&sets);
            let named = [path.to_str().expect("a scratch path is UTF-8"), why];
            assert_refused_before_any_probe(&run, &scratch, &named);
            assert_eq!(fs::read_to_string(&path).expect("read the set"), text);
            assert_eq!(names_in(&sets), [format!("{SET}.json")], "{args:?}");
        }
    }
}

/// A set says what a removal may delete, so a sets' directory that
/// another user can write is refused by name, and so is a set's file that
/// one can: whoever could write it could have written the set.
#[test]
fn a_sets_directory_that_another_user_can_write_is_refused_by_name() {
    for (dir_mode, set_mode, why) in [
        (0o757, None, "is not one that uid"),
        (0o775, None, "is not one that uid"),
        (0o755, Some(0o664), "is not a file that uid"),
    ] {
        for args in [&["--yes"][..], &["--preview"][..]] {
            let scratch = Scratch::new();
            let sets = sets_dir(scratch.dir.path());
            fs::create_dir(&sets).expect("make the sets' directory");
            fs::set_permissions(&sets, fs::Permissions::from_mode(dir_mode)).expect("set its mode");
            let mut named = vec![sets.to_str().expect("a scratch path is UTF-8"), why];
            let mode = format!("its mode is {:o}", set_mode.unwrap_or(dir_mode));
            named.push(&mode);
            if let Some(set_mode) = set_mode {
                let set = json!({"version": 1, "name": SET, "plan": "plan.lusid"});
                fs::write(set_file(&sets), set.to_string()).expect("write the set");
                fs::set_permissions(set_file(&sets), fs::Permissions::from_mode(set_mode))
                    .expect("set its mode");
            }

            let run = scratch.run(&probing_plan(&scratch.target()), args);

            assert_refused_before_any_probe(&run, &scratch, &named);
        }
    }
}

/// A link where the sets' directory would stand leads where whoever made
/// it chose, and is refused as no real directory, with nothing made
/// behind it.
#[test]
fn a_link_in_the_place_of_the_sets_directory_is_refused_by_name() {
    let scratch = Scratch::new();
    let sets = sets_dir(scratch.dir.path());
    let behind = scratch.dir.path().join("behind");
    fs::create_dir(&behind).expect("make the directory behind the link");
    fs::set_permissions(&behind, fs::Permissions::from_mode(0o755)).expect("set its mode");
    std::os::unix::fs::symlink(&behind, &sets).expect("make the link");

    let run = scratch.run(&probing_plan(&scratch.target()), &["--yes"]);

    let named = [
        sets.to_str().expect("a scratch path is UTF-8"),
        "is no real directory",
    ];
    assert_refused_before_any_probe(&run, &scratch, &named);
    assert_eq!(names_in(&behind), [] as [&str; 0]);
}

/// A run that is refused before its first probe leaves no set: a plan
/// error makes no directory.
#[test]
fn a_run_that_ends_as_a_plan_error_makes_no_set() {
    let scratch = Scratch::new();
    let sets = sets_dir(scratch.dir.path());

    let run = scratch.run(
        "name: \"scratch\"\nversion: \"0.1.0\"\nsetup: 1\n",
        &["--yes"],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(!sets.exists(), "a refused run made {sets:?}");
}
