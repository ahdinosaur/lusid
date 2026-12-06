//! A run that a test holds: stopped at a named event, let go, and waited
//! on to its end, each with no wait on a clock. The hold is in the worker
//! as built, so every test here runs the real binary.
//!
//! What they hold with it: a run that was told to carry on goes to its end
//! once nobody reads its stdout and has a session of its own with no
//! terminal, a listing tells a run in flight from one that was killed with
//! no worker's exit to read, an apply does not begin while an apply is in
//! flight, a read that follows a run in flight writes each line as the
//! run writes it, to the run's end, a run that begins removes what was
//! staged for a run that was killed and nothing of a run in flight, and a
//! run that asks is answered by a front end that attached to it as one that
//! answers, and needs approval where none is there.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{FileTypeExt, MetadataExt},
    process::{Child, ChildStdout},
};

use serde_json::{Value, json};

use crate::approved::{FIRES, ProgramThenCommand, no, yes};
use crate::harness::{
    Gate, Machine, Scratch, read_with, records, records_dir, run_on_a_terminal, start_read,
    start_worker, start_worker_under, wait_for, wait_until_over, within_budget,
};
use crate::staged::{holds, one_directory_plan};

/// The event the tests here hold a run at: an apply has found its change
/// and approved it, and has not yet made it.
const BEFORE_THE_CHANGE: &str = "OperationApplyStart";

/// The lines of a record, each as its event with no envelope.
fn events_of(record: &str) -> Vec<Value> {
    record
        .lines()
        .map(|line| {
            let mut line: Value =
                serde_json::from_str(line).expect("a record's line is one JSON value");
            line["event"].take()
        })
        .collect()
}

/// The listing a worker that reads the records of `scratch` writes: its
/// rows, newest first.
fn listed(scratch: &Scratch) -> Vec<Value> {
    let (code, stdout, stderr) = read_with(scratch.dir.path(), &["--list-runs"]);
    assert_eq!(code, Some(0), "{stderr}");
    let listing: Value = serde_json::from_str(&stdout).expect("the listing is one JSON value");
    listing["runs"].as_array().expect("a list of runs").clone()
}

/// The one record in `scratch`, as its file.
fn only_record_file(scratch: &Scratch) -> std::path::PathBuf {
    let kept = records(scratch.dir.path());
    assert_eq!(kept.len(), 1, "one record: {kept:?}");
    records_dir(scratch.dir.path()).join(format!("{}.jsonl", kept[0].0))
}

#[test]
fn a_run_is_held_at_a_named_event_writes_no_line_after_it_and_let_go_finishes() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();

    // The run stands at the event: it is the record's last line, and the
    // change it announces is not made.
    let (_, record) = records(scratch.dir.path()).remove(0);
    let last = events_of(&record).pop().expect("the record holds a line");
    assert_eq!(last, json!({ BEFORE_THE_CHANGE: { "index": [0, 0] } }));
    assert!(scratch.target_holds().is_empty(), "nothing is made yet");

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert_eq!(scratch.target_holds(), ["made"]);
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert_eq!(
        events_of(&record).pop(),
        Some(json!({ "RunEnded": { "Succeeded": { "had_changes": true } } }))
    );
    // The record's lines are stdout's, the held one among them.
    assert_eq!(record, stdout);
}

#[test]
fn a_run_told_to_carry_on_finishes_once_nobody_reads_its_stdout_and_its_record_holds_the_rest() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    let mut worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes", "--carry-on"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    // The watcher goes: nobody reads the run's stdout or its log, and its
    // stdin is closed.
    drop(worker.stdout.take());
    drop(worker.stderr.take());
    drop(worker.stdin.take());
    let record = only_record_file(&scratch);

    drop(held);
    wait_until_over(&record);

    // The run went to its end as it would have with a watcher.
    let status = worker.wait().expect("wait on the worker");
    assert_eq!(status.code(), Some(0));
    assert_eq!(scratch.target_holds(), ["made"]);
    let record = fs::read_to_string(&record).expect("read the record");
    assert_eq!(
        events_of(&record).pop(),
        Some(json!({ "RunEnded": { "Succeeded": { "had_changes": true } } })),
        "{record}"
    );
}

/// How a run ended is read from its record alone: the final event, and for
/// a record with none, whether its worker still holds it. The worker that
/// lists the records never saw the exit of the workers that wrote them.
#[test]
fn a_listing_says_how_each_run_ended_with_no_worker_s_exit_to_read_and_tells_a_run_in_flight_from_one_that_was_killed()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    // A run that ended, and one that failed.
    assert_eq!(scratch.run(&plan, &["--preview"]).code, Some(0));
    assert_eq!(
        scratch.run("no plan at all", &["--parse-only"]).code,
        Some(1)
    );
    // A run in flight.
    let mut worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();

    let rows = listed(&scratch);
    let said: Vec<(Value, Value)> = rows
        .iter()
        .map(|row| (row["in_flight"].clone(), row["ended"]["ending"].clone()))
        .collect();
    assert_eq!(said.len(), 3, "{rows:?}");
    assert_eq!(
        said[0],
        (json!(true), Value::Null),
        "the apply is in flight"
    );
    assert_eq!(said[1].0, json!(false));
    assert_eq!(said[1].1["Failed"]["error"]["kind"], "Plan", "{rows:?}");
    assert_eq!(
        said[2],
        (
            json!(false),
            json!({ "Succeeded": { "had_changes": false } })
        )
    );

    // The run is killed outright, where it stands.
    worker.kill().expect("kill the worker");
    worker.wait().expect("wait on the worker");
    drop(held);

    let rows = listed(&scratch);
    let killed = &rows[0];
    assert!(
        killed["run"]
            .as_str()
            .is_some_and(|run| run.ends_with("-apply"))
    );
    assert_eq!(killed["ended"], Value::Null, "{killed}");
    assert_eq!(killed["in_flight"], json!(false), "{killed}");
    // Its record ends where it was killed.
    let record = records(scratch.dir.path())
        .pop()
        .expect("the newest record")
        .1;
    let last = events_of(&record).pop().expect("the record holds a line");
    assert_eq!(last, json!({ BEFORE_THE_CHANGE: { "index": [0, 0] } }));
    assert!(scratch.target_holds().is_empty(), "nothing was made");
}

#[test]
fn an_apply_started_while_an_apply_is_held_is_refused_by_that_run_s_name_and_a_preview_beside_it_runs()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (first, _) = records(scratch.dir.path()).remove(0);

    let second = scratch.run(&plan, &["--yes"]);

    // The second apply read nothing of the plan, and says which run is in
    // its way, by a kind of its own that holds the run's name.
    assert_eq!(second.code, Some(2), "{second}");
    assert_eq!(second.events.len(), 2, "{second}");
    let error = &second.events[1]["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], json!("ApplyInFlight"), "{second}");
    assert_eq!(error["run"], json!(first), "{second}");
    let message = error["message"].as_str().expect("the error has a message");
    assert!(
        message.contains(&format!("the apply {first} is in flight")),
        "{message}"
    );
    // It kept no record, and the held run kept its own.
    let kept: Vec<String> = records(scratch.dir.path())
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(kept, std::slice::from_ref(&first));

    // A preview begins beside the apply in flight.
    let preview = scratch.preview(&plan);
    assert_eq!(preview.events_named("ChangeSet").len(), 1, "{preview}");

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    // Once the first is over, an apply begins.
    scratch.apply(&plan);
}

/// The session and the terminal of the process `pid`, as the fields
/// `session` and `tty_nr` of `/proc/<pid>/stat` hold them: a terminal of 0
/// is none (Linux man-pages 6.9.1, `proc_pid_stat(5)`).
fn session_and_terminal(pid: u32) -> (u32, u32) {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).expect("read the process's stat");
    // The second field, the command's name, is in parentheses and may hold
    // a space or a parenthesis, so the fields are counted after its last.
    let after_name = &stat[stat.rfind(')').expect("the stat names its command") + 1..];
    let fields: Vec<&str> = after_name.split_whitespace().collect();
    // The fields after the name: state, ppid, pgrp, session, tty_nr.
    let field = |index: usize| fields[index].parse().expect("a field is a number");
    (field(3), field(4))
}

#[test]
fn a_worker_told_to_carry_on_leads_a_session_of_its_own_with_no_terminal_and_one_not_told_stays_in_the_session_it_was_started_in()
 {
    let this_test = session_and_terminal(std::process::id());
    for carry_on in [true, false] {
        let scratch = Scratch::new();
        let gate = Gate::new(scratch.dir.path());
        let plan = one_directory_plan(&scratch.target());
        let args: &[&str] = if carry_on {
            &["--yes", "--carry-on"]
        } else {
            &["--yes"]
        };
        let worker = start_worker(
            scratch.dir.path(),
            &plan,
            args,
            &[gate.hold_at(BEFORE_THE_CHANGE)],
        );
        let held = gate.held();

        let (session, terminal) = session_and_terminal(worker.id());
        if carry_on {
            assert_eq!(session, worker.id(), "the worker leads its session");
            assert_eq!(terminal, 0, "the worker has no terminal");
        } else {
            assert_eq!((session, terminal), this_test, "the test's session");
        }

        drop(held);
        let (code, stdout, stderr) = wait_for(worker);
        assert_eq!(code, Some(0), "carry on {carry_on}: {stdout}\n{stderr}");
    }
}

#[test]
fn a_worker_told_to_carry_on_that_leads_a_process_group_and_has_a_terminal_is_refused_by_name_and_begins_no_record()
 {
    let scratch = Scratch::new();
    let plan = one_directory_plan(&scratch.target());

    let (code, shown) = run_on_a_terminal(scratch.dir.path(), &plan, &["--yes", "--carry-on"]);

    assert_eq!(code, Some(2), "{shown}");
    assert!(
        shown.contains("leads a process group and has a terminal"),
        "{shown}"
    );
    assert!(
        shown.contains("start it through `lusid`, or under the program `setsid`"),
        "the way out is named: {shown}"
    );
    assert!(!shown.contains("StreamVersion"), "no stream: {shown}");
    assert!(
        !records_dir(scratch.dir.path()).exists(),
        "no record is begun"
    );
    assert!(scratch.target_holds().is_empty(), "nothing is made");
}

#[test]
fn a_hold_that_does_not_read_starts_no_run() {
    let scratch = Scratch::new();
    let plan = one_directory_plan(&scratch.target());

    let worker = start_worker(
        scratch.dir.path(),
        &plan,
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

/// Read `count` lines of what a follow writes, and return them with the
/// reader. Panics where the follow ends before it has written them.
fn next_lines(
    mut followed: BufReader<ChildStdout>,
    count: usize,
) -> (BufReader<ChildStdout>, Vec<String>) {
    within_budget("a follow to write its lines", move || {
        let lines = (0..count)
            .map(|_| {
                let mut line = String::new();
                let read = followed.read_line(&mut line).expect("read the follow");
                assert_ne!(read, 0, "the follow ended before its line {count}");
                line
            })
            .collect();
        (followed, lines)
    })
}

/// What a follow writes from here to its end.
fn the_rest(mut followed: BufReader<ChildStdout>) -> String {
    within_budget("a follow to end", move || {
        let mut rest = String::new();
        followed.read_to_string(&mut rest).expect("read the follow");
        rest
    })
}

#[test]
fn a_follow_of_a_held_run_from_a_point_writes_the_version_then_each_line_from_the_point_as_it_comes_and_ends_with_the_final_event()
 {
    const POINT: usize = 3;
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (name, at_the_hold) = records(scratch.dir.path()).remove(0);
    let at_the_hold: Vec<&str> = at_the_hold.split_inclusive('\n').collect();
    assert!(at_the_hold.len() > POINT, "the run is past the point");

    let mut follow = start_read(
        scratch.dir.path(),
        &["--show-run", &name, "--follow", "--from", "3"],
    );
    let followed = BufReader::new(follow.stdout.take().expect("the follow's stdout is a pipe"));

    // While the run is held, the follow has written what the record holds
    // from the point, with the version ahead of it, and has not ended.
    let (followed, seen) = next_lines(followed, 1 + at_the_hold.len() - POINT);
    assert_eq!(seen[0], at_the_hold[0]);
    assert_eq!(seen[1..], at_the_hold[POINT..]);
    assert_eq!(follow.try_wait().expect("ask after the follow"), None);

    drop(held);
    let rest = the_rest(followed);
    let (code, _, stderr) = wait_for(follow);
    assert_eq!(code, Some(0), "{stderr}");
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");

    // Every line from the point on, none missing and none twice, to the
    // final event.
    let (_, record) = records(scratch.dir.path()).remove(0);
    let record: Vec<&str> = record.split_inclusive('\n').collect();
    assert_eq!(
        format!("{}{rest}", seen.concat()),
        format!("{}{}", record[0], record[POINT..].concat())
    );
    assert_eq!(
        events_of(&rest).pop(),
        Some(json!({ "RunEnded": { "Succeeded": { "had_changes": true } } }))
    );
}

#[test]
fn a_follow_of_a_run_that_is_killed_where_it_is_held_returns_with_the_lines_the_record_holds() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let mut worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (name, at_the_hold) = records(scratch.dir.path()).remove(0);
    let mut follow = start_read(scratch.dir.path(), &["--show-run", &name, "--follow"]);
    let followed = BufReader::new(follow.stdout.take().expect("the follow's stdout is a pipe"));
    let (followed, seen) = next_lines(followed, at_the_hold.lines().count());

    // The run is killed outright, where it stands.
    worker.kill().expect("kill the worker");
    worker.wait().expect("wait on the worker");
    drop(held);

    // The follow returns: the run is over, and its record holds no more.
    let rest = the_rest(followed);
    let (code, _, stderr) = wait_for(follow);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(format!("{}{rest}", seen.concat()), at_the_hold);
    let last = events_of(&at_the_hold)
        .pop()
        .expect("the record holds a line");
    assert_eq!(last, json!({ BEFORE_THE_CHANGE: { "index": [0, 0] } }));
}

/// A run that is killed outright gives nothing back, so the next run to
/// begin on the machine removes what was staged for it. That run takes
/// nothing from a run in flight, and nothing from a start whose worker has
/// not begun.
#[test]
fn a_start_clears_what_was_staged_for_a_run_that_was_killed_and_nothing_of_a_run_in_flight_or_of_one_not_begun()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let gate_in = |name: &str| {
        let dir = scratch.dir.path().join(name);
        fs::create_dir(&dir).expect("make the gate's directory");
        Gate::new(&dir)
    };

    // An apply that is killed where it is held: its record holds no final
    // event, and what was staged for it stays.
    let killed = machine.stage("killed", &plan);
    let gate = gate_in("gate-of-the-killed");
    let mut worker = machine.start("killed", &["--yes"], &[gate.hold_at(BEFORE_THE_CHANGE)]);
    let held = gate.held();
    worker.kill().expect("kill the worker");
    within_budget("the killed worker to end", move || {
        worker.wait().expect("wait on the worker")
    });
    drop(held);
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert!(!record.contains("RunEnded"), "{record}");
    assert_eq!(holds(&killed), ["begun", "project", "secrets"]);

    // A preview in flight, held as it begins, and a start that has staged
    // and whose worker has not begun.
    let in_flight = machine.stage("in-flight", &plan);
    let gate = gate_in("gate-of-the-one-in-flight");
    let going = machine.start("in-flight", &["--preview"], &[gate.hold_at("RunStarted")]);
    let held = gate.held();
    let not_begun = machine.stage("not-begun", &plan);

    // The next run begins, and goes to its end.
    let next = machine.stage("next", &plan);
    let run = machine.run("next", &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");

    assert!(!killed.exists(), "what the killed run left is gone");
    assert_eq!(holds(&in_flight), ["begun", "project", "secrets"]);
    assert_eq!(holds(&not_begun), ["project", "secrets"]);
    assert!(!next.exists(), "and the run gave its own back");

    // The run in flight still reads what was staged for it, and gives it
    // back itself.
    drop(held);
    let (code, stdout, stderr) = wait_for(going);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("\"ChangeSet\""), "{stdout}");
    assert_eq!(holds(&machine.runs()), ["not-begun"]);
}

/// An apply that is refused beside one in flight is a run that ended, so
/// it gives back what was staged for it, and takes nothing that was staged
/// for the run in flight.
#[test]
fn an_apply_refused_beside_one_in_flight_gives_back_what_was_staged_for_it_and_takes_nothing_of_that_run_s()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let gate = Gate::new(scratch.dir.path());

    let first = machine.stage("first", &plan);
    let going = machine.start("first", &["--yes"], &[gate.hold_at(BEFORE_THE_CHANGE)]);
    let held = gate.held();

    let second = machine.stage("second", &plan);
    let refused = machine.run("second", &["--yes"]);

    assert_eq!(refused.code, Some(2), "{refused}");
    let ended = refused.events_named("RunEnded")[0];
    assert_eq!(
        ended["Failed"]["error"]["kind"], "ApplyInFlight",
        "{refused}"
    );
    assert!(!second.exists(), "{refused}");
    assert_eq!(holds(&first), ["begun", "project", "secrets"]);

    drop(held);
    let (code, stdout, stderr) = wait_for(going);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert_eq!(holds(&machine.runs()), Vec::<String>::new());
}

/// The event a run asks with. A run held there has written its ask, and
/// has not yet looked who is there to answer it.
const AT_THE_ASK: &str = "EpochReady";

/// An apply of the fixture's plan, held to its change set and held at its
/// ask about the change the preview could not know: the worker, what holds
/// it, and the run's name. Nobody started it as one who answers.
fn held_at_its_ask(
    fixture: &ProgramThenCommand,
    gate: &Gate,
) -> (Child, crate::harness::Held, String) {
    let worker = start_worker(
        fixture.scratch.dir.path(),
        &fixture.plan,
        &["--change-set", &fixture.approved],
        &[gate.hold_at(AT_THE_ASK)],
    );
    let held = gate.held();
    // The preview's record is there too: the apply's is the newest.
    let (name, record) = records(fixture.scratch.dir.path())
        .pop()
        .expect("the apply keeps a record");
    let last = events_of(&record).pop().expect("the record holds a line");
    assert_eq!(
        last[AT_THE_ASK]["resource_epoch"],
        ProgramThenCommand::ASKED
    );
    (worker, held, name)
}

/// A front end attached to the run `run` through the worker's reading
/// mode, with `flags` after `--show-run <run> --follow`, which has read the
/// run as far as its ask: so it is attached, where it attaches at all. It
/// stands in for the terminal UI, which no test has a terminal for.
fn attached_at_the_ask(
    scratch: &Scratch,
    run: &str,
    flags: &[&str],
) -> (Child, BufReader<ChildStdout>) {
    let args = [&["--show-run", run, "--follow"], flags].concat();
    let mut front_end = start_read(scratch.dir.path(), &args);
    let followed = BufReader::new(
        front_end
            .stdout
            .take()
            .expect("the follow's stdout is a pipe"),
    );
    let followed = within_budget("a front end to read the ask", move || {
        let mut followed = followed;
        loop {
            let mut line = String::new();
            let read = followed.read_line(&mut line).expect("read the follow");
            assert_ne!(read, 0, "the follow ended before it wrote the ask");
            if events_of(&line)[0].get(AT_THE_ASK).is_some() {
                return followed;
            }
        }
    });
    (front_end, followed)
}

/// Write `answer` on the stdin of `front_end`, as the terminal UI writes
/// its answer on the stdin of the worker it started.
fn answer(front_end: &mut Child, answer: &str) {
    let stdin = front_end
        .stdin
        .as_mut()
        .expect("the front end's stdin is a pipe");
    stdin
        .write_all(answer.as_bytes())
        .expect("write the answer");
    stdin.flush().expect("flush the answer");
}

/// The epochs of the operations a run whose stream is `stdout` sent to be
/// applied.
fn applied_epochs(stdout: &str) -> Vec<u64> {
    events_of(stdout)
        .iter()
        .filter_map(|event| event.get("OperationsApplyEpochAdded"))
        .map(|epoch| epoch["resource_epoch"].as_u64().expect("an epoch"))
        .collect()
}

#[test]
fn an_apply_held_to_a_change_set_with_a_front_end_attached_that_answers_yes_applies_the_unknown_s_change_and_succeeds()
 {
    let fixture = ProgramThenCommand::previewed(FIRES);
    let gate = Gate::new(fixture.scratch.dir.path());
    let (worker, held, run) = held_at_its_ask(&fixture, &gate);

    let (mut front_end, followed) = attached_at_the_ask(&fixture.scratch, &run, &["--answers"]);
    answer(&mut front_end, &yes(ProgramThenCommand::ASKED));
    drop(held);

    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert!(fixture.target.join("installed").is_file(), "{stderr}");
    assert!(fixture.target.join("fired").is_file(), "{stderr}");
    assert_eq!(applied_epochs(&stdout), [0, 1, 2, 3, 3], "{stdout}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(events_of(&stdout).pop(), Some(succeeded.clone()));

    // The front end read the run to its end, through the record.
    let rest = the_rest(followed);
    assert_eq!(events_of(&rest).pop(), Some(succeeded));
    let (code, _, stderr) = wait_for(front_end);
    assert_eq!(code, Some(0), "{stderr}");
    // The run's road went with the run.
    let road = records_dir(fixture.scratch.dir.path()).join(format!("{run}.answers"));
    assert!(!road.exists());
}

#[test]
fn a_no_from_an_attached_front_end_ends_the_run_as_aborted_with_exit_130() {
    let fixture = ProgramThenCommand::previewed(FIRES);
    let gate = Gate::new(fixture.scratch.dir.path());
    let (worker, held, run) = held_at_its_ask(&fixture, &gate);

    let (mut front_end, _followed) = attached_at_the_ask(&fixture.scratch, &run, &["--answers"]);
    answer(&mut front_end, &no(ProgramThenCommand::ASKED));
    drop(held);

    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    let aborted = json!({ "RunEnded": { "Aborted": { "resource_epoch": 3 } } });
    assert_eq!(events_of(&stdout).pop(), Some(aborted));
    assert!(!fixture.target.join("installed").exists(), "{stderr}");
    assert_eq!(applied_epochs(&stdout), [0, 1, 2], "{stdout}");
}

/// The front end is attached as the run asks, and leaves with no answer:
/// its stdin closes, as when its `lusid` goes away, or its process is
/// killed. Whichever comes first, the run's look or the leaving, nobody is
/// left to answer, so the run ends as one that needs approval, and nothing
/// of the epoch is applied.
#[test]
fn a_front_end_that_leaves_at_the_ask_with_no_answer_ends_the_run_as_needing_approval_with_exit_4_and_nothing_of_the_epoch_applied()
 {
    for killed in [false, true] {
        let fixture = ProgramThenCommand::previewed(FIRES);
        let gate = Gate::new(fixture.scratch.dir.path());
        let (worker, held, run) = held_at_its_ask(&fixture, &gate);

        let (mut front_end, followed) = attached_at_the_ask(&fixture.scratch, &run, &["--answers"]);
        if killed {
            front_end.kill().expect("kill the front end");
            front_end.wait().expect("wait on the front end");
        } else {
            drop(front_end.stdin.take());
        }
        drop(held);

        let (code, stdout, stderr) = wait_for(worker);
        assert_eq!(code, Some(4), "killed: {killed}\n{stdout}\n{stderr}");
        let ended = events_of(&stdout).pop().expect("a final event");
        let ended = &ended["RunEnded"]["NeedsApproval"];
        assert_eq!(ended["resource_epoch"], 3, "{stdout}");
        assert_eq!(ended["ask"], "Unknown", "{stdout}");
        assert_eq!(
            ended["differences"],
            json!([
                { "atom": "command:check", "difference": { "WasUnknown": {} } },
                { "atom": "command:check", "difference": { "Handlers": { "item": "check" } } },
            ]),
            "{stdout}"
        );
        assert!(fixture.target.join("tool").is_file(), "{stderr}");
        assert!(!fixture.target.join("installed").exists(), "{stderr}");
        assert!(!fixture.target.join("fired").exists(), "{stderr}");
        assert_eq!(applied_epochs(&stdout), [0, 1, 2], "{stdout}");
        // A front end whose stdin closed still reads the run to its end.
        if !killed {
            let rest = the_rest(followed);
            assert!(rest.contains("NeedsApproval"), "{rest}");
            let (code, _, stderr) = wait_for(front_end);
            assert_eq!(code, Some(0), "{stderr}");
        }
    }
}

/// Two front ends follow the run from its start and were not started as
/// ones that answer, and a third follows it from a point. Each has a yes on
/// its stdin, which is never read. None of them is someone there, so the
/// run needs approval. A follow from a point is refused `--answers`: it
/// has not read what a yes would approve.
#[test]
fn an_attached_front_end_that_cannot_answer_does_not_count_as_someone_there_and_nor_does_one_attached_from_a_point()
 {
    let fixture = ProgramThenCommand::previewed(FIRES);
    let gate = Gate::new(fixture.scratch.dir.path());
    let (worker, held, run) = held_at_its_ask(&fixture, &gate);
    let scratch = &fixture.scratch;

    let (mut reads, followed) = attached_at_the_ask(scratch, &run, &[]);
    answer(&mut reads, &yes(ProgramThenCommand::ASKED));
    let (mut from_a_point, followed_from_a_point) =
        attached_at_the_ask(scratch, &run, &["--from", "5"]);
    answer(&mut from_a_point, &yes(ProgramThenCommand::ASKED));

    let (code, stdout, stderr) = read_with(
        scratch.dir.path(),
        &["--show-run", &run, "--follow", "--from", "5", "--answers"],
    );
    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "", "nothing is written");
    let (code, stdout, stderr) = read_with(scratch.dir.path(), &["--show-run", &run, "--answers"]);
    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "", "nothing is written");

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(4), "{stdout}\n{stderr}");
    assert!(!fixture.target.join("installed").exists(), "{stderr}");
    assert_eq!(applied_epochs(&stdout), [0, 1, 2], "{stdout}");
    for (front_end, followed) in [(reads, followed), (from_a_point, followed_from_a_point)] {
        assert!(the_rest(followed).contains("NeedsApproval"));
        let (code, _, stderr) = wait_for(front_end);
        assert_eq!(code, Some(0), "{stderr}");
    }
}

/// What a test that runs as one user can read of how the road is closed,
/// under a umask that takes nothing away: a FIFO beside the run's record,
/// this user's, which only its owner may open, in a directory only its
/// owner may enter. That another user is refused takes a second user, which
/// no test here has.
#[test]
fn the_road_of_a_run_in_flight_is_a_fifo_of_this_user_s_with_mode_0600_in_the_records_directory_and_is_gone_at_the_run_s_end()
 {
    let fixture = ProgramThenCommand::previewed("");
    let gate = Gate::new(fixture.scratch.dir.path());
    let worker = start_worker_under(
        fixture.scratch.dir.path(),
        &fixture.plan,
        &["--change-set", &fixture.approved],
        &[gate.hold_at(AT_THE_ASK)],
        Some("000"),
    );
    let held = gate.held();
    let (run, _) = records(fixture.scratch.dir.path())
        .pop()
        .expect("the apply keeps a record");

    let dir = records_dir(fixture.scratch.dir.path());
    let road = dir.join(format!("{run}.answers"));
    let found = fs::symlink_metadata(&road).expect("the run has a road");
    let uid = nix::unistd::geteuid().as_raw();
    assert!(found.file_type().is_fifo());
    assert_eq!(found.mode() & 0o7777, 0o600);
    assert_eq!(found.uid(), uid);
    let found = fs::symlink_metadata(&dir).expect("the records' directory is there");
    assert_eq!(found.mode() & 0o7777, 0o700);
    assert_eq!(found.uid(), uid);
    // A preview asks nothing, and has no road.
    let roads = fs::read_dir(&dir)
        .expect("read the records' directory")
        .filter_map(Result::ok)
        .filter(|entry| {
            entry
                .path()
                .extension()
                .is_some_and(|ends| ends == "answers")
        })
        .count();
    assert_eq!(roads, 1);

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(4), "{stdout}\n{stderr}");
    assert!(!road.exists(), "the road is removed with its run");
}
