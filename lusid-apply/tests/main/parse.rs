//! A run that only parses, on every system the worker is built for: it
//! keeps its record under the scratch directory, the reading mode lists
//! and shows it, and a test holds it in flight.
//!
//! A parse reads nothing of its machine and changes nothing there, so
//! these are the tests of the record, the reading mode and the hold that
//! a worker built for Windows runs, where no run probes or applies yet.

use std::io::{BufRead, BufReader};

use serde_json::{Value, json};

use crate::harness::{
    Gate, Scratch, events_of, listed, next_lines, read_with, records, records_dir, start_read,
    start_read_writing_to, start_worker, the_rest, wait_for, within_budget,
};

/// A plan with no item: a run of it reads the plan and finds nothing to
/// probe. A plan that holds an item is a mistake for a Windows machine,
/// which no resource type is for yet.
pub(crate) const EMPTY_PLAN: &str =
    "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) => []\n";

/// The event a parse is held at: the run has named itself, and has read
/// nothing of the plan.
const NAMED: &str = "RunStarted";

/// How a parse of [`EMPTY_PLAN`] ends.
fn succeeded() -> Value {
    json!({ "Succeeded": { "had_changes": false } })
}

/// A parse of [`EMPTY_PLAN`] in `scratch`, held once it has named
/// itself: the worker, what holds it, the run's name and its record as
/// it stands at the hold.
fn held_parse(
    scratch: &Scratch,
    gate: &Gate,
) -> (crate::harness::Worker, crate::harness::Held, String, String) {
    let worker = start_worker(
        scratch.dir.path(),
        EMPTY_PLAN,
        &["--parse-only"],
        &[gate.hold_at(NAMED)],
    );
    let held = gate.held(&worker);
    let (name, at_the_hold) = records(scratch.dir.path()).remove(0);
    assert_eq!(
        events_of(&at_the_hold).len(),
        2,
        "the version and the run's name: {at_the_hold}"
    );
    (worker, held, name, at_the_hold)
}

#[test]
fn a_run_that_only_parses_exits_0_keeps_its_record_in_the_scratch_directory_and_the_reading_mode_lists_and_shows_it()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();

    let run = scratch.run(EMPTY_PLAN, &["--parse-only"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(records_dir(dir).starts_with(dir));
    let kept = records(dir);
    assert_eq!(kept.len(), 1, "{kept:?}");
    let (name, record) = &kept[0];
    assert!(name.ends_with("-parse"), "{name}");
    assert_eq!(*record, run.stdout, "the record's lines are stdout's");

    let rows = listed(&scratch);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["run"], json!(name), "{rows:?}");
    assert_eq!(rows[0]["in_flight"], json!(false), "{rows:?}");
    assert_eq!(rows[0]["ended"]["ending"], succeeded(), "{rows:?}");

    let (code, shown, stderr) = read_with(dir, &["--show-run", name]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(shown, *record);
}

#[test]
fn a_parse_that_is_held_is_listed_as_in_flight_and_a_follow_reads_its_record_while_it_is_held_and_then_to_its_final_event()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let gate = Gate::new(dir);
    let (worker, held, name, at_the_hold) = held_parse(&scratch, &gate);

    let rows = listed(&scratch);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["run"], json!(name), "{rows:?}");
    assert_eq!(
        (rows[0]["in_flight"].clone(), rows[0]["ended"].clone()),
        (json!(true), Value::Null),
        "the parse is in flight: {rows:?}"
    );

    // The follow reads what the run has written while the run holds its
    // record.
    let follow = start_read(dir, &["--show-run", &name, "--follow"]);
    let followed = BufReader::new(follow.stdout());
    let (followed, seen) = next_lines(followed, 2);
    assert_eq!(seen.concat(), at_the_hold);

    drop(held);

    let rest = the_rest(followed);
    let (code, _, stderr) = wait_for(follow);
    assert_eq!(code, Some(0), "{stderr}");
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    let (_, record) = records(dir).remove(0);
    assert_eq!(format!("{}{rest}", seen.concat()), record);
    assert_eq!(
        events_of(&record).pop(),
        Some(json!({ "RunEnded": succeeded() }))
    );
    let rows = listed(&scratch);
    assert_eq!(rows[0]["in_flight"], json!(false), "{rows:?}");
    assert_eq!(rows[0]["ended"]["ending"], succeeded(), "{rows:?}");
}

/// How a run ended is read from its record alone. A worker that was
/// ended holds no lock on its record, and wrote no final event.
#[test]
fn a_parse_whose_worker_is_ended_where_it_is_held_is_listed_as_a_run_that_did_not_end_and_a_follow_of_it_returns()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let gate = Gate::new(dir);
    let (mut worker, held, name, at_the_hold) = held_parse(&scratch, &gate);
    let follow = start_read(dir, &["--show-run", &name, "--follow"]);
    let followed = BufReader::new(follow.stdout());
    let (followed, seen) = next_lines(followed, 2);

    // The run is ended outright, where it stands.
    worker.kill().expect("end the worker");
    within_budget("the ended worker to have gone", move || {
        worker.wait().expect("wait on the worker")
    });
    drop(held);

    // The follow returns: the run is over, and its record holds no more.
    let rest = the_rest(followed);
    let (code, _, stderr) = wait_for(follow);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(format!("{}{rest}", seen.concat()), at_the_hold);

    let rows = listed(&scratch);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["ended"], Value::Null, "{rows:?}");
    assert_eq!(rows[0]["in_flight"], json!(false), "{rows:?}");
    assert_eq!(records(dir).remove(0).1, at_the_hold);
}

/// A front end that goes while the run stands still. On Linux and on a
/// Mac the follow's watch on its stdout ends it there. On Windows no
/// pipe is watched, and the follow ends at the write of the run's next
/// line, which nobody takes. Either way it has ended, with the code of a
/// write to a stdout nobody reads, once the run has gone on.
#[test]
fn a_follow_whose_reader_went_while_the_run_was_held_has_ended_as_at_a_write_nobody_takes_once_the_run_has_gone_on()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let gate = Gate::new(dir);
    let (worker, held, name, at_the_hold) = held_parse(&scratch, &gate);
    let (reader, writer) = std::io::pipe().expect("make a pipe");
    let follow = start_read_writing_to(dir, &["--show-run", &name, "--follow"], writer);

    // The follow has written every line the record holds, so it has
    // none to write until the run goes on.
    let seen = within_budget("a follow to write its lines", move || {
        let mut followed = BufReader::new(reader);
        let mut seen = String::new();
        for _ in 0..2 {
            followed.read_line(&mut seen).expect("read the follow");
        }
        seen
        // The reader is dropped here: the follow's reader has gone.
    });
    assert_eq!(seen, at_the_hold);

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");

    let ended = within_budget("a follow whose reader went to end", move || {
        follow.wait_with_output().expect("wait on the follow")
    });
    assert_eq!(
        ended.status.code(),
        Some(2),
        "as at a write to a stdout nobody reads: {}",
        String::from_utf8_lossy(&ended.stderr)
    );
}

#[test]
fn a_hold_that_does_not_read_starts_no_run() {
    let scratch = Scratch::new();
    let worker = start_worker(
        scratch.dir.path(),
        EMPTY_PLAN,
        &["--yes"],
        &[(
            lusid_apply::Hold::VARIABLE,
            "OperationApplyStart".to_owned(),
        )],
    );
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "", "no stream is written");
    assert!(stderr.contains("which is no hold"), "{stderr}");
    assert!(
        !records_dir(scratch.dir.path()).exists(),
        "no record is kept"
    );
}

/// A Windows machine holds no list, and its worker reads no file for
/// one. So an entry that says the machine is listed is refused by name,
/// and the entry's kinds hold a run as they do on a machine with no
/// list.
// Rests on a worker built for Windows, which reads no list of its
// machine: on Linux and on a Mac the same words read the machine's file.
#[cfg(windows)]
#[test]
fn a_worker_built_for_windows_refuses_an_entry_that_says_its_machine_is_listed_by_name_and_holds_a_run_to_the_entry_s_kinds()
 {
    let scratch = Scratch::new();

    for args in [
        &["--parse-only", "--listed"][..],
        // The entry's kinds do not stand in for a list.
        &["--parse-only", "--listed", "--kinds", "[]"],
    ] {
        let run = scratch.run(EMPTY_PLAN, args);
        assert_eq!(run.code, Some(2), "{run}");
        let ended = run.events.last().expect("a final event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Environment", "{run}");
        let message = error["message"].as_str().expect("the error's message");
        for named in ["a Windows machine holds no list", "`listed = true`"] {
            assert!(message.contains(named), "{named:?} is not in: {message}");
        }
    }

    let run = scratch.run(EMPTY_PLAN, &["--parse-only", "--kinds", "[]"]);
    assert_eq!(run.code, Some(0), "{run}");
}
