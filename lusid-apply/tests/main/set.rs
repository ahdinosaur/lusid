//! A run is told the name of the managed set it keeps on its machine, as
//! `--set`, and takes no other name for it. An apply keeps the set as a
//! file in the sets' directory, which every run here is handed inside its
//! scratch directory. On Windows that is the machine's, and a run here
//! is a standard user's, whose set lies under its state directory: a
//! test reads the set at [`sets_of_a_run`].
//!
//! A test's plan is of a `directory` under its scratch target, written
//! into the plan as the machine spells it ([`probing_plan`]), so every
//! system the worker is built for runs it. A test of a mode or of a link
//! is Unix's: what holds a sets' directory on Windows has its tests in
//! `windows_tests` of the worker's own `set` module. A test of a worker
//! that is not root and keeps the machine's set is Linux's.

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::harness::{
    Run, SET, Scratch, declared, in_a_plan, read_with, run_handed, run_keeping_sets_in, sets_dir,
    sets_in, sets_of_a_run,
};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::harness::{ScratchVarLib, Who, grants_root};

/// The event a probe starts with: a run that sent none probed nothing.
pub(crate) const A_PROBE_STARTS: &str = "ResourceStatesNodeStart";

/// The file the set every run here is handed keeps, in `sets`.
pub(crate) fn set_file(sets: &Path) -> PathBuf {
    sets.join(format!("{SET}.json"))
}

/// What the set in `sets` holds, as JSON.
fn set_in(sets: &Path) -> Value {
    let text = fs::read_to_string(set_file(sets)).expect("read the set");
    serde_json::from_str(&text).expect("the set is JSON")
}

/// Everything `set` says but its entries, which it holds: so a set that
/// says one thing more, as a machine's name, differs.
fn said_beside_its_entries(mut set: Value) -> Value {
    let said = set.as_object_mut().expect("a set is an object");
    let entries = said.remove("entries").expect("a set holds its entries");
    assert!(entries.is_array(), "{entries}");
    set
}

/// The files of `dir`, each by its name with its bytes, in the names'
/// order. Over a sets' directory on Windows that is with the file a
/// writer holds its lock on, which the first apply makes: two readings
/// compare only where both are after it.
pub(crate) fn files_in(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let read = |name: String| {
        let holds = fs::read(dir.join(&name)).expect("read the file");
        (name, holds)
    };
    names_in(dir).into_iter().map(read).collect()
}

/// The names of what `dir` holds, in order. [`sets_in`] is the one for a
/// sets' directory, which leaves out a writer's lock file on Windows.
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
// Used by tests that rest on Unix alone.
#[cfg(unix)]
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
pub(crate) fn probing_plan(target: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "made"
    params:
      state: "present"
      path: {}
"#,
        in_a_plan(&target.join("made"))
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
/// directory for the machine's sets, and its state directory there too,
/// so no test reads or writes this machine's own, `/var/lib/lusid/sets`
/// on Linux: an apply's set is inside the scratch directory, whichever
/// of the two its side keeps it in.
#[test]
fn a_run_this_harness_starts_is_handed_a_scratch_directory_for_its_sets() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    assert!(!sets.exists());

    scratch.apply(&probing_plan(&scratch.target()));

    assert_eq!(sets_in(&sets), [format!("{SET}.json")]);
}

/// A set opens with its version, says the name the run asked by and the
/// plan file that wrote it, and names no machine.
#[test]
fn after_an_apply_the_set_says_its_version_the_name_it_was_asked_by_and_the_plan_file_s_name() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());

    scratch.apply(&probing_plan(&scratch.target()));

    assert_eq!(
        said_beside_its_entries(set_in(&sets)),
        json!({"version": 7, "name": SET, "plan": "plan.lusid"})
    );
    let text = fs::read_to_string(set_file(&sets)).expect("read the set");
    assert!(text.starts_with(r#"{"version":7,"#), "{text}");
    // The file the writer wrote the set into is gone.
    assert_eq!(sets_in(&sets), [format!("{SET}.json")]);
}

/// The worker makes the sets' directory for its user to write and
/// everyone to read, and the set so too, whatever the umask.
// Rests on a mode and a umask, which Unix alone has.
#[cfg(unix)]
#[test]
fn whatever_the_umask_an_apply_leaves_the_set_and_its_directory_for_their_owner_alone_to_write() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());

    let run = scratch.run_under_umask(&probing_plan(&scratch.target()), &["--yes"], "000");

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(mode_of(&sets), 0o755);
    assert_eq!(mode_of(&set_file(&sets)), 0o644);
    assert_eq!(sets_in(&sets), [format!("{SET}.json")]);
}

/// The plan file a set names is the one that last wrote it: an apply of
/// another plan file under the same name writes its own over it.
#[test]
fn an_apply_of_a_second_plan_file_under_the_same_name_leaves_the_set_holding_the_second_file_s_name()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let sets = sets_of_a_run(dir);
    let plan = probing_plan(&scratch.target());
    scratch.apply(&plan);
    assert_eq!(set_in(&sets)["plan"], "plan.lusid");

    let run = run_keeping_sets_in(dir, &sets_dir(dir), "other.lusid", &plan, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(set_in(&sets)["plan"], "other.lusid");
}

/// A preview reads the set and makes nothing: no directory where there is
/// none, and no write of a set that is there.
#[test]
fn a_preview_writes_no_set_and_makes_no_directory() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let sets = sets_of_a_run(dir);
    let plan = probing_plan(&scratch.target());

    scratch.preview(&plan);
    assert!(!sets.exists(), "a preview made {sets:?}");

    // Of another plan file than the one the set names: the set stays.
    scratch.apply(&plan);
    let run = run_keeping_sets_in(dir, &sets_dir(dir), "other.lusid", &plan, &["--preview"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(set_in(&sets)["plan"], "plan.lusid");
    assert_eq!(sets_in(&sets), [format!("{SET}.json")]);
}

/// The event by which a run says that its set names another plan file
/// than its own.
pub(crate) const ANOTHER_PLAN: &str = "SetNamesAnotherPlan";

/// Where the first event of `name` stands among the events of `run`.
fn place_of(run: &Run, name: &str) -> usize {
    let found = run
        .events
        .iter()
        .position(|event| event.get(name).is_some());
    found.unwrap_or_else(|| panic!("the run wrote the event {name}: {run}"))
}

/// A preview of a second plan file under the first one's set name says
/// so, with both names, before its first probe: the one tell of a name
/// that two descriptions were given alike, and of a plan file that moved.
/// It refuses nothing and changes nothing in the set, and the run ends as
/// a preview does, with its change set after the event.
#[test]
fn a_preview_of_a_second_plan_file_under_the_first_one_s_set_name_says_so_with_both_names_before_its_first_probe()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let sets = sets_of_a_run(dir);
    let plan = probing_plan(&scratch.target());
    scratch.apply(&plan);
    let before = fs::read_to_string(set_file(&sets)).expect("read the set");
    fs::remove_dir(scratch.target().join("made")).expect("remove what the apply made");

    let run = run_keeping_sets_in(dir, &sets_dir(dir), "other.lusid", &plan, &["--preview"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.events_named(ANOTHER_PLAN),
        [&json!({"set": SET, "named": "plan.lusid", "plan": "other.lusid"})],
        "{run}"
    );
    let said = place_of(&run, ANOTHER_PLAN);
    assert!(said < place_of(&run, A_PROBE_STARTS), "{run}");
    assert!(said < place_of(&run, "ChangeSet"), "{run}");
    assert_eq!(
        run.events.last(),
        Some(&json!({"RunEnded": {"Succeeded": {"had_changes": false}}})),
        "{run}"
    );
    assert_eq!(
        fs::read_to_string(set_file(&sets)).expect("read the set"),
        before
    );
    assert_eq!(sets_in(&sets), [format!("{SET}.json")]);
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);
}

/// An apply of a second plan file under the first one's set name says so
/// too, before its first probe, and goes on: the set names its plan file
/// from then on, so the next run of that file says nothing.
#[test]
fn an_apply_of_a_second_plan_file_under_the_first_one_s_set_name_says_so_and_goes_on() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let sets = sets_of_a_run(dir);
    let plan = probing_plan(&scratch.target());
    scratch.apply(&plan);

    let run = run_keeping_sets_in(dir, &sets_dir(dir), "other.lusid", &plan, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.events_named(ANOTHER_PLAN),
        [&json!({"set": SET, "named": "plan.lusid", "plan": "other.lusid"})],
        "{run}"
    );
    assert!(
        place_of(&run, ANOTHER_PLAN) < place_of(&run, A_PROBE_STARTS),
        "{run}"
    );
    assert_eq!(set_in(&sets)["plan"], "other.lusid");

    let again = run_keeping_sets_in(dir, &sets_dir(dir), "other.lusid", &plan, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    assert!(again.events_named(ANOTHER_PLAN).is_empty(), "{again}");
}

/// A run with no set has no plan file's name to differ from, and a run
/// whose set names its own plan file has none that differs: neither a
/// preview nor an apply of either says anything of another plan file.
#[test]
fn a_run_with_no_set_and_a_run_whose_set_names_its_own_plan_file_each_say_nothing_of_another() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = probing_plan(&scratch.target());

    // No set: the preview makes none, so the apply after it has none too.
    assert!(!sets.exists());
    for args in [&["--preview"][..], &["--yes"][..]] {
        let run = scratch.run(&plan, args);
        assert_eq!(run.code, Some(0), "{args:?}: {run}");
        assert!(run.events_named(ANOTHER_PLAN).is_empty(), "{args:?}: {run}");
    }

    // The set that apply left names this plan file.
    assert_eq!(set_in(&sets)["plan"], "plan.lusid");
    for args in [&["--preview"][..], &["--yes"][..]] {
        let run = scratch.run(&plan, args);
        assert_eq!(run.code, Some(0), "{args:?}: {run}");
        assert!(run.events_named(ANOTHER_PLAN).is_empty(), "{args:?}: {run}");
    }
}

/// A set that does not read, one of a version this worker does not know
/// and one that says another name are each refused by name, by an apply
/// and by a preview, and never read as no set: nothing is probed, and the
/// file stays as it was.
#[test]
fn a_set_that_cannot_be_read_and_one_that_says_another_name_each_refuse_the_run_before_any_probe() {
    let another = json!({"version": 1, "name": "another", "plan": "plan.lusid"}).to_string();
    let newer = json!({"version": 8, "name": SET, "plan": "plan.lusid", "more": []}).to_string();
    let cases = [
        ("not a set", "does not read as a set"),
        (another.as_str(), r#"says it is the set "another""#),
        (newer.as_str(), "is of version 8"),
    ];
    for (text, why) in cases {
        for args in [&["--yes"][..], &["--preview"][..]] {
            let scratch = Scratch::new();
            let sets = sets_of_a_run(scratch.dir.path());
            fs::create_dir_all(&sets).expect("make the sets' directory");
            fs::write(set_file(&sets), text).expect("write the set");
            // Whatever the umask: what another user can write is refused
            // for that. On Windows each takes its list from the scratch
            // directory, which is the user's own.
            #[cfg(unix)]
            for (path, mode) in [(sets.clone(), 0o755), (set_file(&sets), 0o644)] {
                fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set its mode");
            }

            let run = scratch.run(&probing_plan(&scratch.target()), args);

            let path = set_file(&sets);
            let named = [path.to_str().expect("a scratch path is UTF-8"), why];
            assert_refused_before_any_probe(&run, &scratch, &named);
            assert_eq!(fs::read_to_string(&path).expect("read the set"), text);
            assert_eq!(sets_in(&sets), [format!("{SET}.json")], "{args:?}");
        }
    }
}

/// A set says what a removal may delete, so a sets' directory that
/// another user can write is refused by name, and so is a set's file that
/// one can: whoever could write it could have written the set.
// Rests on a mode, which Unix alone has.
#[cfg(unix)]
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
// Rests on a link, which the worker's tests make on Unix alone.
#[cfg(unix)]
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
    let sets = sets_of_a_run(scratch.dir.path());

    let run = scratch.run(
        "name: \"scratch\"\nversion: \"0.1.0\"\nsetup: 1\n",
        &["--yes"],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(!sets.exists(), "a refused run made {sets:?}");
}

/// What a machine's `/var/lib` holds once an apply has kept the set every
/// run here is handed: the two directories and the set, each root's, for
/// root to write and everyone to read ([`ScratchVarLib::var_lib_holds`]).
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub(crate) fn the_set_as_root_s() -> Vec<String> {
    vec![
        "lusid 0:0 755".to_owned(),
        "lusid/sets 0:0 755".to_owned(),
        format!("lusid/sets/{SET}.json 0:0 644"),
    ]
}

/// Where a machine of this system keeps its sets: what a refusal names.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
fn the_machine_s_sets() -> String {
    let os = lusid_system::OsKind::BUILT_FOR;
    lusid_apply::machines_sets_dir(os, |name| std::env::var(name))
        .expect("this machine says where its sets lie")
        .display()
        .to_string()
}

/// The set every run here is handed, on a machine: what a refusal names.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub(crate) fn the_machine_s_set() -> String {
    format!("{}/{SET}.json", the_machine_s_sets())
}

/// The message a run failed with.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub(crate) fn failed_with(run: &Run) -> &str {
    run.events_named("RunEnded")[0]["Failed"]["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("the run failed with a message: {run}"))
}

/// A person who is not root applies on their own machine, handed no
/// `--sets`, and the set is still root's: the worker starts itself as
/// root under `sudo` to make the directories and write the set, whatever
/// its own umask, and changes what its plan names as itself. It reads
/// the set a first apply left itself, and has it written as root again.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn an_apply_by_a_worker_that_is_not_root_leaves_a_set_that_is_root_s_at_0644_in_directories_at_0755()
 {
    let machine = ScratchVarLib::new();
    let target = machine.dir_of("worker").join("target");
    let plan = probing_plan(&target);

    let run = machine.run(
        "worker",
        Who::NotRoot,
        &plan,
        &["--yes"],
        &grants_root(),
        &[],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(machine.var_lib_holds(), the_set_as_root_s(), "{run}");
    let set: Value = serde_json::from_str(&machine.read(&format!("lusid/sets/{SET}.json")))
        .expect("the set is JSON");
    assert_eq!(
        said_beside_its_entries(set),
        json!({"version": 7, "name": SET, "plan": "plan.lusid"})
    );
    // The plan's own change is the worker's, and no doing of root's: the
    // test's user, which the worker ran as, owns what it made.
    let made = fs::metadata(target.join("made")).expect("the plan's directory is made");
    let own = fs::metadata("/proc/self").expect("read this process's own entry in /proc");
    assert_eq!(made.uid(), own.uid());

    let again = machine.run(
        "worker",
        Who::NotRoot,
        &plan,
        &["--yes"],
        &grants_root(),
        &[],
    );
    assert_eq!(again.code, Some(0), "{again}");
    assert_eq!(machine.var_lib_holds(), the_set_as_root_s(), "{again}");
}

/// A `sudo` that grants nobody anything, as where the user may not use
/// it at all.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const REFUSES_EVERY_COMMAND: &str = "#!/bin/sh
echo 'lusid-test-user is not in the sudoers file.' >&2
exit 1
";

/// A `sudo` that grants the command a run authenticates with, `true`, and
/// refuses every other, as where the machine's sudoers grants the user a
/// list of commands.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const REFUSES_ALL_BUT_TRUE: &str = "#!/bin/sh
[ \"$2\" = true ] && exit 0
echo 'Sorry, user lusid-test-user is not allowed to execute that as root.' >&2
exit 1
";

/// An apply whose set cannot be kept does not go on: where `sudo` grants
/// a worker that is not root nothing, or not the start that keeps its
/// set, the apply ends before any probe, by a message that names the
/// sets' directory and holds what `sudo` said, and makes nothing. A
/// preview there needs no root: it reads the set, where there is none and
/// where root's apply left one, and runs.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn where_sudo_is_refused_an_apply_by_a_worker_that_is_not_root_ends_before_any_probe_and_names_the_directory_and_a_preview_there_runs()
 {
    for (sudo, said) in [
        (REFUSES_EVERY_COMMAND, "is not in the sudoers file"),
        (
            REFUSES_ALL_BUT_TRUE,
            "is not allowed to execute that as root",
        ),
    ] {
        let machine = ScratchVarLib::new();
        let target = machine.dir_of("worker").join("target");
        let plan = probing_plan(&target);

        let refused = machine.run("worker", Who::NotRoot, &plan, &["--yes"], sudo, &[]);

        assert_eq!(refused.code, Some(2), "{refused}");
        assert!(refused.events_named(A_PROBE_STARTS).is_empty(), "{refused}");
        let message = failed_with(&refused);
        let road_out = "`side = \"user\"` in the machine's entry";
        let sets = the_machine_s_sets();
        for named in [sets.as_str(), "is root's alone to write", road_out, said] {
            assert!(message.contains(named), "{named:?} is named: {message}");
        }
        assert_eq!(names_in(&target), [] as [&str; 0], "{refused}");
        assert_eq!(machine.var_lib_holds(), [] as [&str; 0], "{refused}");

        let previewed = machine.run("worker", Who::NotRoot, &plan, &["--preview"], sudo, &[]);
        assert_eq!(previewed.code, Some(0), "{previewed}");
        assert_eq!(previewed.events_named(A_PROBE_STARTS).len(), 1);
        assert_eq!(machine.var_lib_holds(), [] as [&str; 0], "{previewed}");

        // Beside a set that root's own apply left: the preview reads it,
        // and the refused apply leaves it as it was.
        // Root's apply finds its directory there, so its set records
        // nothing as made: the worker's plan names none of the set's
        // keys, and a plan that named no made key would be refused.
        let root_s_target = machine.dir_of("root").join("target");
        fs::create_dir(root_s_target.join("made")).expect("make what root's apply finds");
        let root_s = probing_plan(&root_s_target);
        let kept = machine.run("root", Who::Root, &root_s, &["--yes"], sudo, &[]);
        assert_eq!(kept.code, Some(0), "{kept}");
        for (args, code) in [(&["--preview"][..], 0), (&["--yes"][..], 2)] {
            let run = machine.run("worker", Who::NotRoot, &plan, args, sudo, &[]);
            assert_eq!(run.code, Some(code), "{args:?}: {run}");
            assert_eq!(machine.var_lib_holds(), the_set_as_root_s(), "{args:?}");
        }
        assert_eq!(names_in(&target), [] as [&str; 0]);
    }
}

/// Where the plan has a step under `sudo` of its own, an apply that
/// `sudo` grants nothing ends before any probe by the words of the
/// password's ask, which say what `sudo` was given: the set is not all
/// the run wanted root for, so the refusal is not the set's.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn an_apply_by_a_worker_that_is_not_root_whose_plan_has_a_step_under_sudo_is_refused_by_the_words_of_the_password_s_ask()
 {
    let machine = ScratchVarLib::new();
    let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "tool"
    params:
      status: "install"
      is_installed: "false"
      install: "true"
      sudo: true
"#;

    let refused = machine.run(
        "worker",
        Who::NotRoot,
        plan,
        &["--yes"],
        REFUSES_EVERY_COMMAND,
        &[],
    );

    assert_eq!(refused.code, Some(2), "{refused}");
    assert!(refused.events_named(A_PROBE_STARTS).is_empty(), "{refused}");
    let message = failed_with(&refused);
    assert!(
        message.starts_with("the run has a step that needs root, and sudo did not grant it"),
        "{message}"
    );
    assert!(message.contains("is not in the sudoers file"), "{message}");
    assert_eq!(machine.var_lib_holds(), [] as [&str; 0], "{refused}");
}
