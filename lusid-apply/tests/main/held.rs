//! A run that a test holds: stopped at a named event, let go, and waited
//! on to its end, each with no wait on a clock. The hold is in the worker
//! as built, so every test here runs the real binary.
//!
//! What they hold with it: a run that was told to carry on goes to its end
//! once nobody reads its stdout, writes its stream there only as far as
//! its name, waits on no write to its stdout or its stderr and has a
//! session of its own with no terminal, a listing tells a run in flight from one that was killed with
//! no worker's exit to read, an apply does not begin while an apply is in
//! flight, a read that follows a run in flight writes each line as the
//! run writes it, to the run's end, a run that begins removes what was
//! staged for a run that was killed and nothing of a run in flight, and a
//! run that asks is answered by a front end that attached to it as one that
//! answers, and needs approval where none is there, and a run that is
//! canceled, by its name or by a signal to its process, starts nothing
//! more and ends as aborted, with its final event, and its stream says
//! that it was told to stop as it is told, and the record of a run
//! that stops between a change and the handler it fires says that the
//! handler is owed, whatever stopped the run.

use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{FileTypeExt, MetadataExt},
    path::Path,
};

use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use serde_json::{Value, json};

use lusid_apply_stdio::{AppView, Sequenced};

use crate::approved::{FIRES, ProgramThenCommand};
use crate::harness::{
    Gate, Machine, Reading, Run, Say, Scratch, Worker, answer_line, guessed_yes, read_with,
    records, records_dir, start_read, start_worker, start_worker_under, wait_for, wait_until_over,
    within_budget,
};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::harness::{ScratchVarLib, Who, grants_root, run_leading_a_session, run_on_a_terminal};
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
    let held = gate.held(&worker);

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

/// A plan that holds `count` directories under `target` present.
fn directories_plan(target: &Path, count: usize) -> String {
    let mut plan =
        String::from("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n");
    for number in 0..count {
        plan.push_str(&format!(
            r#"  - module: "@resource/directory"
    id: "dir{number}"
    params:
      state: "present"
      path: "{}/made{number}"
"#,
            target.display()
        ));
    }
    plan
}

/// A run is held however much it writes before its hold. A pipe holds
/// 65536 bytes at most as Linux makes one, and less for a user with many
/// pipes, so a run that wrote more than that before its hold, to a stdout
/// nobody read, would never get there.
#[test]
fn a_run_that_writes_more_than_a_pipe_holds_before_its_hold_is_held_all_the_same() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = directories_plan(&scratch.target(), 300);

    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--preview"],
        &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
    );
    let held = gate.held(&worker);

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stderr}");
    let before_the_hold = stdout
        .find(&format!("{{\"{ONCE_THE_PLAN_IS_READ}\""))
        .expect("the run wrote the event it was held at");
    assert!(
        before_the_hold > 65536,
        "the run wrote {before_the_hold} bytes before its hold, which a pipe holds"
    );
}

/// A worker that ends before its hold is a test's failure at once, which
/// says how the worker ended: a preview applies nothing, so one held
/// before a change never gets to its gate.
#[test]
#[should_panic(
    expected = "the run ended before it was held at its gate: lusid-apply exited with Some(0)"
)]
fn a_wait_for_a_run_to_be_held_fails_with_how_the_worker_ended_where_it_ended_before_its_hold() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--preview"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    gate.held(&worker);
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
    let held = gate.held(&worker);
    // The watcher goes: nobody reads the run's stdout or its log, and its
    // stdin is closed.
    worker.leave();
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

/// Whoever starts such a run reads its name off its stdout, and follows
/// it through its record: no line after the name is written into a pipe.
#[test]
fn a_run_told_to_carry_on_writes_its_stream_on_stdout_as_far_as_the_line_that_names_it_and_all_of_it_to_its_record()
 {
    let scratch = Scratch::new();
    let plan = one_directory_plan(&scratch.target());

    let worker = start_worker(scratch.dir.path(), &plan, &["--yes", "--carry-on"], &[]);
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(0), "{stderr}");
    let (_, record) = records(scratch.dir.path()).remove(0);
    let named: String = record.split_inclusive('\n').take(2).collect();
    assert_eq!(stdout, named);
    assert!(
        events_of(&stdout)[1].get("RunStarted").is_some(),
        "{stdout}"
    );
    assert_eq!(
        events_of(&record).pop(),
        Some(json!({ "RunEnded": { "Succeeded": { "had_changes": true } } })),
        "{record}"
    );
}

/// Whether a write to the descriptor `fd` of the process `pid` never
/// waits: the `flags` of `/proc/<pid>/fdinfo/<fd>`, which are octal, hold
/// `O_NONBLOCK` (Linux man-pages 6.9.1, `proc_pid_fdinfo(5)`).
// Rests on `/proc/<pid>/fdinfo`, which Linux alone has.
#[cfg(target_os = "linux")]
fn never_waits(pid: u32, fd: u32) -> bool {
    let info = fs::read_to_string(format!("/proc/{pid}/fdinfo/{fd}")).expect("read the fdinfo");
    let flags = info
        .lines()
        .find_map(|line| line.strip_prefix("flags:"))
        .expect("the fdinfo holds the flags");
    let flags = i32::from_str_radix(flags.trim(), 8).expect("the flags are octal");
    flags & nix::fcntl::OFlag::O_NONBLOCK.bits() != 0
}

/// A starter that lives and does not read holds no run: a run that
/// carries on waits on no write to the pipes its starter gave it. A run
/// that was not told to carry on is its starter's, and its pipes are left
/// as they were made.
// Rests on `/proc/<pid>/fdinfo`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_held_worker_told_to_carry_on_waits_on_no_write_to_its_stdout_or_its_stderr_and_one_not_told_has_them_as_it_was_started()
 {
    let told: [(&[&str], bool); 2] = [(&["--yes", "--carry-on"], true), (&["--yes"], false)];
    for (args, expected) in told {
        let scratch = Scratch::new();
        let gate = Gate::new(scratch.dir.path());
        let plan = one_directory_plan(&scratch.target());

        let worker = start_worker(
            scratch.dir.path(),
            &plan,
            args,
            &[gate.hold_at(BEFORE_THE_CHANGE)],
        );
        let held = gate.held(&worker);
        for fd in [1, 2] {
            assert_eq!(never_waits(worker.id(), fd), expected, "{args:?}, {fd}");
        }

        drop(held);
        let (code, _, stderr) = wait_for(worker);
        assert_eq!(code, Some(0), "{stderr}");
    }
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
    let held = gate.held(&worker);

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
    let held = gate.held(&worker);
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
// Rests on `/proc/<pid>/stat`, which Linux alone has.
#[cfg(target_os = "linux")]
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

// Rests on `/proc/<pid>/stat`, which Linux alone has.
#[cfg(target_os = "linux")]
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
        let held = gate.held(&worker);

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

// Rests on `script --quiet --return --command` of util-linux, which a
// Mac's `script` does not take.
#[cfg(target_os = "linux")]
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

/// The system refuses a new session to a worker that leads its process
/// group, as one an SSH session's shell starts may. With no terminal it
/// has none to leave, so it runs to its end.
// Rests on `setsid` of util-linux, which a Mac does not have.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_told_to_carry_on_that_leads_a_session_with_no_terminal_runs_to_its_end() {
    let scratch = Scratch::new();
    let plan = one_directory_plan(&scratch.target());

    let run = run_leading_a_session(scratch.dir.path(), &plan, &["--yes", "--carry-on"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(scratch.target_holds(), ["made"]);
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
fn next_lines(mut followed: BufReader<Reading>, count: usize) -> (BufReader<Reading>, Vec<String>) {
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
fn the_rest(mut followed: BufReader<Reading>) -> String {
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
    let held = gate.held(&worker);
    let (name, at_the_hold) = records(scratch.dir.path()).remove(0);
    let at_the_hold: Vec<&str> = at_the_hold.split_inclusive('\n').collect();
    assert!(at_the_hold.len() > POINT, "the run is past the point");

    let mut follow = start_read(
        scratch.dir.path(),
        &["--show-run", &name, "--follow", "--from", "3"],
    );
    let followed = BufReader::new(follow.stdout());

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
    let held = gate.held(&worker);
    let (name, at_the_hold) = records(scratch.dir.path()).remove(0);
    let follow = start_read(scratch.dir.path(), &["--show-run", &name, "--follow"]);
    let followed = BufReader::new(follow.stdout());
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

/// A front end that goes while the run stands still: the follow has no
/// line to write, so no write tells it, and it ends by the watch on its
/// stdout, as it would at a write nobody takes.
#[test]
fn a_follow_of_a_held_run_ends_once_the_reader_of_its_stdout_has_gone_while_the_run_is_held_and_writes_no_line()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let mut worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held(&worker);
    let (name, at_the_hold) = records(scratch.dir.path()).remove(0);
    let mut follow = start_read(scratch.dir.path(), &["--show-run", &name, "--follow"]);
    let followed = BufReader::new(follow.stdout());
    // The follow has written every line the record holds, so it has none
    // to write until the run goes on.
    let (_, seen) = next_lines(followed, at_the_hold.lines().count());
    assert_eq!(seen.concat(), at_the_hold);

    follow.leave();

    let (code, _, _) = wait_for(follow);
    assert_eq!(code, Some(2), "as at a write to a stdout nobody reads");
    // The run stood still meanwhile: it is held, and wrote no line.
    assert_eq!(worker.try_wait().expect("ask after the run"), None);
    assert_eq!(records(scratch.dir.path()).remove(0).1, at_the_hold);

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
}

/// A run that is killed outright gives nothing back, so the next run to
/// begin on the machine removes what was staged for it. That run takes
/// nothing from a run in flight, and nothing from a start that is still
/// staging. The lock alone says which is which: a run writes no file into
/// its directory.
#[test]
fn a_run_that_begins_removes_what_was_staged_for_a_killed_run_and_nothing_of_a_run_in_flight_or_of_a_start_that_is_still_staging()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let gate_in = |name: &str| {
        let dir = scratch.dir.path().join(name);
        fs::create_dir(&dir).expect("make the gate's directory");
        Gate::new(&dir)
    };

    // An apply whose start has gone, and which is then killed where it is
    // held: its record holds no final event, and what was staged for it
    // stays.
    let holder = machine.hold("killed");
    let killed = machine.stage("killed", &plan);
    let gate = gate_in("gate-of-the-killed");
    let mut worker = machine.start("killed", &["--yes"], &[gate.hold_at(BEFORE_THE_CHANGE)]);
    let held = gate.held(&worker);
    assert_eq!(holder.let_go(), Some(0));
    worker.kill().expect("kill the worker");
    within_budget("the killed worker to end", move || {
        worker.wait().expect("wait on the worker")
    });
    drop(held);
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert!(!record.contains("RunEnded"), "{record}");
    assert_eq!(holds(&killed), ["project", "secrets"]);

    // A preview in flight, held as it begins, whose start has gone too,
    // and a start that has staged and whose worker has not begun.
    let holder = machine.hold("in-flight");
    let in_flight = machine.stage("in-flight", &plan);
    let gate = gate_in("gate-of-the-one-in-flight");
    let going = machine.start("in-flight", &["--preview"], &[gate.hold_at("RunStarted")]);
    let held = gate.held(&going);
    assert_eq!(holder.let_go(), Some(0));
    let staging = machine.hold("staging");
    let still_staged = machine.stage("staging", &plan);

    // The next run begins, and goes to its end.
    let next = machine.stage("next", &plan);
    let run = machine.run("next", &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");

    assert!(!killed.exists(), "what the killed run left is gone");
    // The run in flight has written no file into its directory: it holds
    // what was staged, and nothing else.
    assert_eq!(holds(&in_flight), ["project", "secrets"]);
    assert_eq!(holds(&still_staged), ["project", "secrets"]);
    assert!(!next.exists(), "and the run gave its own back");

    // The run in flight still reads what was staged for it, and gives it
    // back itself.
    drop(held);
    let (code, stdout, stderr) = wait_for(going);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert!(stdout.contains("\"ChangeSet\""), "{stdout}");
    assert_eq!(holds(&machine.runs()), ["staging"]);
    assert_eq!(staging.let_go(), Some(0));
    assert_eq!(holds(&machine.runs()), Vec::<String>::new());
}

/// Two users of one machine each stage in a part of the stage that is
/// their own, and the worker reads every part: a run removes what a killed
/// run left whoever staged it, and nothing a start of the other user still
/// holds. What stands in the stage and is no user's part of it, a link
/// that leads outside among it, is not followed.
#[test]
fn a_worker_removes_what_was_staged_for_its_run_and_what_a_killed_run_of_either_user_left_and_nothing_outside_the_stage()
 {
    let scratch = Scratch::where_a_program_runs();
    let deploy = Machine::in_dir(scratch.dir.path());
    let root = deploy.staged_on_by("root");
    let plan = one_directory_plan(&scratch.target());
    let stage = scratch.dir.path().join("stage");
    // A directory outside the stage that is shaped as a user's part of
    // it, and a link in the stage that leads to it.
    let elsewhere = scratch.dir.path().join("elsewhere");
    fs::create_dir_all(elsewhere.join("runs").join("kept")).expect("make a directory outside");
    std::os::unix::fs::symlink(&elsewhere, stage.join("link")).expect("make the link");

    // A run of each user, killed where it is held once its start has
    // gone: what was staged for it stays, and nobody holds it.
    let mut left = Vec::new();
    for machine in [&deploy, &root] {
        let holder = machine.hold("killed");
        let killed = machine.stage("killed", &plan);
        let dir = scratch.dir.path().join(format!("gate-{}", left.len()));
        fs::create_dir(&dir).expect("make the gate's directory");
        let gate = Gate::new(&dir);
        let mut worker = machine.start("killed", &["--yes"], &[gate.hold_at(BEFORE_THE_CHANGE)]);
        let held = gate.held(&worker);
        assert_eq!(holder.let_go(), Some(0));
        worker.kill().expect("kill the worker");
        within_budget("the killed worker to end", move || {
            worker.wait().expect("wait on the worker")
        });
        drop(held);
        assert_eq!(holds(&killed), ["project", "secrets"]);
        left.push(killed);
    }
    // A start of the other user that is still staging.
    let staging = root.hold("staging");
    let still_staged = root.stage("staging", &plan);

    // A run of the first user begins, and goes to its end.
    let holder = deploy.hold("run");
    let own = deploy.stage("run", &plan);
    let run = deploy.run("run", &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");

    assert!(!own.exists(), "the run gave its own back");
    for killed in &left {
        assert!(!killed.exists(), "{killed:?} is gone");
    }
    assert_eq!(holds(&still_staged), ["project", "secrets"]);
    assert_eq!(holds(&root.runs()), ["staging"]);
    assert_eq!(holds(&deploy.runs()), Vec::<String>::new());
    assert_eq!(holds(&elsewhere.join("runs")), ["kept"]);
    assert_eq!(holds(&stage), ["deploy", "link", "root"]);
    assert_eq!(holder.let_go(), Some(0));
    assert_eq!(staging.let_go(), Some(0));
    assert_eq!(holds(&root.runs()), Vec::<String>::new());
}

/// The start holds the directory until the run's worker has it, and lets
/// go after: as `lusid` leaves a run, or its session closes under it.
#[test]
fn a_directory_whose_start_lets_go_after_the_run_s_worker_took_it_is_left_to_the_run_which_removes_it_at_its_end()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());
    let gate = Gate::new(scratch.dir.path());

    let holder = machine.hold("run");
    let staged = machine.stage("run", &plan);
    let going = machine.start("run", &["--yes"], &[gate.hold_at(BEFORE_THE_CHANGE)]);
    let held = gate.held(&going);

    assert_eq!(holder.let_go(), Some(0));
    assert_eq!(holds(&staged), ["project", "secrets"]);

    drop(held);
    let (code, stdout, stderr) = wait_for(going);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert_eq!(scratch.target_holds(), ["made"]);
    assert_eq!(holds(&machine.runs()), Vec::<String>::new());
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
    let held = gate.held(&going);

    let second = machine.stage("second", &plan);
    let refused = machine.run("second", &["--yes"]);

    assert_eq!(refused.code, Some(2), "{refused}");
    let ended = refused.events_named("RunEnded")[0];
    assert_eq!(
        ended["Failed"]["error"]["kind"], "ApplyInFlight",
        "{refused}"
    );
    assert!(!second.exists(), "{refused}");
    assert_eq!(holds(&first), ["project", "secrets"]);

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
) -> (Worker, crate::harness::Held, String) {
    let worker = start_worker(
        fixture.scratch.dir.path(),
        &fixture.plan,
        &["--change-set", &fixture.approved],
        &[gate.hold_at(AT_THE_ASK)],
    );
    let held = gate.held(&worker);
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
/// stands in for the terminal UI, which no test has a terminal for. With
/// it comes the token of the ask it read, which its answer holds.
fn attached_at_the_ask(
    scratch: &Scratch,
    run: &str,
    flags: &[&str],
) -> (Worker, BufReader<Reading>, Value) {
    let (front_end, followed, ask) = attached_as_far_as(scratch, run, flags, AT_THE_ASK);
    (front_end, followed, ask["token"].clone())
}

/// As [`attached_at_the_ask`], for a front end that has read the run as
/// far as its first event named `event`, which comes with it.
fn attached_as_far_as(
    scratch: &Scratch,
    run: &str,
    flags: &[&str],
    event: &'static str,
) -> (Worker, BufReader<Reading>, Value) {
    let args = [&["--show-run", run, "--follow"], flags].concat();
    let front_end = start_read(scratch.dir.path(), &args);
    let followed = BufReader::new(front_end.stdout());
    let (followed, read) = within_budget("a front end to read the event", move || {
        let mut followed = followed;
        loop {
            let mut line = String::new();
            let read = followed.read_line(&mut line).expect("read the follow");
            assert_ne!(read, 0, "the follow ended before it wrote {event}");
            if let Some(read) = events_of(&line)[0].get(event) {
                return (followed, read.clone());
            }
        }
    });
    (front_end, followed, read)
}

/// Write `answer` on the stdin of `front_end`, as the terminal UI writes
/// its answer on the stdin of the worker it started.
fn answer(front_end: &mut Worker, answer: &str) {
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
/// applied. The write of the plan's program leaves it at its mode, so the
/// mode's epoch, 2, sends none.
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

    let (mut front_end, followed, token) =
        attached_at_the_ask(&fixture.scratch, &run, &["--answers"]);
    answer(&mut front_end, &answer_line(&token, "apply"));
    drop(held);

    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert!(fixture.target.join("installed").is_file(), "{stderr}");
    assert!(fixture.target.join("fired").is_file(), "{stderr}");
    assert_eq!(applied_epochs(&stdout), [0, 1, 3, 3], "{stdout}");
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

    let (mut front_end, _followed, token) =
        attached_at_the_ask(&fixture.scratch, &run, &["--answers"]);
    answer(&mut front_end, &answer_line(&token, "abort"));
    drop(held);

    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    let aborted =
        json!({ "RunEnded": { "Aborted": { "resource_epoch": 3, "at": "Ask", "by": "No" } } });
    assert_eq!(events_of(&stdout).pop(), Some(aborted));
    assert!(!fixture.target.join("installed").exists(), "{stderr}");
    assert_eq!(applied_epochs(&stdout), [0, 1], "{stdout}");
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

        let (mut front_end, followed, _token) =
            attached_at_the_ask(&fixture.scratch, &run, &["--answers"]);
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
        assert_eq!(applied_epochs(&stdout), [0, 1], "{stdout}");
        // A front end whose stdin closed still reads the run to its end.
        if !killed {
            let rest = the_rest(followed);
            assert!(rest.contains("NeedsApproval"), "{rest}");
            let (code, _, stderr) = wait_for(front_end);
            assert_eq!(code, Some(0), "{stderr}");
        }
    }
}

/// A front end attaches as one that answers, writes onto the road a yes
/// that is whole and holds a token it made up, and leaves: once before the
/// run has asked, and once with the ask written, before the run has looked
/// who is there. The line names no ask: it is dropped, and the run finds
/// nobody there. It ends as one that needs approval, with nothing of the
/// epoch applied.
#[test]
fn a_yes_that_holds_a_token_it_guessed_written_onto_the_road_before_the_ask_or_once_it_stands_by_a_front_end_that_then_left_ends_the_run_as_needing_approval_and_exits_4()
 {
    for held_at in [ONCE_THE_PLAN_IS_READ, AT_THE_ASK] {
        let fixture = ProgramThenCommand::previewed(FIRES);
        let gate = Gate::new(fixture.scratch.dir.path());
        let worker = start_worker(
            fixture.scratch.dir.path(),
            &fixture.plan,
            &["--change-set", &fixture.approved],
            &[gate.hold_at(held_at)],
        );
        let held = gate.held(&worker);
        // The preview's record is there too: the apply's is the newest.
        let (run, _) = records(fixture.scratch.dir.path())
            .pop()
            .expect("the apply keeps a record");

        let (mut front_end, followed, _) =
            attached_as_far_as(&fixture.scratch, &run, &["--answers"], held_at);
        answer(&mut front_end, &guessed_yes());
        drop(front_end.stdin.take());
        drop(held);

        let (code, stdout, stderr) = wait_for(worker);
        let run = Run::of(code, stdout, stderr);
        fixture.needed_approval_with_nothing_of_the_epoch_applied(&run);
        assert!(the_rest(followed).contains("NeedsApproval"), "{held_at}");
        let (code, _, stderr) = wait_for(front_end);
        assert_eq!(code, Some(0), "{held_at}: {stderr}");
    }
}

/// Two front ends follow the run from its start and were not started as
/// ones that answer, and a third follows it from a point. Each has a yes on
/// its stdin that holds the ask's token, which is never read. None of them
/// is someone there, so the run needs approval. A follow from a point is
/// refused `--answers`: it has not read what a yes would approve.
#[test]
fn an_attached_front_end_that_cannot_answer_does_not_count_as_someone_there_and_nor_does_one_attached_from_a_point()
 {
    let fixture = ProgramThenCommand::previewed(FIRES);
    let gate = Gate::new(fixture.scratch.dir.path());
    let (worker, held, run) = held_at_its_ask(&fixture, &gate);
    let scratch = &fixture.scratch;

    let (mut reads, followed, token) = attached_at_the_ask(scratch, &run, &[]);
    answer(&mut reads, &answer_line(&token, "apply"));
    let (mut from_a_point, followed_from_a_point, token) =
        attached_at_the_ask(scratch, &run, &["--from", "5"]);
    answer(&mut from_a_point, &answer_line(&token, "apply"));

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
    assert_eq!(applied_epochs(&stdout), [0, 1], "{stdout}");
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
    let held = gate.held(&worker);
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
    // The preview that came before is over, and its road went with it.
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

/// A plan of one epoch with three operations, run one after another: the
/// file `made` under `target`, whose change fires two handlers. The first
/// runs `first`, then makes the file `one`, and the second makes the file
/// `two`.
fn three_operations_plan(target: &Path, first: &str) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "made"
    params:
      state: "present"
      path: "{target}/made"
    on_change:
      - module: "@operation/command"
        params:
          command: "{first} && touch {target}/one"
      - module: "@operation/command"
        params:
          command: "touch {target}/two"
"#
    )
}

/// The event that says an operation has ended. A run held at its first
/// stands between two operations of an epoch: the file is made, and the
/// first handler is not started.
const AFTER_AN_OPERATION: &str = "OperationApplyComplete";

/// An event a run writes once its plan is read, before its first epoch's
/// probes. A run held there has probed nothing.
const ONCE_THE_PLAN_IS_READ: &str = "PipelineInfo";

/// The name of the one run `scratch` keeps a record of.
fn only_run(scratch: &Scratch) -> String {
    let kept = records(scratch.dir.path());
    assert_eq!(kept.len(), 1, "one record: {kept:?}");
    kept[0].0.clone()
}

/// Ask the run `run` to stop, as `lusid` does: a worker in its reading
/// mode, which returns once the cancel is written.
fn cancel(scratch: &Scratch, run: &str) {
    let (code, stdout, stderr) = read_with(scratch.dir.path(), &["--cancel-run", run]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(stdout, "", "a cancel writes nothing on stdout");
}

/// The indices of the events named `name` among `events`.
fn indices(events: &[Value], name: &str) -> Vec<Value> {
    events
        .iter()
        .filter_map(|event| event.get(name))
        .map(|event| event["index"].clone())
        .collect()
}

#[test]
fn a_run_held_between_two_operations_of_an_epoch_and_canceled_by_its_name_ends_as_aborted_and_the_operation_after_the_hold_never_ran()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = three_operations_plan(&scratch.target(), "true");

    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(AFTER_AN_OPERATION)],
    );
    let held = gate.held(&worker);
    assert_eq!(scratch.target_holds(), ["made"], "the first operation ran");

    cancel(&scratch, &only_run(&scratch));
    drop(held);
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    assert_eq!(scratch.target_holds(), ["made"], "no handler ran: {stderr}");
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert_eq!(record, stdout, "the record's lines are stdout's");
    let events = events_of(&record);
    // The final event says where the run stood, and what stopped it: the
    // first handler was next, and did not start.
    let aborted = json!({ "RunEnded": { "Aborted": {
        "resource_epoch": 0,
        "at": { "Operation": { "index": [1, 0] } },
        "by": "Cancel",
    } } });
    assert_eq!(events.last(), Some(&aborted), "{record}");
    // A held run writes no line, so the stream says that the run was told
    // once the hold lets go, before the ending.
    let told = &events[place_of(&events, TOLD_TO_STOP)];
    assert_eq!(
        told,
        &json!({ TOLD_TO_STOP: { "by": "Cancel" } }),
        "{record}"
    );
    assert_eq!(indices(&events, "OperationApplyStart"), [json!([0, 0])]);
    assert_eq!(indices(&events, AFTER_AN_OPERATION), [json!([0, 0])]);
    assert!(
        stderr.contains(
            "aborted at resource epoch 1 of 1, before its operation 1.0: it was canceled"
        ),
        "{stderr}"
    );
    // The run's road went with the run.
    let roads = fs::read_dir(records_dir(scratch.dir.path()))
        .expect("read the records' directory")
        .filter_map(Result::ok)
        .filter(|entry| entry.path().extension().is_some_and(|e| e == "answers"))
        .count();
    assert_eq!(roads, 0);
}

/// The cancel comes while an operation is out: here the first handler,
/// whose command waits at a FIFO the test holds. The run lets it run to
/// its end, so its events are whole and what it does is done, and starts
/// no operation after it.
#[test]
fn a_run_canceled_while_an_operation_is_out_lets_it_run_to_its_end_and_starts_none_after_it() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let waits = format!(
        "cat {} > /dev/null",
        scratch.dir.path().join("gate").display()
    );
    let plan = three_operations_plan(&scratch.target(), &waits);

    let worker = start_worker(scratch.dir.path(), &plan, &["--yes"], &[]);
    // The open returns once the handler's command has opened the other
    // end: the operation is out.
    let out = gate.held(&worker);
    assert_eq!(scratch.target_holds(), ["made"]);

    cancel(&scratch, &only_run(&scratch));
    drop(out);
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    assert_eq!(
        scratch.target_holds(),
        ["made", "one"],
        "the operation that was out ran to its end, and none after it: {stderr}"
    );
    let events = events_of(&stdout);
    let aborted = json!({ "RunEnded": { "Aborted": {
        "resource_epoch": 0,
        "at": { "Operation": { "index": [1, 1] } },
        "by": "Cancel",
    } } });
    assert_eq!(events.last(), Some(&aborted), "{stdout}");
    // Every operation that started has its end, and ended well.
    let started = indices(&events, "OperationApplyStart");
    assert_eq!(started, [json!([0, 0]), json!([1, 0])], "{stdout}");
    assert_eq!(indices(&events, AFTER_AN_OPERATION), started, "{stdout}");
    let failed = events
        .iter()
        .filter_map(|event| event.get(AFTER_AN_OPERATION))
        .any(|ended| !ended["error"].is_null());
    assert!(!failed, "{stdout}");
}

/// The event that says a run was told to stop.
const TOLD_TO_STOP: &str = "RunToldToStop";

/// Wait until the run of `worker` has written its first event named
/// `event` on its stdout, with no wait on a clock, and return that event.
/// Panics where the worker's stdout ends before it.
fn written_by(worker: &Worker, event: &'static str) -> Value {
    let stream = BufReader::new(worker.stdout());
    within_budget("a run to write an event", move || {
        let mut stream = stream;
        loop {
            let mut line = String::new();
            let read = stream.read_line(&mut line).expect("read the run's stdout");
            assert_ne!(read, 0, "the run's stdout ended before it wrote {event}");
            if let Some(written) = events_of(&line)[0].get(event) {
                return written.clone();
            }
        }
    })
}

/// Where the first event named `name` stands among `events`.
fn place_of(events: &[Value], name: &str) -> usize {
    events
        .iter()
        .position(|event| event.get(name).is_some())
        .unwrap_or_else(|| panic!("no {name} among {events:?}"))
}

/// The stream says that the run was told to stop as the cancel is read,
/// and not once the run next looks: the test reads the event while the
/// handler's command still waits at the FIFO the test holds.
#[test]
fn a_run_canceled_while_an_operation_is_out_writes_that_it_was_told_to_stop_before_that_operation_s_end_and_ends_as_aborted()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let waits = format!(
        "cat {} > /dev/null",
        scratch.dir.path().join("gate").display()
    );
    let plan = three_operations_plan(&scratch.target(), &waits);

    let worker = start_worker(scratch.dir.path(), &plan, &["--yes"], &[]);
    let out = gate.held(&worker);

    cancel(&scratch, &only_run(&scratch));
    let told = written_by(&worker, TOLD_TO_STOP);
    assert_eq!(told, json!({ "by": "Cancel" }));
    assert_eq!(
        scratch.target_holds(),
        ["made"],
        "the operation is still out"
    );

    drop(out);
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert_eq!(record, stdout, "the record's lines are stdout's");
    let events = events_of(&record);
    assert_eq!(indices(&events, AFTER_AN_OPERATION).len(), 2, "{record}");
    let ends: Vec<usize> = events
        .iter()
        .enumerate()
        .filter(|(_, event)| event.get(AFTER_AN_OPERATION).is_some())
        .map(|(place, _)| place)
        .collect();
    let told_at = place_of(&events, TOLD_TO_STOP);
    assert!(
        ends[0] < told_at && told_at < ends[1],
        "told while the second operation was out: {record}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|e| e.get(TOLD_TO_STOP).is_some())
            .count(),
        1,
        "written once: {record}"
    );
    let aborted = json!({ "RunEnded": { "Aborted": {
        "resource_epoch": 0,
        "at": { "Operation": { "index": [1, 1] } },
        "by": "Cancel",
    } } });
    assert_eq!(events.last(), Some(&aborted), "{record}");
}

/// A plan of one epoch with two operations: the file `made` under
/// `target`, whose change fires one handler, the run's last operation,
/// which runs `last`.
fn last_operation_plan(target: &Path, last: &str) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "made"
    params:
      state: "present"
      path: "{target}/made"
    on_change:
      - module: "@operation/command"
        params:
          command: "{last} && touch {target}/one"
"#
    )
}

/// The cancel came too late: the run had nothing more to start, so it
/// ends as it would have. Its record says that it was told all the same,
/// which is how whoever sent the cancel reads that it changed nothing.
#[test]
fn a_run_canceled_while_its_last_operation_is_out_ends_as_succeeded_and_its_record_holds_that_it_was_told_to_stop()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let waits = format!(
        "cat {} > /dev/null",
        scratch.dir.path().join("gate").display()
    );
    let plan = last_operation_plan(&scratch.target(), &waits);

    let worker = start_worker(scratch.dir.path(), &plan, &["--yes"], &[]);
    let out = gate.held(&worker);

    cancel(&scratch, &only_run(&scratch));
    assert_eq!(written_by(&worker, TOLD_TO_STOP), json!({ "by": "Cancel" }));
    drop(out);
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert_eq!(scratch.target_holds(), ["made", "one"], "{stderr}");
    let (_, record) = records(scratch.dir.path()).remove(0);
    let events = events_of(&record);
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(events.last(), Some(&succeeded), "{record}");
    let told_at = place_of(&events, TOLD_TO_STOP);
    assert_eq!(events[told_at], json!({ TOLD_TO_STOP: { "by": "Cancel" } }));
    // The fold says so of a run that has ended too.
    let view = record
        .lines()
        .map(|line| serde_json::from_str::<Sequenced>(line).expect("a line of the record"))
        .try_fold(AppView::default(), |view, line| view.update(line.event))
        .expect("the record folds");
    assert_eq!(view.told_to_stop, Some(lusid_apply_stdio::ToldBy::Cancel));
}

/// The run is held by an operation that is out, whose command waits at a
/// FIFO the test holds. The stream says that the signal was taken, which
/// is what the test waits on: no clock says when a signal has been taken,
/// and the worker's log is no seam.
#[test]
fn sigterm_to_the_process_of_a_run_held_at_an_operation_writes_that_it_was_told_to_stop_and_ends_it_as_aborted_with_a_final_event_in_its_record()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let waits = format!(
        "cat {} > /dev/null",
        scratch.dir.path().join("gate").display()
    );
    let plan = three_operations_plan(&scratch.target(), &waits);

    let mut worker = start_worker(scratch.dir.path(), &plan, &["--yes"], &[]);
    let out = gate.held(&worker);

    let pid = Pid::from_raw(worker.id().try_into().expect("a process id"));
    kill(pid, Signal::SIGTERM).expect("signal the worker");
    assert_eq!(written_by(&worker, TOLD_TO_STOP), json!({ "by": "Signal" }));
    // The signal ended nothing by itself: the operation is still out.
    assert_eq!(worker.try_wait().expect("look at the worker"), None);
    assert_eq!(scratch.target_holds(), ["made"]);

    drop(out);
    let (code, stdout, _) = wait_for(worker);

    assert_eq!(code, Some(130), "{stdout}");
    assert_eq!(
        scratch.target_holds(),
        ["made", "one"],
        "the operation that was out ran to its end, and none after it"
    );
    let (_, record) = records(scratch.dir.path()).remove(0);
    let events = events_of(&record);
    let aborted = json!({ "RunEnded": { "Aborted": {
        "resource_epoch": 0,
        "at": { "Operation": { "index": [1, 1] } },
        "by": "Signal",
    } } });
    assert_eq!(events.last(), Some(&aborted), "{record}");
    let told_at = place_of(&events, TOLD_TO_STOP);
    assert_eq!(events[told_at], json!({ TOLD_TO_STOP: { "by": "Signal" } }));
}

/// A cancel of a run that has ended, and of one that was killed, is
/// refused by the run's name, and changes nothing: the record is as it
/// was, nothing is left beside it, and the target is as the run left it.
/// A run with no record is refused as a read of it is.
#[test]
fn a_cancel_of_a_run_that_has_ended_is_refused_by_the_run_s_name_and_changes_nothing() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    assert_eq!(scratch.run(&plan, &["--yes"]).code, Some(0));
    let ended = only_run(&scratch);
    let before = (
        holds(&records_dir(scratch.dir.path())),
        records(scratch.dir.path()),
    );

    let (code, stdout, stderr) = read_with(scratch.dir.path(), &["--cancel-run", &ended]);
    assert_eq!(code, Some(7), "{stderr}");
    assert_eq!(stdout, "");
    assert!(
        stderr.contains(&format!("the run {ended} is over, so it takes no cancel")),
        "{stderr}"
    );
    let after = (
        holds(&records_dir(scratch.dir.path())),
        records(scratch.dir.path()),
    );
    assert_eq!(after, before);
    assert_eq!(scratch.target_holds(), ["made"]);

    // A run that was killed is over too, though its record holds no
    // final event.
    let mut worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
    );
    let held = gate.held(&worker);
    worker.kill().expect("kill the worker");
    worker.wait().expect("wait on the worker");
    drop(held);
    let (killed, _) = records(scratch.dir.path())
        .pop()
        .expect("the newest record");
    let (code, _, stderr) = read_with(scratch.dir.path(), &["--cancel-run", &killed]);
    assert_eq!(code, Some(7), "{stderr}");
    assert!(stderr.contains(&killed), "{stderr}");

    let (code, _, stderr) = read_with(
        scratch.dir.path(),
        &["--cancel-run", "20200101-000000-000-apply"],
    );
    assert_eq!(code, Some(5), "{stderr}");
    assert!(stderr.contains("20200101-000000-000-apply"), "{stderr}");
}

/// Read the stream `worker` writes on its stdout as far as its first ask:
/// the rest of the stream, what was read, and the ask's token.
fn read_to_its_ask(worker: &Worker) -> (BufReader<Reading>, String, Value) {
    let stream = BufReader::new(worker.stdout());
    within_budget("the run to ask", move || {
        let mut stream = stream;
        let mut read = String::new();
        loop {
            let mut line = String::new();
            let got = stream.read_line(&mut line).expect("read the stream");
            assert_ne!(got, 0, "the run ended before it asked");
            read.push_str(&line);
            if let Some(ask) = events_of(&line)[0].get(AT_THE_ASK) {
                return (stream, read, ask["token"].clone());
            }
        }
    })
}

/// A cancel is the way out of an ask that waits: the starter holds its
/// stdin open, and says nothing. The run takes the cancel at
/// the ask, and ends as aborted there, with nothing of the epoch applied.
/// A signal to the worker ends the wait the same way. Each is said on the
/// stream ahead of the final event.
#[test]
fn a_cancel_and_a_signal_each_end_a_run_that_stands_at_an_ask_its_front_end_never_answers() {
    for by in ["Cancel", "Signal"] {
        let scratch = Scratch::new();
        let plan = one_directory_plan(&scratch.target());

        let mut worker = start_worker(scratch.dir.path(), &plan, &["--answers"], &[]);
        let (mut stream, mut read, _token) = read_to_its_ask(&worker);

        if by == "Cancel" {
            cancel(&scratch, &only_run(&scratch));
        } else {
            let pid = Pid::from_raw(worker.id().try_into().expect("a process id"));
            kill(pid, Signal::SIGTERM).expect("signal the worker");
        }
        let rest = within_budget("the run to end", move || {
            let mut rest = String::new();
            stream.read_to_string(&mut rest).expect("read the stream");
            rest
        });
        read.push_str(&rest);
        // The starter's stdin was open all along.
        let status = worker.wait().expect("wait on the worker");

        assert_eq!(status.code(), Some(130), "{by}: {read}");
        let aborted =
            json!({ "RunEnded": { "Aborted": { "resource_epoch": 0, "at": "Ask", "by": by } } });
        let mut events = events_of(&read);
        assert_eq!(events.pop(), Some(aborted), "{read}");
        // The run ends at once, and its stream says all the same that it
        // was told, between the ask and the final event.
        let told = json!({ TOLD_TO_STOP: { "by": by } });
        assert_eq!(events.pop(), Some(told), "{read}");
        assert!(
            events
                .pop()
                .is_some_and(|ask| ask.get(AT_THE_ASK).is_some()),
            "{read}"
        );
        assert!(scratch.target_holds().is_empty(), "nothing was made");
    }
}

/// The line a front end of an older version wrote to keep its ask, its
/// beat, keeps nothing: the worker reads it as no answer, so a no, and the
/// run ends as aborted with nothing made.
#[test]
fn the_beat_of_an_older_front_end_on_the_worker_s_stdin_is_a_no_and_the_run_ends_as_aborted() {
    let scratch = Scratch::new();
    let plan = one_directory_plan(&scratch.target());
    let mut starter = start_worker(scratch.dir.path(), &plan, &["--answers"], &[]);
    let (stream, _, token) = read_to_its_ask(&starter);

    let beat = format!("{}\n", json!({ "token": token, "action": "here" }));
    answer(&mut starter, &beat);

    let rest = the_rest(stream);
    let (code, _, stderr) = wait_for(starter);
    assert_eq!(code, Some(130), "{rest}\n{stderr}");
    assert!(scratch.target_holds().is_empty(), "nothing was made");
}

/// A preview takes a cancel too: it has a road, though it asks nothing.
/// Canceled before its first probe, it ends as aborted and sends no
/// change set.
#[test]
fn a_preview_canceled_before_its_probes_ends_as_aborted_and_sends_no_change_set() {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = one_directory_plan(&scratch.target());

    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--preview"],
        &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
    );
    let held = gate.held(&worker);
    cancel(&scratch, &only_run(&scratch));
    drop(held);
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    let events = events_of(&stdout);
    let aborted = json!({ "RunEnded": { "Aborted": {
        "resource_epoch": 0,
        "at": "Probes",
        "by": "Cancel",
    } } });
    assert_eq!(events.last(), Some(&aborted), "{stdout}");
    assert!(
        !events.iter().any(|event| event.get("ChangeSet").is_some()
            || event.get("ResourceStatesNodeStart").is_some()),
        "{stdout}"
    );
}

/// The items whose handlers the run of `record` leaves owed, each by its
/// path: what the fold every reader shares holds once it has taken each
/// line of the record, whether or not the last is a final event.
fn left_owed(record: &str) -> Vec<String> {
    let mut view = AppView::default();
    for line in record.lines() {
        let line: Sequenced = serde_json::from_str(line).expect("a record's line is an event");
        view = view.update(line.event).expect("the fold takes the event");
    }
    view.owed.iter().map(ToString::to_string).collect()
}

/// The paths each event named `name` among `events` names, in order.
fn items_named(events: &[Value], name: &str) -> Vec<Value> {
    events
        .iter()
        .filter_map(|event| event.get(name))
        .map(|event| event["items"].clone())
        .collect()
}

/// The run is held once its change is made, and canceled there: the
/// handlers the change fires never start. Its record says that they are
/// owed, by their item's path, in a line written ahead of the change's
/// first operation.
#[test]
fn a_run_stopped_between_a_change_and_the_handler_it_fires_leaves_the_handler_owed_by_its_item_s_path()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = three_operations_plan(&scratch.target(), "true");

    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(AFTER_AN_OPERATION)],
    );
    let held = gate.held(&worker);
    cancel(&scratch, &only_run(&scratch));
    drop(held);
    let (code, stdout, stderr) = wait_for(worker);

    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    assert_eq!(scratch.target_holds(), ["made"], "no handler ran: {stderr}");
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert_eq!(left_owed(&record), ["made"], "{record}");
    let events = events_of(&record);
    let said = |name: &str| {
        let at = events.iter().position(|event| event.get(name).is_some());
        at.unwrap_or_else(|| panic!("the record holds no {name}: {record}"))
    };
    assert!(
        said("HandlersOwed") < said("OperationApplyStart"),
        "{record}"
    );
    assert_eq!(
        items_named(&events, "HandlersSettled"),
        [] as [Value; 0],
        "{record}"
    );
}

/// A plan of one item whose change waits at the FIFO `gate`, and makes
/// nothing, and whose handler makes the file `reloaded` under `target`.
fn waiting_change_plan(gate: &Path, target: &Path) -> String {
    let (gate, target) = (gate.display(), target.display());
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "conf"
    params:
      status: "install"
      is_installed: "test -e {target}/never"
      install: "cat {gate} > /dev/null"
    on_change:
      - module: "@operation/command"
        params:
          command: "touch {target}/reloaded"
"#
    )
}

/// The worker is killed while its change is out, so it writes no line
/// more: its record holds no final event, and no word of how the change
/// ended. The handler is owed all the same, since it came to be owed
/// before the change began.
#[test]
fn the_record_of_a_worker_killed_while_its_change_was_out_holds_no_final_event_and_says_the_handler_is_owed()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = waiting_change_plan(&scratch.dir.path().join("gate"), &scratch.target());

    let mut worker = start_worker(scratch.dir.path(), &plan, &["--yes"], &[]);
    // The open returns once the change's command has opened the other
    // end: the change is out.
    let out = gate.held(&worker);
    worker.kill().expect("kill the worker");
    worker.wait().expect("wait on the worker");
    drop(out);

    let (_, record) = records(scratch.dir.path()).remove(0);
    let events = events_of(&record);
    assert!(
        !events.iter().any(|event| event.get("RunEnded").is_some()),
        "{record}"
    );
    assert_eq!(
        indices(&events, "OperationApplyStart"),
        [json!([0, 0])],
        "{record}"
    );
    assert_eq!(
        indices(&events, AFTER_AN_OPERATION),
        [] as [Value; 0],
        "{record}"
    );
    assert_eq!(left_owed(&record), ["conf"], "{record}");
    assert!(scratch.target_holds().is_empty(), "no handler ran");
}

/// A run that fired its handlers says the item is settled, after the last
/// of them, and leaves nothing owed. A run whose handler failed says no
/// such thing, and leaves it owed.
#[test]
fn a_run_that_fired_its_handler_leaves_nothing_owed_and_a_handler_whose_operation_failed_stays_owed()
 {
    let scratch = Scratch::new();
    let fired = scratch.run(
        &three_operations_plan(&scratch.target(), "true"),
        &["--yes"],
    );
    assert_eq!(fired.code, Some(0), "{fired}");
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{fired}");
    assert_eq!(
        items_named(&fired.events, "HandlersOwed"),
        [json!(["made"])],
        "{fired}"
    );
    assert_eq!(
        items_named(&fired.events, "HandlersSettled"),
        [json!(["made"])],
        "{fired}"
    );
    // The item is settled by its second handler's end, and not its first.
    let ends_before_it_is_settled = fired
        .events
        .iter()
        .take_while(|event| event.get("HandlersSettled").is_none())
        .filter(|event| event.get(AFTER_AN_OPERATION).is_some())
        .count();
    assert_eq!(ends_before_it_is_settled, 3, "{fired}");
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert_eq!(left_owed(&record), [] as [&str; 0], "{record}");

    let scratch = Scratch::new();
    let failed = scratch.run(
        &three_operations_plan(&scratch.target(), "false"),
        &["--yes"],
    );
    assert_eq!(failed.code, Some(1), "{failed}");
    assert_eq!(scratch.target_holds(), ["made"], "{failed}");
    let ending = &failed.events.last().expect("a final event")["RunEnded"]["Failed"]["error"];
    assert_eq!(ending["kind"], "Operation", "{failed}");
    assert_eq!(ending["atoms"], json!([made_key(&scratch)]), "{failed}");
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert_eq!(left_owed(&record), ["made"], "{record}");
}

/// The key of the file `made` under the target of `scratch`.
fn made_key(scratch: &Scratch) -> String {
    format!("file:{}/made", scratch.target().display())
}

/// [`three_operations_plan`]'s item, with a restart of a unit as its one
/// handler.
fn restart_alone_plan(target: &Path) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "made"
    params:
      state: "present"
      path: "{target}/made"
    on_change:
      - module: "@operation/systemd"
        params:
          action: "restart"
          name: "nginx.service"
"#
    )
}

/// A worker told its machine is not booted says what it leaves owed as
/// any run does: stopped between a change and a handler that runs a
/// command, it leaves that handler owed. A handler that is a unit's
/// restart alone is never owed there: the run starts no operation of it,
/// and says so.
#[test]
fn an_offline_run_stopped_before_a_handler_that_runs_a_command_leaves_it_owed_and_a_handler_of_a_unit_s_restart_alone_is_never_owed()
 {
    let scratch = Scratch::new();
    let gate = Gate::new(scratch.dir.path());
    let plan = three_operations_plan(&scratch.target(), "true");
    let worker = start_worker(
        scratch.dir.path(),
        &plan,
        &["--offline", "--yes"],
        &[gate.hold_at(AFTER_AN_OPERATION)],
    );
    let held = gate.held(&worker);
    cancel(&scratch, &only_run(&scratch));
    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    assert_eq!(scratch.target_holds(), ["made"], "no handler ran: {stderr}");
    let (_, record) = records(scratch.dir.path()).remove(0);
    assert_eq!(left_owed(&record), ["made"], "{record}");

    let scratch = Scratch::new();
    let restarts = restart_alone_plan(&scratch.target());
    let run = scratch.run(&restarts, &["--offline", "--yes"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(scratch.target_holds(), ["made"], "{run}");
    // The change fired the handler, and the run started none of it.
    assert_eq!(run.events_named("OperationsLeftOffline").len(), 1, "{run}");
    assert!(run.events_named("HandlersOwed").is_empty(), "{run}");
    assert!(run.events_named("HandlersSettled").is_empty(), "{run}");
}

/// A set has one writer at a time. An apply is its set's writer from
/// before its first probe to its end, and a second apply of the same set
/// meanwhile, as another user's would be, is refused by name before any
/// probe. Once the first has ended the set takes a writer again.
#[test]
fn a_set_has_one_writer_at_a_time_and_a_second_run_that_would_write_it_is_refused_by_name() {
    let first = Scratch::new();
    let sets = crate::harness::sets_dir(first.dir.path());
    let gate = Gate::new(first.dir.path());
    let plan = crate::set::probing_plan(&first.target());
    let worker = start_worker(
        first.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at(crate::set::A_PROBE_STARTS)],
    );
    let held = gate.held(&worker);

    // In a scratch directory of its own, so that the records' rule of one
    // apply at a time for a user does not refuse it first. Its plan is
    // the first's, as the set's other user would run the one
    // description: a plan that named nothing the first made would be
    // refused for that.
    let second = Scratch::new();
    let second_plan = &plan;
    let args = &["--yes"];
    let refused = crate::harness::run_keeping_sets_in(
        second.dir.path(),
        &sets,
        "plan.lusid",
        second_plan,
        args,
    );

    let set = crate::set::set_file(&sets);
    let named = [
        set.to_str().expect("a scratch path is UTF-8"),
        "is locked, as by another run that writes a set there",
        "a machine's sets have one writer at a time",
    ];
    crate::set::assert_refused_before_any_probe(&refused, &second, &named);
    // A preview writes nothing, and runs beside the writer.
    let previewed = crate::harness::run_keeping_sets_in(
        second.dir.path(),
        &sets,
        "plan.lusid",
        second_plan,
        &["--preview"],
    );
    assert_eq!(previewed.code, Some(0), "{previewed}");

    drop(held);
    let (code, _, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(
        crate::set::names_in(&sets),
        [format!("{}.json", crate::harness::SET)]
    );

    let run = crate::harness::run_keeping_sets_in(
        second.dir.path(),
        &sets,
        "plan.lusid",
        second_plan,
        args,
    );
    assert_eq!(run.code, Some(0), "{run}");
}

/// An apply of `plan` under `--yes` and whatever `args` add, canceled
/// once its first operation has ended: for [`three_operations_plan`],
/// between its change and the handlers the change fires. The file is
/// made, and the item `made` is left owed. Returns the run's name.
fn stopped_after_its_first_operation(scratch: &Scratch, plan: &str, args: &[&str]) -> String {
    let gate = Gate::new(scratch.dir.path());
    let args = [&["--yes"], args].concat();
    let worker = start_worker(
        scratch.dir.path(),
        plan,
        &args,
        &[gate.hold_at(AFTER_AN_OPERATION)],
    );
    let held = gate.held(&worker);
    let (run, _) = records(scratch.dir.path()).pop().expect("the run's record");
    cancel(scratch, &run);
    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(130), "{stdout}\n{stderr}");
    assert_eq!(scratch.target_holds(), ["made"], "no handler ran: {stderr}");
    run
}

/// [`stopped_after_its_first_operation`], of [`three_operations_plan`]
/// whole.
fn stopped_between_a_change_and_its_handlers(scratch: &Scratch) -> String {
    let plan = three_operations_plan(&scratch.target(), "true");
    stopped_after_its_first_operation(scratch, &plan, &[])
}

/// The record of the newest run in `scratch`.
fn newest_record(scratch: &Scratch) -> String {
    let (_, record) = records(scratch.dir.path()).pop().expect("a record");
    record
}

/// How many operations `run` started.
fn operations_started(run: &Run) -> usize {
    run.events_named("OperationApplyStart").len()
}

/// The final event of a run that succeeded, which says whether it had
/// changes.
fn succeeded(had_changes: bool) -> Value {
    json!({ "RunEnded": { "Succeeded": { "had_changes": had_changes } } })
}

/// An apply fires what the apply before it left owed, once, and says the
/// item is settled, though it finds nothing to change. The fault this
/// holds off: a handler that a stopped run never fired is never fired.
#[test]
fn an_apply_under_yes_fires_the_handler_a_stopped_apply_left_owed_once_and_leaves_nothing_owed() {
    let scratch = Scratch::new();
    stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");

    let second = scratch.run(&plan, &["--yes"]);

    assert_eq!(second.code, Some(0), "{second}");
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{second}");
    // The two handlers, each once, and no operation of a change.
    assert_eq!(operations_started(&second), 2, "{second}");
    assert_eq!(second.events.last(), Some(&succeeded(true)), "{second}");
    let record = newest_record(&scratch);
    assert_eq!(left_owed(&record), [] as [&str; 0], "{record}");
}

/// What the one event that says what `run` carried in holds.
fn carried_in(run: &Run) -> Value {
    let said = run.events_named("HandlersCarriedIn");
    assert_eq!(said.len(), 1, "{run}");
    said[0].clone()
}

/// What an apply carried in of its own plan file: the item `made`, as the
/// run `left_by` left it.
fn made_left_by(left_by: &str) -> Value {
    json!([{ "item": "made", "run": left_by }])
}

/// Once the handler is fired and settled, nothing is owed: the apply
/// after carries nothing in, starts no operation and has no change.
#[test]
fn a_third_apply_after_the_one_that_fired_what_was_owed_carries_nothing_in_and_runs_nothing() {
    let scratch = Scratch::new();
    stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");
    scratch.apply(&plan);

    let third = scratch.run(&plan, &["--yes"]);

    assert_eq!(third.code, Some(0), "{third}");
    assert_eq!(operations_started(&third), 0, "{third}");
    assert_eq!(third.events.last(), Some(&succeeded(false)), "{third}");
    assert_eq!(
        carried_in(&third),
        json!({ "items": [], "of_other_plans": [], "not_read": null }),
        "{third}"
    );
}

/// What a run carried in counts as owed in its own record from that line
/// on. So an apply that carried the handler in and was killed before it
/// read its plan leaves it owed still, as left by the first run, and the
/// apply after it fires it.
#[test]
fn an_apply_that_carried_the_handler_in_and_was_stopped_before_it_leaves_it_owed_and_the_apply_after_fires_it()
 {
    let scratch = Scratch::new();
    let first = stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");

    let gate = Gate::new(scratch.dir.path());
    let mut second = start_worker(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[gate.hold_at("HandlersCarriedIn")],
    );
    let held = gate.held(&second);
    second.kill().expect("kill the worker");
    second.wait().expect("wait on the worker");
    drop(held);
    let record = newest_record(&scratch);
    assert!(
        !events_of(&record)
            .iter()
            .any(|event| event.get("RunEnded").is_some() || event.get("ResourcesNode").is_some()),
        "killed before its plan was read: {record}"
    );
    assert_eq!(left_owed(&record), ["made"], "{record}");
    assert_eq!(scratch.target_holds(), ["made"]);

    let third = scratch.run(&plan, &["--yes"]);

    assert_eq!(third.code, Some(0), "{third}");
    assert_eq!(carried_in(&third)["items"], made_left_by(&first), "{third}");
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{third}");
    assert_eq!(left_owed(&newest_record(&scratch)), [] as [&str; 0]);
}

/// [`three_operations_plan`]'s item with no `on_change`.
fn made_with_no_handler_plan(target: &Path) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "made"
    params:
      state: "present"
      path: "{target}/made"
"#
    )
}

/// [`made_with_no_handler_plan`] with its item under another id: the
/// item `made` is gone, and the plan still names the file lusid made, so
/// the run is not refused as one that names nothing lusid made.
fn made_under_another_item_plan(target: &Path) -> String {
    made_with_no_handler_plan(target).replace("id: \"made\"", "id: \"moved\"")
}

/// The plan gives the item no handlers to fire now: its `on_change` was
/// taken out, or the item was. What was owed is dropped, and the stream
/// says so with why. Nothing runs, and nothing is owed after.
#[test]
fn what_is_owed_for_an_item_the_plan_has_dropped_or_given_no_on_change_is_dropped_and_said() {
    let cases = [
        (
            made_with_no_handler_plan as fn(&Path) -> String,
            "NoOnChange",
        ),
        (
            made_under_another_item_plan as fn(&Path) -> String,
            "ItemGone",
        ),
    ];
    for (plan, why) in cases {
        let scratch = Scratch::new();
        stopped_between_a_change_and_its_handlers(&scratch);
        let before = scratch.target_holds().len();

        let second = scratch.run(&plan(&scratch.target()), &["--yes"]);

        assert_eq!(second.code, Some(0), "{second}");
        assert_eq!(
            items_named(&second.events, "HandlersDropped"),
            [json!([{ "item": "made", "why": why }])],
            "{second}"
        );
        let holds = scratch.target_holds();
        assert!(
            !holds.contains(&"one".to_owned()) && holds.len() == before,
            "no handler ran: {holds:?}"
        );
        assert_eq!(left_owed(&newest_record(&scratch)), [] as [&str; 0]);
    }
}

/// A plan that names nothing lusid made is refused, and the refused
/// apply drops nothing that is owed: the item `made` is gone from the
/// plan it was refused for, and its handlers stay owed. The next apply
/// of the plan as it was carries them in and fires them.
#[test]
fn an_apply_refused_for_naming_nothing_lusid_made_leaves_what_is_owed_owed() {
    let scratch = Scratch::new();
    let first = stopped_between_a_change_and_its_handlers(&scratch);

    let refused = scratch.run(&one_directory_plan(&scratch.target()), &["--yes"]);

    assert_eq!(refused.code, Some(1), "{refused}");
    assert!(
        refused.events_named("HandlersDropped").is_empty(),
        "{refused}"
    );
    assert_eq!(left_owed(&newest_record(&scratch)), ["made"], "{refused}");

    let plan = three_operations_plan(&scratch.target(), "true");
    let mended = scratch.run(&plan, &["--yes"]);

    assert_eq!(mended.code, Some(0), "{mended}");
    assert_eq!(
        carried_in(&mended)["items"],
        made_left_by(&first),
        "{mended}"
    );
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{mended}");
}

/// What is owed is matched to a plan by the plan file's name. A run of
/// another plan file carries it on as it is, in the list of what other
/// plan files are owed, and fires nothing of it. The next run of the
/// first plan file carries it in from that run's record, and fires it.
#[test]
fn a_run_of_another_plan_file_carries_what_is_owed_on_and_the_next_run_of_the_first_fires_it() {
    let scratch = Scratch::new();
    let first = stopped_between_a_change_and_its_handlers(&scratch);
    let dir = scratch.dir.path();
    let sets = crate::harness::sets_dir(dir);

    let other = made_with_no_handler_plan(&scratch.target());
    let other = crate::harness::run_keeping_sets_in(dir, &sets, "other.lusid", &other, &["--yes"]);

    assert_eq!(other.code, Some(0), "{other}");
    assert_eq!(
        carried_in(&other),
        json!({
            "items": [],
            "of_other_plans": [{ "plan": "plan.lusid", "item": "made", "run": first }],
            "not_read": null,
        }),
        "{other}"
    );
    assert!(other.events_named("HandlersDropped").is_empty(), "{other}");
    assert_eq!(operations_started(&other), 0, "{other}");
    assert_eq!(scratch.target_holds(), ["made"], "{other}");

    let plan = three_operations_plan(&scratch.target(), "true");
    let again = scratch.run(&plan, &["--yes"]);

    assert_eq!(again.code, Some(0), "{again}");
    assert_eq!(carried_in(&again)["items"], made_left_by(&first), "{again}");
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{again}");
}

/// [`three_operations_plan`] with a second item beside it, the file
/// `other`, which requires nothing.
fn with_another_item_plan(target: &Path) -> String {
    format!(
        r#"{}  - module: "@resource/file"
    id: "other"
    params:
      state: "present"
      path: "{}/other"
"#,
        three_operations_plan(target, "true"),
        target.display()
    )
}

/// A run whose selection leaves every atom of the item out carries its
/// handler on: it fires nothing of it and leaves it owed. A run that
/// covers the item fires it.
#[test]
fn a_selection_that_leaves_the_item_out_carries_what_is_owed_on_and_a_run_that_covers_it_fires_it()
{
    let scratch = Scratch::new();
    let plan = with_another_item_plan(&scratch.target());
    let first = stopped_after_its_first_operation(&scratch, &plan, &["--select", "made"]);

    let part = scratch.run(&plan, &["--yes", "--select", "other"]);

    assert_eq!(part.code, Some(0), "{part}");
    assert_eq!(carried_in(&part)["items"], made_left_by(&first), "{part}");
    assert!(part.events_named("HandlersDropped").is_empty(), "{part}");
    assert_eq!(scratch.target_holds(), ["made", "other"], "{part}");
    assert_eq!(left_owed(&newest_record(&scratch)), ["made"]);

    let whole = scratch.run(&plan, &["--yes"]);

    assert_eq!(whole.code, Some(0), "{whole}");
    assert_eq!(
        scratch.target_holds(),
        ["made", "one", "other", "two"],
        "{whole}"
    );
    assert_eq!(left_owed(&newest_record(&scratch)), [] as [&str; 0]);
}

/// A handler that is fired because it is owed, and fails again, stays
/// owed: the run ends as failed, names the atoms the handler ran for, and
/// never says the item is settled.
#[test]
fn a_handler_that_is_owed_and_fails_again_stays_owed() {
    let scratch = Scratch::new();
    stopped_between_a_change_and_its_handlers(&scratch);

    let failing = three_operations_plan(&scratch.target(), "false");
    let second = scratch.run(&failing, &["--yes"]);

    assert_eq!(second.code, Some(1), "{second}");
    assert_eq!(scratch.target_holds(), ["made"], "{second}");
    let ending = &second.events.last().expect("a final event")["RunEnded"]["Failed"]["error"];
    assert_eq!(ending["kind"], "Operation", "{second}");
    assert_eq!(ending["atoms"], json!([made_key(&scratch)]), "{second}");
    assert!(
        second.events_named("HandlersSettled").is_empty(),
        "{second}"
    );
    assert_eq!(left_owed(&newest_record(&scratch)), ["made"]);
}

/// A record of another stream version cannot be read for what its run
/// left owed. The apply names it in its stream as not read, with why,
/// carries nothing in and goes on: the handler is forgotten, and that
/// line is the one word of it.
#[test]
fn a_record_of_another_stream_version_is_named_in_the_stream_as_not_read_and_nothing_is_carried_in()
{
    let scratch = Scratch::new();
    let first = stopped_between_a_change_and_its_handlers(&scratch);
    let version = lusid_apply_stdio::STREAM_VERSION;
    let record = only_record_file(&scratch);
    let written = fs::read_to_string(&record).expect("read the record");
    let this = format!(r#""StreamVersion":{{"version":{version}}}"#);
    assert!(written.contains(&this), "{written}");
    let before = format!(r#""StreamVersion":{{"version":{}}}"#, version - 1);
    fs::write(&record, written.replacen(&this, &before, 1)).expect("write the record");

    let plan = three_operations_plan(&scratch.target(), "true");
    let second = scratch.run(&plan, &["--yes"]);

    assert_eq!(second.code, Some(0), "{second}");
    assert_eq!(
        carried_in(&second),
        json!({
            "items": [],
            "of_other_plans": [],
            "not_read": {
                "run": first,
                "why": format!(
                    "it is of stream version {}, and this worker reads version {version}",
                    version - 1
                ),
            },
        }),
        "{second}"
    );
    assert_eq!(operations_started(&second), 0, "{second}");
    assert_eq!(scratch.target_holds(), ["made"], "{second}");
    assert_eq!(second.events.last(), Some(&succeeded(false)), "{second}");
}

/// An apply told its machine is not booted reads no record: it writes no
/// line of what it carried in and fires nothing owed. The apply after it
/// reads past its record, and carries in what the apply before the
/// offline one left.
#[test]
fn an_apply_told_offline_fires_no_owed_handler_and_the_apply_after_it_carries_in_what_the_one_before_left()
 {
    let scratch = Scratch::new();
    let first = stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");

    let offline = scratch.run(&plan, &["--offline", "--yes"]);

    assert_eq!(offline.code, Some(0), "{offline}");
    assert!(
        offline.events_named("HandlersCarriedIn").is_empty(),
        "{offline}"
    );
    assert_eq!(operations_started(&offline), 0, "{offline}");
    assert_eq!(scratch.target_holds(), ["made"], "{offline}");

    let after = scratch.run(&plan, &["--yes"]);

    assert_eq!(after.code, Some(0), "{after}");
    assert_eq!(carried_in(&after)["items"], made_left_by(&first), "{after}");
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{after}");
}

/// An apply with no `--yes` asks before it fires an owed handler, though
/// no atom changes: the ask shows the handler as owed, with the run that
/// left it. A no ends the run as aborted with nothing fired, and leaves
/// the handler owed. A yes fires it.
#[test]
fn an_apply_with_no_yes_asks_before_it_fires_an_owed_handler_and_a_no_leaves_it_owed() {
    let scratch = Scratch::new();
    let first = stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");

    let refused = scratch.run_answering(&plan, &["--answers"], &[Say::No]);

    assert_eq!(refused.code, Some(130), "{refused}");
    let asks = refused.events_named(AT_THE_ASK);
    assert_eq!(asks.len(), 1, "{refused}");
    let summary = &asks[0]["summary"];
    assert_eq!(summary["atoms_changed"], 0, "{refused}");
    assert_eq!(summary["handlers"][0]["item"], "made", "{refused}");
    assert_eq!(summary["handlers"][0]["owed"], first.as_str(), "{refused}");
    assert_eq!(
        summary["handlers"][0]["atoms"],
        json!([made_key(&scratch)]),
        "{refused}"
    );
    assert_eq!(operations_started(&refused), 0, "{refused}");
    assert_eq!(scratch.target_holds(), ["made"], "{refused}");
    assert_eq!(left_owed(&newest_record(&scratch)), ["made"]);

    let approved = scratch.run_answering(&plan, &["--answers"], &[Say::Yes]);

    assert_eq!(approved.code, Some(0), "{approved}");
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{approved}");
    assert_eq!(approved.events.last(), Some(&succeeded(true)), "{approved}");
}

/// The change set `preview` sent, written to a file in `scratch`. Returns
/// the file's path.
fn change_set_file(scratch: &Scratch, preview: &Run) -> String {
    let path = scratch.dir.path().join("change-set.json");
    let found = preview.events_named("ChangeSet")[0].to_string();
    fs::write(&path, found).expect("write the change set");
    path.to_str().expect("a scratch path is UTF-8").to_owned()
}

/// The handlers the change set of `preview` holds.
fn handlers_held(preview: &Run) -> Value {
    preview.events_named("ChangeSet")[0]["handlers"].clone()
}

/// A preview reads what the newest apply left owed, as an apply does. Its
/// change set names the handler as owed, with the run that left it and
/// the atoms it would run for, though no atom would change. The preview
/// carries nothing: it writes no line of it, and its record leaves
/// nothing owed for a later run to read. A parse reads no record.
#[test]
fn a_preview_after_a_run_stopped_between_a_change_and_its_handler_names_the_handler_as_owed_in_its_change_set_and_carries_nothing()
 {
    let scratch = Scratch::new();
    let first = stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");

    let preview = scratch.preview(&plan);

    let change_set = &preview.events_named("ChangeSet")[0];
    assert_eq!(
        change_set["answers"][0]["answer"],
        json!({ "NoChange": {} }),
        "{preview}"
    );
    let held = handlers_held(&preview);
    assert_eq!(held.as_array().map(Vec::len), Some(1), "{preview}");
    assert_eq!(held[0]["item"], "made", "{preview}");
    assert_eq!(held[0]["owed"], first.as_str(), "{preview}");
    assert_eq!(held[0]["atoms"], json!([made_key(&scratch)]), "{preview}");
    assert_eq!(
        held[0]["operations"].as_array().map(Vec::len),
        Some(2),
        "{preview}"
    );
    assert_eq!(preview.events.last(), Some(&succeeded(false)), "{preview}");
    assert_eq!(scratch.target_holds(), ["made"], "{preview}");
    let parse = scratch.run(&plan, &["--parse-only"]);
    assert_eq!(parse.code, Some(0), "{parse}");
    for carries_nothing in [&preview, &parse] {
        let said = carries_nothing.events_named("HandlersCarriedIn");
        assert!(said.is_empty(), "{carries_nothing}");
    }
    // The newest record is the parse's, and the one before it the
    // preview's.
    let mut kept = records(scratch.dir.path());
    kept.pop();
    let (_, record) = kept.pop().expect("the preview's record");
    assert_eq!(left_owed(&record), [] as [&str; 0], "{record}");
}

/// An apply held to a change set that holds a handler as owed fires it,
/// with no atom changed and nothing asked: it carried the handler in from
/// the stopped run's record, past the preview's. The handler runs once,
/// the item is settled, and nothing is owed after.
#[test]
fn an_apply_of_a_change_set_that_holds_a_handler_as_owed_runs_the_handler_once_and_leaves_nothing_owed()
 {
    let scratch = Scratch::new();
    let first = stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");
    let path = change_set_file(&scratch, &scratch.preview(&plan));

    let held = scratch.run(&plan, &["--change-set", &path]);

    assert_eq!(held.code, Some(0), "{held}");
    assert_eq!(carried_in(&held)["items"], made_left_by(&first), "{held}");
    // The two handlers, each once, and no operation of a change.
    assert_eq!(operations_started(&held), 2, "{held}");
    assert!(held.events_named(AT_THE_ASK).is_empty(), "{held}");
    assert_eq!(
        items_named(&held.events, "HandlersSettled"),
        [json!(["made"])],
        "{held}"
    );
    assert_eq!(held.events.last(), Some(&succeeded(true)), "{held}");
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{held}");
    assert_eq!(left_owed(&newest_record(&scratch)), [] as [&str; 0]);

    // Nothing is owed, so a preview holds no handler and an apply runs
    // none.
    assert_eq!(handlers_held(&scratch.preview(&plan)), json!([]));
    let after = scratch.run(&plan, &["--yes"]);
    assert_eq!(operations_started(&after), 0, "{after}");
    assert_eq!(carried_in(&after)["items"], json!([]), "{after}");
}

/// An apply held to a change set that does not hold an owed handler has
/// no approval for it. Every atom is as approved, so the run fires
/// nothing, goes on and ends as succeeded with no change. The handler
/// stays owed, and the next apply under `--yes` fires it. Leaving a
/// handler unfired does nothing that was not approved, so the run does
/// not stop as not as approved.
#[test]
fn an_apply_held_to_a_change_set_that_does_not_hold_an_owed_handler_leaves_it_owed_and_ends_as_succeeded()
 {
    let scratch = Scratch::new();
    let plan = three_operations_plan(&scratch.target(), "true");
    // A preview of a machine that is as wanted: nothing owed, no change.
    scratch.apply(&plan);
    let preview = scratch.preview(&plan);
    assert_eq!(handlers_held(&preview), json!([]), "{preview}");
    let path = change_set_file(&scratch, &preview);
    // Then the file is taken away by hand, and an apply that makes it
    // again is stopped before its handlers.
    for made in ["made", "one", "two"] {
        fs::remove_file(scratch.target().join(made)).expect("remove the file");
    }
    let stopped = stopped_between_a_change_and_its_handlers(&scratch);

    let held = scratch.run(&plan, &["--change-set", &path]);

    assert_eq!(held.code, Some(0), "{held}");
    assert_eq!(carried_in(&held)["items"], made_left_by(&stopped), "{held}");
    assert_eq!(operations_started(&held), 0, "{held}");
    assert_eq!(held.events.last(), Some(&succeeded(false)), "{held}");
    assert_eq!(scratch.target_holds(), ["made"], "{held}");
    assert_eq!(left_owed(&newest_record(&scratch)), ["made"]);

    let after = scratch.run(&plan, &["--yes"]);

    assert_eq!(after.code, Some(0), "{after}");
    assert_eq!(
        carried_in(&after)["items"],
        made_left_by(&stopped),
        "{after}"
    );
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{after}");
}

/// An apply held to a change set drops what is owed for an item the plan
/// gives no handlers to fire now, and says so, as any apply does: a drop
/// runs nothing, so it needs no approval.
#[test]
fn an_apply_held_to_a_change_set_drops_what_is_owed_for_an_item_with_no_on_change_now() {
    let scratch = Scratch::new();
    stopped_between_a_change_and_its_handlers(&scratch);
    let plan = made_with_no_handler_plan(&scratch.target());
    let path = change_set_file(&scratch, &scratch.preview(&plan));

    let held = scratch.run(&plan, &["--change-set", &path]);

    assert_eq!(held.code, Some(0), "{held}");
    assert_eq!(
        items_named(&held.events, "HandlersDropped"),
        [json!([{ "item": "made", "why": "NoOnChange" }])],
        "{held}"
    );
    assert_eq!(operations_started(&held), 0, "{held}");
    assert_eq!(left_owed(&newest_record(&scratch)), [] as [&str; 0]);
}

/// A change set's digest covers the mark of an owed handler, and the mark
/// is the same from one preview to the next: two previews of one machine
/// with one thing owed give one digest, and a preview of the same machine
/// once nothing is owed gives another.
#[test]
fn two_previews_of_one_machine_with_one_handler_owed_give_one_digest_and_another_once_nothing_is_owed()
 {
    let scratch = Scratch::new();
    stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");
    let digest = |preview: &Run| preview.events_named("ChangeSet")[0]["digest"].clone();

    let one = scratch.preview(&plan);
    let other = scratch.preview(&plan);

    assert_eq!(digest(&one), digest(&other), "{one}\n{other}");
    assert_eq!(handlers_held(&one), handlers_held(&other));

    scratch.apply(&plan);
    let settled = scratch.preview(&plan);
    assert_ne!(digest(&one), digest(&settled), "{settled}");
}

/// A change set that marks a handler which a run in between settled fires
/// nothing for the mark: an apply fires only what it carried in.
#[test]
fn an_apply_of_a_change_set_whose_owed_handler_a_run_in_between_settled_fires_nothing_for_the_mark()
{
    let scratch = Scratch::new();
    stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");
    let path = change_set_file(&scratch, &scratch.preview(&plan));
    scratch.apply(&plan);
    for fired in ["one", "two"] {
        fs::remove_file(scratch.target().join(fired)).expect("remove the file");
    }

    let held = scratch.run(&plan, &["--change-set", &path]);

    assert_eq!(held.code, Some(0), "{held}");
    assert_eq!(operations_started(&held), 0, "{held}");
    assert_eq!(held.events.last(), Some(&succeeded(false)), "{held}");
    assert_eq!(scratch.target_holds(), ["made"], "{held}");
}

/// A preview told its machine is not booted reads no record, as an apply
/// told so reads none: its change set holds no owed handler.
#[test]
fn a_preview_told_offline_reads_no_record_and_its_change_set_holds_no_owed_handler() {
    let scratch = Scratch::new();
    stopped_between_a_change_and_its_handlers(&scratch);
    let plan = three_operations_plan(&scratch.target(), "true");

    let offline = scratch.run(&plan, &["--offline", "--preview"]);

    assert_eq!(offline.code, Some(0), "{offline}");
    assert_eq!(handlers_held(&offline), json!([]), "{offline}");
}

/// Where an approved change of an apply held to a change set fires the
/// handlers of an item that was owed, they run as approved, and the item
/// is settled: nothing is owed after.
#[test]
fn an_apply_held_to_a_change_set_whose_own_change_fires_an_owed_handler_settles_it() {
    let scratch = Scratch::new();
    let first = stopped_between_a_change_and_its_handlers(&scratch);
    // The file is gone again, so a preview finds its change, which fires
    // the item's handlers.
    fs::remove_file(scratch.target().join("made")).expect("remove the file");
    let plan = three_operations_plan(&scratch.target(), "true");
    let path = change_set_file(&scratch, &scratch.preview(&plan));

    let held = scratch.run(&plan, &["--change-set", &path]);

    assert_eq!(held.code, Some(0), "{held}");
    assert_eq!(carried_in(&held)["items"], made_left_by(&first), "{held}");
    assert_eq!(
        items_named(&held.events, "HandlersSettled"),
        [json!(["made"])],
        "{held}"
    );
    assert_eq!(scratch.target_holds(), ["made", "one", "two"], "{held}");
    assert_eq!(left_owed(&newest_record(&scratch)), [] as [&str; 0]);
}

/// One writer at a time holds between a worker that is root and one that
/// is not, on the machine's own set: the one that is not root keeps the
/// set by a start of itself as root, which takes the same lock. So while
/// root's apply writes the set, an apply of it by a worker that is not
/// root is refused by the set's name before any probe, and a preview runs
/// beside. Once root's apply has ended, the other's is the writer, and
/// root's is refused the same way, until that one has ended too.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_that_is_not_root_is_refused_by_name_while_a_worker_that_is_root_writes_the_same_set_and_so_is_root_s_while_the_other_s_does()
 {
    let machine = ScratchVarLib::new();
    let set = crate::set::the_machine_s_set();
    let named = [
        set.as_str(),
        "is locked, as by another run that writes a set there",
        "a machine's sets have one writer at a time",
    ];
    // Each in a directory of its own, so that the records' rule of one
    // apply at a time for a user refuses neither first, and all of the
    // one description: a plan that named nothing the set records as
    // made would be refused for that.
    let plan = crate::set::probing_plan(&machine.dir_of("shared").join("target"));
    let run = |name: &str, who: Who, args: &[&str]| {
        machine.run(name, who, &plan, args, &grants_root(), &[])
    };
    let refused = |name: &str, who: Who| {
        let refused = run(name, who, &["--yes"]);
        assert_eq!(refused.code, Some(2), "{refused}");
        let probes = refused.events_named(crate::set::A_PROBE_STARTS);
        assert!(probes.is_empty(), "{refused}");
        let message = crate::set::failed_with(&refused);
        for named in named {
            assert!(message.contains(named), "{named:?} is named: {message}");
        }
    };

    for (writer, who_writes, other, who_else) in [
        ("root", Who::Root, "user", Who::NotRoot),
        ("held-user", Who::NotRoot, "other-root", Who::Root),
    ] {
        let gate = Gate::new(&machine.dir_of(writer));
        let worker = machine.start(
            writer,
            who_writes,
            &plan,
            &["--yes"],
            &grants_root(),
            &[gate.hold_at(crate::set::A_PROBE_STARTS)],
        );
        let held = gate.held(&worker);

        refused(other, who_else);
        let previewed = run(other, who_else, &["--preview"]);
        assert_eq!(previewed.code, Some(0), "{previewed}");

        drop(held);
        let (code, _, stderr) = wait_for(worker);
        assert_eq!(code, Some(0), "{stderr}");
        // The writer has let go by its end, a worker that is not root's
        // start as root among them: the set takes a writer at once.
        let applied = run(other, who_else, &["--yes"]);
        assert_eq!(applied.code, Some(0), "{applied}");
        assert_eq!(machine.var_lib_holds(), crate::set::the_set_as_root_s());
    }
}
