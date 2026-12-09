//! A description that stops naming a file lusid made has the file removed
//! by an apply that asks: the ask shows the removal, a yes or `--yes`
//! approves it, and the apply deletes the file and drops its entry,
//! before it probes anything of the plan. A preview lists the removal and
//! removes nothing, and an apply held to a change set stops by name where
//! its set gives one, since a change set holds none.
//!
//! Every file here is under a test's scratch target.

use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

use serde_json::{Value, json};

use crate::entries::{file, readings, readings_in, three_files};
use crate::harness::{
    Gate, Run, SET, Say, Scratch, ScratchVarLib, Who, grants_root, run_keeping_sets_in,
    run_worker_with_programs, sets_dir, start_worker, wait_for,
};
use crate::preview::change_set;
use crate::set::{A_PROBE_STARTS, ANOTHER_PLAN, files_in, set_file};
use crate::sudo::GRANTS;
use crate::unnamed::{UNNAMED, and_stays, kept_and_dropped, less, listed, unnamed};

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
    let held = readings(&sets_dir(scratch.dir.path()));
    assert!(held.contains(&file(scratch, "made", "made")), "{run}");
}

#[test]
fn after_an_item_of_a_file_lusid_made_is_dropped_an_apply_under_yes_deletes_the_file_and_drops_the_entry()
 {
    let (scratch, less) = made_and_dropped();
    let sets = sets_dir(scratch.dir.path());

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
    let held = readings(&sets_dir(scratch.dir.path()));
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
    let sets = sets_dir(scratch.dir.path());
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

/// A preview reports the removal and removes nothing, and its change set
/// holds no answer for the removed key. An apply held to that change set
/// stops by name: before any probe, with the file in place and the set
/// byte for byte as it was, and its message names the way through.
#[test]
fn a_preview_reports_the_removal_and_an_apply_held_to_its_change_set_stops_by_name_before_any_operation_with_the_file_in_place_and_the_set_byte_for_byte_as_it_was()
 {
    let (scratch, less) = made_and_dropped();
    let sets = sets_dir(scratch.dir.path());
    let before = files_in(&sets);
    let key = file(&scratch, "made", "").0;

    let preview = scratch.preview(&less);

    assert_eq!(*unnamed(&preview), removing_made(&scratch), "{preview}");
    assert!(preview.events_named(REMOVAL).is_empty(), "{preview}");
    assert!(preview.events_named("EpochReady").is_empty(), "{preview}");
    let answers = change_set(&preview)["answers"].as_array().expect("answers");
    assert_eq!(answers.len(), 3, "{preview}");
    assert!(answers.iter().all(|answer| answer["atom"] != key.as_str()));
    assert!(scratch.target().join("made").is_file(), "{preview}");
    assert_eq!(files_in(&sets), before, "a preview writes nothing");

    let approved = scratch.dir.path().join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");
    let approved = approved.to_str().expect("a scratch path is UTF-8");
    let apply = scratch.run(&less, &["--change-set", approved]);

    assert_eq!(apply.code, Some(3), "{apply}");
    for event in [A_PROBE_STARTS, "OperationApplyStart", UNNAMED, REMOVAL] {
        assert!(apply.events_named(event).is_empty(), "{event}: {apply}");
    }
    let error = &apply.events_named("RunEnded")[0]["Failed"]["error"];
    assert_eq!(error["kind"], "ChangeSet", "{apply}");
    let message = error["message"].as_str().expect("a message");
    for named in [
        key.as_str(),
        "a change set holds no removal",
        "`lusid apply --yes`",
        "`lusid apply --step`",
        "the set is as it was",
    ] {
        assert!(message.contains(named), "{named:?} is named: {message}");
    }
    assert!(scratch.target().join("made").is_file(), "{apply}");
    assert_eq!(files_in(&sets), before, "{apply}");
}

/// A plan of two files under `target`, `kept` and `dropped`, the second
/// reached under `sudo`, or of `kept` alone, which starts no `sudo`.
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
#[test]
fn a_dropped_file_under_sudo_is_removed_under_sudo_and_a_run_whose_one_step_under_sudo_is_that_removal_authenticates_before_it()
 {
    let scratch = Scratch::where_a_program_runs();
    let dir = scratch.dir.path();
    let target = scratch.target();
    let sets = sets_dir(dir);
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

/// The text of a set named `name` that holds the file `held` under the
/// target of `scratch` as a thing lusid made for another description.
fn another_set_holding(scratch: &Scratch, name: &str, held: &str) -> String {
    let entry = json!({
        "key": file(scratch, held, "").0,
        "paths": ["theirs"],
        "requires": [],
        "sudo": false,
        "first": { "thing": "made" },
    });
    let set = json!({ "version": 2, "name": name, "plan": "theirs.lusid", "entries": [entry] });
    format!("{set}\n")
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
    let sets = sets_dir(dir);
    let plan = and_stays(&scratch, &three_files(&scratch));
    // The set is last written by another plan file than the held run's,
    // so that run says so, once it has read the sets and before it takes
    // their lock.
    let first = run_keeping_sets_in(dir, &sets, "first.lusid", &plan, &["--yes"]);
    assert_eq!(first.code, Some(0), "{first}");
    let less = less(&plan, &["changed", "found", "stays"]);
    let gate = Gate::new(dir);

    let worker = start_worker(dir, &less, &["--yes"], &[gate.hold_at(ANOTHER_PLAN)]);
    let held = gate.held(&worker);
    let theirs = sets.join("another.json");
    fs::write(&theirs, another_set_holding(&scratch, "another", "made")).expect("write the set");
    fs::set_permissions(&theirs, fs::Permissions::from_mode(0o644)).expect("set its mode");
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
        fs::read_to_string(&theirs).expect("read the other set"),
        another_set_holding(&scratch, "another", "made"),
        "the other set is as it was"
    );
    assert_ne!(SET, "another", "the other set is none of the run's own");
}

/// A link stands at the made file's path. The removal reads the path
/// itself and follows no link: a link whose target is missing is
/// something there, and is removed, the link and nothing else. A link
/// to a file is removed the same way, and the file it led to stays.
#[test]
fn a_removal_at_a_path_that_holds_a_link_whose_target_is_missing_removes_the_link_and_never_what_a_link_leads_to()
 {
    for target_is_there in [false, true] {
        let (scratch, less) = made_and_dropped();
        let made = scratch.target().join("made");
        let leads_to = scratch.dir.path().join("elsewhere");
        if target_is_there {
            fs::write(&leads_to, "a person's own\n").expect("write the link's target");
        }
        fs::remove_file(&made).expect("take the file away");
        symlink(&leads_to, &made).expect("put a link at the path");

        let run = scratch.run(&less, &["--yes"]);

        assert_eq!(run.code, Some(0), "{run}");
        assert_eq!(
            run.events_named(REMOVAL),
            [&came(&scratch, json!({ "Removed": {} }))],
            "{run}"
        );
        assert!(fs::symlink_metadata(&made).is_err(), "the link is gone");
        assert_eq!(leads_to.exists(), target_is_there, "{run}");
        if target_is_there {
            let holds = fs::read_to_string(&leads_to).expect("read the link's target");
            assert_eq!(holds, "a person's own\n", "{run}");
        }
    }
}

/// An entry holds nothing of a file's content, so a made file whose
/// bytes a person changed since lusid wrote it is deleted as any made
/// file is, and only behind an ask that shows its removal: with nobody
/// there the file stands as the person left it, and a yes deletes it.
#[test]
fn a_made_file_whose_bytes_changed_since_lusid_wrote_it_is_deleted_only_behind_an_ask_that_shows_its_removal()
 {
    let (scratch, less) = made_and_dropped();
    let made = scratch.target().join("made");
    fs::write(&made, "edited by hand since\n").expect("edit the file");

    let nobody = scratch.run(&less, &[]);

    assert_eq!(nobody.code, Some(4), "{nobody}");
    let asks = removal_asks(&nobody);
    assert_eq!(asks.len(), 1, "{nobody}");
    let label = &asks[0]["change_labels"][0];
    assert_eq!(label["atom"], file(&scratch, "made", "").0, "{nobody}");
    assert_eq!(label["kind"], "Removed", "{nobody}");
    assert_eq!(
        fs::read_to_string(&made).expect("read the file"),
        "edited by hand since\n",
        "{nobody}"
    );
    assert_made_is_held(&scratch, &nobody);

    let yes = scratch.run_answering(&less, &["--answers"], &[Say::Yes]);
    assert_eq!(yes.code, Some(0), "{yes}");
    assert_eq!(removal_asks(&yes).len(), 1, "{yes}");
    assert!(
        place_of(&yes, "EpochReady") < place_of(&yes, REMOVAL),
        "{yes}"
    );
    assert!(!made.exists(), "{yes}");
}

/// At the seam of a worker that is not root: it reads the sets again
/// once the start of itself that keeps its set as root holds their lock,
/// removes the file, and drops the entry through that start. The set in
/// root's own directory then holds the entry no more. A worker that is
/// root does both by itself, and the set comes to the same.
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
