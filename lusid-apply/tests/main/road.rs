//! A run's road, on every system the worker is built for: a front end
//! that follows a run answers its ask by it, and a cancel that names a
//! run stops it. The road is a FIFO beside the run's record on Linux and
//! on a Mac, and a named pipe on Windows.
//!
//! Each run is the user's own, of a plan of one file at a path the
//! machine's own way, and is held at a named event: no test waits on a
//! clock.
//!
//! `held` holds an answer, a front end that leaves and a cancel too, on
//! Linux and on a Mac alone, each beside what only its plan shows: an
//! apply held to a change set, a later operation of an epoch, a
//! `command`. These are the same facts over a plan every system takes,
//! so that a Windows machine holds them.

use serde_json::{Value, json};

use crate::files::{key_of, plan_of, present};
use crate::harness::{
    AT_THE_ASK, Gate, Scratch, answer, answer_line, attached_at_the_ask, events_of, only_run,
    read_with, records, start_worker, the_rest, wait_for,
};
use crate::users_run::as_the_user;

/// A run that nobody started as one who answers asks about its file's
/// change, and a session that came later answers: it follows the run
/// from its record, reads the ask and writes its answer, which travels
/// the run's road. A yes approves the ask, and the file is written. A no
/// ends the run as aborted, and nothing is written.
#[test]
fn a_front_end_that_follows_a_held_run_from_its_record_answers_its_ask_by_the_road_and_the_file_is_written_on_a_yes_and_not_on_a_no()
 {
    for (says, code) in [("abort", 130), ("apply", 0)] {
        let scratch = Scratch::new();
        let made = scratch.target().join("made.txt");
        let plan = plan_of(&[present("made", &made)]);
        let gate = Gate::new(scratch.dir.path());
        let worker = start_worker(
            scratch.dir.path(),
            &plan,
            &as_the_user(&[]),
            &[gate.hold_at(AT_THE_ASK)],
        );
        let held = gate.held(&worker);
        let run = only_run(&scratch);

        let (mut front_end, followed, token) = attached_at_the_ask(&scratch, &run, &["--answers"]);
        answer(&mut front_end, &answer_line(&token, says));
        drop(held);

        let (ended, stdout, stderr) = wait_for(worker);
        assert_eq!(ended, Some(code), "{says}: {stdout}\n{stderr}");
        let events = events_of(&stdout);
        let asks: Vec<&Value> = events
            .iter()
            .filter_map(|event| event.get(AT_THE_ASK))
            .collect();
        assert_eq!(asks.len(), 1, "{says}: {stdout}");
        assert_eq!(
            asks[0]["summary"]["change_labels"][0]["atom"],
            key_of("file", &made),
            "{says}: {stdout}"
        );
        let last = events.last().expect("a final event");
        match says {
            "apply" => {
                assert_eq!(
                    last,
                    &json!({ "RunEnded": { "Succeeded": { "had_changes": true } } }),
                    "{stdout}"
                );
                assert_eq!(scratch.target_holds(), ["made.txt"], "{stderr}");
            }
            _ => {
                assert_eq!(last["RunEnded"]["Aborted"]["by"], "No", "{stdout}");
                assert_eq!(scratch.target_holds(), [] as [&str; 0], "{stderr}");
            }
        }

        // The front end read the run to its end, through the record.
        let rest = the_rest(followed);
        assert_eq!(events_of(&rest).last(), Some(last), "{says}");
        // A read exits 0 for a record it showed, however its run ended.
        let (ended, _, stderr) = wait_for(front_end);
        assert_eq!(ended, Some(0), "{says}: {stderr}");
    }
}

/// A front end that attached and left with no answer is nobody there:
/// the run ends as one that needs approval, and nothing is written.
#[test]
fn a_front_end_that_attached_by_the_road_and_left_at_the_ask_with_no_answer_ends_the_run_as_needing_approval_and_nothing_is_written()
 {
    let scratch = Scratch::new();
    let made = scratch.target().join("made.txt");
    let plan = plan_of(&[present("made", &made)]);
    let gate = Gate::new(scratch.dir.path());
    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &as_the_user(&[]),
        &[gate.hold_at(AT_THE_ASK)],
    );
    let held = gate.held(&worker);

    let (mut front_end, followed, _token) =
        attached_at_the_ask(&scratch, &only_run(&scratch), &["--answers"]);
    drop(front_end.stdin.take());
    drop(held);

    let (ended, stdout, stderr) = wait_for(worker);
    assert_eq!(ended, Some(4), "{stdout}\n{stderr}");
    let last = events_of(&stdout).pop().expect("a final event");
    assert!(last["RunEnded"].get("NeedsApproval").is_some(), "{stdout}");
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{stderr}");
    assert_eq!(events_of(&the_rest(followed)).last(), Some(&last));
    let (ended, _, stderr) = wait_for(front_end);
    assert_eq!(ended, Some(0), "{stderr}");
}

/// The event a run under `--yes` writes as it has answered its own ask,
/// before the first operation of the epoch. A run held there has
/// started no operation.
const BEFORE_AN_OPERATION: &str = "OperationsApplyEpochAdded";

/// A cancel that names a run, from another start of the worker, travels
/// the run's road. The run is held before its one operation: let go, it
/// starts none, and ends as aborted with its final event, which says
/// that a cancel stopped it. A cancel of the run once it is over is
/// refused by its name.
#[test]
fn a_cancel_that_names_a_run_held_before_its_operation_ends_it_as_aborted_with_its_final_event_and_nothing_is_written()
 {
    let scratch = Scratch::new();
    let made = scratch.target().join("made.txt");
    let plan = plan_of(&[present("made", &made)]);
    let gate = Gate::new(scratch.dir.path());
    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &as_the_user(&["--yes"]),
        &[gate.hold_at(BEFORE_AN_OPERATION)],
    );
    let held = gate.held(&worker);
    let run = only_run(&scratch);

    let (code, stdout, stderr) = read_with(scratch.dir.path(), &["--cancel-run", &run]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(stdout, "", "a cancel writes nothing on stdout");
    drop(held);

    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{stderr}");
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert_eq!(record, stdout, "the record's lines are stdout's");
    let events = events_of(&record);
    assert_eq!(
        events.last(),
        Some(&json!({ "RunEnded": { "Aborted": {
            "resource_epoch": 0,
            "at": { "Operation": { "index": [0, 0] } },
            "by": "Cancel",
        } } })),
        "{record}"
    );
    let told: Vec<&Value> = events
        .iter()
        .filter_map(|event| event.get("RunToldToStop"))
        .collect();
    assert_eq!(told, [&json!({ "by": "Cancel" })], "{record}");
    let started = events
        .iter()
        .filter(|event| event.get("OperationApplyStart").is_some())
        .count();
    assert_eq!(started, 0, "{record}");

    let (code, _, stderr) = read_with(scratch.dir.path(), &["--cancel-run", &run]);
    assert_eq!(code, Some(7), "{stderr}");
    assert!(
        stderr.contains(&format!("the run {run} is over, so it takes no cancel")),
        "{stderr}"
    );
}
