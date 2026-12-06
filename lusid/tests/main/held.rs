//! A run outlives its watcher: once a run on this machine has started, it
//! goes to its end whatever becomes of the `lusid` that started it.
//!
//! Each test here holds a run at a named event, takes its watcher away
//! there, lets the run go and waits for its end, with no wait on a clock:
//! the gate says when the run is held, and the lock a worker keeps on its
//! record says when the run is over.

use std::{
    fs,
    io::{BufRead, BufReader},
    process::{Child, ChildStdout},
};

use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};
use serde_json::{Value, json};

use lusid_apply_stdio::{AppUpdate, RunEnding, Sequenced};

use crate::harness::{
    Gate, MACHINE, ScratchProject, directory_plan, wait_for, wait_until_over, within_budget,
};
use crate::mcp::{plan_preview, value};

/// The event the tests here hold an apply at: it has found its change and
/// approved it, and has not yet made it.
const BEFORE_THE_CHANGE: &str = "OperationApplyStart";

/// A project whose plan holds one directory present, at its target.
fn one_directory_project() -> ScratchProject {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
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

/// A plan whose one command waits at `gate` and then makes the directory
/// at `target`: a run that a test keeps in flight until it lets the
/// command go.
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
      install: "cat {gate} && mkdir {target}"
"#,
        gate = gate.path().display(),
        target = target.display(),
    )
}

/// The event the tests of a waiting command hold a run at: the plan is
/// read, and nothing is probed yet. The run has lines to write once it is
/// let go, and then waits at its command.
const BEFORE_THE_PROBES: &str = "ResourcesComplete";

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
    let held = gate.held();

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

/// A terminal sends Ctrl-C and a hangup to the process group in its
/// foreground, which is the one `lusid` runs in. Neither reaches the run.
#[test]
fn sigint_and_sighup_sent_to_the_process_group_lusid_runs_in_leave_a_held_run_to_finish() {
    for signal in [Signal::SIGINT, Signal::SIGHUP] {
        let project = one_directory_project();
        let gate = project.gate();
        let mut lusid = project.start(
            &["apply", MACHINE, "--yes", "--json"],
            &[gate.hold_at(BEFORE_THE_CHANGE)],
        );
        let held = gate.held();
        let (_stdout, run) = read_to(&mut lusid, BEFORE_THE_CHANGE);

        // `lusid` leads its group, as the harness started it.
        let group = Pid::from_raw(lusid.id().try_into().expect("a process id"));
        killpg(group, signal).expect("signal lusid's process group");

        // `lusid` ends, and says which run it leaves. The run stands
        // where it was held.
        let lusid = wait_for(lusid);
        assert_eq!(lusid.code, Some(6), "{signal}: {lusid}");
        assert!(
            lusid
                .stderr
                .contains(&format!("left the run {run} of {MACHINE} in flight")),
            "{signal}: {lusid}"
        );
        assert!(lusid.stderr.contains(signal.as_str()), "{signal}: {lusid}");
        assert!(!project.target().exists(), "{signal}: nothing is made yet");
        let record = project.only_record_file();

        drop(held);
        wait_until_over(&record);

        assert_finished(&project);
    }
}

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
    assert!(said.contains(&format!("`lusid runs {MACHINE} {run}` shows it")));
    // The process it names is the worker's: the one that holds the record.
    let process: u32 = said
        .split("as process ")
        .nth(1)
        .and_then(|rest| rest.split(',').next())
        .and_then(|process| process.parse().ok())
        .unwrap_or_else(|| panic!("the line names the worker's process: {said}"));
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
