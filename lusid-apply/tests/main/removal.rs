//! A description that stops naming a file lusid made has the file removed
//! by an apply that asks: the ask shows the removal, a yes or `--yes`
//! approves it, and the apply deletes the file and drops its entry,
//! before it probes anything of the plan. A preview probes the removal
//! and removes nothing: its change set holds it as a `removed` change,
//! and an apply held to that change set makes it with nothing asked, or
//! stops where its removals are not those the change set holds.
//!
//! Every file here is under a test's scratch target. A plan that every
//! system runs is of a `file` and a `directory`, at paths the machine
//! spells ([`in_a_plan`]). A test of a link, of a secret's file or of a
//! removal under `sudo` is Unix's, and one of a worker that is not root
//! is Linux's.

use std::fs;
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::{
    os::unix::fs::{MetadataExt as _, symlink},
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::entries::{file, readings, three_files};
use crate::harness::{
    Gate, Run, SET, Say, Scratch, in_a_plan, key_of, run_keeping_sets_in, sets_dir, sets_of_a_run,
    start_worker, wait_for,
};
use crate::others::another_set;
use crate::preview::change_set;
use crate::set::{A_PROBE_STARTS, ANOTHER_PLAN, files_in, set_file};
use crate::unnamed::{UNNAMED, and_stays, less, listed, unnamed};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::{harness::run_worker_with_programs, sudo::GRANTS};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use {
    crate::entries::readings_in,
    crate::harness::{ScratchVarLib, Who, grants_root},
    crate::unnamed::kept_and_dropped,
};

/// The event that says what came of one removal.
const REMOVAL: &str = "Removal";

/// A machine after the apply of [`three_files`] and one more made file,
/// `stays`, and that plan with the item of `made` dropped: the set
/// records `made` as made by lusid, and the plan names it no more.
fn made_and_dropped() -> (Scratch, String) {
    let scratch = Scratch::new();
    let plan = and_stays(&scratch, &three_files(&scratch));
    scratch.apply(&plan);
    let less = less(&plan, &["changed", "found", "stays"]);
    (scratch, less)
}

/// What a run says of its set where `made` is its one removal.
fn removing_made(scratch: &Scratch) -> Value {
    json!({
        "no_set": false,
        "forgotten": [],
        "waiting": [],
        "left": [],
        "named_to_forget": [],
        "held_by_others": [],
        "removing": [listed(scratch, "made")],
    })
}

/// What a run says came of the removal of `made`.
fn came(scratch: &Scratch, came: Value) -> Value {
    let mut removal = listed(scratch, "made");
    removal["came"] = came;
    removal
}

/// The asks of `run` about its removals, each ask's summary.
fn removal_asks(run: &Run) -> Vec<&Value> {
    let asks = run.events_named("EpochReady").into_iter();
    asks.map(|ask| &ask["summary"])
        .filter(|summary| summary["ask"] == "Removals")
        .collect()
}

/// Where the first event named `name` stands in `run`.
fn place_of(run: &Run, name: &str) -> usize {
    run.events
        .iter()
        .position(|event| event.get(name).is_some())
        .unwrap_or_else(|| panic!("no {name}: {run}"))
}

/// Assert that the set of `scratch` holds `made` still, as made.
fn assert_made_is_held(scratch: &Scratch, run: &Run) {
    let held = readings(&sets_of_a_run(scratch.dir.path()));
    assert!(held.contains(&file(scratch, "made", "made")), "{run}");
}

#[test]
fn after_an_item_of_a_file_lusid_made_is_dropped_an_apply_under_yes_deletes_the_file_and_drops_the_entry()
 {
    let (scratch, less) = made_and_dropped();
    let sets = sets_of_a_run(scratch.dir.path());

    let run = scratch.run(&less, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(*unnamed(&run), removing_made(&scratch), "{run}");
    assert_eq!(
        run.events_named(REMOVAL),
        [&came(&scratch, json!({ "Removed": {} }))],
        "{run}"
    );
    assert_eq!(scratch.target_holds(), ["changed", "found", "stays"]);
    assert_eq!(
        readings(&sets),
        [
            file(&scratch, "changed", "changed"),
            file(&scratch, "found", "found"),
            file(&scratch, "stays", "made"),
        ],
        "{run}"
    );
    // The ask showed the removal, before its one operation, which is of
    // the removals' phase. All of it stands before the plan's first
    // probe: a removal runs before every addition.
    let asks = removal_asks(&run);
    assert_eq!(asks.len(), 1, "{run}");
    assert_eq!(asks[0]["atoms_changed"], 1, "{run}");
    assert_eq!(asks[0]["handlers"], json!([]), "{run}");
    let label = &asks[0]["change_labels"][0];
    assert_eq!(label["atom"], file(&scratch, "made", "").0, "{run}");
    assert_eq!(label["kind"], "Removed", "{run}");
    let operations = run.events_named("OperationsApplyEpochAdded");
    assert_eq!(operations.len(), 1, "{run}");
    assert_eq!(operations[0]["phase"], "Removal", "{run}");
    let order = ["EpochReady", "OperationApplyStart", REMOVAL, A_PROBE_STARTS];
    let places = order.map(|name| place_of(&run, name));
    assert!(places.is_sorted(), "{places:?}: {run}");
    assert_eq!(
        run.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": true } } })),
        "{run}"
    );

    // Removed once: the next run's set holds no key the plan does not
    // name.
    let again = scratch.run(&less, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    assert!(again.events_named(UNNAMED).is_empty(), "{again}");
}

/// The ask shows the removal, and nothing is removed before a yes to
/// it: with nobody there the run ends as needing approval, and after a
/// no as aborted, each with the file in place and its entry in the set.
/// A yes removes it.
#[test]
fn an_apply_with_no_change_set_removes_nothing_before_a_yes_to_an_ask_that_shows_the_removal_and_with_nobody_there_it_ends_as_needing_approval_with_the_file_in_place()
 {
    let (scratch, less) = made_and_dropped();
    let shown = |run: &Run| {
        let asks = removal_asks(run);
        assert_eq!(asks.len(), 1, "{run}");
        let key = file(&scratch, "made", "").0;
        assert_eq!(asks[0]["change_labels"][0]["atom"], key, "{run}");
    };
    let nothing_removed = |run: &Run| {
        assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
        assert!(run.events_named(REMOVAL).is_empty(), "{run}");
        assert!(run.events_named(A_PROBE_STARTS).is_empty(), "{run}");
        assert!(scratch.target().join("made").is_file(), "{run}");
        assert_made_is_held(&scratch, run);
    };

    let nobody = scratch.run(&less, &[]);
    assert_eq!(nobody.code, Some(4), "{nobody}");
    shown(&nobody);
    nothing_removed(&nobody);
    assert_eq!(
        nobody.events.last(),
        Some(&json!({ "RunEnded": { "NeedsApproval": {
            "resource_epoch": 0,
            "ask": "Removals",
            "differences": [],
        } } })),
        "{nobody}"
    );

    let no = scratch.run_answering(&less, &["--answers"], &[Say::No]);
    assert_eq!(no.code, Some(130), "{no}");
    shown(&no);
    nothing_removed(&no);
    // The ending names the removals, and no epoch's ask.
    assert_eq!(
        no.events.last(),
        Some(&json!({ "RunEnded": { "Aborted": {
            "resource_epoch": 0,
            "at": "Removals",
            "by": "No",
        } } })),
        "{no}"
    );

    let yes = scratch.run_answering(&less, &["--answers"], &[Say::Yes]);
    assert_eq!(yes.code, Some(0), "{yes}");
    shown(&yes);
    assert!(
        place_of(&yes, "EpochReady") < place_of(&yes, "OperationApplyStart"),
        "{yes}"
    );
    assert_eq!(scratch.target_holds(), ["changed", "found", "stays"]);
}

/// The set names a thing as made that is not there: something else took
/// the file away. The removal has nothing to do, says so and drops the
/// entry, with nobody asked and no operation.
#[test]
fn a_removal_that_finds_nothing_at_its_path_says_so_and_drops_the_entry() {
    let (scratch, less) = made_and_dropped();
    fs::remove_file(scratch.target().join("made")).expect("take the file away");

    // No `--yes`, and nobody there: nothing is asked.
    let run = scratch.run(&less, &[]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(*unnamed(&run), removing_made(&scratch), "{run}");
    assert_eq!(
        run.events_named(REMOVAL),
        [&came(&scratch, json!({ "NothingThere": {} }))],
        "{run}"
    );
    assert!(run.events_named("EpochReady").is_empty(), "{run}");
    assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
    let held = readings(&sets_of_a_run(scratch.dir.path()));
    assert!(!held.contains(&file(&scratch, "made", "made")), "{run}");
    assert_eq!(
        run.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": false } } })),
        "{run}"
    );
}

/// The dropped file was recorded at the path `made`, and a run of the
/// part `stays` is over no such path: it says nothing of the file and
/// removes nothing. A run of the whole plan then removes it.
#[test]
fn a_run_of_a_part_removes_no_key_recorded_outside_the_selection() {
    let (scratch, less) = made_and_dropped();
    let sets = sets_of_a_run(scratch.dir.path());
    let before = fs::read(set_file(&sets)).expect("read the set");

    let part = scratch.run(&less, &["--yes", "--select", "stays"]);

    assert_eq!(part.code, Some(0), "{part}");
    assert!(part.events_named(UNNAMED).is_empty(), "{part}");
    assert!(part.events_named(REMOVAL).is_empty(), "{part}");
    assert!(scratch.target().join("made").is_file(), "{part}");
    assert_eq!(fs::read(set_file(&sets)).expect("read the set"), before);

    let whole = scratch.run(&less, &["--yes"]);
    assert_eq!(whole.code, Some(0), "{whole}");
    assert!(!scratch.target().join("made").exists(), "{whole}");
}

/// Write the change set `preview` sent to a file of `scratch`, and
/// return the file's path, for `--change-set`.
fn written_change_set(scratch: &Scratch, preview: &Run) -> String {
    let path = scratch.dir.path().join("change-set.json");
    fs::write(&path, change_set(preview).to_string()).expect("write the change set");
    path.to_str().expect("a scratch path is UTF-8").to_owned()
}

/// A preview probes the removal and removes nothing: its change set
/// holds a `removed` change for the dropped file's key, beside the
/// answers, and each answer follows a change, since an apply removes
/// first. The apply held to that change set asks nothing: it deletes the
/// file and drops the entry, before it probes anything of the plan.
#[test]
fn after_an_item_of_a_file_lusid_made_is_dropped_the_preview_s_change_set_holds_a_removed_change_for_its_key_and_the_apply_held_to_it_deletes_the_file_and_drops_the_entry()
 {
    let (scratch, less) = made_and_dropped();
    let sets = sets_of_a_run(scratch.dir.path());
    let before = files_in(&sets);
    let key = file(&scratch, "made", "").0;

    let preview = scratch.preview(&less);

    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(*unnamed(&preview), removing_made(&scratch), "{preview}");
    assert!(preview.events_named(REMOVAL).is_empty(), "{preview}");
    assert!(preview.events_named("EpochReady").is_empty(), "{preview}");
    let found = change_set(&preview);
    let answers = found["answers"].as_array().expect("answers");
    assert_eq!(answers.len(), 3, "{preview}");
    assert!(answers.iter().all(|answer| answer["atom"] != key.as_str()));
    assert!(
        answers
            .iter()
            .all(|answer| answer["follows_a_change"] == true)
    );
    let removals = found["removals"].as_array().expect("removals");
    assert_eq!(removals.len(), 1, "{preview}");
    let mut removed = listed(&scratch, "made");
    removed["resource_type"] = json!("file");
    removed["kind"] = json!("Removed");
    let path = scratch.target().join("made");
    removed["change"] = json!({ "File": { "Remove": { "path": path } } });
    assert_eq!(removals[0], removed, "{preview}");
    assert!(scratch.target().join("made").is_file(), "{preview}");
    assert_eq!(files_in(&sets), before, "a preview writes nothing");

    let approved = written_change_set(&scratch, &preview);
    let apply = scratch.run(&less, &["--change-set", &approved]);

    assert_eq!(apply.code, Some(0), "{apply}");
    assert!(apply.events_named("EpochReady").is_empty(), "{apply}");
    assert_eq!(
        apply.events_named(REMOVAL),
        [&came(&scratch, json!({ "Removed": {} }))],
        "{apply}"
    );
    assert_eq!(scratch.target_holds(), ["changed", "found", "stays"]);
    let held = readings(&sets);
    assert!(!held.contains(&file(&scratch, "made", "made")), "{apply}");
    let order = ["OperationApplyStart", REMOVAL, A_PROBE_STARTS];
    let places = order.map(|name| place_of(&apply, name));
    assert!(places.is_sorted(), "{places:?}: {apply}");
    assert_eq!(
        apply.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": true } } })),
        "{apply}"
    );
}

/// An apply held to a change set stops as not as approved, before any
/// removal, any probe of the plan and any operation, where its removals
/// are not those the change set holds. The set gives one the change set
/// does not hold: the preview found nothing at the path, and the file is
/// there at the apply. And the change set holds one the run would not
/// make: the file was there at the preview, and is gone at the apply.
/// Each leaves the file as it was and the entry in the set.
#[test]
fn an_apply_held_to_a_change_set_stops_before_any_operation_where_the_set_gives_a_removal_the_change_set_does_not_hold()
 {
    let (scratch, less) = made_and_dropped();
    let made = scratch.target().join("made");
    let key = file(&scratch, "made", "").0;
    let written = fs::read(&made).expect("read the made file");

    // What an apply held to `change_set` ends on, and that it did nothing.
    let stopped = |change_set: &str| {
        let apply = scratch.run(&less, &["--change-set", change_set]);
        assert_eq!(apply.code, Some(3), "{apply}");
        for event in [A_PROBE_STARTS, "OperationApplyStart", REMOVAL, "EpochReady"] {
            assert!(apply.events_named(event).is_empty(), "{event}: {apply}");
        }
        assert_made_is_held(&scratch, &apply);
        let error = apply.events_named("RunEnded")[0]["Failed"]["error"].clone();
        assert_eq!(error["kind"], "NotAsApproved", "{apply}");
        assert_eq!(error["resource_epoch"], 0, "{apply}");
        let message = error["message"].as_str().expect("a message");
        assert!(message.contains("Nothing was removed"), "{message}");
        assert!(message.contains(key.as_str()), "{message}");
        error["differences"].clone()
    };

    fs::remove_file(&made).expect("take the file away");
    let found_nothing = scratch.preview(&less);
    assert_eq!(change_set(&found_nothing)["removals"], json!([]));
    let holds_none = written_change_set(&scratch, &found_nothing);
    fs::write(&made, &written).expect("put the file back");
    assert_eq!(
        stopped(&holds_none),
        json!([{ "atom": key, "difference": { "Removal": {} } }]),
    );
    assert_eq!(fs::read(&made).expect("read the made file"), written);

    let found_it = scratch.preview(&less);
    let holds_it = written_change_set(&scratch, &found_it);
    fs::remove_file(&made).expect("take the file away");
    assert_eq!(
        stopped(&holds_it),
        json!([{ "atom": key, "difference": { "NoRemoval": {} } }]),
    );
    assert!(!made.exists());
}

/// A plan of two files under `target`, `kept` and `dropped`, the second
/// reached under `sudo`, or of `kept` alone, which starts no `sudo`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn kept_and_dropped_under_sudo(target: &Path, dropped: bool) -> String {
    let kept = format!(
        r#"  - module: "@resource/file"
    id: "kept"
    params:
      state: "present"
      path: "{}/kept"
"#,
        target.display()
    );
    let dropped = match dropped {
        true => format!(
            r#"  - module: "@resource/file"
    id: "dropped"
    params:
      state: "present"
      path: "{}/dropped"
      sudo: true
"#,
            target.display()
        ),
        false => String::new(),
    };
    format!("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n{kept}{dropped}")
}

/// A `sudo` that grants as [`GRANTS`] does, and first appends the command
/// it was handed to `calls`, a line for each start.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn grants_and_writes_each_call_to(calls: &Path) -> String {
    let said = format!("shift\necho \"$*\" >> '{}'\n", calls.display());
    GRANTS.replacen("shift\n", &said, 1)
}

/// The entry of a file whose item had `sudo: true` says so, and its
/// removal is made under `sudo`: the probe of what is there and the
/// `rm`. The plan that dropped the item starts no `sudo` itself, so the
/// removal is the run's one step under it, and the run authenticates
/// before that step, as it does for any privileged step. Where `sudo`
/// grants nothing the run ends before anything is probed or removed,
/// and its refusal names the removal.
// Rests on `sudo`, with a stand-in that is a shell script, which Unix
// alone has.
#[cfg(unix)]
#[test]
fn a_dropped_file_under_sudo_is_removed_under_sudo_and_a_run_whose_one_step_under_sudo_is_that_removal_authenticates_before_it()
 {
    let scratch = Scratch::where_a_program_runs();
    let dir = scratch.dir.path();
    let target = scratch.target();
    let sets = sets_of_a_run(dir);
    let calls = dir.join("sudo-calls");
    let sudo = grants_and_writes_each_call_to(&calls);
    let first = kept_and_dropped_under_sudo(&target, true);
    let run = run_worker_with_programs(dir, &first, &["--yes"], &[("sudo", &sudo)]);
    assert_eq!(run.code, Some(0), "{run}");
    let set: Value = serde_json::from_str(&fs::read_to_string(set_file(&sets)).expect("read"))
        .expect("the set is JSON");
    assert_eq!(set["entries"][1]["sudo"], true, "{set}");
    let dropped = target.join("dropped");
    let key = format!("file:{}", dropped.display());
    let less = kept_and_dropped_under_sudo(&target, false);

    // A `sudo` that grants nothing: the run goes no further.
    let refuses = "#!/bin/sh\necho 'sudo: a password is required' >&2\nexit 1\n";
    let before = files_in(&sets);
    let refused = run_worker_with_programs(dir, &less, &["--yes"], &[("sudo", refuses)]);
    assert_eq!(refused.code, Some(2), "{refused}");
    for event in [A_PROBE_STARTS, "OperationApplyStart", REMOVAL, UNNAMED] {
        assert!(refused.events_named(event).is_empty(), "{event}: {refused}");
    }
    let message = refused.events_named("RunEnded")[0]["Failed"]["error"]["message"]
        .as_str()
        .expect("a message")
        .to_owned();
    for named in [
        key.as_str(),
        "was to remove under sudo",
        "a password is required",
    ] {
        assert!(message.contains(named), "{named:?} is named: {message}");
    }
    assert!(dropped.is_file(), "{refused}");
    assert_eq!(files_in(&sets), before, "{refused}");

    fs::write(&calls, "").expect("start the list of calls again");
    let run = run_worker_with_programs(dir, &less, &["--yes"], &[("sudo", &sudo)]);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(!dropped.exists(), "{run}");
    let called = fs::read_to_string(&calls).expect("read the calls");
    let called: Vec<&str> = called.lines().collect();
    // The run authenticates with `true`, before any other start.
    assert_eq!(called[0], "true", "{called:?}");
    let removes = format!("rm -f -- {}", dropped.display());
    let removed = called.iter().position(|call| *call == removes);
    assert!(removed.is_some_and(|place| place > 0), "{called:?}");
    assert!(
        called[1..].iter().all(|call| *call != "true"),
        "once: {called:?}"
    );
    let removal = &run.events_named(REMOVAL)[0];
    assert_eq!(removal["key"], key.as_str(), "{run}");
    assert_eq!(removal["came"], json!({ "Removed": {} }), "{run}");
}

/// The run reads the machine's sets before it is their writer, and no
/// other set holds the dropped file then. Another description's set
/// comes to hold it before the run takes the lock: the run is held
/// between the two, at the one event it writes there. The run reads the
/// sets again as their writer, finds the key held, and leaves the file:
/// it drops its own entry and says which set holds the thing.
#[test]
fn a_key_another_set_came_to_hold_after_the_run_s_first_read_of_the_sets_and_before_its_lock_is_not_removed()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let sets = sets_of_a_run(dir);
    let plan = and_stays(&scratch, &three_files(&scratch));
    // The set is last written by another plan file than the held run's,
    // so that run says so, once it has read the sets and before it takes
    // their lock.
    let first = run_keeping_sets_in(dir, &sets_dir(dir), "first.lusid", &plan, &["--yes"]);
    assert_eq!(first.code, Some(0), "{first}");
    let less = less(&plan, &["changed", "found", "stays"]);
    let gate = Gate::new(dir);

    let worker = start_worker(dir, &less, &["--yes"], &[gate.hold_at(ANOTHER_PLAN)]);
    let held = gate.held(&worker);
    let theirs = another_set(&scratch, &sets, "another", &["made"]);
    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    let run = Run::of(code, stdout, stderr);

    assert_eq!(run.code, Some(0), "{run}");
    // The first read found the key this run's alone to remove.
    assert_eq!(*unnamed(&run), removing_made(&scratch), "{run}");
    assert_eq!(
        run.events_named(REMOVAL),
        [&came(
            &scratch,
            json!({ "HeldByOthers": { "sets": ["another"] } })
        )],
        "{run}"
    );
    assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
    assert!(removal_asks(&run).is_empty(), "{run}");
    assert_eq!(
        scratch.target_holds(),
        ["changed", "found", "made", "stays"]
    );
    let held = readings(&sets);
    assert!(!held.contains(&file(&scratch, "made", "made")), "{run}");
    assert_eq!(
        fs::read_to_string(sets.join("another.json")).expect("read the other set"),
        theirs,
        "the other set is as it was"
    );
    assert_ne!(SET, "another", "the other set is none of the run's own");
}

/// What a run says of a made file it left: `why`, and whether it dropped
/// the key, which an apply does and a preview does not.
fn left(scratch: &Scratch, name: &str, why: &str, dropped: bool) -> Value {
    let mut removal = listed(scratch, name);
    removal["came"] = json!({ "Left": { "why": why, "dropped": dropped } });
    removal
}

/// Assert that `apply` left the file `name` of `scratch` and did nothing
/// to the machine: it asked nothing and ran no operation, said why, and
/// dropped the key from the set, where every other key stays.
fn assert_left_and_dropped(scratch: &Scratch, apply: &Run, name: &str, why: &str) {
    assert_eq!(apply.code, Some(0), "{apply}");
    assert_eq!(
        apply.events_named(REMOVAL),
        [&left(scratch, name, why, true)],
        "{apply}"
    );
    for event in ["EpochReady", "OperationsApplyEpochAdded"] {
        assert!(apply.events_named(event).is_empty(), "{event}: {apply}");
    }
    let key = file(scratch, name, "").0;
    let held = readings(&sets_of_a_run(scratch.dir.path()));
    assert!(held.iter().all(|(held, _)| *held != key), "{apply}");
    assert!(held.contains(&file(scratch, "stays", "made")), "{apply}");
    assert_eq!(
        apply.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": false } } })),
        "{apply}"
    );
}

/// A removal never deletes data lusid did not write. A made file whose
/// bytes a person changed since lusid wrote it is left as the person
/// left it: no ask, no operation, its entry dropped, and the run says so
/// by the key, an apply under `--yes` and one held to a change set
/// alike. The next run has nothing more to say of it.
#[test]
fn a_dropped_file_lusid_made_whose_bytes_changed_since_is_left_as_it_is_dropped_from_the_set_and_reported_under_yes_and_held_to_a_change_set_alike()
 {
    const EDITED: &str = "edited by hand since\n";
    for held_to_a_change_set in [false, true] {
        let (scratch, less) = made_and_dropped();
        let made = scratch.target().join("made");
        fs::write(&made, EDITED).expect("edit the file");

        let apply = match held_to_a_change_set {
            false => scratch.run(&less, &["--yes"]),
            true => {
                let approved = written_change_set(&scratch, &scratch.preview(&less));
                scratch.run(&less, &["--change-set", &approved])
            }
        };

        assert_left_and_dropped(&scratch, &apply, "made", "NotAsWritten");
        assert_eq!(fs::read_to_string(&made).expect("read the file"), EDITED);
        let again = scratch.run(&less, &["--yes"]);
        assert_eq!(again.code, Some(0), "{again}");
        assert!(again.events_named(UNNAMED).is_empty(), "{again}");
        assert_eq!(fs::read_to_string(&made).expect("read the file"), EDITED);
    }
}

/// A preview's change set holds no `removed` change for a made file
/// whose bytes changed, as it holds none for one that is gone, and the
/// preview names the file as one an apply would leave. It writes
/// nothing: the set is as it was.
#[test]
fn a_preview_s_change_set_holds_no_removed_change_for_a_file_whose_bytes_changed_and_the_preview_names_the_file()
 {
    let (scratch, less) = made_and_dropped();
    let sets = sets_of_a_run(scratch.dir.path());
    let before = files_in(&sets);
    fs::write(scratch.target().join("made"), "edited\n").expect("edit the file");

    let preview = scratch.preview(&less);

    assert_eq!(change_set(&preview)["removals"], json!([]), "{preview}");
    assert_eq!(
        preview.events_named(REMOVAL),
        [&left(&scratch, "made", "NotAsWritten", false)],
        "{preview}"
    );
    assert_eq!(files_in(&sets), before, "a preview writes nothing");
    assert_eq!(
        preview.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": false } } })),
        "{preview}"
    );
}

/// An entry is written before its epoch's first operation, so the set
/// may name a file as made that lusid never wrote: here the write fails,
/// since the file's directory is not there. A file a person then puts at
/// that path by hand is not lusid's, and a removal leaves it.
#[test]
fn a_file_put_by_hand_at_a_path_whose_entry_was_written_by_a_run_that_stopped_before_its_operation_is_left()
 {
    let scratch = Scratch::new();
    let plan = and_stays(&scratch, &three_files(&scratch));
    let never = scratch.target().join("missing").join("never");
    let with_never = format!(
        r#"{plan}  - module: "@resource/file"
    id: "never"
    params:
      state: "sourced"
      source: "./files/motd"
      path: {}
"#,
        in_a_plan(&never)
    );
    let failed = scratch.run(&with_never, &["--yes"]);
    assert_eq!(failed.code, Some(1), "{failed}");
    assert!(!never.exists(), "{failed}");
    let key = key_of("file", &never);
    let held = readings(&sets_of_a_run(scratch.dir.path()));
    assert!(held.contains(&(key.clone(), json!({ "thing": "made" }))));
    fs::create_dir(never.parent().expect("a parent")).expect("make the directory");
    fs::write(&never, "a person's own\n").expect("put a file there by hand");

    let apply = scratch.run(&plan, &["--yes"]);

    assert_eq!(apply.code, Some(0), "{apply}");
    let said = json!({
        "key": key,
        "paths": ["never"],
        "came": { "Left": { "why": "NotAsWritten", "dropped": true } },
    });
    assert_eq!(apply.events_named(REMOVAL), [&said], "{apply}");
    let holds = fs::read_to_string(&never).expect("read the file");
    assert_eq!(holds, "a person's own\n", "{apply}");
    let held = readings(&sets_of_a_run(scratch.dir.path()));
    assert!(held.iter().all(|(held, _)| *held != key), "{apply}");
}

/// The SHA-256 of the source every file of [`three_files`] has.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const AS_WANTED: &str = "58b771b2dd9fe4ef80c935a37f5956b8e8e2db0506a76e3196b7d0d6bebc4eee";

/// A secret short enough to guess: every text of its length is hashed in
/// no time.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const TOKEN: &str = "pin4827";

/// The SHA-256 of [`TOKEN`]'s bytes, as `printf pin4827 | sha256sum`
/// gives it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const TOKEN_DIGEST: &str = "3bac1ad3b0b7554c3d2b03081ad58102f03690ee604772eaf63665d073d74949";

/// Put [`TOKEN`] under the secrets directory of the project at `root`,
/// and return the item `token`: a file under `target` with that source,
/// so a file of a secret's content.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn token_item(root: &Path, target: &Path) -> String {
    let secrets = root.join("secrets");
    fs::create_dir_all(&secrets).expect("make the secrets directory");
    fs::write(secrets.join("token"), TOKEN).expect("write the secret");
    format!(
        r#"  - module: "@resource/file"
    id: "token"
    params:
      state: "sourced"
      source: "./secrets/token"
      path: "{}/token"
"#,
        target.display()
    )
}

/// The plan of [`three_files`], `stays` and `token`, a file of a
/// secret's content, and that plan with the item of `token` dropped.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn with_and_without_token(scratch: &Scratch) -> (String, String) {
    let less = and_stays(scratch, &three_files(scratch));
    let token = token_item(&scratch.dir.path().join("project"), &scratch.target());
    (format!("{less}{token}"), less)
}

/// The file beside the set every run here is handed, in `sets`, that
/// holds what lusid wrote of each secret's file.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn secrets_file(sets: &Path) -> PathBuf {
    sets.join(format!("{SET}.secrets"))
}

/// Every file under `dir` whose bytes hold `text`, by its path.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn files_holding(dir: &Path, text: &str) -> Vec<PathBuf> {
    let mut holding = Vec::new();
    for entry in fs::read_dir(dir).expect("read the directory") {
        let path = entry.expect("read an entry").path();
        let kind = fs::symlink_metadata(&path).expect("look at the entry");
        if kind.is_dir() {
            holding.extend(files_holding(&path, text));
        } else if kind.is_file() {
            let holds = fs::read(&path).expect("read the file");
            if String::from_utf8_lossy(&holds).contains(text) {
                holding.push(path);
            }
        }
    }
    holding
}

/// A secret dropped from a plan has its file deleted where the file is
/// still what lusid wrote, as any other file lusid made is: an apply
/// under `--yes` and one held to a preview's change set alike remove it,
/// drop its entry and leave nothing of it beside the set.
// Rests on a file sourced from the project's secrets directory, which is
// refused for Windows as the plan is read.
#[cfg(unix)]
#[test]
fn a_dropped_secret_s_file_whose_bytes_are_as_lusid_wrote_them_is_deleted_and_its_entry_dropped() {
    for held_to_a_change_set in [false, true] {
        let scratch = Scratch::new();
        let sets = sets_of_a_run(scratch.dir.path());
        let (with_token, less) = with_and_without_token(&scratch);
        scratch.apply(&with_token);
        let token = scratch.target().join("token");
        assert_eq!(fs::read_to_string(&token).expect("read the file"), TOKEN);
        assert!(secrets_file(&sets).is_file());

        let apply = match held_to_a_change_set {
            false => scratch.run(&less, &["--yes"]),
            true => {
                let preview = scratch.preview(&less);
                let removals = &change_set(&preview)["removals"];
                assert_eq!(
                    removals[0]["key"],
                    file(&scratch, "token", "").0.as_str(),
                    "{preview}"
                );
                assert!(token.exists(), "a preview removes nothing: {preview}");
                assert!(secrets_file(&sets).is_file(), "{preview}");
                let approved = written_change_set(&scratch, &preview);
                scratch.run(&less, &["--change-set", &approved])
            }
        };

        assert_eq!(apply.code, Some(0), "{apply}");
        let mut removed = listed(&scratch, "token");
        removed["came"] = json!({ "Removed": {} });
        assert_eq!(apply.events_named(REMOVAL), [&removed], "{apply}");
        assert!(!token.exists(), "{apply}");
        let key = file(&scratch, "token", "").0;
        let held = readings(&sets);
        assert!(held.iter().all(|(held, _)| *held != key), "{apply}");
        assert!(held.contains(&file(&scratch, "stays", "made")), "{apply}");
        assert!(!secrets_file(&sets).exists(), "{apply}");
    }
}

/// A removal never deletes data lusid did not write, and a secret's file
/// is held to that as any other is: one whose bytes a person changed
/// since is left as the person left it, with no ask and no operation,
/// its entry dropped, and the run says so by the key. What lusid wrote
/// of it goes with the entry.
// Rests on a file sourced from the project's secrets directory, which is
// refused for Windows as the plan is read.
#[cfg(unix)]
#[test]
fn a_dropped_secret_s_file_whose_bytes_changed_since_is_left_dropped_from_the_set_and_reported() {
    // Of the secret's own length, so the length says nothing.
    const EDITED: &str = "pin9310";
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let (with_token, less) = with_and_without_token(&scratch);
    scratch.apply(&with_token);
    let token = scratch.target().join("token");
    fs::write(&token, EDITED).expect("edit the file");

    let preview = scratch.preview(&less);
    assert_eq!(change_set(&preview)["removals"], json!([]), "{preview}");
    assert_eq!(
        preview.events_named(REMOVAL),
        [&left(&scratch, "token", "NotAsWritten", false)],
        "{preview}"
    );

    let apply = scratch.run(&less, &["--yes"]);

    assert_left_and_dropped(&scratch, &apply, "token", "NotAsWritten");
    assert_eq!(fs::read_to_string(&token).expect("read the file"), EDITED);
    assert!(!secrets_file(&sets).exists(), "{apply}");
}

/// What lusid wrote of a secret's file is its digest, which a guess at
/// the secret can be checked against. So the set holds of it only that
/// it is a secret, where it holds the digest of any other file, and
/// neither the stream, a change set, a run's record nor anything else a
/// run leaves holds the digest: one file does, beside the set, which is
/// its owner's alone to read, whatever the umask.
// Rests on a file sourced from the project's secrets directory, which is
// refused for Windows as the plan is read, and on a mode, an owner and a
// umask, which Unix alone has.
#[cfg(unix)]
#[test]
fn the_set_the_stream_a_change_set_and_a_run_s_record_hold_no_digest_of_a_secret_and_the_one_file_that_holds_it_is_its_owner_s_alone_to_read()
 {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let (with_token, less) = with_and_without_token(&scratch);

    let made = scratch.run_under_umask(&with_token, &["--yes"], "000");
    assert_eq!(made.code, Some(0), "{made}");
    // A second apply finds the file as wanted, and records it again.
    let found = scratch.run(&with_token, &["--yes"]);
    assert_eq!(found.code, Some(0), "{found}");
    let preview = scratch.preview(&less);
    let approved = written_change_set(&scratch, &preview);

    let text = fs::read_to_string(set_file(&sets)).expect("read the set");
    let set: Value = serde_json::from_str(&text).expect("the set is JSON");
    let entry = |name: &str| {
        let key = file(&scratch, name, "").0;
        let entries = set["entries"].as_array().expect("entries").iter();
        let mut of_key = entries.filter(|entry| entry["key"] == key.as_str());
        of_key.next().expect("the set holds the key").clone()
    };
    assert_eq!(entry("token")["first"], json!({ "thing": "made" }));
    assert_eq!(entry("token")["wrote"], json!("secret"), "{text}");
    assert_eq!(
        entry("made")["wrote"],
        json!({ "bytes": { "sha256": AS_WANTED, "len": 10 } }),
        "{text}"
    );

    let beside = secrets_file(&sets);
    let found_at = fs::metadata(&beside).expect("the file is there");
    assert_eq!(found_at.mode() & 0o7777, 0o600);
    assert_eq!(found_at.uid(), fs::metadata(&sets).expect("the sets").uid());
    assert_eq!(
        serde_json::from_str::<Value>(&fs::read_to_string(&beside).expect("read the file"))
            .expect("the file is JSON"),
        json!({
            "version": 7,
            "name": SET,
            "wrote": { file(&scratch, "token", "").0: { "bytes": { "sha256": TOKEN_DIGEST, "len": 7 } } },
        })
    );
    // The records, the logs, the set and the change set are all under
    // the scratch directory, and the secret's file is the one other
    // place the secret itself is.
    assert_eq!(files_holding(scratch.dir.path(), TOKEN_DIGEST), [beside]);
    assert!(
        !fs::read_to_string(&approved)
            .expect("read the change set")
            .contains(TOKEN_DIGEST)
    );
    let dropped = scratch.run(&less, &["--change-set", &approved]);
    assert_eq!(dropped.code, Some(0), "{dropped}");
    for run in [&made, &found, &preview, &dropped] {
        for said in [&run.stdout, &run.stderr] {
            assert!(!said.contains(TOKEN_DIGEST), "{run}");
            assert!(!said.contains(&TOKEN_DIGEST[..16]), "{run}");
        }
    }
    assert_eq!(
        files_holding(scratch.dir.path(), TOKEN_DIGEST),
        Vec::<PathBuf>::new()
    );
}

/// An entry of a secret's file written before a set held that it is one
/// holds nothing of what lusid wrote, and nothing is beside the set: it
/// reads as one that holds none, and its file is left, as it is, though
/// its bytes are those lusid wrote. So is one the set names as a
/// secret's whose digest somebody took from beside the set.
// Rests on a file sourced from the project's secrets directory, which is
// refused for Windows as the plan is read.
#[cfg(unix)]
#[test]
fn an_entry_of_a_secret_s_file_written_before_a_set_held_what_lusid_wrote_of_one_reads_as_holding_nothing_so_a_removal_leaves_its_file()
 {
    for version_before in [true, false] {
        let scratch = Scratch::new();
        let sets = sets_of_a_run(scratch.dir.path());
        let (with_token, less) = with_and_without_token(&scratch);
        scratch.apply(&with_token);
        fs::remove_file(secrets_file(&sets)).expect("remove the file beside the set");
        if version_before {
            let path = set_file(&sets);
            let mut set: Value =
                serde_json::from_str(&fs::read_to_string(&path).expect("read the set"))
                    .expect("JSON");
            assert_eq!(set["version"], 7);
            set["version"] = json!(3);
            let token = file(&scratch, "token", "").0;
            for entry in set["entries"].as_array_mut().expect("entries") {
                if entry["key"] == token.as_str() {
                    let wrote = entry.as_object_mut().expect("an entry").remove("wrote");
                    assert_eq!(wrote, Some(json!("secret")));
                }
            }
            fs::write(&path, set.to_string()).expect("write the set of the version before");
        }

        let preview = scratch.preview(&less);
        assert_eq!(change_set(&preview)["removals"], json!([]), "{preview}");
        let apply = scratch.run(&less, &["--yes"]);

        assert_left_and_dropped(&scratch, &apply, "token", "NothingRecorded");
        let holds = fs::read_to_string(scratch.target().join("token")).expect("read the file");
        assert_eq!(holds, TOKEN, "{apply}");
        let text = fs::read_to_string(set_file(&sets)).expect("read the set");
        assert!(text.starts_with(r#"{"version":7,"#), "{text}");
    }
}

/// An entry of a set of the version before holds nothing of what lusid
/// wrote, and reads as one that holds none: its file is left, as it is,
/// though its bytes are those lusid wrote. The apply writes the set as
/// this version.
#[test]
fn an_entry_of_a_set_of_the_version_before_holds_nothing_of_what_lusid_wrote_so_a_removal_leaves_its_file()
 {
    let (scratch, less) = made_and_dropped();
    let path = set_file(&sets_of_a_run(scratch.dir.path()));
    let mut set: Value =
        serde_json::from_str(&fs::read_to_string(&path).expect("read the set")).expect("JSON");
    assert_eq!(set["version"], 7);
    set["version"] = json!(2);
    for entry in set["entries"].as_array_mut().expect("entries") {
        let wrote = entry.as_object_mut().expect("an entry").remove("wrote");
        assert!(wrote.is_some(), "every file here has what lusid wrote");
    }
    fs::write(&path, set.to_string()).expect("write the set of the version before");

    let apply = scratch.run(&less, &["--yes"]);

    assert_left_and_dropped(&scratch, &apply, "made", "NothingRecorded");
    assert!(scratch.target().join("made").is_file(), "{apply}");
    let text = fs::read_to_string(&path).expect("read the set");
    assert!(text.starts_with(r#"{"version":7,"#), "{text}");
}

/// A plan of [`and_stays`] and one more item, `link`: a link lusid makes
/// at `link` under the target, to the project's `files/motd`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn and_link(scratch: &Scratch, plan: &str) -> String {
    format!(
        r#"{plan}  - module: "@resource/file"
    id: "link"
    params:
      state: "linked"
      source: "./files/motd"
      path: "{}/link"
"#,
        scratch.target().display()
    )
}

/// What lusid wrote of a `linked` file is a link, and a removal takes
/// the link itself and follows none: a link whose target has gone since
/// is something there, and is removed, and where the target is there it
/// stays. Anything at the path that is no link is not what lusid wrote,
/// and is left.
// Rests on a link, which the worker's tests make on Unix alone.
#[cfg(unix)]
#[test]
fn a_removal_of_a_link_lusid_made_removes_the_link_and_never_what_it_leads_to_and_leaves_a_file_put_in_its_place()
 {
    for (case, target_is_there) in [("gone", false), ("there", true), ("a file", true)] {
        let scratch = Scratch::new();
        let plan = and_stays(&scratch, &three_files(&scratch));
        scratch.apply(&and_link(&scratch, &plan));
        let link = scratch.target().join("link");
        let leads_to = scratch.dir.path().join("project/files/motd");
        assert_eq!(fs::read_link(&link).expect("a link"), leads_to, "{case}");
        if !target_is_there {
            fs::remove_file(&leads_to).expect("take the link's target away");
        }
        if case == "a file" {
            fs::remove_file(&link).expect("take the link away");
            fs::write(&link, "a person's own\n").expect("put a file in its place");
        }

        let run = scratch.run(&less(&plan, &["stays"]), &["--yes"]);

        assert_eq!(run.code, Some(0), "{case}: {run}");
        let came = match case {
            "a file" => left(&scratch, "link", "NotAsWritten", true)["came"].clone(),
            _ => json!({ "Removed": {} }),
        };
        let said: Vec<&Value> = run.events_named(REMOVAL);
        let of_link = said.iter().find(|said| said["paths"] == json!(["link"]));
        assert_eq!(of_link.expect("the link's removal")["came"], came, "{run}");
        assert_eq!(
            fs::symlink_metadata(&link).is_ok(),
            case == "a file",
            "{case}"
        );
        assert_eq!(leads_to.exists(), target_is_there, "{case}: {run}");
    }
}

/// A link put by hand at the path of a file lusid wrote is not what
/// lusid wrote: it is left, with what it leads to.
// Rests on a link, which the worker's tests make on Unix alone.
#[cfg(unix)]
#[test]
fn a_link_put_at_the_path_of_a_file_lusid_wrote_is_left() {
    let (scratch, less) = made_and_dropped();
    let made = scratch.target().join("made");
    fs::remove_file(&made).expect("take the file away");
    symlink(scratch.dir.path().join("elsewhere"), &made).expect("put a link at the path");

    let run = scratch.run(&less, &["--yes"]);

    assert_left_and_dropped(&scratch, &run, "made", "NotAsWritten");
    assert!(fs::symlink_metadata(&made).is_ok(), "the link is there");
}

/// At the seam of a worker that is not root: it reads the sets again
/// once the start of itself that keeps its set as root holds their lock,
/// removes the file, and drops the entry through that start. The set in
/// root's own directory then holds the entry no more. A worker that is
/// root does both by itself, and the set comes to the same.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_that_is_not_root_removes_a_dropped_file_once_its_start_as_root_holds_the_lock_and_drops_the_entry_through_it()
 {
    for (name, who) in [("worker", Who::NotRoot), ("root", Who::Root)] {
        let machine = ScratchVarLib::new();
        let target = machine.dir_of(name).join("target");
        let apply = |dropped: bool| {
            let plan = kept_and_dropped(&target, dropped);
            machine.run(name, who, &plan, &["--yes"], &grants_root(), &[])
        };
        let set = || readings_in(&machine.read(&format!("lusid/sets/{SET}.json")));
        let key = |name: &str| format!("file:{}/{name}", target.display());
        let made = |name: &str| (key(name), json!({ "thing": "made" }));

        let first = apply(true);
        assert_eq!(first.code, Some(0), "{name}: {first}");
        assert_eq!(set(), [made("kept"), made("dropped")], "{name}: {first}");

        let second = apply(false);

        assert_eq!(second.code, Some(0), "{name}: {second}");
        assert_eq!(
            second.events_named(REMOVAL),
            [&json!({ "key": key("dropped"), "paths": ["dropped"], "came": { "Removed": {} } })],
            "{name}: {second}"
        );
        assert!(!target.join("dropped").exists(), "{name}: {second}");
        assert!(target.join("kept").exists(), "{name}: {second}");
        assert_eq!(set(), [made("kept")], "{name}: {second}");
        // The set is root's still, and nothing stands beside it.
        assert_eq!(
            machine.var_lib_holds(),
            [
                "lusid 0:0 755".to_owned(),
                "lusid/sets 0:0 755".to_owned(),
                format!("lusid/sets/{SET}.json 0:0 644"),
            ],
            "{name}: {second}"
        );
    }
}

/// A worker that is not root hands what lusid wrote of a secret's file
/// to the start of itself that keeps the set as root, so the file that
/// holds it is root's, and no other user reads it: not the worker
/// itself. So its removal of a dropped secret's file reads that under
/// `sudo`, a preview too, and a `sudo` that grants nothing refuses the
/// run by the file's name before anything is probed.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_that_is_not_root_keeps_what_lusid_wrote_of_a_secret_s_file_as_root_s_alone_and_reads_it_under_sudo_to_delete_the_file()
 {
    const GRANTS_NOTHING: &str = "#!/bin/sh\necho 'sudo: a password is required' >&2\nexit 1\n";
    let machine = ScratchVarLib::new();
    let dir = machine.dir_of("worker");
    let target = dir.join("target");
    let kept = kept_and_dropped(&target, false);
    let with_token = format!("{kept}{}", token_item(&dir.join("project"), &target));
    let run = |plan: &str, args: &[&str], sudo: &str| {
        machine.run("worker", Who::NotRoot, plan, args, sudo, &[])
    };
    let key = format!("file:{}/token", target.display());

    let first = run(&with_token, &["--yes"], &grants_root());
    assert_eq!(first.code, Some(0), "{first}");
    assert_eq!(
        machine.var_lib_holds(),
        [
            "lusid 0:0 755".to_owned(),
            "lusid/sets 0:0 755".to_owned(),
            format!("lusid/sets/{SET}.json 0:0 644"),
            format!("lusid/sets/{SET}.secrets 0:0 600"),
        ],
        "{first}"
    );
    let set = machine.read(&format!("lusid/sets/{SET}.json"));
    assert!(set.contains(r#""wrote":"secret""#), "{set}");
    assert!(!set.contains(TOKEN_DIGEST), "{set}");

    // With nobody to grant it root, a preview is refused, and says what
    // it wanted root for.
    let refused = run(&kept, &["--preview"], GRANTS_NOTHING);
    assert_eq!(refused.code, Some(2), "{refused}");
    let ended = refused.events.last().expect("a final event").to_string();
    assert!(ended.contains(r#""kind":"Environment""#), "{refused}");
    assert!(
        ended.contains(&format!(
            "/var/lib/lusid/sets/{SET}.secrets is root's alone to read"
        )) && ended.contains(&key),
        "{refused}"
    );
    assert!(refused.events_named(REMOVAL).is_empty(), "{refused}");
    assert!(target.join("token").exists(), "{refused}");

    let preview = run(&kept, &["--preview"], &grants_root());
    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(change_set(&preview)["removals"][0]["key"], key.as_str());
    assert!(target.join("token").exists(), "{preview}");

    let second = run(&kept, &["--yes"], &grants_root());

    assert_eq!(second.code, Some(0), "{second}");
    assert_eq!(
        second.events_named(REMOVAL),
        [&json!({ "key": key, "paths": ["token"], "came": { "Removed": {} } })],
        "{second}"
    );
    assert!(!target.join("token").exists(), "{second}");
    assert_eq!(
        machine.var_lib_holds(),
        [
            "lusid 0:0 755".to_owned(),
            "lusid/sets 0:0 755".to_owned(),
            format!("lusid/sets/{SET}.json 0:0 644"),
        ],
        "{second}"
    );
    for run in [&first, &preview, &second] {
        for said in [&run.stdout, &run.stderr] {
            assert!(!said.contains(TOKEN_DIGEST), "{run}");
        }
    }
}

/// `plan`, as [`and_stays`] gives it, with one more item, `name`: a
/// directory with nothing at its path, which lusid makes, at `name`
/// under the target of `scratch`.
fn and_directory(scratch: &Scratch, plan: &str, name: &str) -> String {
    format!(
        r#"{plan}  - module: "@resource/directory"
    id: "{name}"
    params:
      state: "present"
      path: {}
"#,
        in_a_plan(&scratch.target().join(name))
    )
}

/// The key of the directory `name` under the target of `scratch`.
fn directory_key(scratch: &Scratch, name: &str) -> String {
    key_of("directory", &scratch.target().join(name))
}

/// What `run` says came of the removal of the thing the item `name`
/// declared.
fn came_of<'run>(run: &'run Run, name: &str) -> &'run Value {
    let said = run.events_named(REMOVAL);
    let of_name = said.iter().find(|said| said["paths"] == json!([name]));
    &of_name.unwrap_or_else(|| panic!("no removal of {name}: {run}"))["came"]
}

/// What a person put in the directory `held`.
const THEIRS: &str = "a person's own\n";

/// A machine after the apply of a plan that makes a directory of each of
/// `names`, and the plan with their items dropped.
fn directories_dropped(names: &[&str]) -> (Scratch, String) {
    let scratch = Scratch::new();
    let kept = and_stays(&scratch, &three_files(&scratch));
    let plan = names.iter().fold(kept.clone(), |plan, name| {
        and_directory(&scratch, &plan, name)
    });
    scratch.apply(&plan);
    for name in names {
        assert!(scratch.target().join(name).is_dir(), "lusid made {name}");
    }
    (scratch, kept)
}

/// A machine as [`directories_dropped`] leaves it, of two directories.
/// `empty` is as lusid made it, and `held` has gained a file a person put
/// there.
fn held_and_empty_dropped() -> (Scratch, String) {
    let (scratch, kept) = directories_dropped(&["held", "empty"]);
    let theirs = scratch.target().join("held").join("theirs");
    fs::write(theirs, THEIRS).expect("put a file in the directory");
    (scratch, kept)
}

/// Assert that the machine of [`held_and_empty_dropped`] holds what a
/// removal never takes: the directory that holds a file, with its file.
fn assert_held_stays(scratch: &Scratch, run: &Run) {
    let theirs = scratch.target().join("held").join("theirs");
    let theirs = fs::read_to_string(theirs).expect("read the file");
    assert_eq!(theirs, THEIRS, "{run}");
}

/// Assert that the set of `scratch` holds no directory, and still holds
/// the file the plan names.
fn assert_no_directory_is_held(scratch: &Scratch, run: &Run) {
    let held = readings(&sets_of_a_run(scratch.dir.path()));
    let of_a_directory = |(key, _): &(String, Value)| key.starts_with("directory:");
    assert!(!held.iter().any(of_a_directory), "{run}");
    assert!(held.contains(&file(scratch, "stays", "made")), "{run}");
}

/// A directory lusid made is removed only where it is empty. A dropped
/// one that holds a file is left with its file: no operation, its entry
/// dropped, and the run says so by the key. An empty one lusid made is
/// removed and its entry dropped, behind the removals' ask or as a change
/// set holds it. The next run has nothing more to say of either.
#[test]
fn a_dropped_directory_lusid_made_that_holds_a_file_is_left_with_its_file_reported_and_dropped_from_the_set_and_an_empty_one_is_removed_and_its_entry_dropped()
 {
    for held_to_a_change_set in [false, true] {
        let (scratch, kept) = held_and_empty_dropped();

        let apply = match held_to_a_change_set {
            false => scratch.run(&kept, &["--yes"]),
            true => {
                let approved = written_change_set(&scratch, &scratch.preview(&kept));
                scratch.run(&kept, &["--change-set", &approved])
            }
        };

        assert_eq!(apply.code, Some(0), "{apply}");
        assert_eq!(*came_of(&apply, "empty"), json!({ "Removed": {} }));
        let left = json!({ "Left": { "why": "NotEmpty", "dropped": true } });
        assert_eq!(*came_of(&apply, "held"), left, "{apply}");
        assert_eq!(apply.events_named(REMOVAL).len(), 2, "{apply}");
        // One operation, of the empty directory, and it removes that
        // directory alone.
        let operations = apply.events_named("OperationsApplyEpochAdded");
        assert_eq!(operations.len(), 1, "{apply}");
        assert_eq!(operations[0]["phase"], "Removal", "{apply}");
        let empty = scratch.target().join("empty");
        assert_eq!(
            operations[0]["operations"],
            json!([{ "Directory": { "RemoveEmpty": { "path": empty } } }]),
            "{apply}"
        );
        assert_eq!(
            scratch.target_holds(),
            ["changed", "found", "held", "made", "stays"],
            "{apply}"
        );
        assert_held_stays(&scratch, &apply);
        assert_no_directory_is_held(&scratch, &apply);

        let again = scratch.run(&kept, &["--yes"]);
        assert_eq!(again.code, Some(0), "{again}");
        assert!(again.events_named(UNNAMED).is_empty(), "{again}");
        assert_held_stays(&scratch, &again);
    }
}

/// A preview probes a dropped directory's undo and removes nothing. Its
/// change set holds a `removed` change for an empty directory lusid
/// made, and none for one that holds a file: the preview names that one
/// as one an apply would leave, and says why. It writes nothing: the set
/// is as it was.
#[test]
fn a_preview_s_change_set_holds_a_removed_change_for_an_empty_directory_lusid_made_and_none_for_one_that_holds_a_file_which_the_preview_names()
 {
    let (scratch, kept) = held_and_empty_dropped();
    let sets = sets_of_a_run(scratch.dir.path());
    let before = files_in(&sets);

    let preview = scratch.preview(&kept);

    let path = scratch.target().join("empty");
    assert_eq!(
        change_set(&preview)["removals"],
        json!([{
            "key": directory_key(&scratch, "empty"),
            "paths": ["empty"],
            "resource_type": "directory",
            "kind": "Removed",
            "change": { "Directory": { "RemoveEmpty": { "path": path } } },
        }]),
        "{preview}"
    );
    let would_leave = json!({ "Left": { "why": "NotEmpty", "dropped": false } });
    assert_eq!(*came_of(&preview, "held"), would_leave);
    assert_eq!(preview.events_named(REMOVAL).len(), 1, "{preview}");
    assert!(path.is_dir(), "a preview removes nothing: {preview}");
    assert_held_stays(&scratch, &preview);
    assert_eq!(files_in(&sets), before, "a preview writes nothing");
}

/// A link at a dropped directory's path is left, with what it leads to:
/// the removal's probe does not follow it, and the directory it leads to
/// is empty here, so one that did would take the link for an empty
/// directory of lusid's. A preview names it as one an apply would leave,
/// holds no change for it and writes nothing. An apply under `--yes` and
/// one held to that change set alike run no operation for it and drop its
/// entry, beside an empty directory lusid made, which each removes. The
/// next run has nothing more to say of it.
// Rests on a link, which the worker's tests make on Unix alone.
#[cfg(unix)]
#[test]
fn a_link_at_a_dropped_directory_s_path_is_left_with_what_it_leads_to_named_by_a_preview_and_dropped_from_the_set_by_an_apply()
 {
    for held_to_a_change_set in [false, true] {
        let (scratch, kept) = directories_dropped(&["swapped", "empty"]);
        let sets = sets_of_a_run(scratch.dir.path());
        let link = scratch.target().join("swapped");
        let led_to = scratch.dir.path().join("led-to");
        fs::create_dir(&led_to).expect("make the directory the link leads to");
        fs::remove_dir(&link).expect("take the directory away");
        symlink(&led_to, &link).expect("put a link at its path");
        let assert_link_stays = |run: &Run| {
            let found = fs::symlink_metadata(&link).expect("the link is there");
            assert!(found.is_symlink(), "{run}");
            assert!(led_to.is_dir(), "what the link leads to stays: {run}");
        };
        let left =
            |dropped: bool| json!({ "Left": { "why": "NotADirectory", "dropped": dropped } });
        let before = files_in(&sets);

        let preview = scratch.preview(&kept);

        let removals = change_set(&preview)["removals"].as_array();
        let removals = removals.expect("removals");
        assert_eq!(removals.len(), 1, "{preview}");
        let empty_key = directory_key(&scratch, "empty");
        assert_eq!(removals[0]["key"], empty_key.as_str(), "{preview}");
        assert_eq!(*came_of(&preview, "swapped"), left(false), "{preview}");
        assert_eq!(preview.events_named(REMOVAL).len(), 1, "{preview}");
        assert_link_stays(&preview);
        assert_eq!(files_in(&sets), before, "a preview writes nothing");

        let apply = match held_to_a_change_set {
            false => scratch.run(&kept, &["--yes"]),
            true => {
                let approved = written_change_set(&scratch, &preview);
                scratch.run(&kept, &["--change-set", &approved])
            }
        };

        assert_eq!(apply.code, Some(0), "{apply}");
        assert_eq!(*came_of(&apply, "swapped"), left(true), "{apply}");
        assert_eq!(*came_of(&apply, "empty"), json!({ "Removed": {} }));
        assert_eq!(apply.events_named(REMOVAL).len(), 2, "{apply}");
        let operations = apply.events_named("OperationsApplyEpochAdded");
        assert_eq!(operations.len(), 1, "{apply}");
        let empty = scratch.target().join("empty");
        assert_eq!(
            operations[0]["operations"],
            json!([{ "Directory": { "RemoveEmpty": { "path": empty } } }]),
            "{apply}"
        );
        assert_link_stays(&apply);
        assert_no_directory_is_held(&scratch, &apply);

        let again = scratch.run(&kept, &["--yes"]);
        assert_eq!(again.code, Some(0), "{again}");
        assert!(again.events_named(UNNAMED).is_empty(), "{again}");
        assert_link_stays(&again);
    }
}

/// A directory dropped together with a file lusid made in it is removed
/// with the file. Every removal is probed before any is made, so the
/// directory's probe finds the file in it: the run counts out what it
/// takes, removes the file first, and then the directory, which is
/// empty by then. The file's entry requires nothing, since the
/// directory was there when its item came, and it is the later of the
/// two, so place alone removes it first here: the order a directory's
/// path gives against place is held at the core's seam. Neither key is
/// left in the set. A preview's change set holds both
/// removals, and the apply held to it makes both.
#[test]
fn a_directory_dropped_together_with_a_file_lusid_made_in_it_is_removed_with_the_file_and_neither_is_left_in_the_set()
 {
    for held_to_a_change_set in [false, true] {
        let scratch = Scratch::new();
        let sets = sets_of_a_run(scratch.dir.path());
        let kept = and_stays(&scratch, &three_files(&scratch));
        let with_dir = and_directory(&scratch, &kept, "dir");
        scratch.apply(&with_dir);
        let inner = scratch.target().join("dir").join("inner");
        let with_both = format!(
            r#"{with_dir}  - module: "@resource/file"
    id: "inner"
    params:
      state: "sourced"
      source: "./files/motd"
      path: {}
"#,
            in_a_plan(&inner)
        );
        scratch.apply(&with_both);
        assert!(inner.is_file(), "lusid made the file in the directory");
        let inner_key = key_of("file", &inner);
        let dir_key = directory_key(&scratch, "dir");
        let set: Value = serde_json::from_str(&fs::read_to_string(set_file(&sets)).expect("read"))
            .expect("the set is JSON");
        let entries = set["entries"].as_array().expect("entries");
        let of_inner = entries
            .iter()
            .find(|entry| entry["key"] == inner_key.as_str());
        assert_eq!(of_inner.expect("the file's entry")["requires"], json!([]));

        let apply = match held_to_a_change_set {
            false => scratch.run(&kept, &["--yes"]),
            true => {
                let preview = scratch.preview(&kept);
                let removals = change_set(&preview)["removals"]
                    .as_array()
                    .expect("removals");
                let keys: Vec<&Value> = removals.iter().map(|removal| &removal["key"]).collect();
                assert_eq!(keys, [dir_key.as_str(), inner_key.as_str()], "{preview}");
                assert!(preview.events_named(REMOVAL).is_empty(), "{preview}");
                let approved = written_change_set(&scratch, &preview);
                scratch.run(&kept, &["--change-set", &approved])
            }
        };

        assert_eq!(apply.code, Some(0), "{apply}");
        let removed: Vec<&Value> = apply.events_named(REMOVAL);
        let keys: Vec<&Value> = removed.iter().map(|removal| &removal["key"]).collect();
        assert_eq!(keys, [inner_key.as_str(), dir_key.as_str()], "{apply}");
        for removal in removed {
            assert_eq!(removal["came"], json!({ "Removed": {} }), "{apply}");
        }
        assert_eq!(
            scratch.target_holds(),
            ["changed", "found", "made", "stays"],
            "{apply}"
        );
        let held = readings(&sets);
        let gone = |(key, _): &(String, Value)| *key != inner_key && *key != dir_key;
        assert!(held.iter().all(gone), "{apply}");
    }
}

/// The undo of a directory whose item had `sudo: true` reaches it under
/// `sudo`: the probe of what is at the path, the listing of what it
/// holds, and the `rmdir`, which removes the directory itself and
/// nothing under it. One that holds a file is left under `sudo` too,
/// with no `rmdir` started.
// Rests on `sudo`, with a stand-in that is a shell script, which Unix
// alone has.
#[cfg(unix)]
#[test]
fn a_dropped_directory_under_sudo_is_probed_and_removed_under_sudo_and_left_where_it_holds_a_file()
{
    for holds_a_file in [false, true] {
        let scratch = Scratch::where_a_program_runs();
        let dir = scratch.dir.path();
        let target = scratch.target();
        let calls = dir.join("sudo-calls");
        let sudo = grants_and_writes_each_call_to(&calls);
        let kept = kept_and_dropped_under_sudo(&target, false);
        let made = target.join("made-under-sudo");
        let first = format!(
            r#"{kept}  - module: "@resource/directory"
    id: "dropped"
    params:
      state: "present"
      path: "{}"
      sudo: true
"#,
            made.display()
        );
        let run = run_worker_with_programs(dir, &first, &["--yes"], &[("sudo", &sudo)]);
        assert_eq!(run.code, Some(0), "{run}");
        assert!(made.is_dir(), "{run}");
        if holds_a_file {
            fs::write(made.join("theirs"), THEIRS).expect("put a file in the directory");
        }

        fs::write(&calls, "").expect("start the list of calls again");
        let run = run_worker_with_programs(dir, &kept, &["--yes"], &[("sudo", &sudo)]);

        assert_eq!(run.code, Some(0), "{run}");
        let called = fs::read_to_string(&calls).expect("read the calls");
        let called: Vec<&str> = called.lines().collect();
        assert_eq!(called[0], "true", "{called:?}");
        let lists = |call: &&&str| call.contains("find") && call.contains("head -c");
        assert_eq!(called.iter().filter(lists).count(), 1, "{called:?}");
        let removes = format!("rmdir -- {}", made.display());
        let removed = called.iter().any(|call| *call == removes);
        assert_eq!(removed, !holds_a_file, "{called:?}");
        assert_eq!(made.is_dir(), holds_a_file, "{run}");
        let came = match holds_a_file {
            true => json!({ "Left": { "why": "NotEmpty", "dropped": true } }),
            false => json!({ "Removed": {} }),
        };
        assert_eq!(*came_of(&run, "dropped"), came, "{run}");
        if holds_a_file {
            let theirs = fs::read_to_string(made.join("theirs")).expect("read the file");
            assert_eq!(theirs, THEIRS, "{run}");
        }
    }
}
