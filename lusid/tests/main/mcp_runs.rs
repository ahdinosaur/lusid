//! The two tools of `lusid mcp` that read what a machine has run:
//! `runs_list`, the history of its runs, and `run_events`, one run's events
//! from a cursor. Each test leaves a run's record on the scratch machine
//! with the `lusid` binary, then starts the server and reads it with a
//! client.
//!
//! The test of a run in flight is in `held.rs`, with the tests that hold a
//! run.

use std::fs;

use rmcp::model::CallToolResult;
use serde_json::{Value, json};

use lusid_apply_stdio::{AppUpdate, Sequenced};

use crate::approved_apply::{chain_project, previewed};
use crate::harness::{
    FAILING_PROBE_PLAN, MACHINE, McpClient, PLAN_NAME, Run, ScratchProject, directory_plan,
};
use crate::mcp::{MAX_LIST_BYTES, call_with, directories_plan, text, value};

/// Call the history tool for `machine`.
pub(crate) async fn runs_list(client: &McpClient, machine: &str) -> CallToolResult {
    call_with(client, "runs_list", json!({ "machine": machine })).await
}

/// Call the history tool for `machine`, for the runs before the run
/// `before`.
async fn runs_list_before(client: &McpClient, machine: &str, before: &str) -> CallToolResult {
    let arguments = json!({ "machine": machine, "before": before });
    call_with(client, "runs_list", arguments).await
}

/// Call the events tool for the run `run` of `machine`, from the cursor
/// `from`.
pub(crate) async fn run_events(
    client: &McpClient,
    machine: &str,
    run: &str,
    from: u64,
) -> CallToolResult {
    let arguments = json!({ "machine": machine, "run": run, "from": from });
    call_with(client, "run_events", arguments).await
}

/// Every result of the events tool for the run `run` of the project's
/// machine: asked from 0, and then from each cursor it returns, until a
/// result says that the run ended and that its list is whole.
pub(crate) fn every_result(project: &ScratchProject, run: &str) -> Vec<Value> {
    every_result_and_the_server(project, run, &["mcp"]).0
}

/// As [`every_result`], of a server started with `args`, with the server's
/// run: at the log level `info` its stderr holds the log of each worker it
/// started.
fn every_result_and_the_server(
    project: &ScratchProject,
    run: &str,
    args: &[&str],
) -> (Vec<Value>, Run) {
    let (results, server) = project.mcp(args, async |client| {
        let mut results = Vec::new();
        let mut from = 0;
        loop {
            let result = value(&run_events(client, MACHINE, run, from).await).clone();
            let next = result["next"].as_u64().expect("a result has its cursor");
            let last = result["cut"].is_null() && !result["ended"].is_null();
            assert!(
                last || next > from,
                "the cursor moves on while there is more: {result}"
            );
            from = next;
            results.push(result);
            if last {
                return results;
            }
        }
    });
    assert_eq!(server.code, Some(0), "{server}");
    (results, server)
}

/// The entries of `results`, in order.
fn entries(results: &[Value]) -> Vec<&Value> {
    results
        .iter()
        .flat_map(|result| result["events"].as_array().expect("events is an array"))
        .collect()
}

/// The name and the lines of the one record a worker of `project` kept,
/// each line as JSON.
fn only_record(project: &ScratchProject) -> (String, Vec<Value>) {
    let mut records = project.records();
    assert_eq!(records.len(), 1, "one record: {records:?}");
    let (run, text) = records.remove(0);
    let lines = text
        .lines()
        .map(|line| serde_json::from_str(line).expect("a record's line is JSON"))
        .collect();
    (run, lines)
}

/// The name of the event the record's line `line` holds.
fn event_name(line: &Value) -> &str {
    let event = line["event"].as_object().expect("an event is an object");
    event.keys().next().expect("an event has its name")
}

/// Hold that `entries` are the lines of a record, `lines`, none missing
/// and none twice: each entry stands for the line of its `seq`, under that
/// line's own event name and time, but an `OperationOutput`, which stands
/// for each chunk an operation printed from its `seq` through its
/// `through`, and for each word of what the stream left out of them.
fn assert_stand_for(entries: &[&Value], lines: &[Value]) {
    let mut at = 0;
    for entry in entries {
        assert_eq!(entry["seq"], at, "the next line of the record: {entry}");
        let line = &lines[at as usize];
        assert_eq!(entry["at"], line["at"], "{entry}");
        if entry["event"] == "OperationOutput" {
            let through = entry["through"]
                .as_u64()
                .expect("an output entry's last line");
            assert!(through >= at, "{entry}");
            for line in &lines[at as usize..=through as usize] {
                assert!(
                    matches!(
                        event_name(line),
                        "OperationApplyStdout"
                            | "OperationApplyStderr"
                            | "OperationApplyOutputCut"
                            | "OperationApplyOutputLeftOut"
                    ),
                    "{entry} stands for {line}"
                );
            }
            at = through + 1;
        } else {
            assert_eq!(entry["event"], event_name(line), "{entry}");
            at += 1;
        }
    }
    assert_eq!(at as usize, lines.len(), "every line of the record");
}

#[test]
fn after_an_apply_of_a_scratch_plan_the_runs_tool_lists_the_run_with_how_it_ended() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    // A second apply, which fails at a probe.
    project.write_plan(FAILING_PROBE_PLAN);
    let failed = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(failed.code, Some(1), "{failed}");
    // What the command lists, which holds each run's name and its times.
    let listed = project.lusid(&["runs", MACHINE, "--json"]);
    assert_eq!(listed.code, Some(0), "{listed}");
    let listed: Value = serde_json::from_str(&listed.stdout).expect("one JSON object");

    let (result, server) = project.mcp(&["mcp"], async |client| runs_list(client, MACHINE).await);

    assert_eq!(server.code, Some(0), "{server}");
    let result = value(&result);
    let of = |at: usize, how: Value| {
        let listed = &listed["runs"][at];
        let mut ended = json!({ "at": listed["ended"]["at"] });
        let fields = how.as_object().expect("an object").clone();
        ended.as_object_mut().expect("an object").extend(fields);
        json!({
            "run": listed["run"],
            "kind": "apply",
            "began": listed["began"],
            "plan": PLAN_NAME,
            "selection": [],
            "change_set": null,
            "ended": ended,
            "in_flight": false,
            "unread": null,
            "shortened": [],
        })
    };
    // Newest first: the apply that failed, then the one that succeeded.
    assert_eq!(
        result,
        &json!({
            "runs": [
                of(
                    0,
                    json!({ "how": "failed", "had_changes": null, "kind": "probe", "epoch": null })
                ),
                of(
                    1,
                    json!({ "how": "succeeded", "had_changes": true, "kind": null, "epoch": null })
                ),
            ],
            "cut": null,
            "next": null,
        }),
        "{server}"
    );
    for at in 0..2 {
        assert!(result["runs"][at]["run"].is_string(), "{result}");
        assert!(result["runs"][at]["began"].is_string(), "{result}");
        assert!(result["runs"][at]["ended"]["at"].is_string(), "{result}");
    }
    // A read is no run: the machine still keeps the two applies' records.
    assert_eq!(project.records().len(), 2, "{server}");
}

/// A scratch project whose machine keeps a record of more runs than one
/// result of the history tool holds: one apply's, and 240 that no run left,
/// each older than it, 80 of each kind.
fn many_records() -> ScratchProject {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    // A run makes the directory its record is kept in.
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    for at in 0..240 {
        let kind = ["apply", "preview", "parse"][at % 3];
        project.write_record(&format!("20200101-000000-{at:03}-{kind}"), "");
    }
    project
}

/// The names of the runs `lusid runs <machine> --json` lists, in its order.
fn runs_of_the_command(project: &ScratchProject) -> Vec<Value> {
    let listed = project.lusid(&["runs", MACHINE, "--json"]);
    assert_eq!(listed.code, Some(0), "{listed}");
    let listed: Value = serde_json::from_str(&listed.stdout).expect("one JSON object");
    let runs = listed["runs"].as_array().expect("an array");
    runs.iter().map(|run| run["run"].clone()).collect()
}

#[test]
fn with_more_records_than_one_result_holds_the_runs_tool_asked_before_each_cursor_to_the_end_gives_every_run_of_the_command_none_missing_and_none_twice()
 {
    let project = many_records();
    let every = runs_of_the_command(&project);
    assert_eq!(every.len(), 241);

    let (results, server) = project.mcp(&["mcp"], async |client| {
        let mut results = vec![value(&runs_list(client, MACHINE).await).clone()];
        while let Some(next) = results.last().and_then(|last| last["next"].as_str()) {
            let result = value(&runs_list_before(client, MACHINE, next).await).clone();
            results.push(result);
        }
        results
    });

    assert_eq!(server.code, Some(0), "{server}");
    assert!(
        results.len() > 1,
        "the records are over the bound of one result: {} result(s)",
        results.len()
    );
    let mut read = Vec::new();
    for result in &results {
        let runs = result["runs"].as_array().expect("an array");
        let bytes = result["runs"].to_string().len();
        assert!(bytes <= MAX_LIST_BYTES, "{bytes} bytes");
        read.extend(runs.iter().map(|run| run["run"].clone()));
    }
    assert_eq!(read, every, "{server}");
    // A read is no run.
    assert_eq!(project.records().len(), 241, "{server}");
}

#[test]
fn a_result_of_the_runs_tool_that_was_cut_says_how_to_ask_for_the_rest_and_asked_so_the_tool_goes_on_with_the_next_run()
 {
    let project = many_records();
    let every = runs_of_the_command(&project);

    let ((cut, rest), server) = project.mcp(&["mcp"], async |client| {
        let cut = value(&runs_list(client, MACHINE).await).clone();
        let next = cut["next"].as_str().expect("a cut list has its cursor");
        let rest = value(&runs_list_before(client, MACHINE, next).await).clone();
        (cut, rest)
    });

    assert_eq!(server.code, Some(0), "{server}");
    let rows = cut["runs"].as_array().expect("an array");
    assert_eq!(
        cut["cut"],
        json!({ "returned": rows.len(), "total": 241 }),
        "{server}"
    );
    // The cursor is the last run the list holds.
    assert_eq!(Some(&cut["next"]), rows.last().map(|row| &row["run"]));
    // The second list is of the runs before the cursor alone: it goes on
    // with the run after the last of the first, and counts those left.
    let left = 241 - rows.len();
    assert_eq!(rest["runs"][0]["run"], every[rows.len()], "{rest}");
    let rest_rows = rest["runs"].as_array().expect("an array");
    if rest["cut"].is_null() {
        assert_eq!(rest_rows.len(), left, "{rest}");
        assert_eq!(rest["next"], json!(null), "{rest}");
    } else {
        let returned = rest_rows.len();
        assert_eq!(rest["cut"], json!({ "returned": returned, "total": left }));
    }
}

#[test]
fn the_runs_tool_refuses_a_cursor_that_is_no_run_s_name_before_any_machine_is_reached() {
    let project = ScratchProject::new();

    let (refused, server) = project.mcp(&["mcp"], async |client| {
        // No machine is named either: the cursor is read first.
        runs_list_before(client, "nowhere", "../../etc/passwd").await
    });

    assert_eq!(server.code, Some(0), "{server}");
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    assert_eq!(
        text(&refused),
        "\"../../etc/passwd\" is no run's name: a name is a time and what the run is, \
         as 20261206-023643-123-apply",
        "{server}"
    );
}

#[test]
fn the_events_tool_asked_from_0_and_then_from_each_cursor_gives_the_record_s_events_none_missing_and_none_twice_and_each_result_says_how_the_run_ended()
 {
    let project = ScratchProject::new();
    project.write_plan(&directories_plan(&project, 150));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let (run, lines) = only_record(&project);

    let results = every_result(&project, &run);

    assert!(
        results.len() > 2,
        "the record is over the bound of one result: {} result(s)",
        results.len()
    );
    assert_stand_for(&entries(&results), &lines);
    let last = results.last().expect("a result");
    // Each result says how the run ended, whatever it left out.
    for result in &results {
        assert_eq!(result["ended"], last["ended"], "from {}", result["next"]);
    }
    let final_line = lines.last().expect("a line");
    assert_eq!(
        last["ended"],
        json!({
            "seq": lines.len() - 1,
            "at": final_line["at"],
            "how": "succeeded",
            "had_changes": true,
            "kind": null,
            "epoch": null,
            "message": null,
            "ask": null,
            "differences": [],
            "differences_cut": null,
            "owed": [],
            "owed_cut": null,
            "shortened": [],
            "told_to_stop": null,
        })
    );
    assert_eq!(last["next"], lines.len());
    assert_eq!(
        entries(&results).last().map(|entry| &entry["event"]),
        Some(&json!("RunEnded"))
    );

    // A call from the cursor the last result gave finds no more events,
    // and says how the run ended as that result did.
    let (after, server) = project.mcp(&["mcp"], async |client| {
        run_events(client, MACHINE, &run, lines.len() as u64).await
    });
    assert_eq!(server.code, Some(0), "{server}");
    assert_eq!(
        value(&after),
        &json!({ "events": [], "cut": null, "next": lines.len(), "ended": last["ended"] })
    );
}

#[test]
fn a_result_of_the_events_tool_is_within_the_bound_and_says_so_where_it_cut() {
    let project = ScratchProject::new();
    project.write_plan(&directories_plan(&project, 150));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let (run, lines) = only_record(&project);
    let (_, record) = project.records().remove(0);
    let line_bytes: Vec<usize> = record.split_inclusive('\n').map(str::len).collect();

    let results = every_result(&project, &run);

    // No operation of this plan prints, so each line is an entry.
    let mut left = lines.len();
    let bytes = |value: &Value| value.to_string().len();
    for (at, result) in results.iter().enumerate() {
        let entries = result["events"].as_array().expect("events is an array");
        let within = bytes(&result["events"]) + bytes(&result["ended"]);
        assert!(within <= MAX_LIST_BYTES, "{within} bytes: {result}");
        if entries.len() < left {
            // Each line is an entry here, so the lines left are the
            // entries left.
            assert_eq!(
                result["cut"],
                json!({ "returned": entries.len(), "lines_left": left - entries.len() }),
                "a cut list says how many entries it holds and how many lines are left"
            );
            // The entry left out first is the one the next result opens
            // with: the list would be over the bound with it and its
            // comma, or its line is past the window of the record that
            // the call read.
            let left_out = &results[at + 1]["events"][0];
            assert_eq!(left_out["seq"], result["next"], "{left_out}");
            let (first, next) = (lines.len() - left, lines.len() - left + entries.len());
            let window: usize = line_bytes[first.max(1)..=next].iter().sum();
            assert!(
                within + 1 + bytes(left_out) > MAX_LIST_BYTES || window > MAX_READ_BYTES,
                "the list is cut at its bound or at the window's: {within} bytes of entries, \
                 {window} bytes of lines"
            );
        } else {
            assert_eq!(result["cut"], Value::Null, "{result}");
        }
        left -= entries.len();
    }
    assert_eq!(left, 0, "every entry was returned");
    assert!(
        results.iter().any(|result| !result["cut"].is_null()),
        "a result was cut"
    );
}

/// The most bytes of a record's lines that one call of the events tool has
/// the worker write as its window, as `docs/reference/cli.md` gives it
/// under "A bounded result".
const MAX_READ_BYTES: usize = 96 * 1024;

/// A plan of one command that prints the numbers 1 to `lines`, each on a
/// line of its own.
fn printing_plan(lines: u32) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "noisy"
    params:
      status: "install"
      is_installed: "false"
      install: "seq 1 {lines}"
"#
    )
}

/// How many bytes each reading worker the server started says it wrote of
/// a record, in the order they were started: the number in the line each
/// logs once it has written its part.
fn bytes_each_worker_wrote(server: &Run) -> Vec<usize> {
    server
        .stderr
        .lines()
        .filter_map(|line| {
            let (before, _) = line.split_once(" bytes of the record, a part of it")?;
            let (_, bytes) = before.rsplit_once("wrote ")?;
            Some(bytes.parse().expect("the bytes are a number"))
        })
        .collect()
}

/// A read of a run's events moves no more of the record than its window:
/// each call has the worker write the version, the window and each line
/// that says how the run ended, whatever the record's length. Of this
/// run's lines those are what it carried in and the final event. So this
/// record, read a result at a time, is moved once, and each line of it
/// still stands in one entry.
#[test]
fn a_call_of_the_events_tool_over_a_record_of_many_times_one_result_s_bound_has_the_worker_write_no_more_than_its_window_and_the_lines_that_say_how_the_run_ended()
 {
    let project = ScratchProject::new();
    project.write_plan(&printing_plan(100_000));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let (run, lines) = only_record(&project);
    let (_, record) = project.records().remove(0);
    assert!(
        record.len() > 32 * MAX_LIST_BYTES,
        "the record is many times one result's bound: {} bytes",
        record.len()
    );
    let line_bytes = |at: usize| record.split_inclusive('\n').nth(at).expect("a line").len();
    let (version, final_event) = (line_bytes(0), line_bytes(lines.len() - 1));
    // What the run carried in is its third line, ahead of anything of the
    // plan, and a part holds it whatever its window.
    let carried_in = record
        .split_inclusive('\n')
        .nth(2)
        .filter(|line| line.contains("HandlersCarriedIn"))
        .expect("an apply says what it carried in")
        .len();

    let (results, server) = every_result_and_the_server(&project, &run, &["--log", "info", "mcp"]);

    // What the worker of one call wrote is bounded by the window: no line
    // of this run says how it ended but what it carried in and the final
    // event.
    let most = version + MAX_READ_BYTES + carried_in + final_event;
    let written = bytes_each_worker_wrote(&server);
    assert_eq!(
        written.len(),
        results.len(),
        "one worker for a call: {server}"
    );
    for (at, bytes) in written.iter().enumerate() {
        assert!(*bytes <= most, "call {at}: the worker wrote {bytes} bytes");
    }
    // Read to its end, the record was moved once, with the version, what
    // the run carried in and the final event once more for each call: a
    // list of this run's entries is never full, so each result ends
    // where its window does.
    let whole: usize = written.iter().sum();
    assert!(
        whole <= record.len() + results.len() * (version + carried_in + final_event),
        "{whole} bytes for a record of {}",
        record.len()
    );
    assert!(results.len() > 8, "{} results", results.len());

    // The events, none missing and none twice, a result that ends in the
    // middle of the command's output among them, and each result says how
    // the run ended.
    assert_stand_for(&entries(&results), &lines);
    let ended = &results.last().expect("a result")["ended"];
    assert_eq!(ended["how"], "succeeded");
    assert_eq!(ended["seq"], lines.len() - 1);
    for result in &results {
        assert_eq!(&result["ended"], ended, "from {}", result["next"]);
    }
    assert!(
        results.windows(2).any(|pair| {
            let last = pair[0]["events"]
                .as_array()
                .and_then(|entries| entries.last());
            last.is_some_and(|entry| entry["event"] == "OperationOutput")
                && pair[1]["events"][0]["event"] == "OperationOutput"
        }),
        "a result ended in the middle of the output"
    );
}

/// The three secrets of [`secrets_printed`]: one of seven bytes, one that
/// holds a newline, which an operation's output is cut at, and one sealed
/// as an editor leaves a file, with a last newline.
const SHORT_SECRET: &str = "Zq7Xk9w";
const CUT_SECRET: (&str, &str) = ("first-half-Kp3mVx8", "second-half-Tn6bQz4");
const ENDED_SECRET: &str = "Hw4nLs9-ended-Bv2cJx6";

/// A project with three sealed secrets, whose plan writes each to a file
/// under its target and then runs a command that prints the first two
/// files as they are, and the third in the middle of a line, without its
/// last newline. Returns it with the identity that reads the secrets.
fn secrets_printed() -> (ScratchProject, String) {
    let project = ScratchProject::new();
    let cut = format!("{}\n{}", CUT_SECRET.0, CUT_SECRET.1);
    let ended = format!("{ENDED_SECRET}\n");
    let identity =
        project.seal_secrets(&[("short", SHORT_SECRET), ("cut", &cut), ("ended", &ended)]);
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: "{target}"
  - module: "@resource/secret"
    id: "short"
    params:
      name: "short"
      path: "{target}/short"
    requires: ["dir"]
  - module: "@resource/secret"
    id: "cut"
    params:
      name: "cut"
      path: "{target}/cut"
    requires: ["dir"]
  - module: "@resource/secret"
    id: "ended"
    params:
      name: "ended"
      path: "{target}/ended"
    requires: ["dir"]
  - module: "@resource/command"
    id: "prints"
    params:
      status: "install"
      is_installed: "false"
      install: "cat {target}/short {target}/cut; echo token=$(cat {target}/ended)';'"
    requires: ["short", "cut", "ended"]
"#,
        target = project.target().display()
    ));
    (project, identity.display().to_string())
}

#[test]
fn no_result_of_the_events_tool_holds_a_staged_secret_that_an_operation_printed_however_short_and_however_the_output_cut_it()
 {
    let (project, identity) = secrets_printed();
    let applied = project.lusid(&[
        "--identity",
        &identity,
        "--no-tui",
        "apply",
        MACHINE,
        "--yes",
    ]);
    assert_eq!(applied.code, Some(0), "{applied}");
    // The secrets were staged for the run, which wrote each to its file.
    let written = |name: &str| fs::read_to_string(project.target().join(name)).expect("read it");
    assert_eq!(written("short"), SHORT_SECRET, "{applied}");
    assert_eq!(
        written("cut"),
        format!("{}\n{}", CUT_SECRET.0, CUT_SECRET.1)
    );
    assert_eq!(written("ended"), format!("{ENDED_SECRET}\n"));
    // The operation printed all three, and the record holds none: the
    // stream's redaction takes a secret however short, across the line
    // end the output is cut at, and without its own last newline.
    let (run, _) = only_record(&project);
    let printed: Vec<u8> = fs::read_to_string(project.only_record_file())
        .expect("read the record")
        .lines()
        .map(|line| serde_json::from_str::<Sequenced>(line).expect("a line is an event"))
        .filter_map(|line| match line.event {
            AppUpdate::OperationApplyStdout { stdout, .. } => Some(stdout),
            _ => None,
        })
        .flatten()
        .collect();
    let printed = String::from_utf8(printed).expect("the output is text");
    let secrets = [SHORT_SECRET, CUT_SECRET.0, CUT_SECRET.1, ENDED_SECRET];
    assert_eq!(printed, "<redacted><redacted>token=<redacted>;\n");

    let results = every_result(&project, &run);
    let (listing, server) = project.mcp(&["mcp"], async |client| {
        value(&runs_list(client, MACHINE).await).clone()
    });

    assert_eq!(server.code, Some(0), "{server}");
    for result in results.iter().chain([&listing]) {
        let result = result.to_string();
        for secret in secrets {
            assert!(!result.contains(secret), "{secret:?} is in {result}");
        }
    }
    // A result says that the operation printed, and how much, as the
    // stream holds it: one chunk of 38 bytes. The first line end falls
    // inside the secret of two lines, so the start of that line waits
    // with the secret's start, and the line is one chunk.
    let entries = entries(&results);
    let output: Vec<&&Value> = entries
        .iter()
        .filter(|entry| entry["event"] == "OperationOutput")
        .collect();
    assert_eq!(output.len(), 1, "one operation printed: {output:?}");
    assert_eq!(
        output[0]["stdout"],
        json!({ "chunks": 1, "bytes": 38, "cut": false, "left_out": null })
    );
    assert_eq!(
        output[0]["stderr"],
        json!({ "chunks": 0, "bytes": 0, "cut": false, "left_out": null })
    );
}

#[test]
fn for_a_run_that_ended_as_not_as_approved_the_last_result_of_the_events_tool_holds_each_difference_with_its_mark_and_counts_the_epoch_from_1()
 {
    let project = chain_project();
    let target = project.target();
    let change_set = previewed(&project);
    // The directory of the first epoch is made behind the plan's back, so
    // the apply finds no change where one was approved. Its answer was no
    // prediction: the run had changed nothing when it probed the atom.
    fs::create_dir(target.join("first")).expect("change the scratch target");
    let stopped = project.lusid(&["apply", MACHINE, "--change-set", &change_set]);
    assert_eq!(stopped.code, Some(3), "{stopped}");
    let records = project.records();
    let (run, record) = records.last().expect("the apply's record");
    assert!(run.ends_with("-apply"), "{run}");

    let results = every_result(&project, run);

    let ended = &results.last().expect("a result")["ended"];
    assert_eq!(ended["how"], "failed", "{ended}");
    assert_eq!(ended["kind"], "not-as-approved", "{ended}");
    // The stream's final event counts the epoch from 0.
    assert!(
        record.contains("\"kind\":\"NotAsApproved\",\"resource_epoch\":0,"),
        "{record}"
    );
    assert_eq!(ended["epoch"], 1, "{ended}");
    assert_eq!(
        ended["differences"],
        json!([{
            "atom": format!("directory:{}/first", target.display()),
            "difference": "NoChange",
            "predicted": false,
            "item": null,
        }]),
        "{ended}"
    );
    assert_eq!(ended["differences_cut"], Value::Null, "{ended}");
    let message = ended["message"].as_str().expect("a failed run's message");
    assert!(
        message.starts_with("resource epoch 1 of 2 is not as its change set approved: "),
        "{message:?}"
    );
    assert_eq!(ended["shortened"], json!([]), "{ended}");
    // The run stopped before any operation, and the events say so.
    let entries = entries(&results);
    assert!(
        !entries
            .iter()
            .any(|entry| entry["event"] == "OperationApplyStart"),
        "no operation ran: {entries:?}"
    );
}

#[test]
fn the_events_tool_refuses_a_run_with_no_record_a_text_that_is_no_run_s_name_and_a_cursor_past_the_record()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let (run, lines) = only_record(&project);
    let no_such_run = "20200101-000000-000-apply";
    let past = lines.len() as u64 + 5;

    let ((no_record, no_name, no_cursor), server) = project.mcp(&["mcp"], async |client| {
        (
            run_events(client, MACHINE, no_such_run, 0).await,
            // No machine is named either: the name is read first.
            run_events(client, "nowhere", "../../etc/passwd", 0).await,
            run_events(client, MACHINE, &run, past).await,
        )
    });

    assert_eq!(server.code, Some(0), "{server}");
    let refusal = |result: &CallToolResult| {
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert_eq!(result.structured_content, None, "{result:?}");
        text(result).to_owned()
    };
    assert_eq!(
        refusal(&no_record),
        format!("machine {MACHINE:?} keeps no record of the run {no_such_run}"),
        "{server}"
    );
    assert_eq!(
        refusal(&no_name),
        "\"../../etc/passwd\" is no run's name: a name is a time and what the run is, \
         as 20261206-023643-123-apply",
        "{server}"
    );
    assert_eq!(
        refusal(&no_cursor),
        format!(
            "the record of the run {run} holds no line {}, so {past} is no cursor of it: \
             ask from 0, or from the `next` of a result",
            past - 1
        ),
        "{server}"
    );
    // No read kept a record of its own.
    assert_eq!(project.records().len(), 1, "{server}");
}
