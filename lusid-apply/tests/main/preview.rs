//! A preview probes every atom of a plan and changes nothing. Its stream
//! holds the change set: what the whole plan would change, with a digest.

use std::{fs, path::Path};

use serde_json::{Value, json};
use tempfile::TempDir;

use lusid_apply_stdio::ChangeSet;

use crate::harness::{Run, run_refused, run_worker};

/// A scratch directory, with the directory a plan manages things under:
/// `target`, there and empty.
struct Scratch {
    dir: TempDir,
}

impl Scratch {
    fn new() -> Self {
        let dir = TempDir::new().expect("create the temp dir");
        fs::create_dir(dir.path().join("target")).expect("create the scratch target");
        Self { dir }
    }

    fn target(&self) -> std::path::PathBuf {
        self.dir.path().join("target")
    }

    /// The name of everything in the target, in order.
    fn target_holds(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.target())
            .expect("read the scratch target")
            .map(|entry| {
                let entry = entry.expect("read an entry of the scratch target");
                entry.file_name().to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    fn run(&self, plan: &str, args: &[&str]) -> Run {
        run_worker(self.dir.path(), plan, args)
    }

    /// Preview `plan`, and return the run. Panics unless it succeeded.
    fn preview(&self, plan: &str) -> Run {
        let run = self.run(plan, &["--preview"]);
        assert_eq!(run.code, Some(0), "{run}");
        run
    }

    /// Apply `plan` with every epoch approved. Panics unless it succeeded.
    fn apply(&self, plan: &str) {
        let run = self.run(plan, &["--yes"]);
        assert_eq!(run.code, Some(0), "{run}");
    }
}

/// A plan of two epochs: the directory `dir` under `target`, and a file in
/// it, which requires the directory. `on_change` is appended to the
/// directory's item as it is.
fn two_epoch_plan(target: &Path, on_change: &str) -> String {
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
fn change_set(run: &Run) -> &Value {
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
fn answer<'run>(change_set: &'run Value, key: &str) -> &'run Value {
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

/// A probe that fails fails a preview as it fails any run. The run names
/// the atom, and sends no change set.
#[test]
fn a_preview_whose_probe_fails_is_a_failed_run_that_names_the_atom_and_sends_no_change_set() {
    let scratch = Scratch::new();
    // The probe names a program that is on no machine, so it cannot be
    // started at all.
    let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "not-found"
    params:
      status: "install"
      is_installed: "lusid-test-no-such-program"
      install: "true"
"#;

    let run = scratch.run(plan, &["--preview"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.events_named("ChangeSet").len(), 0, "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Probe", "{run}");
    assert_eq!(error["atom"], "command:not-found", "{run}");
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
