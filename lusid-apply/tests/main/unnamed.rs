//! A run reads its managed set against its plan before its first probe,
//! and says which keys the plan stopped naming. One lusid found or
//! changed is forgotten: an apply drops its entry, and the thing stays as
//! lusid last left it. Nothing is done to the thing of a forgotten key.
//! What becomes of a dropped key lusid made is in `removal.rs`.
//!
//! Every plan here is of files under the test's scratch target, written
//! into the plan as the machine spells them ([`in_a_plan`]), so every
//! system the worker is built for runs it. The test of a `command` is
//! Unix's, and the one of a worker that is not root is Linux's.

use std::fs;

use serde_json::{Value, json};

use crate::entries::{file, readings, three_files};
use crate::harness::{
    Run, SET, Scratch, in_a_plan, key_of, sets_in, sets_of_a_run, text_in_a_plan,
};
use crate::preview::change_set;
use crate::set::{A_PROBE_STARTS, set_file};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use {
    crate::entries::readings_in,
    crate::harness::{ScratchVarLib, Who, grants_root},
};

pub(crate) const UNNAMED: &str = "SetHoldsUnnamed";

/// The one event of `run` that says what its set holds that the plan
/// stopped naming, which stands before the run's first probe.
pub(crate) fn unnamed(run: &Run) -> &Value {
    let said = run.events_named(UNNAMED);
    assert_eq!(said.len(), 1, "{run}");
    let place = |name: &str| {
        run.events
            .iter()
            .position(|event| event.get(name).is_some())
    };
    if let Some(probe) = place(A_PROBE_STARTS) {
        assert!(place(UNNAMED) < Some(probe), "{run}");
    }
    said[0]
}

/// One key as the event lists it: the file `name` under the target of
/// `scratch`, which the item at the path `name` declared.
pub(crate) fn listed(scratch: &Scratch, name: &str) -> Value {
    json!({ "key": file(scratch, name, "").0, "paths": [name] })
}

/// `plan`, as [`three_files`] gives it, with only the item of each of
/// `kept` left in it: the plan has stopped naming the others.
pub(crate) fn less(plan: &str, kept: &[&str]) -> String {
    const ITEM: &str = "  - module:";
    let mut items = plan.split(ITEM);
    let head = items.next().expect("what stands before the first item");
    let is_kept = |item: &&str| {
        let mut kept = kept.iter();
        kept.any(|name| item.contains(&format!("id: \"{name}\"")))
    };
    let kept: String = items
        .filter(is_kept)
        .map(|item| format!("{ITEM}{item}"))
        .collect();
    format!("{head}{kept}")
}

/// `plan`, as [`three_files`] gives it, with one more item, `stays`: a
/// file with nothing at its path, which lusid makes. A test whose plan
/// stops naming `made` keeps `stays`, so that the set records a made key
/// the plan still names: a plan that names none is refused.
pub(crate) fn and_stays(scratch: &Scratch, plan: &str) -> String {
    format!(
        r#"{plan}  - module: "@resource/file"
    id: "stays"
    params:
      state: "present"
      path: {}
"#,
        in_a_plan(&scratch.target().join("stays"))
    )
}

/// What the file `name` under the target of `scratch` holds.
fn holds(scratch: &Scratch, name: &str) -> String {
    fs::read_to_string(scratch.target().join(name)).expect("read the file")
}

#[test]
fn a_dropped_file_lusid_found_is_left_reported_and_forgotten_and_one_lusid_changed_is_left_as_lusid_last_wrote_it()
 {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);
    scratch.apply(&plan);

    let run = scratch.run(&less(&plan, &["made"]), &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        *unnamed(&run),
        json!({
            "no_set": false,
            "forgotten": [listed(&scratch, "changed"), listed(&scratch, "found")],
            "waiting": [],
            "left": [],
            "named_to_forget": [],
            "held_by_others": [],
            "removing": [],
        }),
        "{run}"
    );
    assert_eq!(readings(&sets), [file(&scratch, "made", "made")], "{run}");
    // Nothing ran, and both files stand: the one lusid changed as lusid
    // last wrote it, from the source.
    assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
    assert_eq!(scratch.target_holds(), ["changed", "found", "made"]);
    assert_eq!(holds(&scratch, "changed"), "as wanted\n");
    assert_eq!(holds(&scratch, "found"), "as wanted\n");

    // Forgotten once: the next run's set holds no key the plan does not
    // name, and it says nothing of its set.
    let again = scratch.run(&less(&plan, &["made"]), &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    assert!(again.events_named(UNNAMED).is_empty(), "{again}");
}

#[test]
fn a_machine_with_no_set_has_no_candidate_and_the_run_says_so_and_an_apply_makes_the_set_after() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);
    let no_set = json!({
        "no_set": true,
        "forgotten": [],
        "waiting": [],
        "left": [],
        "named_to_forget": [],
        "held_by_others": [],
        "removing": [],
    });

    let preview = scratch.preview(&plan);
    assert_eq!(*unnamed(&preview), no_set, "{preview}");
    assert!(!sets.exists(), "a preview makes nothing");

    let first = scratch.run(&plan, &["--yes"]);
    assert_eq!(first.code, Some(0), "{first}");
    assert_eq!(*unnamed(&first), no_set, "{first}");
    assert_eq!(readings(&sets).len(), 3, "{first}");

    // The machine has a set now, which holds no key the plan stopped
    // naming: nothing is said.
    let second = scratch.run(&plan, &["--yes"]);
    assert_eq!(second.code, Some(0), "{second}");
    assert!(second.events_named(UNNAMED).is_empty(), "{second}");
}

/// The dropped keys were recorded at the paths `changed` and `found`,
/// and a run of the part `made` is over neither: it says nothing of
/// them and forgets none. A run of the whole plan then reads both.
#[test]
fn a_run_of_a_part_reports_and_forgets_no_key_recorded_outside_the_selection() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);
    scratch.apply(&plan);
    let before = fs::read_to_string(set_file(&sets)).expect("read the set");
    let less = less(&plan, &["made"]);

    for args in [
        &["--yes", "--select", "made"][..],
        &["--preview", "--select", "made"][..],
    ] {
        let part = scratch.run(&less, args);

        assert_eq!(part.code, Some(0), "{part}");
        assert!(part.events_named(UNNAMED).is_empty(), "{part}");
        assert_eq!(
            fs::read_to_string(set_file(&sets)).expect("read the set"),
            before,
            "{part}"
        );
    }

    let whole = scratch.run(&less, &["--yes"]);
    assert_eq!(whole.code, Some(0), "{whole}");
    assert_eq!(
        unnamed(&whole)["forgotten"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(readings(&sets), [file(&scratch, "made", "made")], "{whole}");
}

/// A preview lists what an apply would forget, and writes nothing. An
/// apply held to that preview's change set then forgets it: a forgotten
/// key is no change, and no change set holds one.
#[test]
fn a_preview_reports_what_an_apply_would_forget_and_leaves_the_set_byte_for_byte_as_it_was() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);
    scratch.apply(&plan);
    let before = fs::read(set_file(&sets)).expect("read the set");
    let less = less(&plan, &["made", "changed"]);

    let preview = scratch.preview(&less);

    let would = json!({
        "no_set": false,
        "forgotten": [listed(&scratch, "found")],
        "waiting": [],
        "left": [],
        "named_to_forget": [],
        "held_by_others": [],
        "removing": [],
    });
    assert_eq!(*unnamed(&preview), would, "{preview}");
    assert_eq!(fs::read(set_file(&sets)).expect("read the set"), before);
    assert_eq!(
        sets_in(&sets),
        [format!("{SET}.json")],
        "nothing beside the set"
    );

    let approved = scratch.dir.path().join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");
    let approved = approved.to_str().expect("a scratch path is UTF-8");
    let apply = scratch.run(&less, &["--change-set", approved]);

    assert_eq!(apply.code, Some(0), "{apply}");
    assert_eq!(*unnamed(&apply), would, "{apply}");
    assert_eq!(
        readings(&sets),
        [
            file(&scratch, "made", "made"),
            file(&scratch, "changed", "changed"),
        ],
        "{apply}"
    );
}

/// A plan of the files `kept` and `dropped` under `target`, or of `kept`
/// alone. A test makes `dropped` before the first apply, so lusid finds
/// it.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub(crate) fn kept_and_dropped(target: &std::path::Path, dropped: bool) -> String {
    let item = |name: &str| {
        format!(
            r#"  - module: "@resource/file"
    id: "{name}"
    params:
      state: "present"
      path: "{}/{name}"
"#,
            target.display()
        )
    };
    let dropped = if dropped {
        item("dropped")
    } else {
        String::new()
    };
    format!(
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n{}{dropped}",
        item("kept")
    )
}

/// At the seam of a worker that is not root: what it forgets goes to the
/// start of itself that keeps the set as root, as one line, and the set
/// in root's own directory then holds the entry no more. A worker that
/// is root forgets by its own write, and the set comes to the same.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_that_is_not_root_forgets_an_entry_through_the_start_that_keeps_its_set_as_root() {
    for (name, who) in [("worker", Who::NotRoot), ("root", Who::Root)] {
        let machine = ScratchVarLib::new();
        let target = machine.dir_of(name).join("target");
        fs::write(target.join("dropped"), "").expect("write the file lusid finds");
        let apply = |dropped: bool| {
            let plan = kept_and_dropped(&target, dropped);
            machine.run(name, who, &plan, &["--yes"], &grants_root(), &[])
        };
        let set = || readings_in(&machine.read(&format!("lusid/sets/{SET}.json")));
        let key = |name: &str| format!("file:{}/{name}", target.display());

        let first = apply(true);
        assert_eq!(first.code, Some(0), "{name}: {first}");
        assert_eq!(
            set(),
            [
                (key("kept"), json!({ "thing": "made" })),
                (key("dropped"), json!({ "thing": "found" })),
            ],
            "{name}: {first}"
        );

        let second = apply(false);

        assert_eq!(second.code, Some(0), "{name}: {second}");
        assert_eq!(
            unnamed(&second)["forgotten"],
            json!([{ "key": key("dropped"), "paths": ["dropped"] }]),
            "{name}: {second}"
        );
        assert_eq!(
            set(),
            [(key("kept"), json!({ "thing": "made" }))],
            "{name}: {second}"
        );
        assert!(target.join("dropped").exists(), "{name}: the file stays");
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

/// A plan of a file lusid makes, `stays`, and, with `tool`, a command
/// whose `install` writes `installed` under the target of `scratch`.
// Used by a test that rests on Unix alone.
#[cfg(unix)]
fn stays_and_a_command(scratch: &Scratch, tool: bool) -> String {
    let target = scratch.target();
    let target = target.display();
    let stays = format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "stays"
    params:
      state: "present"
      path: "{target}/stays"
"#
    );
    let command = format!(
        r#"  - module: "@resource/command"
    id: "tool"
    params:
      status: "install"
      is_installed: "test -e {target}/installed"
      install: "touch {target}/installed"
"#
    );
    match tool {
        true => format!("{stays}{command}"),
        false => stays,
    }
}

/// A command lusid made, which the plan stops naming, is left: a preview
/// says so and leaves the set byte for byte as it was, an apply says so,
/// starts no probe and no operation for it and drops its entry, and
/// what the command installed stands. The next run says nothing of it.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_dropped_command_lusid_made_is_left_on_the_machine_said_as_left_and_dropped_from_the_set_by_an_apply_and_a_preview_drops_nothing()
 {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    scratch.apply(&stays_and_a_command(&scratch, true));
    let made = json!({ "thing": "made" });
    let stays = file(&scratch, "stays", "made");
    assert_eq!(
        readings(&sets),
        [stays.clone(), ("command:tool".to_owned(), made)]
    );
    let before = fs::read(set_file(&sets)).expect("read the set");
    let dropped = stays_and_a_command(&scratch, false);
    let left = json!({
        "no_set": false,
        "forgotten": [],
        "waiting": [],
        "left": [{ "key": "command:tool", "paths": ["tool"] }],
        "named_to_forget": [],
        "held_by_others": [],
        "removing": [],
    });

    let preview = scratch.preview(&dropped);
    assert_eq!(*unnamed(&preview), left, "{preview}");
    assert_eq!(change_set(&preview)["removals"], json!([]), "{preview}");
    assert_eq!(
        fs::read(set_file(&sets)).expect("read the set"),
        before,
        "a preview drops nothing"
    );

    let run = scratch.run(&dropped, &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(*unnamed(&run), left, "{run}");
    assert_eq!(readings(&sets), [stays], "{run}");
    assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
    assert!(run.events_named("Removal").is_empty(), "{run}");
    let names_the_tool = |event: &&Value| event.to_string().contains("command:tool");
    assert_eq!(
        run.events.iter().filter(names_the_tool).count(),
        1,
        "the one event that says it is left names it: {run}"
    );
    assert_eq!(scratch.target_holds(), ["installed", "stays"]);

    let again = scratch.run(&dropped, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    assert!(again.events_named(UNNAMED).is_empty(), "{again}");
}

/// `text` as a string of JSON holds it, which writes a Windows path's `\`
/// as `\\`.
fn in_json(text: &str) -> String {
    let quoted = Value::from(text).to_string();
    quoted[1..quoted.len() - 1].to_owned()
}

/// `plan` with a `forget` that names each of `keys`, after its items.
fn forgetting(plan: &str, keys: &[&str]) -> String {
    let entry = |key: &&str| format!("  - {}\n", text_in_a_plan(key));
    let keys: String = keys.iter().map(entry).collect();
    format!("{plan}\nforget:\n{keys}")
}

/// The plan stops naming the one file lusid made, and names its key to
/// forget, beside a key its set never held. It is refused nothing,
/// though it names no thing its set records as made. A preview says the
/// key in a list of its own, holds no removal of it and leaves the set
/// byte for byte as it was. An apply says the same, starts no probe and
/// no operation for it and drops its entry: the file is there as it
/// was, and the set holds no entry for it. The next run says nothing of
/// its set, though the plan still names both keys to forget.
#[test]
fn after_an_apply_of_a_plan_that_names_a_made_file_s_key_to_forget_the_file_is_there_as_it_was_and_the_set_holds_no_entry_for_it()
 {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);
    scratch.apply(&plan);
    let made = file(&scratch, "made", "made");
    assert_eq!(readings(&sets)[0], made);
    let before = fs::read(set_file(&sets)).expect("read the set");
    let never_held = key_of("file", &scratch.target().join("never-held"));
    let forgets = forgetting(&less(&plan, &["changed", "found"]), &[&made.0, &never_held]);
    let named = json!({
        "no_set": false,
        "forgotten": [],
        "waiting": [],
        "left": [],
        "named_to_forget": [listed(&scratch, "made")],
        "held_by_others": [],
        "removing": [],
    });

    let preview = scratch.preview(&forgets);
    assert_eq!(*unnamed(&preview), named, "{preview}");
    assert_eq!(change_set(&preview)["removals"], json!([]), "{preview}");
    assert_eq!(
        fs::read(set_file(&sets)).expect("read the set"),
        before,
        "a preview drops nothing"
    );

    let run = scratch.run(&forgets, &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(*unnamed(&run), named, "{run}");
    assert_eq!(
        readings(&sets),
        [
            file(&scratch, "changed", "changed"),
            file(&scratch, "found", "found")
        ],
        "{run}"
    );
    assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
    assert!(run.events_named("Removal").is_empty(), "{run}");
    let key = in_json(&made.0);
    let names_the_file = |event: &&Value| event.to_string().contains(&key);
    assert_eq!(
        run.events.iter().filter(names_the_file).count(),
        1,
        "the one event that says it is forgotten names it: {run}"
    );
    assert_eq!(scratch.target_holds(), ["changed", "found", "made"]);
    assert_eq!(holds(&scratch, "made"), "as wanted\n");

    let again = scratch.run(&forgets, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    assert!(again.events_named(UNNAMED).is_empty(), "{again}");
}

/// `forgot:` written for `forget:` would name nothing to forget, and the
/// file lusid made that the plan stopped naming would be removed under
/// `--yes`. It is a plan's error that names the key, before any probe, a
/// preview and an apply alike: the file is there as it was, and the set
/// is byte for byte as it was.
#[test]
fn a_plan_whose_forget_is_written_forgot_is_refused_by_the_key_s_name_and_removes_nothing() {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = and_stays(&scratch, &three_files(&scratch));
    scratch.apply(&plan);
    let before = fs::read(set_file(&sets)).expect("read the set");
    let made = file(&scratch, "made", "made").0;
    let forgot = forgetting(&less(&plan, &["changed", "found", "stays"]), &[&made])
        .replace("\nforget:\n", "\nforgot:\n");
    let line = forgot.lines().count();

    for args in [&["--preview"][..], &["--yes"][..]] {
        let run = scratch.run(&forgot, args);

        assert_eq!(run.code, Some(1), "{run}");
        assert!(run.events_named(A_PROBE_STARTS).is_empty(), "{run}");
        assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
        let ended = run.events_named("RunEnded");
        let error: &Value = &ended[0]["Failed"]["error"];
        assert_eq!(error["kind"], "Plan", "{run}");
        assert_eq!(error["file"], "plan.lusid", "{run}");
        assert_eq!(error["span"]["start"]["line"], line, "{run}");
        let message = error["message"].as_str().expect("a message");
        assert!(message.contains("Unknown property \"forgot\""), "{message}");
        assert_eq!(fs::read(set_file(&sets)).expect("read the set"), before);
        assert_eq!(
            scratch.target_holds(),
            ["changed", "found", "made", "stays"]
        );
        assert_eq!(holds(&scratch, "made"), "as wanted\n");
    }
}

/// A plan that names a key to forget and declares it in an item says
/// two things of one thing: the run ends as a plan's error at the entry
/// of `forget`, before any probe, a preview and an apply alike, and the
/// set is as it was.
#[test]
fn a_plan_that_names_a_key_to_forget_which_an_item_of_it_declares_is_refused_at_the_entry_before_any_probe()
 {
    let scratch = Scratch::new();
    let sets = sets_of_a_run(scratch.dir.path());
    let plan = three_files(&scratch);
    scratch.apply(&plan);
    let before = fs::read(set_file(&sets)).expect("read the set");
    let made = file(&scratch, "made", "made").0;
    let both = forgetting(&plan, &[&made]);
    let line = both.lines().count();

    for args in [&["--preview"][..], &["--yes"][..]] {
        let run = scratch.run(&both, args);

        assert_eq!(run.code, Some(1), "{run}");
        assert!(run.events_named(A_PROBE_STARTS).is_empty(), "{run}");
        let ended = run.events_named("RunEnded");
        let error: &Value = &ended[0]["Failed"]["error"];
        assert_eq!(error["kind"], "Plan", "{run}");
        assert_eq!(error["file"], "plan.lusid", "{run}");
        assert_eq!(error["span"]["start"]["line"], line, "{run}");
        let message = error["message"].as_str().expect("a message");
        let says = format!(
            "the 'forget' of plan.lusid names {made}, which the item made in plan.lusid declares"
        );
        assert!(message.contains(&says), "{message}");
        assert_eq!(fs::read(set_file(&sets)).expect("read the set"), before);
    }
}
