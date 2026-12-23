//! A machine may hold other sets than a run's own, of other
//! descriptions. A key the plan stopped naming that another set still
//! holds is dropped from the run's set and never removed, whatever lusid
//! did first to the thing, and the run names each set that holds it.
//! Another set that cannot be read refuses the run before any probe.
//!
//! Another set of a test lies beside the run's own, at
//! [`sets_of_a_run`]: among the machine's on Linux and on a Mac, and
//! among the user's on Windows. Every plan here is of files at paths the
//! machine spells ([`three_files`]), so every system the worker is built
//! for runs it. The test of a worker that is not root is Linux's.

// Used by a helper that sets a mode, on Unix alone.
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{fs, path::Path};

use serde_json::{Value, json};

use crate::entries::{file, readings, three_files};
use crate::harness::{Run, SET, Scratch, sets_in, sets_of_a_run};
use crate::set::{assert_refused_before_any_probe, files_in};
use crate::unnamed::{UNNAMED, and_stays, less, listed, unnamed};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use {
    crate::entries::readings_in,
    crate::harness::{ScratchVarLib, Who, grants_root},
    crate::unnamed::kept_and_dropped,
};

/// The name of the other set a test here puts beside the run's own.
const OTHER: &str = "another";

/// Put the file `<name>.json` in `sets`, holding `text`, as a set's file
/// stands there: for its owner alone to write, whatever the umask. On
/// Windows each takes its access list from the scratch directory, which
/// is the user's own.
fn put(sets: &Path, name: &str, text: &str) {
    fs::create_dir_all(sets).expect("make the sets' directory");
    let path = sets.join(format!("{name}.json"));
    fs::write(&path, text).expect("write the set");
    #[cfg(unix)]
    for (path, mode) in [(sets, 0o755), (&path, 0o644)] {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set its mode");
    }
}

/// Put the set `name` in `sets`, of another description, which holds the
/// file `held` of each of the target of `scratch` as a thing lusid made
/// for it, and return the set's text.
pub(crate) fn another_set(scratch: &Scratch, sets: &Path, name: &str, held: &[&str]) -> String {
    let entries: Vec<Value> = held
        .iter()
        .map(|held| {
            json!({
                "key": file(scratch, held, "").0,
                "paths": ["theirs"],
                "requires": [],
                "sudo": false,
                "first": { "thing": "made" },
            })
        })
        .collect();
    let set = json!({ "version": 2, "name": name, "plan": "theirs.lusid", "entries": entries });
    let text = format!("{set}\n");
    put(sets, name, &text);
    text
}

/// One key as the event lists it among those another set holds: the
/// file `name` under the target of `scratch`, with each of `sets`.
fn held_by(scratch: &Scratch, name: &str, sets: &[&str]) -> Value {
    let mut listed = listed(scratch, name);
    listed["sets"] = json!(sets);
    listed
}

/// Assert that `run` ran no operation and that all three files of
/// [`three_files`] stand. The file [`and_stays`] adds is not looked at:
/// no plan here stops naming it.
fn assert_nothing_removed(run: &Run, scratch: &Scratch) {
    assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
    let mut holds = scratch.target_holds();
    holds.retain(|name| name != "stays");
    assert_eq!(holds, ["changed", "found", "made"], "{run}");
}

#[test]
fn a_dropped_key_lusid_made_that_another_set_holds_is_dropped_from_the_run_s_set_and_the_report_names_that_set()
 {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = and_stays(&scratch, &three_files(&scratch));
    scratch.apply(&plan);
    let theirs = another_set(&scratch, &sets, OTHER, &["made"]);
    let less = less(&plan, &["changed", "found", "stays"]);

    let run = scratch.run(&less, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        *unnamed(&run),
        json!({
            "no_set": false,
            "forgotten": [],
            "waiting": [],
            "left": [],
            "named_to_forget": [],
            "held_by_others": [held_by(&scratch, "made", &[OTHER])],
            "removing": [],
        }),
        "{run}"
    );
    // The entry is gone from the run's set, the other set is as it was,
    // and the file stands: it is the other description's still.
    assert_eq!(
        readings(&sets),
        [
            file(&scratch, "changed", "changed"),
            file(&scratch, "found", "found"),
            file(&scratch, "stays", "made"),
        ],
        "{run}"
    );
    let other = sets.join(format!("{OTHER}.json"));
    assert_eq!(fs::read_to_string(other).expect("read the set"), theirs);
    assert_nothing_removed(&run, &scratch);

    // Dropped once: the next run's set holds no key the plan stopped
    // naming.
    let again = scratch.run(&less, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    assert!(again.events_named(UNNAMED).is_empty(), "{again}");
}

/// A key lusid only found is forgotten whoever else holds it, and where
/// another set does, the report says so with that set's name, and with
/// each name where two sets hold it.
#[test]
fn a_dropped_key_lusid_found_that_another_set_holds_is_forgotten_with_that_set_s_name_in_its_report()
 {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);
    scratch.apply(&plan);
    another_set(&scratch, &sets, OTHER, &["found"]);
    another_set(&scratch, &sets, "a-third", &["found", "made"]);

    let run = scratch.run(&less(&plan, &["made"]), &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        *unnamed(&run),
        json!({
            "no_set": false,
            "forgotten": [listed(&scratch, "changed")],
            "waiting": [],
            "left": [],
            "named_to_forget": [],
            "held_by_others": [held_by(&scratch, "found", &["a-third", OTHER])],
            "removing": [],
        }),
        "{run}"
    );
    assert_eq!(readings(&sets), [file(&scratch, "made", "made")], "{run}");
    assert_nothing_removed(&run, &scratch);
}

#[test]
fn a_preview_reports_a_key_another_set_holds_with_that_set_s_name_and_writes_nothing() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = and_stays(&scratch, &three_files(&scratch));
    scratch.apply(&plan);
    another_set(&scratch, &sets, OTHER, &["made", "found"]);
    let before = files_in(&sets);

    let preview = scratch.preview(&less(&plan, &["changed", "stays"]));

    assert_eq!(
        *unnamed(&preview),
        json!({
            "no_set": false,
            "forgotten": [],
            "waiting": [],
            "left": [],
            "named_to_forget": [],
            "held_by_others": [
                held_by(&scratch, "made", &[OTHER]),
                held_by(&scratch, "found", &[OTHER]),
            ],
            "removing": [],
        }),
        "{preview}"
    );
    assert_eq!(files_in(&sets), before, "{preview}");
    let both = [format!("{OTHER}.json"), format!("{SET}.json")];
    assert_eq!(
        sets_in(&sets),
        both,
        "the two sets, and nothing beside them"
    );
    assert_nothing_removed(&preview, &scratch);
}

/// Another set that holds other keys takes nothing from the run's: a
/// dropped file lusid made that no other set holds is the run's to
/// remove, and an apply removes it and drops its entry.
#[test]
fn a_dropped_key_lusid_made_that_no_other_set_holds_is_the_run_s_to_remove() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = and_stays(&scratch, &three_files(&scratch));
    scratch.apply(&plan);
    another_set(&scratch, &sets, OTHER, &["found", "elsewhere"]);

    let run = scratch.run(&less(&plan, &["changed", "found", "stays"]), &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        *unnamed(&run),
        json!({
            "no_set": false,
            "forgotten": [],
            "waiting": [],
            "left": [],
            "named_to_forget": [],
            "held_by_others": [],
            "removing": [listed(&scratch, "made")],
        }),
        "{run}"
    );
    assert_eq!(
        readings(&sets),
        [
            file(&scratch, "changed", "changed"),
            file(&scratch, "found", "found"),
            file(&scratch, "stays", "made"),
        ],
        "{run}"
    );
    assert_eq!(scratch.target_holds(), ["changed", "found", "stays"]);
}

/// Read as a set that holds nothing, another set that does not read
/// would let a removal delete what it holds. So it refuses the run by
/// its file's name, a preview and an apply alike, before any probe and
/// before the apply makes its own set.
#[test]
fn another_set_that_cannot_be_read_refuses_the_run_by_name_before_any_probe() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);
    // The plan's own files, which it would probe, are no part of this.
    for name in ["changed", "found"] {
        fs::remove_file(scratch.target().join(name)).expect("remove the file");
    }
    put(&sets, OTHER, "{ no set");
    let path = sets.join(format!("{OTHER}.json"));
    let path = path.to_str().expect("a scratch path is UTF-8");

    for args in [&["--preview"][..], &["--yes"][..]] {
        let run = scratch.run(&plan, args);

        assert_refused_before_any_probe(
            &run,
            &scratch,
            &[path, "does not read as a set", "every set of its machine"],
        );
        assert_eq!(sets_in(&sets), [format!("{OTHER}.json")], "{run}");
    }

    // A file a write has not landed from is no set, and refuses nothing.
    fs::rename(path, sets.join(format!("{OTHER}.json.new"))).expect("rename the file");
    let run = scratch.run(&plan, &["--preview"]);
    assert_eq!(run.code, Some(0), "{run}");
}

/// At the seam of a worker that is not root: it reads the machine's
/// other sets itself, which are root's and for everyone to read, and
/// drops the key through the start of itself that keeps its set as root.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_that_is_not_root_reads_the_machine_s_other_sets_itself_and_drops_a_key_one_of_them_holds()
 {
    let machine = ScratchVarLib::new();
    let target = machine.dir_of("worker").join("target");
    let apply = |dropped: bool| {
        let plan = kept_and_dropped(&target, dropped);
        machine.run(
            "worker",
            Who::NotRoot,
            &plan,
            &["--yes"],
            &grants_root(),
            &[],
        )
    };
    let set = |name: &str| readings_in(&machine.read(&format!("lusid/sets/{name}.json")));
    let key = |name: &str| format!("file:{}/{name}", target.display());
    let (made, found) = (json!({ "thing": "made" }), json!({ "thing": "found" }));

    let first = apply(true);
    assert_eq!(first.code, Some(0), "{first}");
    // Another description of the machine comes to hold both files.
    machine.apply_of_set(OTHER, "theirs", &kept_and_dropped(&target, true));
    let both = [(key("kept"), found.clone()), (key("dropped"), found)];
    assert_eq!(set(OTHER), both);

    let second = apply(false);

    assert_eq!(second.code, Some(0), "{second}");
    assert_eq!(
        *unnamed(&second),
        json!({
            "no_set": false,
            "forgotten": [],
            "waiting": [],
            "left": [],
            "named_to_forget": [],
            "held_by_others": [{ "key": key("dropped"), "paths": ["dropped"], "sets": [OTHER] }],
            "removing": [],
        }),
        "{second}"
    );
    assert_eq!(set(SET), [(key("kept"), made)], "{second}");
    assert_eq!(set(OTHER), both, "{second}");
    assert!(target.join("dropped").exists(), "the file stays");
    assert_eq!(
        machine.var_lib_holds(),
        [
            "lusid 0:0 755".to_owned(),
            "lusid/sets 0:0 755".to_owned(),
            format!("lusid/sets/{OTHER}.json 0:0 644"),
            format!("lusid/sets/{SET}.json 0:0 644"),
        ],
        "{second}"
    );
}
