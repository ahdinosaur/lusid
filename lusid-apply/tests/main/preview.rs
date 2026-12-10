//! A preview probes every atom of a plan and changes nothing. Its stream
//! holds the change set: what the whole plan would change, with a digest.

use std::{fs, path::Path};

use serde_json::{Value, json};

use lusid_apply_stdio::ChangeSet;

use crate::harness::{Run, Scratch, run_refused};

/// A plan of two epochs: the directory `dir` under `target`, and a file in
/// it, which requires the directory. `on_change` is appended to the
/// directory's item as it is.
pub(crate) fn two_epoch_plan(target: &Path, on_change: &str) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "file"
    params:
      state: "present"
      path: "{target}/dir/file"
    requires: ["dir"]
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: "{target}/dir"
{on_change}"#
    )
}

/// The change set of a preview's run: the one `ChangeSet` event, which
/// stands just before the final event.
pub(crate) fn change_set(run: &Run) -> &Value {
    let sent = run.events_named("ChangeSet");
    assert_eq!(sent.len(), 1, "a preview sends one change set: {run}");
    let before_last = &run.events[run.events.len() - 2];
    assert_eq!(before_last.get("ChangeSet"), Some(sent[0]), "{run}");
    sent[0]
}

fn digest(run: &Run) -> &str {
    change_set(run)["digest"]
        .as_str()
        .unwrap_or_else(|| panic!("a change set holds its digest: {run}"))
}

/// The answer of `change_set` for the atom of `key`.
pub(crate) fn answer<'run>(change_set: &'run Value, key: &str) -> &'run Value {
    let answers = change_set["answers"].as_array().expect("a list of answers");
    answers
        .iter()
        .find(|answer| answer["atom"] == key)
        .unwrap_or_else(|| panic!("no answer for {key} in {change_set}"))
}

#[test]
fn a_preview_of_two_epochs_predicts_the_dependent_atom_s_change_and_leaves_the_target_as_it_was() {
    let scratch = Scratch::new();
    let target = scratch.target();
    let plan = two_epoch_plan(&target, "");

    let run = scratch.preview(&plan);

    let change_set = change_set(&run);
    // The directory is in the first epoch, so what was probed is what an
    // apply would find.
    let directory = answer(change_set, &format!("directory:{}/dir", target.display()));
    assert_eq!(directory["answer"]["Change"]["kind"], "Added", "{run}");
    assert_eq!(directory["follows_a_change"], false, "{run}");
    // The file requires the directory, and was probed with no directory
    // there. Its change is predicted all the same, and marked as one that
    // follows a change.
    let file = answer(change_set, &format!("file:{}/dir/file", target.display()));
    assert_eq!(file["answer"]["Change"]["kind"], "Added", "{run}");
    assert_eq!(file["follows_a_change"], true, "{run}");

    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{run}");
    // Nothing was asked and no operation was run.
    for name in [
        "EpochReady",
        "OperationsApplyEpochAdded",
        "OperationApplyStart",
    ] {
        assert_eq!(run.events_named(name).len(), 0, "{name}: {run}");
    }
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": false } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
}

#[test]
fn every_change_of_a_change_set_names_its_atom_s_key_path_resource_type_and_kind() {
    let scratch = Scratch::new();
    let target = scratch.target();

    let run = scratch.preview(&two_epoch_plan(&target, ""));

    // The answers stand in the order of their keys.
    let names: Vec<Value> = change_set(&run)["answers"]
        .as_array()
        .expect("a list of answers")
        .iter()
        .map(|answer| {
            let change = &answer["answer"]["Change"];
            assert!(change["change"].is_object(), "the change itself: {run}");
            json!({
                "atom": answer["atom"],
                "paths": answer["paths"],
                "resource_type": answer["resource_type"],
                "kind": change["kind"],
            })
        })
        .collect();
    assert_eq!(
        names,
        [
            json!({
                "atom": format!("directory:{}/dir", target.display()),
                "paths": ["dir"],
                "resource_type": "directory",
                "kind": "Added",
            }),
            json!({
                "atom": format!("file:{}/dir/file", target.display()),
                "paths": ["file"],
                "resource_type": "file",
                "kind": "Added",
            }),
        ],
        "{run}"
    );
}

#[test]
fn two_previews_of_one_plan_and_target_give_one_digest_and_a_changed_target_another() {
    let scratch = Scratch::new();
    let plan = two_epoch_plan(&scratch.target(), "");

    let first = scratch.preview(&plan);
    let second = scratch.preview(&plan);
    assert_eq!(digest(&first), digest(&second));
    let hex = digest(&first).strip_prefix("sha256:").expect("its form");
    assert_eq!(hex.len(), 64, "{first}");

    // The directory is made behind the plan's back, so its answer is no
    // change where it was a change.
    fs::create_dir(scratch.target().join("dir")).expect("change the scratch target");
    let moved = scratch.preview(&plan);
    assert_ne!(digest(&moved), digest(&first), "{moved}");
}

#[test]
fn a_preview_of_a_plan_already_applied_says_nothing_would_change() {
    let scratch = Scratch::new();
    let plan = two_epoch_plan(&scratch.target(), "");
    scratch.apply(&plan);
    assert_eq!(scratch.target_holds(), ["dir"]);

    let run = scratch.preview(&plan);

    let change_set = change_set(&run);
    let answers = change_set["answers"].as_array().expect("a list of answers");
    assert_eq!(answers.len(), 2, "an answer for every atom: {run}");
    for answer in answers {
        assert_eq!(answer["answer"], json!({ "NoChange": {} }), "{run}");
        assert_eq!(answer["follows_a_change"], false, "{run}");
    }
    assert_eq!(change_set["handlers"], json!([]), "{run}");
}

/// A reader takes the worker's change set as the type, which checks the
/// digest it states against what it holds.
#[test]
fn a_worker_s_change_set_reads_back_as_the_change_set_it_states() {
    let scratch = Scratch::new();
    let on_change = r#"    on_change:
      - module: "@operation/command"
        params:
          command: "true"
"#;

    let run = scratch.preview(&two_epoch_plan(&scratch.target(), on_change));

    let read: ChangeSet = serde_json::from_value(change_set(&run).clone())
        .unwrap_or_else(|error| panic!("{error}: {run}"));
    assert_eq!(read.digest(), digest(&run), "{run}");
    assert_eq!(read.answers().len(), 2, "{run}");
    assert_eq!(read.handlers().len(), 1, "{run}");
}

/// The change set covers a handler that would fire as an entry of its
/// own, under `handlers`: the item whose `on_change` it is, the atoms
/// whose change fires it, and its operations.
#[test]
fn a_preview_covers_the_handler_an_item_s_change_would_fire_and_runs_none() {
    let scratch = Scratch::new();
    let target = scratch.target();
    let fired = target.join("fired");
    let on_change = format!(
        r#"    on_change:
      - module: "@operation/command"
        params:
          command: "touch {}"
"#,
        fired.display()
    );
    let plan = two_epoch_plan(&target, &on_change);

    let run = scratch.preview(&plan);

    assert_eq!(
        change_set(&run)["handlers"],
        json!([{
            "item": "dir",
            "atoms": [format!("directory:{}/dir", target.display())],
            "operations": [{ "Command": {
                "command": format!("touch {}", fired.display()),
                "executor": "shell",
            } }],
            "left_offline": [],
        }]),
        "{run}"
    );
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{run}");

    // The handler is one an apply does fire, and once it has, a preview
    // holds none.
    scratch.apply(&plan);
    assert_eq!(scratch.target_holds(), ["dir", "fired"]);
    let run = scratch.preview(&plan);
    assert_eq!(change_set(&run)["handlers"], json!([]), "{run}");
}

/// A plan of three items. The probe of `not-found` names a program that
/// is on no machine, and the item requires nothing, so its probe fails.
/// `after` requires it, and `beside` stands apart.
fn plan_with_a_probe_that_fails(target: &Path) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "not-found"
    params:
      status: "install"
      is_installed: "lusid-test-no-such-program"
      install: "true"
  - module: "@resource/file"
    id: "after"
    params:
      state: "present"
      path: "{target}/after"
    requires: ["not-found"]
  - module: "@resource/file"
    id: "beside"
    params:
      state: "present"
      path: "{target}/beside"
"#
    )
}

/// A preview goes on past a probe that fails. Its change set marks that
/// atom as failed, with the probe's message, answers unknown for the
/// atom that requires it, which names what it waits on and is not
/// probed, and answers for every other atom. The run then ends as
/// failed, naming the atom, and the worker exits 1: the report is not
/// whole.
#[test]
fn a_preview_goes_on_past_a_probe_that_fails_and_its_change_set_marks_that_atom_failed_what_requires_it_unknown_and_answers_for_the_rest()
 {
    let scratch = Scratch::new();
    let plan = plan_with_a_probe_that_fails(&scratch.target());
    let after = format!("file:{}/after", scratch.target().display());
    let beside = format!("file:{}/beside", scratch.target().display());

    let run = scratch.run(&plan, &["--preview"]);

    assert_eq!(run.code, Some(1), "{run}");
    let change_set = change_set(&run);
    let failed = &answer(change_set, "command:not-found")["answer"]["Failed"];
    let message = failed["error"].as_str().expect("the probe's message");
    assert!(message.contains("lusid-test-no-such-program"), "{run}");
    assert_eq!(
        answer(change_set, &after)["answer"],
        json!({ "Unknown": { "waits_on": ["command:not-found"] } }),
        "{run}"
    );
    assert_eq!(
        answer(change_set, &beside)["answer"]["Change"]["kind"],
        "Added",
        "{run}"
    );
    // The atom behind the failed probe was not probed.
    let probed: Vec<&Value> = run
        .events_named("ResourceStatesNodeStart")
        .into_iter()
        .map(|event| &event["ResourceStatesNodeStart"]["atom"])
        .collect();
    assert!(!probed.contains(&&json!(after)), "{run}");
    assert_eq!(probed.len(), 2, "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Probes", "{run}");
    assert_eq!(error["atoms"], json!(["command:not-found"]), "{run}");
    let said = error["message"].as_str().expect("a message");
    assert!(
        said.starts_with(
            "the probe of 1 atom(s) failed, and the preview went on past each: command:not-found: "
        ) && said.ends_with(
            ". The change set answers failed for each, unknown for each atom that requires \
             one, and for every other atom what its probe found. Nothing was changed, and no \
             apply is held to this change set. Mend what failed, and preview again."
        ),
        "{run}"
    );
    assert!(scratch.target_holds().is_empty(), "{run}");
    // The change set reads back, digest and all.
    let read: ChangeSet = serde_json::from_value(change_set.clone()).expect("a change set");
    assert_eq!((read.count_failed(), read.count_unknown()), (1, 1), "{run}");
}

/// An apply of the same plan is as it was: it ends at the probe that
/// fails, as failed with that atom, and sends no change set.
#[test]
fn an_apply_ends_at_the_first_probe_that_fails_and_names_the_atom() {
    let scratch = Scratch::new();
    let plan = plan_with_a_probe_that_fails(&scratch.target());

    let run = scratch.run(&plan, &["--yes"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.events_named("ChangeSet").len(), 0, "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Probe", "{run}");
    assert_eq!(error["atom"], "command:not-found", "{run}");
    assert!(scratch.target_holds().is_empty(), "{run}");
}

/// A change set that holds a failed probe approves no run: nothing says
/// what an apply would do to that atom. An apply handed one is refused
/// by the atom's key, before any probe, and the worker exits 3.
#[test]
fn an_apply_handed_a_change_set_that_holds_a_failed_probe_is_refused_by_the_atom_s_key_before_any_probe()
 {
    let scratch = Scratch::new();
    let plan = plan_with_a_probe_that_fails(&scratch.target());
    let preview = scratch.run(&plan, &["--preview"]);
    let approved = scratch.dir.path().join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");

    let approved = approved.to_str().expect("a scratch path is UTF-8");
    let held = scratch.run(&plan, &["--change-set", approved]);

    assert_eq!(held.code, Some(3), "{held}");
    assert_eq!(
        held.events_named("ResourceStatesNodeStart").len(),
        0,
        "{held}"
    );
    let ended = held.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "ChangeSet", "{held}");
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.contains("command:not-found") && message.contains("whose probe failed"),
        "{held}"
    );
    assert!(scratch.target_holds().is_empty(), "{held}");
}

/// A preview asks nothing, so `--yes` beside it has nothing to answer,
/// and a run that only parses probes nothing. The worker refuses each
/// pair by name, before it writes a line.
#[test]
fn a_preview_is_refused_beside_yes_and_beside_parse_only() {
    let scratch = Scratch::new();
    let plan = two_epoch_plan(&scratch.target(), "");

    for other in ["--yes", "--parse-only"] {
        let (code, stdout) = run_refused(scratch.dir.path(), &plan, &["--preview", other]);
        assert_eq!(code, Some(2), "--preview {other}");
        assert_eq!(stdout, "", "--preview {other}");
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);
}
