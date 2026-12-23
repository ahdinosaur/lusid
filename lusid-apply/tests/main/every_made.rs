//! A run whose plan names none of the keys its managed set records as
//! made is refused, as a description emptied by mistake would be: before
//! any probe, a preview and an apply alike, with the set byte for byte
//! as it was. The run ends as failed, and its message names the keys
//! and the roads out.
//!
//! The plan is of files at paths the machine spells ([`three_files`]), so
//! every system the worker is built for runs it. The test of a worker
//! that is not root is Linux's.

// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use std::fs;

use serde_json::Value;

use crate::entries::three_files;
use crate::harness::{
    Run, SET, Scratch, key_of, run_keeping_sets_in, sets_dir, sets_in, sets_of_a_run,
};
use crate::set::{A_PROBE_STARTS, ANOTHER_PLAN, files_in};
use crate::unnamed::{UNNAMED, less};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::{
    harness::{ScratchVarLib, Who, grants_root},
    unnamed::kept_and_dropped,
};

/// Assert that `run` was refused for the made file at `key`, which its
/// plan stopped naming: it ended as failed, as a plan's error with the
/// code of one, by a message that names the key and both roads out,
/// before any probe and with nothing said of what an apply forgets.
fn assert_refused_for(run: &Run, key: &str) {
    assert_eq!(run.code, Some(1), "{run}");
    assert!(run.events_named(A_PROBE_STARTS).is_empty(), "{run}");
    assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
    assert!(run.events_named(UNNAMED).is_empty(), "{run}");
    let ended = run.events_named("RunEnded");
    let error: &Value = &ended[0]["Failed"]["error"];
    assert_eq!(error["kind"], "Plan", "{run}");
    assert_eq!(error["span"], Value::Null, "{run}");
    let message = error["message"]
        .as_str()
        .unwrap_or_else(|| panic!("the run failed with a message: {run}"));
    for named in [
        key,
        "every thing lusid made is refused",
        "the set is as it was",
        "`state: \"absent\"`",
        "name its key in the plan file's `forget`, a list of keys beside `setup`",
    ] {
        assert!(message.contains(named), "{named:?} is named: {message}");
    }
    assert!(!message.contains("yet"), "both roads are there: {message}");
}

/// The plan stops naming the one file lusid made, and a file lusid found
/// beside it. The run is refused, so the found file's entry stays too:
/// nothing is forgotten. A run of another plan file under the set's name
/// is refused the same way, and does not write its own name over the one
/// the set holds, which every apply that goes on does as it becomes the
/// set's writer.
#[test]
fn a_run_that_would_remove_every_key_lusid_made_ends_as_failed_by_a_message_that_names_both_roads_out_and_leaves_the_set_byte_for_byte_as_it_was_for_a_preview_and_an_apply_and_for_a_set_another_plan_file_last_wrote()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let sets = sets_of_a_run(dir);
    let plan = three_files(&scratch);
    scratch.apply(&plan);
    let before = files_in(&sets);
    let the_set = [format!("{SET}.json")];
    assert_eq!(sets_in(&sets), the_set, "the set, and nothing beside it");
    let less = less(&plan, &["changed"]);
    let made = format!("{} (made)", key_of("file", &scratch.target().join("made")));

    for args in [&["--preview"][..], &["--yes"][..], &[][..]] {
        let run = scratch.run(&less, args);

        assert_refused_for(&run, &made);
        assert_eq!(files_in(&sets), before, "{run}");
        assert_eq!(scratch.target_holds(), ["changed", "found", "made"]);

        // The set's last writer was `plan.lusid`, and this run is of
        // another plan file: it says so, and is refused all the same.
        let other = run_keeping_sets_in(dir, &sets_dir(dir), "other.lusid", &less, args);

        assert_refused_for(&other, &made);
        assert_eq!(other.events_named(ANOTHER_PLAN).len(), 1, "{other}");
        assert_eq!(files_in(&sets), before, "{other}");
        assert_eq!(scratch.target_holds(), ["changed", "found", "made"]);
    }

    // The first road out: the item says that the file is to go.
    let absent = plan.replacen(
        "state: \"sourced\"\n      source: \"./files/motd\"",
        "state: \"absent\"",
        1,
    );
    let run = scratch.run(&absent, &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(scratch.target_holds(), ["changed", "found"], "{run}");
}

/// A worker that is not root keeps its set through a start of itself as
/// root, which writes the set as it takes the lock. A refused run starts
/// none: the set in root's directory is as it was, and so is a root
/// worker's. The set names another plan file here, as one another plan
/// file last wrote, so a writer's first write would show: it puts the
/// run's own plan file's name over that one.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_refused_run_of_a_worker_that_is_not_root_starts_nothing_that_writes_its_set() {
    for (name, who) in [("worker", Who::NotRoot), ("root", Who::Root)] {
        let machine = ScratchVarLib::new();
        let target = machine.dir_of(name).join("target");
        fs::write(target.join("dropped"), "").expect("write the file lusid finds");
        let both = kept_and_dropped(&target, true);
        let first = machine.run(name, who, &both, &["--yes"], &grants_root(), &[]);
        assert_eq!(first.code, Some(0), "{name}: {first}");
        let file = format!("lusid/sets/{SET}.json");
        let set = || machine.read(&file);
        machine.replace_in(&file, "\"plan\":\"plan.lusid\"", "\"plan\":\"other.lusid\"");
        assert!(set().contains("\"plan\":\"other.lusid\""), "{}", set());
        let (before, stood) = (set(), machine.var_lib_holds());
        // `kept` is the one file lusid made, and the plan stops naming it.
        let less = less(&both, &["dropped"]);
        let made = format!("file:{}/kept (kept)", target.display());

        for args in [&["--preview"][..], &["--yes"][..]] {
            let run = machine.run(name, who, &less, args, &grants_root(), &[]);

            assert_refused_for(&run, &made);
            assert_eq!(run.events_named(ANOTHER_PLAN).len(), 1, "{name}: {run}");
            assert_eq!(set(), before, "{name}: {run}");
            assert_eq!(machine.var_lib_holds(), stood, "{name}: {run}");
            assert!(target.join("kept").exists(), "{name}: the file stays");
        }
    }
}
