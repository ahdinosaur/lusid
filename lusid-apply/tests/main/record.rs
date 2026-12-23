//! The worker keeps a record of every run: the lines of its stream, in a
//! file in the state directory of the user it runs as, which a test hands
//! it inside the temp dir.
//!
//! Every plan here is of a `file` and a `directory`, at paths under the
//! test's scratch target written into the plan as the machine spells
//! them ([`in_a_plan`]), so every system the worker is built for runs
//! it.

// Rests on a file's mode, which Unix alone has.
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{fs, path::Path};

use jiff::Timestamp;
use serde_json::{Value, json};
use tempfile::TempDir;

use lusid_apply::RECORDS_KEPT;
use lusid_apply_stdio::{AppView, RunEnding, RunKind, RunName, StreamReader};

use crate::harness::{
    Run, Scratch, in_a_plan, records, records_dir, run_with_stdout_unread, run_worker, state_dir,
};
use crate::preview::change_set;

/// A plan that holds the directory `dir` under `target` present, and the
/// file `file` in it, which requires it.
fn two_item_plan(target: &Path) -> String {
    let dir = target.join("dir");
    let (file, dir) = (in_a_plan(&dir.join("file")), in_a_plan(&dir));
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: {dir}
  - module: "@resource/file"
    id: "file"
    params:
      state: "present"
      path: {file}
    requires: ["dir"]
"#
    )
}

/// The one record in `scratch`: the run's name and the record's text.
fn only_record(scratch: &Scratch) -> (String, String) {
    let mut kept = records(scratch.dir.path());
    assert_eq!(kept.len(), 1, "one run leaves one record: {kept:?}");
    kept.remove(0)
}

/// The lines of `record`, each as JSON.
fn lines(record: &str) -> Vec<Value> {
    record
        .lines()
        .map(|line| serde_json::from_str(line).expect("a record's line is one JSON value"))
        .collect()
}

/// The view `stream` folds to, read as every consumer reads one.
fn folded(stream: &str) -> AppView {
    let mut reader = StreamReader::new();
    let mut view = AppView::default();
    for line in stream.lines() {
        let read = reader.read(line.as_bytes()).expect("a line of the stream");
        let sequenced = read.expect("no line is blank");
        view = view.update(sequenced.event).expect("the event folds");
    }
    reader.end().expect("the stream ends with the final event");
    view
}

#[test]
fn an_apply_leaves_its_record_in_the_scratch_directory_and_its_lines_are_those_of_stdout() {
    let scratch = Scratch::new();

    let run = scratch.run(&two_item_plan(&scratch.target()), &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    let (name, record) = only_record(&scratch);
    assert!(!record.is_empty(), "{run}");
    assert_eq!(record, run.stdout, "{run}");
    // The record is kept under the name the run gave itself, which says
    // that it is an apply.
    let started = run.events_named("RunStarted");
    assert_eq!(started.len(), 1, "{run}");
    assert_eq!(started[0]["run"], json!(name), "{run}");
    let name: RunName = name.parse().expect("a record is kept under a run's name");
    assert_eq!(name.kind(), RunKind::Apply);
}

#[test]
fn the_fold_over_a_record_is_the_fold_over_the_live_run_s_stream() {
    let scratch = Scratch::new();

    let run = scratch.run(&two_item_plan(&scratch.target()), &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    let (_, record) = only_record(&scratch);
    let live = folded(&run.stdout);
    let kept = folded(&record);
    assert_eq!(
        serde_json::to_value(&kept).unwrap(),
        serde_json::to_value(&live).unwrap(),
        "{run}"
    );
    // The view is that of the run: it changed both atoms, and says what
    // it was.
    assert_eq!(
        kept.ending,
        Some(RunEnding::Succeeded { had_changes: true }),
        "{run}"
    );
    assert_eq!(kept.changed_count(), 2, "{run}");
    assert!(kept.started.is_some(), "{run}");
}

#[test]
fn a_preview_and_a_failed_run_each_leave_a_record_whose_last_line_is_the_final_event() {
    let preview = Scratch::new();
    let run = preview.preview(&two_item_plan(&preview.target()));
    let (_, record) = only_record(&preview);
    assert_eq!(record, run.stdout, "{run}");
    assert_eq!(
        lines(&record).last().map(|line| &line["event"]),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": false } } })),
        "{run}"
    );

    // The mistake: no directory has the state "presnt".
    let failed = Scratch::new();
    let plan = two_item_plan(&failed.target()).replacen("present", "presnt", 1);
    let run = failed.run(&plan, &["--yes"]);
    assert_eq!(run.code, Some(1), "{run}");
    let (_, record) = only_record(&failed);
    assert_eq!(record, run.stdout, "{run}");
    let last = lines(&record).pop().expect("the record has a line");
    assert_eq!(
        last["event"]["RunEnded"]["Failed"]["error"]["kind"],
        json!("Plan"),
        "{run}"
    );
}

#[test]
fn one_run_more_than_the_bound_leaves_the_bound_s_count_of_records_and_the_oldest_is_gone() {
    let scratch = Scratch::new();
    let plan = two_item_plan(&scratch.target());
    let names_of = |kind: RunKind| -> Vec<String> {
        records(scratch.dir.path())
            .into_iter()
            .map(|(name, _)| name)
            .filter(|name| name.parse::<RunName>().expect("a run's name").kind() == kind)
            .collect()
    };
    let run_named = |run: &Run| -> String {
        let name = &run.events_named("RunStarted")[0]["run"];
        name.as_str().expect("a run's name is text").to_owned()
    };

    // An apply's record, which no run of another kind drops.
    let apply = scratch.run(&plan, &["--yes"]);
    assert_eq!(apply.code, Some(0), "{apply}");

    let first = scratch.run(&plan, &["--parse-only"]);
    assert_eq!(first.code, Some(0), "{first}");
    for _ in 1..RECORDS_KEPT {
        let run = scratch.run(&plan, &["--parse-only"]);
        assert_eq!(run.code, Some(0), "{run}");
    }
    // The bound's count is kept, the first among them.
    let kept = names_of(RunKind::Parse);
    assert_eq!(kept.len(), RECORDS_KEPT);
    assert_eq!(kept.first(), Some(&run_named(&first)));

    // One run more than the bound.
    let last = scratch.run(&plan, &["--parse-only"]);
    assert_eq!(last.code, Some(0), "{last}");

    let kept = names_of(RunKind::Parse);
    assert_eq!(kept.len(), RECORDS_KEPT, "{kept:?}");
    assert!(!kept.contains(&run_named(&first)), "{kept:?}");
    assert_eq!(kept.last(), Some(&run_named(&last)), "{kept:?}");
    assert_eq!(names_of(RunKind::Apply), [run_named(&apply)]);
}

#[test]
fn a_record_directory_the_worker_cannot_write_fails_the_run_before_any_probe_and_is_named() {
    let dir = TempDir::new().expect("create the temp dir");
    let target = dir.path().join("target");
    // A file stands where the directory above the records' would be, so
    // the directory cannot be made, by root either.
    let state = state_dir(dir.path());
    let above = state.parent().expect("the state directory is in another");
    fs::create_dir_all(above).expect("create the directory above the state directory");
    fs::write(&state, "").expect("write the file in the way");
    let plan = two_item_plan(&target);

    let run = run_worker(dir.path(), &plan, &["--yes"], &[]);

    assert_eq!(run.code, Some(2), "{run}");
    assert!(!target.exists(), "a run with no record made the target");
    // The stream is the version and the final event: nothing of the plan
    // was read, and no atom was probed.
    assert_eq!(run.events.len(), 2, "{run}");
    let error = &run.events[1]["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], json!("Environment"), "{run}");
    let message = error["message"].as_str().expect("an error has a message");
    let records_dir = records_dir(dir.path());
    assert!(
        message.contains(&records_dir.display().to_string()),
        "the error names {}: {run}",
        records_dir.display()
    );
}

// Rests on a file's mode, which Unix alone has.
#[cfg(unix)]
#[test]
fn a_record_can_be_read_by_its_owner_alone() {
    let scratch = Scratch::new();

    let run = scratch.run(&two_item_plan(&scratch.target()), &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    let (name, _) = only_record(&scratch);
    let dir = records_dir(scratch.dir.path());
    let mode = |path: &Path| {
        let found = fs::metadata(path).expect("read the mode");
        found.permissions().mode() & 0o7777
    };
    assert_eq!(mode(&dir.join(format!("{name}.jsonl"))), 0o600);
    assert_eq!(mode(&dir), 0o700);
}

#[test]
fn a_record_says_what_its_run_was_its_plan_file_its_selection_and_when_it_began_and_ended() {
    let scratch = Scratch::new();
    let plan = two_item_plan(&scratch.target());

    // A preview of a part of the plan, then an apply held to its change
    // set, which covers the same part. A parse, and an apply of the whole.
    let preview = scratch.run(&plan, &["--preview", "--select", "dir"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let approved = scratch.dir.path().join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");
    let approved = approved.display().to_string();

    let digest = change_set(&preview)["digest"].clone();
    assert!(digest.is_string(), "{preview}");

    let cases: [(&[&str], RunKind, Value, Value); 4] = [
        (
            &["--preview", "--select", "dir"],
            RunKind::Preview,
            json!(["dir"]),
            Value::Null,
        ),
        (
            &["--change-set", &approved],
            RunKind::Apply,
            json!(["dir"]),
            digest,
        ),
        (&["--parse-only"], RunKind::Parse, json!([]), Value::Null),
        (&["--yes"], RunKind::Apply, json!([]), Value::Null),
    ];
    // When the run before ended. The test reads no clock of its own: the
    // times are the worker's, and each run begins after the one before
    // it ended, so they are a clock's and not one time written twice.
    let mut ended_before: Option<Timestamp> = None;
    for (args, kind, selection, change_set) in cases {
        let run = scratch.run(&plan, args);
        assert_eq!(run.code, Some(0), "{args:?}: {run}");

        let (name, record) = records(scratch.dir.path())
            .pop()
            .expect("the run left a record");
        let record = lines(&record);
        // The second line says what the run is.
        assert_eq!(
            record[1]["event"],
            json!({ "RunStarted": {
                "run": name,
                "kind": format!("{kind:?}"),
                "plan": "plan.lusid",
                "selection": selection,
                "change_set": change_set,
            } }),
            "{args:?}: {run}"
        );
        let name: RunName = name.parse().expect("a run's name");
        assert_eq!(name.kind(), kind, "{args:?}");
        // The first line's time is when the run began, and the final
        // event's when it ended: in order, the name's time first.
        let at = |line: &Value| -> Timestamp {
            let at = line["at"]
                .as_str()
                .expect("a line says when it was written");
            at.parse().expect("a line's time is a timestamp")
        };
        let began = at(&record[0]);
        let last = record.last().expect("the record has a line");
        assert!(last["event"]["RunEnded"].is_object(), "{args:?}: {run}");
        let ended = at(last);
        assert!(
            name.at() <= began && began <= ended,
            "{args:?}: {} <= {began} <= {ended}",
            name.at()
        );
        assert!(
            ended_before.is_none_or(|before| before < began),
            "{args:?}: {ended_before:?} < {began}"
        );
        ended_before = Some(ended);
    }
}

#[test]
fn an_apply_whose_change_set_does_not_read_names_no_change_set() {
    let scratch = Scratch::new();
    let unread = scratch.dir.path().join("change-set.json");
    fs::write(&unread, "{\"digest\":\"sha256:0\"}").expect("write the change set");

    let run = scratch.run(
        &two_item_plan(&scratch.target()),
        &["--change-set", &unread.display().to_string()],
    );

    assert_eq!(run.code, Some(3), "{run}");
    let (name, record) = only_record(&scratch);
    assert_eq!(
        lines(&record)[1]["event"],
        json!({ "RunStarted": {
            "run": name,
            "kind": "Apply",
            "plan": "plan.lusid",
            "selection": [],
            "change_set": null,
        } }),
        "{run}"
    );
}

#[test]
fn a_run_whose_stdout_has_no_reader_from_its_first_line_leaves_a_record_that_says_what_it_is() {
    let scratch = Scratch::new();

    let (code, stderr) = run_with_stdout_unread(
        scratch.dir.path(),
        &two_item_plan(&scratch.target()),
        &["--yes"],
    );

    assert_ne!(code, Some(0), "{stderr}");
    // The run ends at the line stdout did not take.
    assert!(scratch.target_holds().is_empty(), "{stderr}");
    let (name, record) = only_record(&scratch);
    let record = lines(&record);
    assert_eq!(record.len(), 3, "{record:?}");
    assert_eq!(
        record[1]["event"]["RunStarted"]["run"],
        json!(name),
        "{record:?}"
    );
    assert!(
        record[2]["event"]["RunEnded"]["Failed"].is_object(),
        "{record:?}"
    );
}

#[test]
fn a_run_that_cannot_be_named_after_the_newest_record_exits_2_and_names_that_record() {
    let scratch = Scratch::new();
    let dir = records_dir(scratch.dir.path());
    fs::create_dir_all(&dir).expect("create the records' directory");
    // Whatever the umask: a records' directory another user can read is
    // refused. On Windows a directory made here takes its list from the
    // scratch directory, which is the user's own.
    #[cfg(unix)]
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700)).expect("make it private");
    // A record named at the last millisecond a timestamp takes.
    let last = dir.join("99991230-220000-999-apply.jsonl");
    fs::write(&last, "").expect("write the record in the way");

    let run = scratch.run(&two_item_plan(&scratch.target()), &["--yes"]);

    assert_eq!(run.code, Some(2), "{run}");
    assert!(scratch.target_holds().is_empty(), "{run}");
    // The version and a final event that names the record in the way.
    assert_eq!(run.events.len(), 2, "{run}");
    let error = &run.events[1]["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], json!("Environment"), "{run}");
    let message = error["message"].as_str().expect("an error has a message");
    assert!(
        message.contains(&last.display().to_string()),
        "the error names {}: {run}",
        last.display()
    );
    // The run left no record of its own.
    assert_eq!(
        records(scratch.dir.path()),
        [("99991230-220000-999-apply".to_owned(), String::new())]
    );
}
