//! An apply records each atom it applies in its managed set, with what
//! lusid did first to the thing: made, changed or found. An epoch's atoms
//! are recorded once the epoch is approved and before its first operation
//! starts, so a run that fails leaves what it did, and the atom whose
//! operation failed among it.
//!
//! Every plan here is of a `file` and a `directory`, at paths under the
//! test's scratch target written into the plan as the machine spells
//! them ([`in_a_plan`]), so every system the worker is built for runs
//! it. A test of a systemd unit, and one of a worker that is not root,
//! are Linux's.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::harness::{Say, Scratch, in_a_plan, key_of, sets_of_a_run};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::harness::{SET, ScratchVarLib, Who, grants_root};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::offline::run_with_a_unit;
use crate::preview::{change_set, two_epoch_plan};
use crate::set::set_file;

/// Each entry of the set `text` holds, in the set's order: its key, and
/// its first reading as the set writes it.
pub(crate) fn readings_in(text: &str) -> Vec<(String, Value)> {
    let set: Value = serde_json::from_str(text).expect("the set is JSON");
    let entries = set["entries"].as_array().expect("a set holds its entries");
    let reading = |entry: &Value| {
        let key = entry["key"].as_str().expect("an entry holds its key");
        (key.to_owned(), entry["first"].clone())
    };
    entries.iter().map(reading).collect()
}

/// [`readings_in`], of the set every run here is handed, in `sets`.
pub(crate) fn readings(sets: &Path) -> Vec<(String, Value)> {
    readings_in(&fs::read_to_string(set_file(sets)).expect("read the set"))
}

/// The key of the file `name` under the target of `scratch`, with a
/// reading.
pub(crate) fn file(scratch: &Scratch, name: &str, first: &str) -> (String, Value) {
    let key = key_of("file", &scratch.target().join(name));
    (key, json!({ "thing": first }))
}

/// A plan of three files under the target of `scratch`, each with the one
/// source, which the project is given here: `made`, with nothing at its
/// path, `changed`, where a file that differs stands, and `found`, where
/// one as the source stands.
pub(crate) fn three_files(scratch: &Scratch) -> String {
    let files = scratch.dir.path().join("project/files");
    fs::create_dir_all(&files).expect("make the project's files");
    fs::write(files.join("motd"), "as wanted\n").expect("write the source");
    let target = scratch.target();
    fs::write(target.join("changed"), "as a package shipped it\n").expect("write the file");
    fs::write(target.join("found"), "as wanted\n").expect("write the file");
    let item = |name: &str| {
        format!(
            r#"  - module: "@resource/file"
    id: "{name}"
    params:
      state: "sourced"
      source: "./files/motd"
      path: {}
"#,
            in_a_plan(&target.join(name))
        )
    };
    format!(
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n{}{}{}",
        item("made"),
        item("changed"),
        item("found")
    )
}

#[test]
fn after_an_apply_the_set_holds_an_entry_for_each_atom_a_file_that_was_not_there_as_made_one_that_differed_as_changed_and_one_already_as_wanted_as_found()
 {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());

    scratch.apply(&three_files(&scratch));

    assert_eq!(
        readings(&sets),
        [
            file(&scratch, "made", "made"),
            file(&scratch, "changed", "changed"),
            file(&scratch, "found", "found"),
        ]
    );
    // An entry whole: where the plan declares the atom, what it requires
    // and whether its item reaches it under `sudo`, beside the reading,
    // and what lusid wrote: the source's bytes, `as wanted\n`, by their
    // SHA-256 and their count.
    let set: Value = serde_json::from_str(&fs::read_to_string(set_file(&sets)).expect("read"))
        .expect("the set is JSON");
    assert_eq!(set["version"], 7);
    assert_eq!(
        set["entries"][0],
        json!({
            "key": file(&scratch, "made", "made").0,
            "paths": ["made"],
            "requires": [],
            "sudo": false,
            "first": { "thing": "made" },
            "wrote": { "bytes": {
                "sha256": "58b771b2dd9fe4ef80c935a37f5956b8e8e2db0506a76e3196b7d0d6bebc4eee",
                "len": 10,
            } },
        })
    );
}

/// What lusid did first is never written over: a second apply probes
/// every file as wanted, and each entry keeps the reading of the first.
#[test]
fn a_second_apply_leaves_each_entry_s_first_reading_as_it_was() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);
    scratch.apply(&plan);
    let first = readings(&sets);

    let again = scratch.run(&plan, &["--yes"]);

    assert_eq!(again.code, Some(0), "{again}");
    assert!(
        again.events_named("OperationApplyStart").is_empty(),
        "{again}"
    );
    assert_eq!(readings(&sets), first);
    assert_eq!(first[0], file(&scratch, "made", "made"));
}

/// The path of the file whose write fails in
/// [`fails_in_its_second_epoch`]: in `no-dir` under the target of
/// `scratch`, a directory that is not there and that no item makes.
fn in_no_directory(scratch: &Scratch) -> PathBuf {
    scratch.target().join("no-dir").join("file")
}

/// A plan of two epochs: the file `made` under the target of `scratch`,
/// and the file `fails`, which requires it and whose one operation
/// fails on every system: its probe finds nothing at its path, and its
/// write finds no directory to write in ([`in_no_directory`]).
fn fails_in_its_second_epoch(scratch: &Scratch) -> String {
    let made = in_a_plan(&scratch.target().join("made"));
    let fails = in_a_plan(&in_no_directory(scratch));
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "made"
    params:
      state: "present"
      path: {made}
  - module: "@resource/file"
    id: "fails"
    requires: ["made"]
    params:
      state: "present"
      path: {fails}
"#
    )
}

#[test]
fn a_run_that_fails_in_its_second_epoch_leaves_the_first_epoch_s_entries_in_the_set() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());

    let run = scratch.run(&fails_in_its_second_epoch(&scratch), &["--yes"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(scratch.target_holds(), ["made"]);
    assert_eq!(readings(&sets)[0], file(&scratch, "made", "made"));
}

/// An atom is recorded before its epoch's first operation starts. So an
/// atom whose operation fails is in the set, with the reading of the
/// probe before that operation, here as made, and with the bytes that
/// operation was to write, here none: the set may name a thing that was
/// never made, and never misses one that was half made.
#[test]
fn an_atom_whose_operation_fails_is_in_the_set_with_the_reading_of_its_probe_before_the_operation()
{
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());

    let run = scratch.run(&fails_in_its_second_epoch(&scratch), &["--yes"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.events_named("ResourceApplyFailed").len(), 1, "{run}");
    let set: Value = serde_json::from_str(&fs::read_to_string(set_file(&sets)).expect("read"))
        .expect("the set is JSON");
    assert_eq!(
        set["entries"][1],
        json!({
            "key": key_of("file", &in_no_directory(&scratch)),
            "paths": ["fails"],
            "requires": [file(&scratch, "made", "made").0],
            "sudo": false,
            "first": { "thing": "made" },
            "wrote": { "bytes": {
                "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                "len": 0,
            } },
        }),
        "{run}"
    );
}

#[test]
fn a_preview_writes_no_entry_and_a_run_of_a_part_writes_only_what_it_covers() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);

    let part = scratch.run(&plan, &["--yes", "--select", "changed"]);
    assert_eq!(part.code, Some(0), "{part}");
    assert_eq!(readings(&sets), [file(&scratch, "changed", "changed")]);

    // A preview of the whole plan, beside the set that run left.
    let before = fs::read_to_string(set_file(&sets)).expect("read the set");
    scratch.preview(&plan);
    assert_eq!(
        fs::read_to_string(set_file(&sets)).expect("read the set"),
        before
    );
}

/// An apply held to a change set records what it applies as one under
/// `--yes` does. So does one that asks, an epoch at a time: an epoch
/// answered yes is recorded, and one answered no is not, the file it
/// would have made among it.
#[test]
fn an_apply_held_to_a_change_set_and_one_that_asks_each_record_the_epochs_they_apply() {
    let scratch = Scratch::new();
    let plan = three_files(&scratch);
    let approved = scratch.dir.path().join("change-set.json");
    let preview = scratch.preview(&plan);
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");

    let approved = approved.to_str().expect("a scratch path is UTF-8");
    let held = scratch.run(&plan, &["--change-set", approved]);

    assert_eq!(held.code, Some(0), "{held}");
    assert_eq!(
        readings(&sets_of_a_run(scratch.dir.path())),
        [
            file(&scratch, "made", "made"),
            file(&scratch, "changed", "changed"),
            file(&scratch, "found", "found"),
        ]
    );

    let scratch = Scratch::new();
    let plan = two_epoch_plan(&scratch.target(), "");
    let asked = scratch.run_answering(&plan, &["--answers"], &[Say::Yes, Say::No]);

    assert_eq!(asked.code, Some(130), "{asked}");
    let dir = key_of("directory", &scratch.target().join("dir"));
    assert_eq!(
        readings(&sets_of_a_run(scratch.dir.path())),
        [(dir, json!({ "thing": "made" }))],
        "{asked}"
    );
}

// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const UNIT: &str = "systemd:nginx.service";

/// The stand-in `systemctl` answers for a unit that is disabled and
/// stopped. On a live machine lusid made its enabling and its starting.
/// In a root nothing is started, and the probe does not read whether the
/// unit runs, so no starting is recorded.
// Rests on systemd, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn a_unit_disabled_and_stopped_before_the_run_has_both_aspects_recorded_as_made_and_offline_only_its_enabling()
 {
    for (args, first) in [
        (
            &["--yes"][..],
            json!({ "unit": { "enabling": "made", "starting": "made" } }),
        ),
        (
            &["--offline", "--yes"][..],
            json!({ "unit": { "enabling": "made" } }),
        ),
    ] {
        let scratch = Scratch::where_a_program_runs();
        let (run, _) = run_with_a_unit(&scratch, args);

        assert_eq!(run.code, Some(0), "{args:?}: {run}");
        let recorded = readings(&sets_of_a_run(scratch.dir.path()));
        let unit = recorded.iter().find(|(key, _)| key == UNIT);
        assert_eq!(unit, Some(&(UNIT.to_owned(), first)), "{args:?}: {run}");
    }
}

/// At the seam of a worker that is not root: its entries go to the start
/// of itself that keeps the set as root, an epoch at a time, and the set
/// root's own directory holds has an entry for each atom of both epochs.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn an_apply_by_a_worker_that_is_not_root_leaves_an_entry_for_each_atom() {
    let machine = ScratchVarLib::new();
    let target = machine.dir_of("worker").join("target");
    let plan = two_epoch_plan(&target, "");

    let run = machine.run(
        "worker",
        Who::NotRoot,
        &plan,
        &["--yes"],
        &grants_root(),
        &[],
    );

    assert_eq!(run.code, Some(0), "{run}");
    let made = |key: String| (key, json!({ "thing": "made" }));
    assert_eq!(
        readings_in(&machine.read(&format!("lusid/sets/{SET}.json"))),
        [
            made(format!("directory:{}/dir", target.display())),
            made(format!("file:{}/dir/file", target.display())),
        ],
        "{run}"
    );
}
