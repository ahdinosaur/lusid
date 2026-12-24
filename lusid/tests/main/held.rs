//! A run outlives its watcher: once a run on this machine has started, it
//! goes to its end whatever becomes of the `lusid` that started it.
//!
//! Most tests here hold a run at a named event, take its watcher away
//! there, or stop it, let the run go and wait for its end, with no wait on
//! a clock: the gate says when the run is held, and the lock a worker
//! keeps on its record says when the run is over.
//!
//! A front end attaches to such a run with `lusid runs <machine> <run>`:
//! the tests of that hold a run the same way, and read what a front end
//! writes while the run is held, and once it is let go.
//!
//! A run that asks is held at its ask the same way, so that a test knows
//! who is attached when the run looks for someone to answer.
//!
//! A run is canceled with `lusid runs <machine> <run> --cancel`, which a
//! test gives a held run, and then lets the run go.
//!
//! Every system builds the tests at the head of the file that run a
//! plan that holds no item, but three of what a wait that gives up says,
//! eight that hold a run of one directory's plan, a cancel by name and
//! four over `lusid mcp` among them, the two of a `stat` line's reading,
//! and those of `on_windows` at the file's end. Each other test is marked
//! for Unix or for Linux alone, under what it rests on: a signal,
//! `command`, an `on_change`, `/proc`, `ps`, a gate that is a FIFO, or
//! the plain log's watch for a reader that has gone.

use std::{
    fs,
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Child, ChildStderr, ChildStdout},
    time::Duration,
};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::io::Write;

// Rests on `prctl` and `waitid`, which `nix` gives on no Apple target.
#[cfg(target_os = "linux")]
use nix::sys::{
    prctl::set_child_subreaper,
    wait::{Id, waitid},
};
// Rests on a signal, which Unix alone has.
#[cfg(unix)]
use nix::{
    sys::{
        signal::{Signal, kill, killpg},
        wait::{WaitPidFlag, WaitStatus, waitpid},
    },
    unistd::Pid,
};
use rmcp::model::{CallToolResponse, InputResponses};
use serde_json::{Value, json};

use lusid_apply_stdio::{AppUpdate, RunEnding, Sequenced};

use crate::harness::{
    Gate, MACHINE, Person, Run, ScratchProject, Unread, directory_plan, discover, final_line,
    wait_for, wait_until_over, within, within_budget,
};
use crate::mcp::{plan_preview, text, value};
use crate::mcp_apply::{apply, apply_once, previewed, yes};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::mcp_cancel::{run_cancel, yes_to_both};
use crate::mcp_runs::{run_events, runs_list};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::preview::program_then_command;

/// A plan that holds no item: it names no path, so it is one plan on
/// every system.
const NO_ITEM_PLAN: &str =
    "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) => []\n";

/// The event the tests of a plan with no item hold a run at: the plan is
/// read, and the run has still to read its set and to say how it ended.
const ONCE_THE_PLAN_IS_READ: &str = "PipelineInfo";

/// A project whose plan holds no item.
fn no_item_project() -> ScratchProject {
    let project = ScratchProject::new();
    project.write_plan(NO_ITEM_PLAN);
    project
}

/// The lines of the record at `record`, each as the stream wrote it.
fn lines_of(record: &std::path::Path) -> Vec<Sequenced> {
    fs::read_to_string(record)
        .expect("read the record")
        .lines()
        .map(|line| serde_json::from_str(line).expect("a record's line is an event"))
        .collect()
}

/// Whether the run whose record is at `record` is in flight: its worker
/// holds the lock on it.
fn in_flight(record: &std::path::Path) -> bool {
    let record = fs::File::open(record).expect("open the record");
    matches!(record.try_lock_shared(), Err(fs::TryLockError::WouldBlock))
}

/// Hold that the run of the one record in `project` went to its end, as
/// one of a plan with no item does: the record ends with a final event
/// that says it succeeded, with nothing changed.
fn assert_ended_with_nothing_changed(project: &ScratchProject) {
    let record = project.only_record_file();
    let last = lines_of(&record).pop().expect("the record holds a line");
    assert!(
        matches!(
            last.event,
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false })
        ),
        "the record ends as succeeded: {last:?}"
    );
}

/// The name of the run whose record is at `record`.
fn run_of(record: &std::path::Path) -> String {
    let name = record.file_stem().expect("a record's file has a name");
    name.to_string_lossy().into_owned()
}

/// What a wait of the harness says as it gives up, beside a run of a plan
/// with no item that is held once its plan is read, and that run's name.
/// The run is let go after, and goes to its end.
fn said_by_a_wait_that_gives_up_beside_a_held_run() -> (String, String) {
    let project = no_item_project();
    let gate = project.gate();
    let lusid = project.start(
        &["apply", MACHINE, "--yes"],
        &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
    );
    let held = gate.held();

    // A wait that never returns, since nothing is ever sent: a budget of
    // no time at all is met, with no wait on a clock.
    let (_never_sent, never) = std::sync::mpsc::channel::<()>();
    let said = said_as_it_gave_up(|| {
        let _ = within(Duration::ZERO, "a wait that never returns", move || {
            never.recv()
        });
    });

    let run = run_of(&project.only_record_file());
    drop(held);
    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(0), "{lusid}");
    assert_ended_with_nothing_changed(&project);
    (said, run)
}

/// The words of the panic that `wait` ends with.
fn said_as_it_gave_up(wait: impl FnOnce()) -> String {
    let gave_up = std::panic::catch_unwind(std::panic::AssertUnwindSafe(wait));
    let said = gave_up.expect_err("the wait gave up");
    *said.downcast::<String>().expect("a panic's words")
}

/// A wait that gives up names itself and says what the run did: the test's
/// scratch directory goes as the test fails, so what the panic does not
/// say of the run is lost.
#[test]
fn a_wait_that_gives_up_says_which_wait_it_was_and_the_last_lines_of_the_held_run_s_record() {
    let (said, run) = said_by_a_wait_that_gives_up_beside_a_held_run();

    assert!(
        said.starts_with("waited for a wait that never returns for 0ns\n"),
        "{said}"
    );
    assert!(
        said.contains(&format!("the record {run}.jsonl holds ")),
        "{said}"
    );
    // The held run's last line is the event it is held at.
    let last = said
        .lines()
        .rfind(|line| line.contains("\"event\""))
        .expect("a line of the record");
    assert!(last.contains(ONCE_THE_PLAN_IS_READ), "{said}");
}

/// It lists the run's processes too, so a `lusid` that has ended is told
/// from one that stands still.
// Rests on `ps`, a program Unix alone has.
#[cfg(unix)]
#[test]
fn a_wait_that_gives_up_lists_the_lusid_and_the_worker_of_the_held_run() {
    let (said, _) = said_by_a_wait_that_gives_up_beside_a_held_run();

    let processes: Vec<&str> = said
        .lines()
        .skip_while(|line| !line.contains("the processes that name it:"))
        .collect();
    let named = |words: &str| processes.iter().any(|line| line.contains(words));
    assert!(named("lusid --config"), "{said}");
    // The run's own worker, which alone is told to carry on.
    assert!(named("--carry-on"), "{said}");
}

/// A `lusid` that ends before its run began leaves no record, and says
/// why on a stream only the test holds. The wait at the gate that is
/// handed it fails at once, with those words.
// Rests on a gate that is a FIFO, whose wait beside `lusid` Unix alone has.
#[cfg(unix)]
#[test]
fn a_wait_at_the_gate_beside_a_lusid_that_ends_first_fails_at_once_with_what_lusid_wrote() {
    let project = no_item_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", "no-such-machine", "--yes"],
        &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
    );

    let said = said_as_it_gave_up(|| drop(gate.held_beside(&mut lusid)));

    assert!(
        said.starts_with("`lusid` ended before its run was held at its gate: "),
        "{said}"
    );
    assert!(said.contains("no worker began a record"), "{said}");
    let wrote = said
        .split_once("on its stderr:\n")
        .expect("what lusid wrote on its stderr");
    assert!(wrote.1.contains("no-such-machine"), "{said}");
}

/// A wait at the gate that gives up ends the `lusid` it was handed, and
/// says what the run did, and after it what `lusid` wrote on each stream.
// Rests on a gate that is a FIFO, whose wait beside `lusid` Unix alone has.
#[cfg(unix)]
#[test]
fn a_wait_at_the_gate_that_gives_up_ends_the_lusid_it_was_handed_and_says_what_the_run_did() {
    let project = no_item_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes"],
        &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
    );
    let held = gate.held();
    // A gate no run comes to.
    let another = project.command_gate();

    let said = said_as_it_gave_up(|| {
        drop(another.held_beside_within(Duration::ZERO, &mut lusid));
    });

    assert!(
        said.starts_with("waited for a run to be held at its gate for 0ns\n"),
        "{said}"
    );
    let record = project.only_record_file();
    let run = run_of(&record);
    let record_said = said
        .find(&format!("the record {run}.jsonl holds "))
        .expect("the run's record");
    for stream in ["stdout", "stderr"] {
        let wrote = said
            .find(&format!(" byte(s) on its {stream}:\n"))
            .unwrap_or_else(|| panic!("what lusid wrote on its {stream}: {said}"));
        assert!(record_said < wrote, "{said}");
    }
    let ended = lusid.try_wait().expect("look at lusid");
    assert!(ended.is_some(), "the wait ended lusid");

    drop(held);
    wait_until_over(&record);
    assert_ended_with_nothing_changed(&project);
}

#[test]
fn a_run_of_a_plan_with_no_item_held_at_an_event_goes_to_its_end_after_the_lusid_that_started_it_is_ended_there()
 {
    let project = no_item_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes"],
        &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
    );
    let held = gate.held();

    // The watcher is ended outright, where the run stands.
    lusid.kill().expect("end lusid");
    lusid.wait().expect("wait on lusid");
    let record = project.only_record_file();
    assert!(in_flight(&record), "the run's worker lives on, held");
    let at_the_hold = lines_of(&record).len();

    drop(held);
    wait_until_over(&record);

    let written = lines_of(&record).len();
    assert!(written > at_the_hold, "the run wrote on once it was let go");
    assert_ended_with_nothing_changed(&project);
}

/// What a `lusid` whose reader has gone does: it leaves the run, says
/// which, and exits 6, and the run goes to its end. The reader of its
/// `--json` is gone from before the first line, so `lusid` meets it at
/// that line, while the run is held: a build for Windows learns that a
/// reader has gone only by a write, where one for Linux or for a Mac
/// watches the pipe too.
#[test]
fn a_lusid_json_whose_reader_has_gone_leaves_the_held_run_it_started_with_exit_6_and_says_which_and_the_run_goes_to_its_end()
 {
    let project = no_item_project();
    let gate = project.gate();
    let lusid = project.start_with_no_reader_of(
        Unread::Stdout,
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
    );
    let held = gate.held();

    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(6), "{lusid}");
    let record = project.only_record_file();
    let left = format!("left the run {} of {MACHINE} in flight", run_of(&record));
    assert!(lusid.stderr.contains(&left), "{lusid}");
    assert!(in_flight(&record), "the run is held still");

    drop(held);
    wait_until_over(&record);
    assert_ended_with_nothing_changed(&project);
}

/// As above, for the plain log, which is written on stderr: `lusid` ends
/// with its own code, and no panic's, and the run goes on.
#[test]
fn a_plain_log_whose_reader_has_gone_has_lusid_leave_the_held_run_it_started_with_exit_6_and_the_run_goes_to_its_end()
 {
    let project = no_item_project();
    let gate = project.gate();
    let lusid = project.start_with_no_reader_of(
        Unread::Stderr,
        &["apply", MACHINE, "--yes"],
        &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
    );
    let held = gate.held();

    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(6), "{lusid}");
    let record = project.only_record_file();
    assert!(in_flight(&record), "the run is held still");

    drop(held);
    wait_until_over(&record);
    assert_ended_with_nothing_changed(&project);
}

/// `lusid` reads the run it started through the run's record, so what
/// `--json` writes is the record, line for line, of a preview and of an
/// apply.
#[test]
fn a_preview_and_an_apply_of_a_plan_with_no_item_under_json_each_write_their_run_s_record_line_for_line_and_exit_0()
 {
    for command in [
        &["preview", MACHINE, "--json"][..],
        &["apply", MACHINE, "--yes", "--json"],
    ] {
        let project = no_item_project();

        let lusid = project.lusid(command);

        assert_eq!(lusid.code, Some(0), "{command:?}: {lusid}");
        let record = fs::read_to_string(project.only_record_file()).expect("read the record");
        assert!(lusid.stdout == record, "{command:?}: {lusid}");
        assert_ended_with_nothing_changed(&project);
    }
}

/// An apply held to the change set of a preview is handed that change
/// set as a file `lusid` stages for its worker, which reads it: the apply
/// goes to its end, as approved, with nothing changed.
#[test]
fn an_apply_held_to_the_change_set_a_preview_of_a_plan_with_no_item_wrote_is_as_approved_and_exits_0()
 {
    let project = no_item_project();
    let preview = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let change_set = project.project_dir().join("preview.jsonl");
    fs::write(&change_set, &preview.stdout).expect("keep the preview's stream");

    let change_set = change_set.display().to_string();
    let apply = project.lusid(&["apply", MACHINE, "--change-set", &change_set, "--json"]);

    assert_eq!(apply.code, Some(0), "{apply}");
    let last = apply.stdout.lines().last().expect("the apply wrote a line");
    let last: Sequenced = serde_json::from_str(last).expect("a line is an event");
    assert!(
        matches!(
            last.event,
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false })
        ),
        "{apply}"
    );
}

/// The event the tests here hold an apply at: it has found its change and
/// approved it, and has not yet made it.
const BEFORE_THE_CHANGE: &str = "OperationApplyStart";

/// A project whose plan holds one directory present, at its target.
fn one_directory_project() -> ScratchProject {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    project
}

/// Hold that the run of the one record in `project` finished as an apply
/// that made its change: the record ends with a final event that says it
/// succeeded, and the target is as the plan wants it.
fn assert_finished(project: &ScratchProject) {
    let record = project.only_record_file();
    let last = lines_of(&record).pop().expect("the record holds a line");
    assert!(
        matches!(
            last.event,
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: true })
        ),
        "the record ends as succeeded: {last:?}"
    );
    assert!(project.target().is_dir(), "the plan's directory is made");
}

/// Read the stream `lusid --json` writes as far as its first event named
/// `event`, and return the reader with the run's name, which the second
/// line holds. So `lusid` has read every line up to that event too.
fn read_to(lusid: &mut Child, event: &'static str) -> (BufReader<ChildStdout>, String) {
    let stdout = lusid.stdout.take().expect("lusid's stdout is a pipe");
    within_budget("lusid to pass the held event on", move || {
        let mut stdout = BufReader::new(stdout);
        let mut run = None;
        loop {
            let mut line = String::new();
            let read = stdout.read_line(&mut line).expect("read lusid's stdout");
            assert_ne!(read, 0, "the stream ended before {event}");
            let line: Value = serde_json::from_str(&line).expect("a line is JSON");
            if let Some(name) = line["event"]["RunStarted"]["run"].as_str() {
                run = Some(name.to_owned());
            }
            if line["event"].get(event).is_some() {
                let run = run.expect("the stream named its run before the held event");
                return (stdout, run);
            }
        }
    })
}

#[test]
fn a_run_held_at_an_event_finishes_after_the_lusid_that_watched_it_is_killed_there() {
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    assert!(!project.target().exists(), "the change is not made yet");

    // The watcher is killed outright, where the run stands.
    lusid.kill().expect("kill lusid");
    lusid.wait().expect("wait on lusid");
    let record = project.only_record_file();

    drop(held);
    wait_until_over(&record);

    assert_finished(&project);
}

/// A `lusid` that is killed outright ends nothing as it goes. The worker
/// that read the run for it ends all the same: nobody reads its stdout,
/// which it watches, though the run stands still and gives it no line to
/// write.
///
/// That worker is no child of the test, which could not wait on it. So
/// the test has the system hand it every process orphaned below it
/// (Linux man-pages 6.9.1, `PR_SET_CHILD_SUBREAPER(2const)`), and waits on
/// the reading worker as on a child, with no wait on a clock. The mark is
/// the process's, which is this test's alone under nextest.
// Rests on `PR_SET_CHILD_SUBREAPER` and on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn the_reading_worker_of_a_lusid_that_started_a_held_run_and_is_killed_outright_ends_while_the_run_is_held()
 {
    set_child_subreaper(true).expect("be handed the orphans below the test");
    let mut held = held_at(one_directory_project(), BEFORE_THE_CHANGE);
    let project = &held.project;
    let record = project.only_record_file();
    let at_the_hold = fs::read_to_string(&record).expect("read the record");
    let reader = reading_worker_of(held.lusid.id());

    held.lusid.kill().expect("kill lusid");
    held.lusid.wait().expect("wait on lusid");

    let reader = Pid::from_raw(reader.try_into().expect("a process id"));
    let ended = within_budget("the reading worker to end", move || waitpid(reader, None));
    // As at a write to a stdout nobody reads.
    assert_eq!(ended, Ok(WaitStatus::Exited(reader, 2)));
    // The run stood still meanwhile: its worker holds the record, and
    // wrote no line.
    let lock = fs::File::open(&record).expect("open the record");
    assert!(
        matches!(lock.try_lock_shared(), Err(fs::TryLockError::WouldBlock)),
        "the run is in flight"
    );
    assert_eq!(
        fs::read_to_string(&record).expect("read the record"),
        at_the_hold
    );
    assert!(!project.target().exists(), "the change is not made yet");

    drop(held.held);
    wait_until_over(&record);
    assert_finished(project);
}

/// A plan whose one command prints more than a pipe holds, which is 65536
/// bytes at most as Linux makes one, and then makes the directory at
/// `target`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn printing_command_plan(target: &std::path::Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "prints"
    params:
      status: "install"
      is_installed: "test -d {target}"
      install: "seq 1 100000 && mkdir {target}"
"#,
        target = target.display(),
    )
}

/// A `lusid` that a test stopped, killed as this is dropped: a stopped
/// process a failed test left would stay, with all it started.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
struct Stopped(Child);

// Used by tests that rest on Unix alone.
#[cfg(unix)]
impl Drop for Stopped {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A `lusid` that lives and reads nothing holds no run: the run writes no
/// line into a pipe that `lusid` reads. The test reads neither of the
/// stopped `lusid`'s pipes, so nothing that `lusid` started is read
/// either.
// Rests on a signal, which Unix alone has.
#[cfg(unix)]
#[test]
fn a_run_held_at_an_event_goes_to_its_end_while_the_lusid_that_started_it_is_stopped_and_reads_nothing()
 {
    let project = ScratchProject::new();
    project.write_plan(&printing_command_plan(&project.target()));
    let gate = project.gate();
    let lusid = Stopped(project.start(
        &["apply", MACHINE, "--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    ));
    let held = gate.held();

    // The system says once `lusid` is stopped, where the run stands.
    let stopped = Pid::from_raw(lusid.0.id().try_into().expect("a process id"));
    kill(stopped, Signal::SIGSTOP).expect("stop lusid");
    let status = within_budget("lusid to be stopped", move || {
        waitpid(stopped, Some(WaitPidFlag::WUNTRACED)).expect("wait on lusid")
    });
    assert_eq!(status, WaitStatus::Stopped(stopped, Signal::SIGSTOP));
    let record = project.only_record_file();

    drop(held);
    wait_until_over(&record);

    // Stopped still: it has neither ended nor been let go on.
    let flags = WaitPidFlag::WNOHANG | WaitPidFlag::WCONTINUED;
    assert_eq!(waitpid(stopped, Some(flags)), Ok(WaitStatus::StillAlive));
    let printed = fs::metadata(&record).expect("read the record's size").len();
    assert!(
        printed > 65536,
        "the record holds {printed} bytes, which a pipe holds"
    );
    assert_finished(&project);
}

/// `lusid` reads the run it started through the run's record, so what
/// `--json` writes is the record, line for line.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn lusid_json_writes_every_line_of_the_run_it_started_equal_to_the_run_s_record() {
    let project = ScratchProject::new();
    project.write_plan(&printing_command_plan(&project.target()));

    let lusid = project.lusid(&["apply", MACHINE, "--yes", "--json"]);

    assert_eq!(lusid.code, Some(0), "{}", lusid.stderr);
    let record = fs::read_to_string(project.only_record_file()).expect("read the record");
    assert!(record.len() > 65536, "{} bytes", record.len());
    assert!(lusid.stdout == record, "{}", lusid.stderr);
    assert_finished(&project);
}

/// A plan whose one command waits at `gate` and then makes the directory
/// at `target`: a run that a test keeps in flight until it lets the
/// command go.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn waiting_command_plan(gate: &Gate, target: &std::path::Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "waits"
    params:
      status: "install"
      is_installed: "test -d {target}"
      install: "{waits} && mkdir {target}"
"#,
        waits = gate.wait_command(),
        target = target.display(),
    )
}

/// A command that was let go waits for no end of its gate: the line a
/// test writes there is all it reads. The test keeps the gate's end open
/// to the run's end, so a command that read on, for the end, would never
/// get there. A FIFO's reader on a Mac can miss the end, so no command
/// rests on one.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_command_let_go_by_a_line_at_its_gate_ends_while_the_gate_s_end_is_still_open() {
    let project = ScratchProject::new();
    let command_gate = project.command_gate();
    project.write_plan(&waiting_command_plan(&command_gate, &project.target()));
    let lusid = project.start(&["apply", MACHINE, "--yes"], &[]);

    let still_open = command_gate.held().let_go_and_keep_the_gate_open();
    let lusid = wait_for(lusid);

    assert_eq!(lusid.code, Some(0), "{lusid}");
    assert_finished(&project);
    drop(still_open);
}

/// An event a run writes once its plan is read, before its first probe:
/// a run held there has probed nothing. The run has lines to write once
/// it is let go.
const BEFORE_THE_PROBES: &str = "ResourcesComplete";

// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_run_finishes_after_the_reader_of_lusid_json_closes_its_end_and_lusid_says_which_run_it_left() {
    let project = ScratchProject::new();
    let command_gate = project.command_gate();
    project.write_plan(&waiting_command_plan(&command_gate, &project.target()));
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(BEFORE_THE_PROBES)],
    );
    let held = gate.held();
    let (stdout, run) = read_to(&mut lusid, BEFORE_THE_PROBES);

    // The program that read the stream goes away, and the run goes on to
    // its command, where it waits.
    drop(stdout);
    drop(held);

    // `lusid` had nowhere to pass the stream on to, and said which run it
    // left, while that run was in flight.
    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(6), "{lusid}");
    assert!(
        lusid
            .stderr
            .contains(&format!("left the run {run} of {MACHINE} in flight")),
        "{lusid}"
    );
    assert!(!project.target().exists(), "the change is not made yet");

    let record = project.only_record_file();
    drop(command_gate.held());
    wait_until_over(&record);

    assert_finished(&project);
}

/// The plain log is written on stderr. Where nobody reads it any more,
/// `lusid` ends with its own code, and no panic's, and the run goes on.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_run_finishes_after_the_reader_of_the_plain_log_goes_away_and_lusid_exits_6() {
    let project = ScratchProject::new();
    let command_gate = project.command_gate();
    project.write_plan(&waiting_command_plan(&command_gate, &project.target()));
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes"],
        &[gate.hold_at(BEFORE_THE_PROBES)],
    );
    let held = gate.held_beside(&mut lusid);

    drop(lusid.stderr.take());
    drop(held);

    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(6), "{lusid}");
    assert!(!project.target().exists(), "the change is not made yet");

    let record = project.only_record_file();
    drop(command_gate.held());
    wait_until_over(&record);

    assert_finished(&project);
}

/// A reader may go once `lusid` has passed on every line the run has for
/// it: no write is left to fail on a closed pipe, and the run writes none
/// for as long as its command takes. A reader's end that another process
/// held for a moment, as a child the reader started does until it runs
/// its program, comes to the same.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_lusid_json_whose_reader_goes_while_the_run_writes_nothing_leaves_the_run_and_says_which() {
    let project = ScratchProject::new();
    let command_gate = project.command_gate();
    project.write_plan(&waiting_command_plan(&command_gate, &project.target()));
    let mut lusid = project.start(&["apply", MACHINE, "--yes", "--json"], &[]);
    // The last line before the command, where the run waits and writes
    // no line until the test lets the command go.
    let (stdout, run) = read_to(&mut lusid, BEFORE_THE_CHANGE);
    let at_its_command = command_gate.held();

    drop(stdout);

    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(6), "{lusid}");
    assert!(
        lusid
            .stderr
            .contains(&format!("left the run {run} of {MACHINE} in flight")),
        "{lusid}"
    );
    assert!(!project.target().exists(), "the change is not made yet");

    let record = project.only_record_file();
    drop(at_its_command);
    wait_until_over(&record);

    assert_finished(&project);
}

/// As above, for the plain log, which is written on stderr.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_plain_log_whose_reader_goes_while_the_run_writes_nothing_has_lusid_exit_6() {
    let project = ScratchProject::new();
    let command_gate = project.command_gate();
    project.write_plan(&waiting_command_plan(&command_gate, &project.target()));
    let mut lusid = project.start(&["apply", MACHINE, "--yes"], &[]);
    let stderr = lusid.stderr.take().expect("lusid's stderr is a pipe");
    // The log's line of the command's start is the last before the wait.
    let stderr = within_budget("the plain log to say the command started", move || {
        let mut stderr = BufReader::new(stderr);
        loop {
            let mut line = String::new();
            let read = stderr.read_line(&mut line).expect("read lusid's stderr");
            assert_ne!(read, 0, "the log ended before the command started");
            if line.starts_with("[op] ") && line.trim_end().ends_with(" start") {
                return stderr;
            }
        }
    });
    let at_its_command = command_gate.held();

    drop(stderr);

    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(6), "{lusid}");
    assert!(!project.target().exists(), "the change is not made yet");

    let record = project.only_record_file();
    drop(at_its_command);
    wait_until_over(&record);

    assert_finished(&project);
}

/// The process group, the session and the terminal of the process `pid`,
/// as the fields `pgrp`, `session` and `tty_nr` of `/proc/<pid>/stat` hold
/// them: a terminal of 0 is none (Linux man-pages 6.9.1,
/// `proc_pid_stat(5)`). And its parent, as `ppid`.
struct Stat {
    parent: u32,
    group: u32,
    session: u32,
    terminal: u32,
}

/// What one line of a `stat` file says, or `None` where the line does not
/// read. A process in state `X`, dead and for an instant still listed,
/// was seen with a `pgrp` and a `session` of -1, which is no process id.
fn read_stat(line: &str) -> Option<Stat> {
    // The second field, the command's name, is in parentheses and may hold
    // a space or a parenthesis, so the fields are counted after its last.
    let after_name = &line[line.rfind(')')? + 1..];
    let fields: Vec<&str> = after_name.split_whitespace().collect();
    // The fields after the name: state, ppid, pgrp, session, tty_nr.
    let field = |index: usize| fields.get(index)?.parse().ok();
    Some(Stat {
        parent: field(1)?,
        group: field(2)?,
        session: field(3)?,
        terminal: field(4)?,
    })
}

/// The text of `/proc/<pid>/stat`, or `None` where the process `pid` has
/// no such file: it is gone.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn stat_line(pid: &str) -> Option<String> {
    fs::read_to_string(format!("/proc/{pid}/stat")).ok()
}

/// What `/proc/<pid>/stat` says of a process the test names, or `None`
/// where it is gone. A line of its that does not read fails the test.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn stat_of(pid: u32, name: &str) -> Option<Stat> {
    let line = stat_line(&pid.to_string())?;
    let stat = read_stat(&line);
    Some(stat.unwrap_or_else(|| panic!("the stat of {name} reads: {line:?}")))
}

/// The process ids of the children of the process `parent`. The search
/// reads every process on the machine, so a process whose line does not
/// read is skipped, like a process that is gone: it is none of the test's.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn children_of(parent: u32) -> Vec<u32> {
    fs::read_dir("/proc")
        .expect("read /proc")
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.bytes().all(|byte| byte.is_ascii_digit()))
        .filter(|pid| {
            let stat = stat_line(pid).and_then(|line| read_stat(&line));
            stat.is_some_and(|stat| stat.parent == parent)
        })
        .map(|pid| pid.parse().expect("a process id"))
        .collect()
}

/// The process id of the one child of the process `parent`.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn only_child_of(parent: u32) -> u32 {
    let children = children_of(parent);
    assert_eq!(children.len(), 1, "one child of {parent}: {children:?}");
    children[0]
}

/// Whether the command line of the process `pid` holds the word `flag`.
/// A process that is gone holds none.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn told(pid: u32, flag: &str) -> bool {
    let line = fs::read(format!("/proc/{pid}/cmdline")).unwrap_or_default();
    line.split(|byte| *byte == 0)
        .any(|word| word == flag.as_bytes())
}

/// The process id of the one child of the process `parent` whose command
/// line holds the word `flag`.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn child_told(parent: u32, flag: &str) -> u32 {
    let children = children_of(parent);
    let workers: Vec<&u32> = children.iter().filter(|pid| told(**pid, flag)).collect();
    assert_eq!(workers.len(), 1, "one child told {flag}: {children:?}");
    *workers[0]
}

/// The process id of the worker of the run that the `lusid` at `parent`
/// started: its one child that was told to carry on. Its other child
/// follows the run through its record.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn run_s_worker_of(parent: u32) -> u32 {
    child_told(parent, "--carry-on")
}

/// The process id of the reading worker of the `lusid` at `parent`, which
/// started a run: its one child that was told to follow.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn reading_worker_of(parent: u32) -> u32 {
    child_told(parent, "--follow")
}

#[test]
fn a_stat_line_whose_command_holds_a_space_and_a_parenthesis_gives_its_parent_group_session_and_terminal()
 {
    let stat = read_stat("412 (tmux: a) b) S 7 412 398 34816 412 4194560 185 0\n");
    let stat = stat.expect("the line reads");
    assert_eq!(stat.parent, 7);
    assert_eq!(stat.group, 412);
    assert_eq!(stat.session, 398);
    assert_eq!(stat.terminal, 34816);
}

/// The first line is a process in state `X`, the second is cut short and
/// the third has no command.
#[test]
fn a_stat_line_with_a_field_that_is_no_number_or_is_missing_does_not_read_and_is_no_panic() {
    assert!(read_stat("2414660 (git) X 0 -1 -1 0 -1 4227084 185 0\n").is_none());
    assert!(read_stat("5 (cut short) S 7 5\n").is_none());
    assert!(read_stat("no name in parentheses").is_none());
}

/// The worker of a run leads a session of its own, with no terminal, so
/// no signal a terminal sends to `lusid`'s session reaches the run.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_held_run_s_worker_leads_a_session_of_its_own_which_is_not_lusid_s_and_has_no_terminal() {
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (_stdout, _run) = read_to(&mut lusid, BEFORE_THE_CHANGE);

    let worker = run_s_worker_of(lusid.id());
    let of_worker = stat_of(worker, "the worker").expect("the worker runs");
    let of_lusid = stat_of(lusid.id(), "lusid").expect("lusid runs");
    assert_eq!(of_worker.session, worker, "the worker leads its session");
    assert_eq!(of_worker.group, worker, "and the group it makes");
    assert_ne!(of_worker.session, of_lusid.session, "which is not lusid's");
    assert_eq!(of_worker.terminal, 0, "the worker has no terminal");

    drop(held);
    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(0), "{lusid}");
    assert_finished(&project);
}

/// A terminal that closes sends a hangup to the process group in its
/// foreground, which is the one `lusid` runs in. It does not reach the
/// run, and `lusid` leaves the run: a closed terminal is a front end that
/// goes away, and no person's stop.
// Rests on a signal, which Unix alone has.
#[cfg(unix)]
#[test]
fn sighup_sent_to_the_process_group_lusid_runs_in_leaves_a_held_run_to_finish_with_exit_6() {
    let signal = Signal::SIGHUP;
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (_stdout, run) = read_to(&mut lusid, BEFORE_THE_CHANGE);

    // `lusid` leads its group, as the harness started it.
    signal_the_group_of(&lusid, signal);

    // `lusid` ends, and says which run it leaves. The run stands where
    // it was held.
    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(6), "{lusid}");
    assert!(
        lusid
            .stderr
            .contains(&format!("left the run {run} of {MACHINE} in flight")),
        "{lusid}"
    );
    assert!(lusid.stderr.contains(signal.as_str()), "{lusid}");
    assert!(!project.target().exists(), "nothing is made yet");
    let record = project.only_record_file();

    drop(held);
    wait_until_over(&record);

    assert_finished(&project);
}

/// What `lusid` says on stderr once a Ctrl-C has told its run to stop.
const CTRL_C_TOLD: &str = "Ctrl-C told the run to stop";

/// An apply of [`directory_with_a_handler_plan`] under `flags`, held as
/// its change starts, whose `lusid` was sent Ctrl-C ([`sent_ctrl_c`]). The
/// run stands at the hold, with its one change in flight and the handler
/// that change fires still to start.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
struct StoppedByCtrlC {
    project: ScratchProject,
    lusid: Child,
    log: BufReader<ChildStderr>,
    /// What `lusid` wrote on stderr as far as the line that says so.
    said: String,
    /// The file the handler makes.
    reloaded: std::path::PathBuf,
    held: crate::harness::Held,
    _gate: Gate,
}

/// Send `lusid` Ctrl-C as a terminal sends it, to the process group it
/// runs in, and return once it has said that it told its run to stop:
/// the rest of its stderr, and what it wrote there as far as that line.
/// No clock says when a cancel is written.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn sent_ctrl_c(lusid: &mut Child) -> (BufReader<ChildStderr>, String) {
    signal_the_group_of(lusid, Signal::SIGINT);
    let log = BufReader::new(lusid.stderr.take().expect("lusid's stderr is a pipe"));
    read_until(log, CTRL_C_TOLD)
}

/// Read `log`, `lusid`'s stderr, as far as its first line that holds
/// `words`, and return the rest of it and what was read.
fn read_until(
    log: BufReader<ChildStderr>,
    words: &'static str,
) -> (BufReader<ChildStderr>, String) {
    within_budget(&format!("lusid to say {words:?}"), move || {
        let (mut log, mut said) = (log, String::new());
        loop {
            let mut line = String::new();
            let read = log.read_line(&mut line).expect("read lusid's stderr");
            assert_ne!(read, 0, "lusid ended before it said {words:?}: {said}");
            said.push_str(&line);
            if line.contains(words) {
                return (log, said);
            }
        }
    })
}

// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn stopped_by_ctrl_c(flags: &[&str]) -> StoppedByCtrlC {
    let project = ScratchProject::new();
    let reloaded = project.target().join("reloaded");
    project.write_plan(&directory_with_a_handler_plan(
        &project.target(),
        &format!("touch {}", reloaded.display()),
    ));
    let gate = project.gate();
    let args: Vec<&str> = ["apply", MACHINE, "--yes"]
        .into_iter()
        .chain(flags.iter().copied())
        .collect();
    let mut lusid = project.start(&args, &[gate.hold_at(BEFORE_THE_CHANGE)]);
    let held = gate.held();

    let (log, said) = sent_ctrl_c(&mut lusid);
    StoppedByCtrlC {
        project,
        lusid,
        log,
        said,
        reloaded,
        held,
        _gate: gate,
    }
}

/// The rest of what `lusid` wrote on `log`, and the code it exited with.
fn ended(lusid: Child, log: BufReader<ChildStderr>) -> (String, Option<i32>) {
    within_budget("lusid to end", move || {
        let (mut lusid, mut log, mut said) = (lusid, log, String::new());
        log.read_to_string(&mut said).expect("read lusid's stderr");
        (said, lusid.wait().expect("wait on lusid").code())
    })
}

/// The final event of the one record of `project`, as JSON.
fn final_event_of(project: &ScratchProject) -> Value {
    let last = lines_of(&project.only_record_file())
        .pop()
        .expect("the record holds a line");
    serde_json::to_value(&last.event).expect("an event is JSON")
}

/// Ctrl-C is a person's stop: the first one tells the run to stop, and
/// `lusid` stays on the run to its end and exits as the run ended. The
/// change in flight ends, and the handler it fires, the next operation,
/// never starts. So with the plain log, and under `--json`.
// Rests on a signal, which Unix alone has.
#[cfg(unix)]
#[test]
fn sigint_to_an_apply_with_the_plain_log_or_under_json_ends_the_run_as_aborted_and_lusid_exits_130_and_no_operation_after_the_one_in_flight_ran()
 {
    for flags in [&[][..], &["--json"]] {
        let StoppedByCtrlC {
            project,
            lusid,
            log,
            said,
            reloaded,
            held,
            _gate,
        } = stopped_by_ctrl_c(flags);
        assert!(!said.contains("left the run"), "{flags:?}: {said}");
        assert!(!project.target().exists(), "{flags:?}: nothing is made yet");

        drop(held);
        let (rest, code) = ended(lusid, log);

        assert_eq!(code, Some(130), "{flags:?}: {said}{rest}");
        assert!(!rest.contains("left the run"), "{flags:?}: {rest}");
        wait_until_over(&project.only_record_file());
        assert!(
            project.target().is_dir(),
            "{flags:?}: the change in flight ended"
        );
        assert!(!reloaded.exists(), "{flags:?}: the handler never ran");
        let last = final_event_of(&project);
        assert_eq!(last["RunEnded"]["Aborted"]["by"], json!("Cancel"), "{last}");
        if flags.is_empty() {
            assert!(rest.contains("it was canceled"), "{rest}");
            assert!(rest.contains(LEFT_OWED), "{rest}");
        }
    }
}

/// A cancel waits on what the run has out, which may be long. A second
/// Ctrl-C while it does leaves the run, as a front end that goes away:
/// `lusid` exits 6 and names the run, which stops all the same.
// Rests on a signal, which Unix alone has.
#[cfg(unix)]
#[test]
fn a_second_sigint_while_the_run_is_stopping_leaves_the_run_with_exit_6_and_the_run_still_ends_as_aborted()
 {
    let StoppedByCtrlC {
        project,
        lusid,
        log,
        said: _,
        reloaded,
        held,
        _gate,
    } = stopped_by_ctrl_c(&[]);

    signal_the_group_of(&lusid, Signal::SIGINT);
    let (rest, code) = ended(lusid, log);

    assert_eq!(code, Some(6), "{rest}");
    let left = format!("of {MACHINE} in flight (lusid was ended by SIGINT)");
    assert!(rest.contains("left the run"), "{rest}");
    assert!(rest.contains(&left), "{rest}");
    assert!(
        !project.target().exists(),
        "the run stands where it was held"
    );

    drop(held);
    wait_until_over(&project.only_record_file());
    assert!(project.target().is_dir(), "the change in flight ended");
    assert!(!reloaded.exists(), "the handler never ran");
    let last = final_event_of(&project);
    assert_eq!(last["RunEnded"]["Aborted"]["by"], json!("Cancel"), "{last}");
}

/// What `lusid` says on stderr where a second signal waits on the cancel
/// the first one sent.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const LEAVES_ONCE_SENT: &str = "lusid leaves the run once the cancel on its way is written";

/// A Ctrl-C that comes while the first one's cancel is on its way waits for
/// it to be written, and then leaves the run, which stops all the same. A
/// terminal's Ctrl-C goes to `lusid`'s group, and the worker that writes
/// the cancel is in a group of its own, so it does not end it.
///
/// The test holds the cancel on its way: it takes the lock no run begins
/// under while a listing reads, which a cancel waits on to read whether its
/// run is in flight (`lusid-apply/src/record.rs`).
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn two_sigints_to_an_apply_with_the_plain_log_the_second_before_the_run_was_told_end_the_run_as_aborted_once_it_is_let_go()
 {
    let project = ScratchProject::new();
    let reloaded = project.target().join("reloaded");
    project.write_plan(&directory_with_a_handler_plan(
        &project.target(),
        &format!("touch {}", reloaded.display()),
    ));
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let record = project.only_record_file();
    let begins = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(record.with_file_name("begin.lock"))
        .expect("open the lock runs begin under");
    begins.lock().expect("take the lock runs begin under");

    signal_the_group_of(&lusid, Signal::SIGINT);
    let canceling = cancel_worker_of(lusid.id());
    let log = BufReader::new(lusid.stderr.take().expect("lusid's stderr is a pipe"));
    signal_the_group_of(&lusid, Signal::SIGINT);
    let (log, said) = read_until(log, LEAVES_ONCE_SENT);

    assert!(!said.contains(CTRL_C_TOLD), "{said}");
    assert!(!said.contains("left the run"), "{said}");
    let stat = stat_of(canceling, "the cancel's worker").expect("it waits on the lock");
    assert_eq!(stat.group, canceling, "it leads a group of its own");
    begins
        .unlock()
        .expect("let go of the lock runs begin under");
    let (rest, code) = ended(lusid, log);

    assert_eq!(code, Some(6), "{said}{rest}");
    let told = rest.find(CTRL_C_TOLD).expect("lusid says the run was told");
    let left = rest
        .find("left the run")
        .expect("lusid says which run it left");
    assert!(told < left, "{rest}");
    assert!(!rest.contains("lusid stays"), "{rest}");
    assert!(
        !project.target().exists(),
        "the run stands where it was held"
    );

    drop(held);
    wait_until_over(&record);
    assert!(project.target().is_dir(), "the change in flight ended");
    assert!(!reloaded.exists(), "the handler never ran");
    let last = final_event_of(&project);
    assert_eq!(last["RunEnded"]["Aborted"]["by"], json!("Cancel"), "{last}");
}

/// The process id of the worker the `lusid` at `parent` started with the
/// word `flag`, once it has started it. Nothing says when it starts, so
/// the test looks again until it is there, with no wait on a clock.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn worker_once_told(parent: u32, flag: &'static str) -> u32 {
    within_budget(&format!("lusid to start its worker {flag}"), move || {
        loop {
            let children = children_of(parent);
            if let Some(pid) = children.into_iter().find(|pid| told(*pid, flag)) {
                return pid;
            }
            std::thread::yield_now();
        }
    })
}

/// The process id of the worker the `lusid` at `parent` started to write a
/// cancel, once it has started it.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn cancel_worker_of(parent: u32) -> u32 {
    worker_once_told(parent, "--cancel-run")
}

/// A preview changes nothing, and Ctrl-C stops it all the same: one key
/// does one thing on every run a person started.
// Rests on a signal, which Unix alone has.
#[cfg(unix)]
#[test]
fn sigint_to_a_preview_with_the_plain_log_stops_it_and_lusid_exits_130() {
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(&["preview", MACHINE], &[gate.hold_at(BEFORE_THE_PROBES)]);
    let held = gate.held();

    let (log, _) = sent_ctrl_c(&mut lusid);
    drop(held);
    let (rest, code) = ended(lusid, log);

    assert_eq!(code, Some(130), "{rest}");
    assert!(rest.contains("it was canceled"), "{rest}");
    let last = final_event_of(&project);
    assert_eq!(last["RunEnded"]["Aborted"]["by"], json!("Cancel"), "{last}");
}

/// A Ctrl-C can reach the worker that reads the run for `lusid`, in the
/// instant before that worker has its group (`in_a_group_of_its_own` in
/// `lusid-cmd`). The worker holds the interrupt off from its start, so
/// the Ctrl-C ends as the run does, as one that reached `lusid` alone.
///
/// The instant is inside the system's start of a program, where only a
/// tracer holds a process. So the test sends the reading worker the
/// interrupt itself, once that worker runs, which it holds off as it
/// does one from that instant.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn sigint_that_reaches_the_reading_worker_of_a_preview_too_stops_the_run_and_lusid_exits_130() {
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(&["preview", MACHINE], &[gate.hold_at(BEFORE_THE_PROBES)]);
    let held = gate.held();
    let reader = worker_once_told(lusid.id(), "--follow");

    let reader = Pid::from_raw(reader.try_into().expect("a process id"));
    kill(reader, Signal::SIGINT).expect("signal the reading worker");
    let (log, said) = sent_ctrl_c(&mut lusid);
    drop(held);
    let (rest, code) = ended(lusid, log);

    assert_eq!(code, Some(130), "{said}{rest}");
    assert!(!rest.contains("left the run"), "{rest}");
    assert!(rest.contains("it was canceled"), "{rest}");
    let last = final_event_of(&project);
    assert_eq!(last["RunEnded"]["Aborted"]["by"], json!("Cancel"), "{last}");
}

// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_lusid_that_leaves_a_run_in_flight_prints_the_run_s_name_and_its_worker_s_process_and_the_listing_says_the_run_is_in_flight()
 {
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (_stdout, run) = read_to(&mut lusid, BEFORE_THE_CHANGE);

    // A service manager ends `lusid`.
    let pid = Pid::from_raw(lusid.id().try_into().expect("a process id"));
    nix::sys::signal::kill(pid, Signal::SIGTERM).expect("signal lusid");
    let lusid = wait_for(lusid);

    assert_eq!(lusid.code, Some(6), "{lusid}");
    let said = lusid
        .stderr
        .lines()
        .find(|line| line.contains("left the run"))
        .unwrap_or_else(|| panic!("lusid says it left a run: {lusid}"));
    assert!(said.contains(&format!("left the run {run} of {MACHINE} in flight")));
    assert!(said.contains(&format!("`lusid runs {MACHINE} {run}` follows it")));
    // The process it names is the worker's: the one that holds the record.
    let process: u32 = said
        .split("as process ")
        .nth(1)
        .and_then(|rest| rest.split('.').next())
        .and_then(|process| process.parse().ok())
        .unwrap_or_else(|| panic!("the line names the worker's process: {said}"));
    assert!(said.ends_with("and with `--cancel` stops it."), "{said}");
    let command = fs::read_to_string(format!("/proc/{process}/cmdline")).expect("the worker runs");
    assert!(command.contains("lusid-apply"), "{command:?}");
    assert!(command.contains("--carry-on"), "{command:?}");

    // The listing tells the run from one that was killed.
    let listing = project.lusid(&["runs", MACHINE, "--json"]);
    let listing: Value = serde_json::from_str(&listing.stdout).expect("the listing is JSON");
    assert_eq!(listing["runs"][0]["run"], json!(run));
    assert_eq!(listing["runs"][0]["in_flight"], json!(true), "{listing}");
    let table = project.lusid(&["runs", MACHINE]);
    assert!(table.stdout.contains("in flight"), "{table}");

    let record = project.only_record_file();
    drop(held);
    wait_until_over(&record);

    assert_finished(&project);
    let table = project.lusid(&["runs", MACHINE]);
    assert!(
        table.stdout.contains("succeeded: changes applied"),
        "{table}"
    );
}

/// A terminal that has closed takes `lusid`'s stderr with it. `lusid` still
/// ends on the hangup, with its own code, and the run goes on.
// Rests on a signal, which Unix alone has.
#[cfg(unix)]
#[test]
fn a_lusid_whose_stderr_has_gone_still_ends_on_a_signal_with_its_own_code_and_leaves_the_run_to_finish()
 {
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (_stdout, _run) = read_to(&mut lusid, BEFORE_THE_CHANGE);

    // Nobody reads what `lusid` writes on stderr, its line as it leaves
    // among it.
    drop(lusid.stderr.take());
    let pid = Pid::from_raw(lusid.id().try_into().expect("a process id"));
    nix::sys::signal::kill(pid, Signal::SIGHUP).expect("signal lusid");

    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(6), "{lusid}");
    let record = project.only_record_file();
    drop(held);
    wait_until_over(&record);

    assert_finished(&project);
}

/// A `lusid` that has watched a run takes the signals a terminal and a
/// service manager end a program with, for the rest of its life. One
/// that comes once no run it watches is in flight ends it with the code a
/// shell reads for an end by that signal: 128 and the signal's number.
/// `lusid mcp` outlives the run of a preview, which is over by the time
/// the tool gives its result.
// Rests on `/proc`, and on `waitid`, which `nix` gives on no Apple target.
#[cfg(target_os = "linux")]
#[test]
fn a_lusid_mcp_ended_by_a_signal_once_its_run_is_over_exits_128_and_the_signal_s_number() {
    for (signal, code) in [(Signal::SIGINT, 130), (Signal::SIGTERM, 143)] {
        let project = one_directory_project();
        let ((), server) = project.mcp(&["mcp"], async |client| {
            value(&plan_preview(client, MACHINE).await);
            let config = project.project_dir().display().to_string();
            let lusid = child_told(std::process::id(), &config);
            let pid = Pid::from_raw(lusid.try_into().expect("a process id"));
            kill(pid, signal).expect("signal lusid");
            // Ended before the client goes, which would end it too. The
            // wait leaves it for the harness to reap.
            within_budget("lusid to end on the signal", move || {
                waitid(Id::Pid(pid), WaitPidFlag::WEXITED | WaitPidFlag::WNOWAIT)
                    .expect("wait on lusid");
            });
        });

        assert_eq!(server.code, Some(code), "{signal}: {server}");
        assert!(
            !server.stderr.contains("left the run"),
            "{signal}: {server}"
        );
    }
}

/// The hold reaches a worker that `lusid mcp` starts, as it reaches one
/// that a command starts: through the environment.
#[test]
fn a_run_an_mcp_tool_starts_is_held_at_an_event_and_let_go_gives_its_result() {
    let project = one_directory_project();
    let gate = project.gate();

    let ((result, held_at), run) = project.mcp_in(
        &[gate.hold_at("ResourcesComplete")],
        &["mcp"],
        async |client| {
            let held = async {
                let held = gate.held_meanwhile().await;
                let held_at = lines_of(&project.only_record_file()).pop();
                drop(held);
                held_at
            };
            tokio::join!(plan_preview(client, MACHINE), held)
        },
    );

    let held_at = held_at.expect("the held run's record holds a line");
    assert!(
        matches!(held_at.event, AppUpdate::ResourcesComplete {}),
        "{held_at:?}"
    );
    let change_set = value(&result);
    assert!(change_set["digest"].is_string(), "{change_set}: {run}");
    assert!(!project.target().exists(), "a preview makes nothing");
}

/// The apply tool's run is its worker's own: the call returns the run's
/// name while the run is held, the session reads the run meanwhile, and
/// the run finishes after the server has gone.
#[test]
fn the_apply_tool_returns_its_run_s_name_while_the_run_is_held_and_the_run_finishes_once_the_server_has_gone()
 {
    let project = one_directory_project();
    let gate = project.gate();
    let person = Person::who_answers(yes());

    let ((run, held, events, listing, second), server) = project.mcp_asking(
        &person,
        &[gate.hold_at(BEFORE_THE_CHANGE)],
        async |client| {
            let digest = previewed(client).await;
            let applied = apply(client, &digest).await;
            // The call has returned, and its run is held, or about to be.
            let held = gate.held_meanwhile().await;
            let run = value(&applied)["run"].as_str().expect("the run's name");
            let events = run_events(client, MACHINE, run, 0).await;
            let listing = runs_list(client, MACHINE).await;
            // A second apply beside it, with a yes of its own.
            let second = apply(client, &digest).await;
            (run.to_owned(), held, events, listing, second)
        },
    );

    // The server has gone, and the run is held still. The session's end is
    // no failure, and the server said which run it left.
    assert_eq!(server.code, Some(0), "{server}");
    let left = format!("left the run {run} of {MACHINE} in flight (the MCP session ended)");
    assert!(server.stderr.contains(&left), "{server}");
    assert!(!project.target().exists(), "the change is not made yet");
    // One apply runs on a machine at a time, and the refusal names the
    // run in flight.
    assert_eq!(second.is_error, Some(true), "{second:?}");
    let refusal = text(&second);
    assert!(
        refusal.starts_with(
            "the apply was approved and did not start: its run ended before it said what it \
             is: the run failed (apply-in-flight): "
        ) && refusal.contains(&run),
        "{refusal}"
    );
    assert_eq!(person.asked().len(), 2, "each call was asked about");
    let events = value(&events);
    let entries = events["events"].as_array().expect("events is an array");
    assert_eq!(
        entries.last().map(|entry| &entry["event"]),
        Some(&json!(BEFORE_THE_CHANGE)),
        "the session read the run it started, as far as the hold: {server}"
    );
    assert_eq!(events["ended"], Value::Null, "the run has not ended");
    let listed = &value(&listing)["runs"][0];
    assert_eq!(listed["run"], run.as_str(), "{server}");
    assert_eq!(listed["in_flight"], true, "{server}");

    let record = project.record_file(&run);
    drop(held);
    wait_until_over(&record);

    let last = lines_of(&record).pop().expect("the record holds a line");
    assert!(
        matches!(
            last.event,
            AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: true })
        ),
        "{last:?}"
    );
    assert!(project.target().is_dir(), "the target is as the plan wants");
    // The change set the server staged for the run went with the server.
    let cache = project.cache();
    let staged: Vec<_> = walk(&cache)
        .into_iter()
        .filter(|path| path.to_string_lossy().ends_with("change-set.json"))
        .collect();
    assert_eq!(staged, Vec::<std::path::PathBuf>::new(), "{server}");
}

/// The line the server logs where a call finds another call's worker with
/// the turn to start.
const WAITS_ITS_TURN: &str = "a call waits its turn to start a run";

/// The line the server logs where a call was canceled as it waited.
const CANCELED_BEFORE_ITS_START: &str =
    "a call was canceled as it waited its turn, and starts no run";

/// The server reads the cancel its client sends: the call that brought a
/// yes waits its turn behind a preview that is held, its client cancels
/// it there, and its turn then comes. No apply starts.
#[test]
fn an_apply_whose_client_cancels_the_call_that_brought_the_yes_as_it_waits_its_turn_starts_no_run()
{
    let project = one_directory_project();
    let gate = project.gate();
    let person = Person::who_answers(yes());

    let (listing, server) = project.mcp_logged(
        person,
        &[],
        &[gate.hold_at("ResourcesComplete")],
        &["--log", "info", "mcp"],
        discover(),
        async |client, log| {
            // The preview whose change set the apply names, let go at its
            // hold.
            let let_go = async { drop(gate.held_meanwhile().await) };
            let (preview, ()) = tokio::join!(plan_preview(client, MACHINE), let_go);
            let digest = value(&preview)["digest"].as_str().expect("a digest");
            let CallToolResponse::InputRequired(ask) = apply_once(client, digest, None).await
            else {
                panic!("a first call is asked");
            };
            let state = ask.request_state.expect("the ask has its state");

            // A second preview is held, and has the turn meanwhile.
            let canceled = async {
                let held = gate.held_meanwhile().await;
                let said_yes = InputResponses::from([("approve".to_owned(), yes())]);
                let answered = Box::pin(apply_once(client, digest, Some((said_yes, &state))));
                tokio::select! {
                    biased;
                    answered = answered => panic!("the call returned without its turn: {answered:?}"),
                    () = log.holds(WAITS_ITS_TURN) => {}
                }
                // The call's future is dropped there, which sends the
                // protocol's cancel for it.
                log.holds(CANCELED_BEFORE_ITS_START).await;
                drop(held);
            };
            let (_second_preview, ()) = tokio::join!(plan_preview(client, MACHINE), canceled);
            runs_list(client, MACHINE).await
        },
    );

    assert_eq!(server.code, Some(0), "{server}");
    assert!(server.stderr.contains(WAITS_ITS_TURN), "{server}");
    assert!(
        server.stderr.contains(CANCELED_BEFORE_ITS_START),
        "{server}"
    );
    // The two previews, and no apply: in the listing and on disk.
    let listed = value(&listing)["runs"].as_array().expect("the runs");
    let kinds: Vec<_> = listed.iter().map(|run| &run["kind"]).collect();
    assert_eq!(kinds, ["preview", "preview"], "{listing:?}: {server}");
    let records = project.records();
    assert!(
        records.iter().all(|(name, _)| !name.ends_with("-apply")),
        "{records:?}"
    );
    assert!(!project.target().exists(), "nothing was applied");
}

/// Every file under the directory at `dir`, at any depth.
fn walk(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).expect("read the directory") {
        let path = entry.expect("read an entry").path();
        if path.is_dir() {
            files.extend(walk(&path));
        } else {
            files.push(path);
        }
    }
    files
}

/// A run in flight is read as far as it has got: the events tool never
/// waits on one.
#[test]
fn for_a_run_held_at_an_event_the_events_tool_returns_what_the_record_holds_says_the_run_has_not_ended_and_returns_while_the_run_is_held()
 {
    let HeldRun {
        project,
        lusid,
        watched,
        run,
        held,
        _gate,
    } = held_at(one_directory_project(), BEFORE_THE_CHANGE);
    let record = project.only_record_file();
    let at_the_hold = text_lines_of(&record);

    let ((events, listing), server) = project.mcp(&["mcp"], async |client| {
        (
            run_events(client, MACHINE, &run, 0).await,
            runs_list(client, MACHINE).await,
        )
    });

    // The tool returned, and the run is held still: it has written no
    // line since, and has not made its change.
    assert_eq!(server.code, Some(0), "{server}");
    assert_eq!(text_lines_of(&record), at_the_hold, "{server}");
    assert!(!project.target().exists(), "the change is not made yet");
    let events = value(&events);
    let entries = events["events"].as_array().expect("events is an array");
    let seqs: Vec<u64> = entries
        .iter()
        .map(|entry| entry["seq"].as_u64().expect("an entry has its number"))
        .collect();
    let every: Vec<u64> = (0..at_the_hold.len() as u64).collect();
    assert_eq!(seqs, every, "each line the record holds: {server}");
    assert_eq!(
        entries.last().map(|entry| &entry["event"]),
        Some(&json!(BEFORE_THE_CHANGE)),
        "{server}"
    );
    assert_eq!(events["ended"], Value::Null, "the run has not ended");
    assert_eq!(events["cut"], Value::Null, "{server}");
    assert_eq!(events["next"], at_the_hold.len(), "{server}");
    // Whether a run that has not ended is in flight is the listing's to
    // say.
    let listed = &value(&listing)["runs"][0];
    assert_eq!(listed["run"], run.as_str(), "{server}");
    assert_eq!(listed["in_flight"], true, "{server}");
    assert_eq!(listed["ended"], Value::Null, "{server}");

    drop(held);
    let lusid = over(&project, watched, lusid);
    assert_eq!(lusid.code, Some(0), "{lusid}");

    // From the cursor that result gave: what the run wrote since, to its
    // end.
    let next = at_the_hold.len() as u64;
    let (rest, server) = project.mcp(&["mcp"], async |client| {
        run_events(client, MACHINE, &run, next).await
    });
    assert_eq!(server.code, Some(0), "{server}");
    let rest = value(&rest);
    let whole = text_lines_of(&record);
    let seqs: Vec<Option<u64>> = rest["events"]
        .as_array()
        .expect("events is an array")
        .iter()
        .map(|entry| entry["seq"].as_u64())
        .collect();
    let every: Vec<Option<u64>> = (next..whole.len() as u64).map(Some).collect();
    assert_eq!(seqs, every, "each line the run wrote since: {server}");
    assert_eq!(rest["ended"]["how"], "succeeded", "{server}");
    assert_eq!(rest["ended"]["had_changes"], true, "{server}");
    assert_finished(&project);
}

/// The lines of the record at `record`, each as its text, with its newline.
fn text_lines_of(record: &std::path::Path) -> Vec<String> {
    fs::read_to_string(record)
        .expect("read the record")
        .split_inclusive('\n')
        .map(str::to_owned)
        .collect()
}

/// A front end attached to the run `run` of `project`, under `--json` and
/// with `flags` after it: the `lusid` that follows the run, and the reader
/// of what it writes on stdout.
fn attach(project: &ScratchProject, run: &str, flags: &[&str]) -> (Child, BufReader<ChildStdout>) {
    let args = [&["runs", MACHINE, run, "--json"], flags].concat();
    let mut front_end = project.start(&args, &[]);
    let stdout = front_end.stdout.take().expect("lusid's stdout is a pipe");
    (front_end, BufReader::new(stdout))
}

/// Read what a front end writes as far as its first event named `event`,
/// and return the reader with the lines read, that event's among them. So
/// the front end is known to be attached, and to have got that far.
fn lines_to(
    mut stdout: BufReader<ChildStdout>,
    event: &'static str,
) -> (BufReader<ChildStdout>, Vec<String>) {
    within_budget("a front end to write the event", move || {
        let mut lines = Vec::new();
        loop {
            let mut line = String::new();
            let read = stdout.read_line(&mut line).expect("read lusid's stdout");
            assert_ne!(read, 0, "the stream ended before {event}: {lines:?}");
            let read: Value = serde_json::from_str(&line).expect("a line is JSON");
            lines.push(line);
            if read["event"].get(event).is_some() {
                return (stdout, lines);
            }
        }
    })
}

/// The lines a front end writes from here to the end of its stdout.
fn lines_to_the_end(mut stdout: BufReader<ChildStdout>) -> Vec<String> {
    within_budget("a front end to end", move || {
        let mut rest = String::new();
        stdout
            .read_to_string(&mut rest)
            .expect("read lusid's stdout");
        rest.split_inclusive('\n').map(str::to_owned).collect()
    })
}

/// Whether `line` is the final event's.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn is_final(line: &str) -> bool {
    let line: Value = serde_json::from_str(line).expect("a line is JSON");
    line["event"].get("RunEnded").is_some()
}

/// A plan whose one command is not installed, and whose install fails: an
/// apply of it starts its one operation, and ends as failed there.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const FAILING_INSTALL_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "fails"
    params:
      status: "install"
      is_installed: "false"
      install: "false"
"#;

// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_front_end_attached_from_a_point_under_json_writes_every_event_from_it_on_and_exits_as_the_run_ended()
 {
    const POINT: usize = 4;
    // A run that succeeds, and one that fails once it is let go.
    for (fails, code) in [(false, 0), (true, 1)] {
        let project = ScratchProject::new();
        if fails {
            project.write_plan(FAILING_INSTALL_PLAN);
        } else {
            project.write_plan(&directory_plan(&project.target()));
        }
        let gate = project.gate();
        let mut lusid = project.start(
            &["apply", MACHINE, "--yes", "--json"],
            &[gate.hold_at(BEFORE_THE_CHANGE)],
        );
        let held = gate.held();
        let (watched, run) = read_to(&mut lusid, BEFORE_THE_CHANGE);
        let record = project.only_record_file();
        let at_the_hold = text_lines_of(&record);
        assert!(at_the_hold.len() > POINT, "the run is past the point");

        let (front_end, stdout) = attach(&project, &run, &["--from", "4"]);

        // While the run is held, the front end has what the record holds
        // from the point on, with the version ahead of it.
        let (stdout, mut seen) = lines_to(stdout, BEFORE_THE_CHANGE);
        assert_eq!(seen[0], at_the_hold[0], "fails: {fails}");
        assert_eq!(seen[1..], at_the_hold[POINT..], "fails: {fails}");

        drop(held);
        seen.extend(lines_to_the_end(stdout));
        let front_end = wait_for(front_end);
        wait_until_over(&record);

        // Every line from the point on, in order, none missing and none
        // twice, to the final event.
        let whole = text_lines_of(&record);
        assert_eq!(seen[0], whole[0], "{front_end}");
        assert_eq!(seen[1..], whole[POINT..], "{front_end}");
        assert!(is_final(seen.last().expect("a line")), "{front_end}");
        // It exits as the run ended: as the lusid that started the run
        // does, which read the worker's own exit.
        assert_eq!(front_end.code, Some(code), "{front_end}");
        drop(lines_to_the_end(watched));
        let lusid = wait_for(lusid);
        assert_eq!(lusid.code, Some(code), "{lusid}");
    }
}

#[test]
fn a_front_end_attached_from_the_start_writes_the_whole_stream_equal_to_the_record() {
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (watched, run) = read_to(&mut lusid, BEFORE_THE_CHANGE);
    let record = project.only_record_file();

    // One front end under `--json`, and one that prints the plain log.
    let (json, stdout) = attach(&project, &run, &[]);
    let (stdout, mut seen) = lines_to(stdout, BEFORE_THE_CHANGE);
    let plain = project.start(&["runs", MACHINE, &run], &[]);
    assert_eq!(seen, text_lines_of(&record), "what the record holds so far");

    drop(held);
    seen.extend(lines_to_the_end(stdout));
    let json = wait_for(json);
    let plain = wait_for(plain);
    wait_until_over(&record);

    assert_eq!(json.code, Some(0), "{json}");
    assert_eq!(
        seen.concat(),
        fs::read_to_string(&record).expect("read the record"),
        "{json}"
    );
    // The plain log of the followed run ends as the run's own would.
    assert_eq!(plain.code, Some(0), "{plain}");
    assert_eq!(plain.stdout, "", "{plain}");
    assert_eq!(final_line(&plain), "run succeeded: 1 change(s)", "{plain}");
    assert_finished(&project);
    drop(lines_to_the_end(watched));
    assert_eq!(wait_for(lusid).code, Some(0));
}

// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_front_end_that_leaves_at_the_hold_and_one_that_attaches_after_it_each_see_their_events_and_the_run_finishes()
 {
    let project = ScratchProject::new();
    let command_gate = project.command_gate();
    project.write_plan(&waiting_command_plan(&command_gate, &project.target()));
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(BEFORE_THE_PROBES)],
    );
    let held = gate.held();
    let (watched, run) = read_to(&mut lusid, BEFORE_THE_PROBES);
    let record = project.only_record_file();

    // The first front end reads as far as the run has got, and leaves: it
    // is killed where it stands.
    let (mut first, stdout) = attach(&project, &run, &[]);
    let (stdout, first_saw) = lines_to(stdout, BEFORE_THE_PROBES);
    first.kill().expect("kill the front end");
    first.wait().expect("wait on the front end");
    drop(stdout);

    // The run is let go, and goes on to its command, where it waits.
    drop(held);
    let at_its_command = command_gate.held();
    assert!(!project.target().exists(), "the change is not made yet");

    // The second attaches from the line after the first's last.
    let point = first_saw.len().to_string();
    let (second, stdout) = attach(&project, &run, &["--from", &point]);
    let (stdout, mut second_saw) = lines_to(stdout, BEFORE_THE_CHANGE);
    drop(at_its_command);
    second_saw.extend(lines_to_the_end(stdout));
    let second = wait_for(second);
    wait_until_over(&record);

    // Between them they saw the whole stream: the first to its last line,
    // the second the version and then every line after that one.
    assert_eq!(second.code, Some(0), "{second}");
    let whole = text_lines_of(&record);
    assert_eq!(first_saw, whole[..first_saw.len()]);
    assert_eq!(second_saw[0], whole[0], "{second}");
    assert_eq!(second_saw[1..], whole[first_saw.len()..], "{second}");
    assert!(is_final(second_saw.last().expect("a line")), "{second}");
    assert_finished(&project);
    drop(lines_to_the_end(watched));
    assert_eq!(wait_for(lusid).code, Some(0));
}

#[test]
fn two_front_ends_attached_at_once_each_write_the_whole_stream() {
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (watched, run) = read_to(&mut lusid, BEFORE_THE_CHANGE);
    let record = project.only_record_file();

    // Both are attached while the run is held.
    let (one, one_out) = attach(&project, &run, &[]);
    let (other, other_out) = attach(&project, &run, &[]);
    let (one_out, mut one_saw) = lines_to(one_out, BEFORE_THE_CHANGE);
    let (other_out, mut other_saw) = lines_to(other_out, BEFORE_THE_CHANGE);

    drop(held);
    one_saw.extend(lines_to_the_end(one_out));
    other_saw.extend(lines_to_the_end(other_out));
    let (one, other) = (wait_for(one), wait_for(other));
    wait_until_over(&record);

    let whole = fs::read_to_string(&record).expect("read the record");
    for (front_end, saw) in [(one, one_saw), (other, other_saw)] {
        assert_eq!(front_end.code, Some(0), "{front_end}");
        assert_eq!(saw.concat(), whole, "{front_end}");
    }
    // Neither changed the run.
    assert_finished(&project);
    drop(lines_to_the_end(watched));
    assert_eq!(wait_for(lusid).code, Some(0));
}

// Rests on a signal, which Unix alone has.
#[cfg(unix)]
#[test]
fn a_lusid_that_leaves_a_run_in_flight_prints_the_command_that_follows_it() {
    let project = one_directory_project();
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(BEFORE_THE_CHANGE)],
    );
    let held = gate.held();
    let (_stdout, run) = read_to(&mut lusid, BEFORE_THE_CHANGE);
    let pid = Pid::from_raw(lusid.id().try_into().expect("a process id"));
    nix::sys::signal::kill(pid, Signal::SIGTERM).expect("signal lusid");
    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(6), "{lusid}");

    // The line names the run, and beside it the command to see it again.
    let said = lusid
        .stderr
        .lines()
        .find(|line| line.contains(&format!("left the run {run}")))
        .unwrap_or_else(|| panic!("lusid says it left the run: {lusid}"));
    let command = said
        .split('`')
        .nth(1)
        .unwrap_or_else(|| panic!("the line holds a command: {said}"));
    assert_eq!(command, format!("lusid runs {MACHINE} {run}"));

    // The command as printed, given to the `lusid` under test, follows the
    // run: it shows what the run has written while the run is held, and
    // goes on to the run's end. `--json` is added for the test to read it.
    let words: Vec<&str> = command.split(' ').skip(1).chain(["--json"]).collect();
    let mut front_end = project.start(&words, &[]);
    let stdout = BufReader::new(front_end.stdout.take().expect("lusid's stdout is a pipe"));
    let (stdout, mut seen) = lines_to(stdout, BEFORE_THE_CHANGE);
    assert_eq!(front_end.try_wait().expect("ask after lusid"), None);
    let record = project.only_record_file();

    drop(held);
    seen.extend(lines_to_the_end(stdout));
    let front_end = wait_for(front_end);
    wait_until_over(&record);

    assert_eq!(front_end.code, Some(0), "{front_end}");
    assert_eq!(
        seen.concat(),
        fs::read_to_string(&record).expect("read the record")
    );
    assert_finished(&project);
}

/// A run of `project` held at an event, with the `lusid` that started it
/// under `--json`: a run in flight for a follower to attach to.
struct HeldRun {
    project: ScratchProject,
    /// The `lusid` that started the run.
    lusid: Child,
    /// The rest of that `lusid`'s stdout, after the held event.
    watched: BufReader<ChildStdout>,
    /// The run's name.
    run: String,
    /// What holds the run. Dropping it lets the run go.
    held: crate::harness::Held,
    _gate: Gate,
}

fn held_at(project: ScratchProject, event: &'static str) -> HeldRun {
    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--yes", "--json"],
        &[gate.hold_at(event)],
    );
    let held = gate.held();
    let (watched, run) = read_to(&mut lusid, event);
    HeldRun {
        project,
        lusid,
        watched,
        run,
        held,
        _gate: gate,
    }
}

/// A follower of the run `run` attached under `--json`, which has read as
/// far as `event`, with the reader of the rest of what it writes.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn follower_at(
    project: &ScratchProject,
    run: &str,
    event: &'static str,
) -> (Child, BufReader<ChildStdout>) {
    let (follower, stdout) = attach(project, run, &[]);
    let (stdout, _) = lines_to(stdout, event);
    (follower, stdout)
}

/// Wait until the one run of `project` is over, which the caller has let
/// go, and return how the `lusid` that started it ended.
fn over(project: &ScratchProject, watched: BufReader<ChildStdout>, lusid: Child) -> Run {
    wait_until_over(&project.only_record_file());
    drop(lines_to_the_end(watched));
    wait_for(lusid)
}

/// The one line `follower` printed as it stopped following the run `run`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn stopped_following<'run>(follower: &'run Run, run: &str) -> &'run str {
    let said = format!("stopped following the run {run} of {MACHINE}");
    let lines: Vec<&str> = follower
        .stderr
        .lines()
        .filter(|line| line.contains(&said))
        .collect();
    assert_eq!(lines.len(), 1, "one line names the run: {follower}");
    lines[0]
}

/// Send `signal` to the process group `lusid` leads, as a terminal does.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn signal_the_group_of(lusid: &Child, signal: Signal) {
    let group = Pid::from_raw(lusid.id().try_into().expect("a process id"));
    killpg(group, signal).expect("signal lusid's process group");
}

/// A terminal's Ctrl-C goes to the process group in its foreground: to
/// the follower, and to the worker that reads the run's record for it.
// Rests on a signal, which Unix alone has.
#[cfg(unix)]
#[test]
fn a_follower_sent_sigint_in_its_process_group_exits_6_and_says_which_run_it_stopped_following_and_the_run_finishes()
 {
    let held = held_at(one_directory_project(), BEFORE_THE_CHANGE);
    let (project, run) = (&held.project, &held.run);
    let (follower, _stdout) = follower_at(project, run, BEFORE_THE_CHANGE);

    signal_the_group_of(&follower, Signal::SIGINT);

    let follower = wait_for(follower);
    assert_eq!(follower.code, Some(6), "{follower}");
    let said = stopped_following(&follower, run);
    // Whichever the follower saw first: the signal, or its reading worker
    // ended by it.
    assert!(
        said.contains("SIGINT") || said.contains("signal 2"),
        "{said}"
    );
    let command = format!("`lusid runs {MACHINE} {run}`");
    assert!(said.contains(&command), "{said}");
    assert!(!project.target().exists(), "nothing is made yet");

    // The run was never the follower's, and finishes once it is let go.
    drop(held.held);
    let lusid = over(project, held.watched, held.lusid);
    assert_eq!(lusid.code, Some(0), "{lusid}");
    assert_finished(project);
}

/// A signal to the follower alone does not reach the worker that reads
/// the record for it, which the follower ends as it leaves.
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_follower_sent_sigterm_alone_exits_6_and_its_reading_worker_is_gone_by_the_time_it_has_exited()
{
    let held = held_at(one_directory_project(), BEFORE_THE_CHANGE);
    let (project, run) = (&held.project, &held.run);
    let (follower, _stdout) = follower_at(project, run, BEFORE_THE_CHANGE);
    let reader = only_child_of(follower.id());

    let pid = Pid::from_raw(follower.id().try_into().expect("a process id"));
    nix::sys::signal::kill(pid, Signal::SIGTERM).expect("signal the follower");

    let follower = wait_for(follower);
    assert_eq!(follower.code, Some(6), "{follower}");
    let said = stopped_following(&follower, run);
    assert!(said.contains("SIGTERM"), "{said}");
    assert!(said.contains(&format!("`lusid runs {MACHINE} {run}`")));
    // Read at once, with no wait: the follower waited on it.
    let reader = stat_of(reader, "the reading worker");
    assert!(reader.is_none(), "the reading worker is gone");

    drop(held.held);
    let lusid = over(project, held.watched, held.lusid);
    assert_eq!(lusid.code, Some(0), "{lusid}");
    assert_finished(project);
}

// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_follower_under_json_whose_reader_goes_away_exits_6_and_says_which_run_it_stopped_following_and_its_reading_worker_is_gone()
 {
    let project = ScratchProject::new();
    let command_gate = project.command_gate();
    project.write_plan(&waiting_command_plan(&command_gate, &project.target()));
    let held = held_at(project, BEFORE_THE_PROBES);
    let (project, run) = (&held.project, &held.run);
    let (follower, stdout) = follower_at(project, run, BEFORE_THE_PROBES);
    let reader = only_child_of(follower.id());

    // The program that read the follower's stream goes away, and the run
    // goes on to its command, where it waits: it writes lines on the way,
    // which the follower has nowhere to pass on to.
    drop(stdout);
    drop(held.held);

    let follower = wait_for(follower);
    assert_eq!(follower.code, Some(6), "{follower}");
    let said = stopped_following(&follower, run);
    assert!(said.contains(&format!("`lusid runs {MACHINE} {run}`")));
    let reader = stat_of(reader, "the reading worker");
    assert!(reader.is_none(), "the reading worker is gone");
    assert!(!project.target().exists(), "the change is not made yet");

    drop(command_gate.held());
    let lusid = over(project, held.watched, held.lusid);
    assert_eq!(lusid.code, Some(0), "{lusid}");
    assert_finished(project);
}

/// The plain log is written on stderr. Where nobody reads it any more the
/// line has nowhere to go, and the code alone says the follower left.
// Rests on the plain log's watch for a reader that has gone, which
// watches no pipe on Windows.
#[cfg(unix)]
#[test]
fn a_follower_of_the_plain_log_whose_stderr_goes_away_exits_6() {
    let held = held_at(one_directory_project(), BEFORE_THE_CHANGE);
    let project = &held.project;

    let mut follower = project.start(&["runs", MACHINE, &held.run], &[]);
    drop(follower.stderr.take());

    let follower = wait_for(follower);
    assert_eq!(follower.code, Some(6), "{follower}");

    drop(held.held);
    let lusid = over(project, held.watched, held.lusid);
    assert_eq!(lusid.code, Some(0), "{lusid}");
    assert_finished(project);
}

// Rests on a signal, which Unix alone has.
#[cfg(unix)]
#[test]
fn the_command_a_follower_prints_as_it_leaves_run_once_the_run_is_let_go_exits_as_the_run_ended() {
    let project = ScratchProject::new();
    project.write_plan(FAILING_INSTALL_PLAN);
    let held = held_at(project, BEFORE_THE_CHANGE);
    let (project, run) = (&held.project, &held.run);
    let (follower, _stdout) = follower_at(project, run, BEFORE_THE_CHANGE);
    signal_the_group_of(&follower, Signal::SIGINT);
    let follower = wait_for(follower);
    assert_eq!(follower.code, Some(6), "{follower}");
    let command = stopped_following(&follower, run)
        .split('`')
        .nth(1)
        .unwrap_or_else(|| panic!("the line holds a command: {follower}"));

    // The run fails once it is let go, and the `lusid` that started it
    // exits 1.
    drop(held.held);
    let lusid = over(project, held.watched, held.lusid);
    assert_eq!(lusid.code, Some(1), "{lusid}");

    // The command as printed, given to the `lusid` under test, reads the
    // run's end, and exits as the run ended.
    let words: Vec<&str> = command.split(' ').skip(1).collect();
    let came_back = project.lusid(&words);
    assert_eq!(came_back.code, Some(1), "{came_back}");
    let last = final_line(&came_back);
    assert!(last.starts_with("run failed (operation)"), "{came_back}");
}

/// The event a run asks with. A run held there has written its ask, and
/// has not yet looked who is there to answer it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const AT_THE_ASK: &str = "EpochReady";

/// The epoch of the command of [`program_then_command`], which an apply
/// held to a preview's change set asks about: the plan's fourth.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const ASKED: usize = 3;

/// An apply under `--json`, held to a preview's change set, and held at
/// its ask about a change that preview could not know. `--json` shows no
/// ask, so nobody is there to answer by it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
struct AtItsAsk {
    /// A project whose plan holds a command the preview cannot probe.
    project: ScratchProject,
    /// The `lusid` that started the run.
    lusid: Child,
    /// The rest of that `lusid`'s stdout, after the ask.
    watched: BufReader<ChildStdout>,
    /// The run's name.
    run: String,
    /// What holds the run. Dropping it lets the run go.
    held: crate::harness::Held,
    _gate: Gate,
}

// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn held_at_its_ask() -> AtItsAsk {
    let project = program_then_command("{tool}");
    let preview = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let change_set = project.keep("preview.jsonl", &preview.stdout);
    let change_set = change_set.display().to_string();

    let gate = project.gate();
    let mut lusid = project.start(
        &["apply", MACHINE, "--change-set", &change_set, "--json"],
        &[gate.hold_at(AT_THE_ASK)],
    );
    let held = gate.held();
    let (watched, run) = read_to(&mut lusid, AT_THE_ASK);
    AtItsAsk {
        project,
        lusid,
        watched,
        run,
        held,
        _gate: gate,
    }
}

/// The final event among `lines`, the lines of a stream.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn final_event(lines: &[String]) -> RunEnding {
    let last = lines.last().expect("the stream holds a line");
    let last: Sequenced = serde_json::from_str(last).expect("a line is an event");
    match last.event {
        AppUpdate::RunEnded(ending) => ending,
        other => panic!("the stream ended on {other:?}"),
    }
}

/// The terminal UI's stand-in attaches as a front end that answers, reads
/// the run as far as its ask, and says yes to it. The run applies the
/// change the preview could not know, and the `lusid` that started the run
/// under `--json` exits 0.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn an_apply_held_to_a_change_set_with_a_front_end_attached_that_answers_yes_applies_the_unknown_s_change_and_succeeds()
 {
    let AtItsAsk {
        project,
        lusid,
        watched,
        run,
        held,
        _gate,
    } = held_at_its_ask();

    let mut front_end = project.attach_answering(&run);
    let followed = front_end.stdout.take().expect("the front end's stdout");
    let (followed, read) = lines_to(BufReader::new(followed), AT_THE_ASK);
    // The answer holds the token of the ask the front end read.
    let ask: Sequenced =
        serde_json::from_str(read.last().expect("the ask's line")).expect("a line is an event");
    let AppUpdate::EpochReady { token, .. } = ask.event else {
        panic!("the front end read as far as {:?}", ask.event);
    };
    let yes = lusid_apply_stdio::AskAnswer {
        token,
        action: lusid_apply_stdio::AckAction::Apply,
    };
    let yes = format!(
        "{}\n",
        serde_json::to_string(&yes).expect("an answer encodes")
    );
    let stdin = front_end.stdin.as_mut().expect("the front end's stdin");
    stdin.write_all(yes.as_bytes()).expect("write the answer");
    stdin.flush().expect("flush the answer");
    drop(held);

    let rest = lines_to_the_end(watched);
    assert_eq!(
        final_event(&rest),
        RunEnding::Succeeded { had_changes: true },
        "{rest:?}"
    );
    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(0), "{lusid}");
    assert!(
        project.target().join("installed").is_file(),
        "the command's change is applied"
    );
    // The front end read the same ending through the record.
    assert_eq!(
        final_event(&lines_to_the_end(followed)),
        RunEnding::Succeeded { had_changes: true }
    );
    let front_end = wait_for(front_end);
    assert_eq!(front_end.code, Some(0), "{front_end}");
}

/// Three front ends follow the run through `lusid`, and none of them can
/// answer: one under `--json` from the run's start, one under `--json` from
/// a point, and one that prints the plain log. The `lusid` that started the
/// run reads it under `--json` too. So nobody is there when the run asks:
/// it ends as one that needs approval, each `lusid` exits 4, and nothing of
/// the asked epoch is applied.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn the_plain_log_and_json_attached_from_the_start_or_from_a_point_are_not_someone_there_and_the_run_needs_approval_with_exit_4()
 {
    let AtItsAsk {
        project,
        lusid,
        watched,
        run,
        held,
        _gate,
    } = held_at_its_ask();

    let (from_the_start, stdout) = attach(&project, &run, &[]);
    let (from_the_start_stdout, _) = lines_to(stdout, AT_THE_ASK);
    let (from_a_point, stdout) = attach(&project, &run, &["--from", "5"]);
    let (from_a_point_stdout, _) = lines_to(stdout, AT_THE_ASK);
    // The plain log has the ask on stderr, as its `[epoch N ready]` line.
    let mut plain = project.start(&["runs", MACHINE, &run], &[]);
    let log = plain.stderr.take().expect("lusid's stderr is a pipe");
    let log = within_budget("the plain log to print the ask", move || {
        let mut log = BufReader::new(log);
        loop {
            let mut line = String::new();
            let read = log.read_line(&mut line).expect("read lusid's stderr");
            assert_ne!(read, 0, "the plain log ended before the ask");
            if line.contains("[epoch 4 ready]") {
                return log;
            }
        }
    });
    drop(held);

    let rest = lines_to_the_end(watched);
    let RunEnding::NeedsApproval {
        resource_epoch,
        ask,
        ..
    } = final_event(&rest)
    else {
        panic!("the run ended as {:?}", final_event(&rest));
    };
    assert_eq!(resource_epoch, ASKED);
    assert_eq!(ask, lusid_apply_stdio::EpochAsk::Unknown);
    let lusid = wait_for(lusid);
    assert_eq!(lusid.code, Some(4), "{lusid}");
    assert!(
        !project.target().join("installed").exists(),
        "no operation of the asked epoch ran"
    );

    for stdout in [from_the_start_stdout, from_a_point_stdout] {
        assert!(matches!(
            final_event(&lines_to_the_end(stdout)),
            RunEnding::NeedsApproval { .. }
        ));
    }
    let rest_of_the_log = within_budget("the plain log to end", move || {
        let mut log = log;
        let mut rest = String::new();
        log.read_to_string(&mut rest).expect("read lusid's stderr");
        rest
    });
    assert!(
        rest_of_the_log.contains("run needs approval at epoch 4"),
        "{rest_of_the_log}"
    );
    for front_end in [from_the_start, from_a_point, plain] {
        let front_end = wait_for(front_end);
        assert_eq!(front_end.code, Some(4), "{front_end}");
    }
}

/// Start `lusid runs <machine> <run> --cancel` over the held run `run`,
/// and return it once it has told the run to stop, with the rest of its
/// stderr. lusid says so once its worker has written the cancel: no clock
/// says when a cancel is written.
fn tell_to_stop(project: &ScratchProject, run: &str) -> (Child, BufReader<ChildStderr>) {
    let mut canceler = project.start(&["runs", MACHINE, run, "--cancel"], &[]);
    let log = BufReader::new(canceler.stderr.take().expect("lusid's stderr is a pipe"));
    let told = format!("told the run {run} to stop");
    let log = within_budget("lusid to tell the run to stop", move || {
        let mut log = log;
        loop {
            let mut line = String::new();
            let read = log.read_line(&mut line).expect("read lusid's stderr");
            assert_ne!(read, 0, "lusid ended before it told the run to stop");
            if line.contains(&told) {
                return log;
            }
        }
    });
    (canceler, log)
}

/// A person stops a run with `lusid runs <machine> <run> --cancel`: the
/// run is told to stop, which lusid says once the cancel is written, and
/// then followed to its end. Held before its probes, the run makes none
/// once it is let go, and ends as aborted, as the `lusid` that started it
/// and the one that canceled it both say. A cancel of the run once it
/// has ended is refused by its name.
#[test]
fn lusid_runs_with_cancel_cancels_a_held_run_which_ends_as_aborted_once_let_go() {
    let held = held_at(one_directory_project(), BEFORE_THE_PROBES);
    let (project, run) = (&held.project, &held.run);

    let (mut canceler, mut log) = tell_to_stop(project, run);
    assert!(!project.target().exists(), "nothing is made yet");

    drop(held.held);
    let lusid = over(project, held.watched, held.lusid);
    assert_eq!(lusid.code, Some(130), "{lusid}");
    assert!(!project.target().exists(), "the run made nothing");
    let last = lines_of(&project.only_record_file())
        .pop()
        .expect("the record holds a line");
    assert_eq!(
        serde_json::to_value(&last.event).expect("an event is JSON"),
        json!({ "RunEnded": { "Aborted": {
            "resource_epoch": 0,
            "at": "Probes",
            "by": "Cancel",
        } } }),
    );

    // The lusid that canceled followed the run to its end, and exits as
    // the run ended.
    let (followed, status) = within_budget("the lusid that canceled to end", move || {
        let mut followed = String::new();
        log.read_to_string(&mut followed)
            .expect("read lusid's stderr");
        (followed, canceler.wait().expect("wait on lusid"))
    });
    assert_eq!(status.code(), Some(130), "{followed}");
    assert!(
        followed.contains("run aborted at epoch 1, before its probes: it was canceled"),
        "{followed}"
    );

    // The run has ended: a cancel of it is refused by its name, and its
    // record is as it was.
    let record = fs::read_to_string(project.only_record_file()).expect("read the record");
    let again = project.lusid(&["runs", MACHINE, run, "--cancel"]);
    assert_eq!(again.code, Some(1), "{again}");
    assert!(
        again.stderr.contains(&format!(
            "the run {run} of machine {MACHINE:?} is over, so nothing was canceled"
        )),
        "{again}"
    );
    assert_eq!(
        fs::read_to_string(project.only_record_file()).expect("read the record"),
        record
    );
}

/// A plan of one item, `conf`: the directory at `target`, whose change
/// fires a handler that runs `command`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn directory_with_a_handler_plan(target: &Path, command: &str) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "conf"
    params:
      state: "present"
      path: "{}"
    on_change:
      - module: "@operation/command"
        params:
          command: "{command}"
"#,
        target.display()
    )
}

/// The event that says an operation has ended. A run of
/// [`directory_with_a_handler_plan`] held at its first stands between its
/// change and the handler the change fires.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const AFTER_THE_CHANGE: &str = "OperationApplyComplete";

/// The line of the plain log that says the run leaves the handler of
/// `conf` owed.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const LEFT_OWED: &str = "[left owed] the on_change of conf";

/// A project of [`directory_with_a_handler_plan`] whose one apply was
/// canceled between its change and the handler the change fires, with
/// the run's name: the change was made and the handler never ran. The
/// `lusid` that canceled it followed its record to its end, and named the
/// handler as owed.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn canceled_between_the_change_and_its_handler() -> (ScratchProject, String) {
    let project = ScratchProject::new();
    let reloaded = project.target().join("reloaded");
    project.write_plan(&directory_with_a_handler_plan(
        &project.target(),
        &format!("touch {}", reloaded.display()),
    ));
    let HeldRun {
        project,
        lusid,
        watched,
        run,
        held,
        _gate,
    } = held_at(project, AFTER_THE_CHANGE);

    let (mut canceler, mut log) = tell_to_stop(&project, &run);
    drop(held);
    let lusid = over(&project, watched, lusid);
    assert_eq!(lusid.code, Some(130), "{lusid}");
    assert!(project.target().is_dir(), "the change was made");
    assert!(!reloaded.exists(), "the handler never ran");
    let (followed, _) = within_budget("the lusid that canceled to end", move || {
        let mut followed = String::new();
        log.read_to_string(&mut followed)
            .expect("read lusid's stderr");
        (followed, canceler.wait().expect("wait on lusid"))
    });
    assert!(followed.contains(LEFT_OWED), "{followed}");
    (project, run)
}

/// A run is canceled between its change and the handler the change
/// fires. The plain log of its record names the handler as owed, as its
/// last line of the run, after the final event's. So does the plain log
/// of a record that holds no final event, as a killed worker leaves one,
/// after the line that says the run did not end.
// Rests on an `on_change`, which a plan for Windows takes none of: no
// operation is for it yet.
#[cfg(unix)]
#[test]
fn the_plain_log_of_the_record_of_a_run_stopped_between_a_change_and_its_handler_names_the_handler_as_owed()
 {
    let (project, run) = canceled_between_the_change_and_its_handler();
    let (project, run) = (&project, &run);

    let shown = project.lusid(&["runs", MACHINE, run]);
    assert_eq!(shown.code, Some(130), "{shown}");
    let log: Vec<&str> = shown.stderr.lines().collect();
    let at = |line: &str| log.iter().position(|said| *said == line);
    let owed = at("[owed] the on_change of conf").expect("the handler came to be owed");
    let ended = at(final_line(&shown)).expect("the final event's line");
    let left = at(LEFT_OWED).expect("the run leaves the handler owed");
    assert!(owed < ended && ended + 1 == left, "{shown}");
    assert!(
        !shown.stderr.contains("[settled]"),
        "no handler was settled: {shown}"
    );

    // The record of a worker killed there: this run's, less its final
    // event.
    let killed = "20991231-235959-000-apply";
    let record = fs::read_to_string(project.only_record_file()).expect("read the record");
    let (whole, _) = record
        .trim_end()
        .rsplit_once('\n')
        .expect("the record has lines");
    project.write_record(killed, &format!("{whole}\n"));
    let shown = project.lusid(&["runs", MACHINE, killed]);
    assert_eq!(shown.code, Some(1), "{shown}");
    let log: Vec<&str> = shown.stderr.lines().collect();
    let at = |line: &str| log.iter().position(|said| *said == line);
    let did_not_end = at(final_line(&shown)).expect("the line of a run that did not end");
    assert_eq!(
        final_line(&shown),
        "run did not end: its record holds no final event"
    );
    assert_eq!(at(LEFT_OWED), Some(did_not_end + 1), "{shown}");
}

/// Over the record of that run, the events tool names the handler as
/// owed in `ended`, from the record's start and from a cursor past the
/// event that said it, and each of the two events of what is owed is an
/// entry that names its items. A cancel tool that finds the run over
/// names it too.
// Rests on an `on_change`, which a plan for Windows takes none of: no
// operation is for it yet.
#[cfg(unix)]
#[test]
fn the_events_tool_and_a_cancel_tool_over_the_record_of_a_run_stopped_between_a_change_and_its_handler_name_the_handler_as_owed()
 {
    let (project, run) = canceled_between_the_change_and_its_handler();
    let lines = lines_of(&project.only_record_file());
    let owed_at = lines
        .iter()
        .position(|line| matches!(line.event, AppUpdate::HandlersOwed { .. }))
        .expect("the record says the handler is owed") as u64;
    let past_it = owed_at + 2;

    let ((whole, from_past_it), server) = project.mcp(&["mcp"], async |client| {
        (
            run_events(client, MACHINE, &run, 0).await,
            run_events(client, MACHINE, &run, past_it).await,
        )
    });

    assert_eq!(server.code, Some(0), "{server}");
    let whole = value(&whole);
    let entries = whole["events"].as_array().expect("events is an array");
    let owed = entries
        .iter()
        .find(|entry| entry["event"] == "HandlersOwed")
        .expect("an entry of the event");
    assert_eq!(owed["seq"], owed_at, "{server}");
    assert_eq!(owed["items"], json!(["conf"]), "{server}");
    assert!(
        !entries
            .iter()
            .any(|entry| entry["event"] == "HandlersSettled"),
        "no handler was settled: {server}"
    );
    for result in [whole, value(&from_past_it)] {
        let ended = &result["ended"];
        assert_eq!(ended["how"], "aborted", "{server}");
        assert_eq!(ended["owed"], json!(["conf"]), "{server}");
        assert_eq!(ended["owed_cut"], Value::Null, "{server}");
    }
    let first = &value(&from_past_it)["events"][0];
    assert_eq!(first["seq"], past_it, "{server}");

    // A cancel tool finds the run over, tells it nothing, and returns what
    // it leaves owed as the events tool does.
    let person = Person::who_answers(yes_to_both());
    let (over, server) =
        project.mcp_asking(&person, &[], async |client| run_cancel(client, &run).await);
    assert_eq!(server.code, Some(0), "{server}");
    let over = value(&over);
    assert_eq!(over["told"], false, "{over}");
    assert_eq!(over["ended"]["how"], "aborted", "{over}");
    assert_eq!(over["owed"], json!(["conf"]), "{over}");
    assert_eq!(over["owed_cut"], Value::Null, "{over}");
}

/// A live run's plain log says the same: a handler that failed stays
/// owed, and one that ran to a good end is settled and not left.
// Rests on an `on_change`, which a plan for Windows takes none of: no
// operation is for it yet.
#[cfg(unix)]
#[test]
fn the_plain_log_of_a_live_run_names_a_handler_that_failed_as_left_owed_and_one_that_ran_as_settled()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_with_a_handler_plan(&project.target(), "false"));
    let failed = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(failed.code, Some(1), "{failed}");
    assert!(
        final_line(&failed).starts_with("run failed (operation): "),
        "{failed}"
    );
    assert!(
        failed.stderr.lines().any(|line| line == LEFT_OWED),
        "{failed}"
    );

    let project = ScratchProject::new();
    project.write_plan(&directory_with_a_handler_plan(&project.target(), "true"));
    let fired = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(fired.code, Some(0), "{fired}");
    let said = |line: &str| fired.stderr.lines().any(|said| said == line);
    assert!(said("[owed] the on_change of conf"), "{fired}");
    assert!(said("[settled] the on_change of conf"), "{fired}");
    assert!(!fired.stderr.contains("[left owed]"), "{fired}");
}

/// The plain log of an apply under `--yes` after one that left a handler
/// owed: it says what it carried in, with the run that left it, and
/// fires it. Where the handler fails again the log still reads to its
/// end, and names the handler as left owed. An apply that cannot read the
/// record before it says so on a line of its own, and fires nothing.
// Rests on an `on_change`, which a plan for Windows takes none of: no
// operation is for it yet.
#[cfg(unix)]
#[test]
fn the_plain_log_of_an_apply_names_what_it_carried_in_and_fires_it_and_names_a_record_it_could_not_read()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_with_a_handler_plan(&project.target(), "false"));
    let first = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(first.code, Some(1), "{first}");
    let (left_by, _) = project.records().remove(0);
    let carried_in = format!("[carried in] the on_change of conf (left owed by the run {left_by})");

    // The handler fails again: no atom changes, and the log reads on.
    let again = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(again.code, Some(1), "{again}");
    let said = |run: &Run, line: &str| run.stderr.lines().any(|said| said == line);
    assert!(said(&again, &carried_in), "{again}");
    assert!(
        final_line(&again).starts_with("run failed (operation): "),
        "{again}"
    );
    assert!(said(&again, LEFT_OWED), "{again}");

    // The plan's handler of today is the one that fires.
    let marker = project.target().join("reloaded");
    let reloads = format!("touch {}", marker.display());
    project.write_plan(&directory_with_a_handler_plan(&project.target(), &reloads));
    let fired = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(fired.code, Some(0), "{fired}");
    assert!(said(&fired, &carried_in), "{fired}");
    assert!(said(&fired, "[settled] the on_change of conf"), "{fired}");
    assert!(!fired.stderr.contains("[left owed]"), "{fired}");
    assert!(marker.exists(), "{fired}");

    // A record of another stream version is named, and nothing fires.
    let project = ScratchProject::new();
    project.write_plan(&directory_with_a_handler_plan(&project.target(), "false"));
    let first = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(first.code, Some(1), "{first}");
    let (left_by, record) = project.records().remove(0);
    let version = lusid_apply_stdio::STREAM_VERSION;
    let this = format!(r#""StreamVersion":{{"version":{version}}}"#);
    let before = format!(r#""StreamVersion":{{"version":{}}}"#, version - 1);
    assert!(record.contains(&this), "{record}");
    std::fs::write(
        project.only_record_file(),
        record.replacen(&this, &before, 1),
    )
    .expect("write the record");
    let unread = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(unread.code, Some(0), "{unread}");
    let not_read = format!(
        "[not read] the record of the run {left_by}, for what it left owed: it is of stream \
         version {}, and this worker reads version {version}. Nothing is carried in \
         from it, and what it left owed is forgotten",
        version - 1
    );
    assert!(said(&unread, &not_read), "{unread}");
    assert!(!unread.stderr.contains("[carried in]"), "{unread}");
    assert!(!unread.stderr.contains("[op]"), "{unread}");
}

/// What only a build for Windows does with a run it starts: take a
/// Ctrl-C at the console as a person's stop, start its worker outside
/// the job `lusid` is in, and hand that worker no handle `lusid` was
/// started with.
// Rests on a console, on a job and on a handle that is inherited, which
// Windows alone has.
#[cfg(windows)]
mod on_windows {
    use std::{
        io::Read,
        os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    };

    use windows_sys::Win32::{
        Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation},
        System::{
            Console::{
                AttachConsole, CTRL_C_EVENT, FreeConsole, GenerateConsoleCtrlEvent,
                SetConsoleCtrlHandler,
            },
            JobObjects::{
                AssignProcessToJobObject, CreateJobObjectW, IsProcessInJob,
                JOB_OBJECT_LIMIT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
                JobObjectExtendedLimitInformation, SetInformationJobObject,
            },
            Threading::{GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };

    use super::*;

    /// A process on Windows takes every handle of its starter's that is
    /// marked to be inherited, so `lusid` holds whatever its starter did,
    /// beyond its own three streams: an SSH session's shell hands it the
    /// session's own. The worker of a run takes none of them, so whoever
    /// reads the far end of one reads its end once `lusid` has gone,
    /// while the run is still held.
    #[test]
    fn a_handle_lusid_was_started_with_beyond_its_streams_is_closed_once_lusid_is_ended_while_the_run_it_started_is_held()
     {
        let (mut far_end, handed) = std::io::pipe().expect("make a pipe");
        // SAFETY: the handle is open, and the call changes one flag of
        // it.
        let marked = unsafe {
            SetHandleInformation(
                handed.as_raw_handle(),
                HANDLE_FLAG_INHERIT,
                HANDLE_FLAG_INHERIT,
            )
        };
        assert_ne!(marked, 0, "{}", std::io::Error::last_os_error());
        let project = no_item_project();
        let gate = project.gate();
        let mut lusid = project.start(
            &["apply", MACHINE, "--yes"],
            &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
        );
        // `lusid` holds its copy from its start. This is the test's own.
        drop(handed);
        let held = gate.held();

        lusid.kill().expect("end lusid");
        lusid.wait().expect("wait on lusid");

        let read = within_budget("the handle lusid was started with to close", move || {
            let mut read = Vec::new();
            far_end.read_to_end(&mut read).map(|_| read)
        });
        assert_eq!(read.expect("read the pipe to its end"), b"");
        let record = project.only_record_file();
        assert!(in_flight(&record), "the run's worker lives on, held");

        drop(held);
        wait_until_over(&record);
        assert_ended_with_nothing_changed(&project);
    }

    /// Leave the suite's console for the one the process `process` is
    /// on, and take no Ctrl-C here, as OpenSSH for Windows does for a
    /// session with a terminal (`contrib/win32/win32compat/shell-host.c`,
    /// v10.4.0.0). So nothing of the suite's is on the console a Ctrl-C
    /// then goes to.
    fn join_the_console_of(process: u32) {
        let failed = || std::io::Error::last_os_error();
        // SAFETY: each call takes numbers alone. The test is one process
        // of its own under nextest, so the console it leaves is its own
        // to leave.
        unsafe {
            assert_ne!(FreeConsole(), 0, "leave this console: {}", failed());
            assert_ne!(AttachConsole(process), 0, "join its console: {}", failed());
            assert_ne!(
                SetConsoleCtrlHandler(None, 1),
                0,
                "take no Ctrl-C here: {}",
                failed()
            );
        }
    }

    /// Send a Ctrl-C at the console this test is on, as the key does
    /// there: to every process on that console.
    fn send_a_ctrl_c() {
        // SAFETY: the call takes numbers alone.
        let sent = unsafe { GenerateConsoleCtrlEvent(CTRL_C_EVENT, 0) };
        assert_ne!(
            sent,
            0,
            "send the Ctrl-C: {}",
            std::io::Error::last_os_error()
        );
    }

    /// An apply of one directory's plan under `--json`, held before its
    /// probes, whose `lusid` is on a console of its own and was sent a
    /// Ctrl-C there, as the key sends it. `lusid` has said that it told
    /// the run to stop, and this test is still on that console.
    struct StoppedAtItsConsole {
        project: ScratchProject,
        lusid: Child,
        /// The rest of `lusid`'s stderr, after the line that says so.
        log: BufReader<ChildStderr>,
        /// What `lusid` wrote on stderr as far as that line.
        said: String,
        /// What reads the rest of `lusid`'s stdout to its end, so that
        /// `lusid` never waits on a pipe nobody reads.
        watched: std::thread::JoinHandle<Vec<String>>,
        held: crate::harness::Held,
        _gate: Gate,
    }

    fn stopped_at_its_console() -> StoppedAtItsConsole {
        let project = one_directory_project();
        let gate = project.gate();
        // A Ctrl-C that this test's own starter turned off would be off
        // in what it starts too: it is on from here.
        // SAFETY: the call takes numbers alone.
        let on = unsafe { SetConsoleCtrlHandler(None, 0) };
        assert_ne!(
            on,
            0,
            "take a Ctrl-C here: {}",
            std::io::Error::last_os_error()
        );
        let mut lusid = project.start_on_a_console_of_its_own(
            &["apply", MACHINE, "--yes", "--json"],
            &[gate.hold_at(BEFORE_THE_PROBES)],
        );
        let held = gate.held();
        // `lusid` has passed the held event on, so it watches the run and
        // has started the worker that reads it.
        let (watched, _run) = read_to(&mut lusid, BEFORE_THE_PROBES);
        let watched = std::thread::spawn(move || lines_to_the_end(watched));

        join_the_console_of(lusid.id());
        send_a_ctrl_c();
        let log = BufReader::new(lusid.stderr.take().expect("lusid's stderr is a pipe"));
        let (log, said) = read_until(log, CTRL_C_TOLD);
        StoppedAtItsConsole {
            project,
            lusid,
            log,
            said,
            watched,
            held,
            _gate: gate,
        }
    }

    /// The final event of the stream `lusid --json` passed on, which
    /// `watched` read to its end.
    fn passed_on(watched: std::thread::JoinHandle<Vec<String>>) -> Value {
        let lines = watched.join().expect("lusid's stdout was read");
        let last = lines.last().expect("the stream holds a line");
        let last: Sequenced = serde_json::from_str(last).expect("a line is an event");
        serde_json::to_value(&last.event).expect("an event is JSON")
    }

    /// The run was held before its probes, so it made none and nothing
    /// was changed: it ended as aborted there, by a cancel.
    fn aborted_before_its_probes() -> Value {
        json!({ "RunEnded": { "Aborted": {
            "resource_epoch": 0,
            "at": "Probes",
            "by": "Cancel",
        } } })
    }

    /// Ctrl-C on a `lusid` that watches a run it started is a person's
    /// stop, as on Linux and on a Mac: the first one tells the run to
    /// stop, by a cancel on the run's road, since no signal reaches a
    /// worker that has left the console. `lusid` stays on the run to its
    /// end and exits as the run ended. The worker that writes the cancel
    /// and the one that reads the run for `lusid` take no Ctrl-C at that
    /// console, so neither is ended by it.
    #[test]
    fn the_first_ctrl_c_at_the_console_of_a_lusid_that_watches_a_held_run_it_started_cancels_the_run_and_lusid_stays_to_its_end_and_exits_130()
     {
        let StoppedAtItsConsole {
            project,
            lusid,
            log,
            said,
            watched,
            held,
            _gate,
        } = stopped_at_its_console();
        assert!(!said.contains("left the run"), "{said}");
        let record = project.only_record_file();
        assert!(in_flight(&record), "the run is held still");

        drop(held);
        let (rest, code) = ended(lusid, log);

        assert_eq!(code, Some(130), "{said}{rest}");
        assert!(!rest.contains("left the run"), "{rest}");
        wait_until_over(&record);
        assert_eq!(final_event_of(&project), aborted_before_its_probes());
        assert_eq!(passed_on(watched), aborted_before_its_probes());
        assert!(!project.target().exists(), "the run made nothing");
    }

    /// A second Ctrl-C while the run is stopping leaves the run, as a
    /// front end that goes away: `lusid` exits 6 and names the run and
    /// the command that comes back to it, and the run stops all the
    /// same once it is let go.
    #[test]
    fn a_second_ctrl_c_at_the_console_while_the_run_is_stopping_leaves_the_run_with_exit_6_and_the_run_still_ends_as_aborted()
     {
        let StoppedAtItsConsole {
            project,
            lusid,
            log,
            said: _,
            watched,
            held,
            _gate,
        } = stopped_at_its_console();
        let record = project.only_record_file();
        let run = run_of(&record);

        send_a_ctrl_c();
        let (rest, code) = ended(lusid, log);

        assert_eq!(code, Some(6), "{rest}");
        let left = format!("left the run {run} of {MACHINE} in flight (lusid was ended by Ctrl-C)");
        assert!(rest.contains(&left), "{rest}");
        let comes_back =
            format!("`lusid runs {MACHINE} {run}` follows it, and with `--cancel` stops it.");
        assert!(rest.contains(&comes_back), "{rest}");
        assert!(in_flight(&record), "the run stands where it was held");
        drop(watched);

        drop(held);
        wait_until_over(&record);
        assert_eq!(final_event_of(&project), aborted_before_its_probes());
        assert!(!project.target().exists(), "the run made nothing");
    }

    /// A job with no limit but that a process whose start asks to leave
    /// it may, with this test in it: what the test starts is in the job.
    fn a_job_that_lets_a_start_leave_with_this_test_in_it() -> OwnedHandle {
        let failed = || std::io::Error::last_os_error();
        // SAFETY: both null pointers are allowed, for the default
        // security and for a job with no name.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        assert!(!job.is_null(), "make a job: {}", failed());
        // SAFETY: the call succeeded, so `job` is an open handle that
        // nothing else owns.
        let job = unsafe { OwnedHandle::from_raw_handle(job) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
        let size = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>())
            .expect("a job's limits are a few words");
        // SAFETY: the job's handle is open, and `limits` is of the type
        // the class names and of the size given, and lives through the
        // call.
        let set = unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size,
            )
        };
        assert_ne!(set, 0, "set the job's limits: {}", failed());
        // SAFETY: both handles are open.
        let joined = unsafe { AssignProcessToJobObject(job.as_raw_handle(), GetCurrentProcess()) };
        assert_ne!(joined, 0, "join the job: {}", failed());
        job
    }

    /// Whether the process `process` is a handle to is in `job`.
    fn is_in(job: &OwnedHandle, process: HANDLE) -> bool {
        let mut in_it = 0;
        // SAFETY: both handles are open, and `in_it` lives through the
        // call, which writes it.
        let asked = unsafe { IsProcessInJob(process, job.as_raw_handle(), &mut in_it) };
        assert_ne!(
            asked,
            0,
            "ask of the job: {}",
            std::io::Error::last_os_error()
        );
        in_it != 0
    }

    /// A job ends its processes together where its maker says so, as
    /// the one OpenSSH for Windows starts a session in does once the
    /// session's command has ended. `lusid` starts the worker of a run
    /// outside a job that lets a start leave it, so the run does not end
    /// with what started `lusid`.
    #[test]
    fn the_worker_of_a_run_is_started_outside_a_job_that_lets_a_start_leave_it_and_its_lusid_is_in_that_job()
     {
        let job = a_job_that_lets_a_start_leave_with_this_test_in_it();
        let project = no_item_project();
        let gate = project.gate();
        // A `lusid` whose reader has gone names its worker's process as
        // it leaves the run.
        let lusid = project.start_with_no_reader_of(
            Unread::Stdout,
            &["apply", MACHINE, "--yes", "--json"],
            &[gate.hold_at(ONCE_THE_PLAN_IS_READ)],
        );
        // Asked while `lusid` lives: it leaves its run at its first line.
        assert!(is_in(&job, lusid.as_raw_handle()), "lusid is in the job");
        let held = gate.held();

        let lusid = wait_for(lusid);
        assert_eq!(lusid.code, Some(6), "{lusid}");
        let named = "it goes on with nobody watching, as process ";
        let (_, after) = lusid
            .stderr
            .split_once(named)
            .expect("lusid names the worker");
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        let worker: u32 = digits.parse().expect("a process id");
        // SAFETY: the call takes numbers alone.
        let opened = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, worker) };
        assert!(
            !opened.is_null(),
            "open the run's worker, which is held: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: the call succeeded, so `opened` is an open handle that
        // nothing else owns.
        let opened = unsafe { OwnedHandle::from_raw_handle(opened) };
        assert!(
            !is_in(&job, opened.as_raw_handle()),
            "the run's worker is outside the job: {lusid}"
        );

        let record = project.only_record_file();
        drop(held);
        wait_until_over(&record);
        assert_ended_with_nothing_changed(&project);
    }
}
