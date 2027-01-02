//! The three tools of `lusid mcp` that read what a machine has run:
//! `runs_list`, the history of its runs, `run_events`, one run's events
//! from a cursor, and `operation_output`, what one operation of a run
//! printed. Each test leaves a run's record on the scratch machine
//! with the `lusid` binary, then starts the server and reads it with a
//! client.
//!
//! The test of a run in flight is in `held.rs`, with the tests that hold a
//! run.

use std::fs;

use rmcp::model::CallToolResult;
use serde_json::{Value, json};

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use lusid_apply_stdio::{AppUpdate, Sequenced};

use crate::approved_apply::{chain_project, previewed};
use crate::harness::{
    MACHINE, McpClient, PLAN_NAME, Run, ScratchProject, a_file_s_probe_fails, directory_plan,
    failing_probe_plan_beside_directory, in_a_plan, key_of, text_in_a_plan,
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
    project.write_plan(&failing_probe_plan_beside_directory(
        &project,
        &a_file_s_probe_fails(&project),
    ));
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
                    json!({ "how": "failed", "had_changes": null, "kind": "probe", "epoch": null, "stood": null, "by": null })
                ),
                of(
                    1,
                    json!({ "how": "succeeded", "had_changes": true, "kind": null, "epoch": null, "stood": null, "by": null })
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

/// A plan of a directory under the scratch target for each of `names`,
/// each an item of that name.
fn named_directories(project: &ScratchProject, names: &[&str]) -> String {
    let mut plan =
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n".to_owned();
    for name in names {
        plan.push_str(&format!(
            "  - module: \"@resource/directory\"\n    id: \"{name}\"\n    params:\n      state: \"present\"\n      path: {}\n",
            in_a_plan(&project.target().join(name))
        ));
    }
    plan
}

/// A plan of a file with nothing in it at each of `names` under the
/// project's target, each an item of that name.
fn named_files(project: &ScratchProject, names: &[&str]) -> String {
    let mut plan =
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n".to_owned();
    for name in names {
        plan.push_str(&format!(
            "  - module: \"@resource/file\"\n    id: \"{name}\"\n    params:\n      state: \"present\"\n      path: {}\n",
            in_a_plan(&project.target().join(name))
        ));
    }
    plan
}

/// A file lusid made that a person wrote into since, under a plan that
/// names it no more: an apply would leave it. The preview tool's result
/// names it under `would_be_left`, with why, and holds no `removed` entry
/// for it, so an agent can tell the operator that the file stays.
#[test]
fn the_preview_tool_names_a_file_an_apply_would_leave_since_it_is_not_as_lusid_wrote_it() {
    let project = ScratchProject::new();
    let target = project.target();
    fs::create_dir_all(&target).expect("make the target");
    project.write_plan(&named_files(&project, &["kept", "edited"]));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    fs::write(target.join("edited"), "a person's own\n").expect("write into the file");
    project.write_plan(&named_files(&project, &["kept"]));

    let (previewed, server) = project.mcp(&["mcp"], async |client| {
        crate::mcp::plan_preview(client, MACHINE).await
    });

    assert_eq!(server.code, Some(0), "{server}");
    let previewed = value(&previewed);
    let key = key_of("file", &target.join("edited"));
    assert_eq!(
        previewed["would_be_left"],
        json!([{ "key": key, "paths": ["edited"], "why": "not-as-written" }]),
        "{server}"
    );
    assert_eq!(previewed["would_be_left_cut"], json!(null), "{server}");
    assert_eq!(previewed["set_holds_unnamed"]["removing"][0]["key"], key);
    let entries = previewed["entries"].as_array().expect("entries");
    assert!(entries.iter().all(|entry| entry["entry"] != "removed"));
    let holds = fs::read_to_string(target.join("edited")).expect("read the file");
    assert_eq!(holds, "a person's own\n");
}

/// A machine whose set holds a directory lusid found and a thing it
/// made of a type it does not know, under a plan that names neither any
/// more. The preview tool's result lists the first as forgotten and the
/// second as waiting, since no undo is built for such a type, and
/// writes nothing. An apply then forgets the first, says both in its
/// plain log before its first probe, and the events tool gives its
/// event as an entry with both keys. The directory stands.
///
/// The second entry is written into the set here. Every type lusid
/// knows has an undo, so a key of no type stands in for one whose undo
/// is not built: a key that waits is never probed.
#[test]
fn the_events_tool_and_the_preview_tool_each_give_a_forgotten_key_and_a_waiting_one() {
    const WAITS: &str = "no-such-type:lusid-test-waits";
    let project = ScratchProject::new();
    let target = project.target();
    fs::create_dir_all(target.join("found")).expect("make the directory lusid finds");
    project.write_plan(&named_directories(&project, &["kept", "found"]));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let set_file = project.sets_of_a_run().join("lusid-test.json");
    let mut set: Value =
        serde_json::from_str(&fs::read_to_string(&set_file).expect("read the set"))
            .expect("the set is JSON");
    let held = set["entries"].as_array_mut().expect("a set holds entries");
    held.push(json!({
        "key": WAITS,
        "paths": ["made"],
        "requires": [],
        "sudo": false,
        "first": { "thing": "made" },
    }));
    fs::write(&set_file, set.to_string()).expect("write the set");
    project.write_plan(&named_directories(&project, &["kept"]));
    let key =
        |name: &str| json!({ "key": key_of("directory", &target.join(name)), "paths": [name] });
    let waits = json!({ "key": WAITS, "paths": ["made"] });
    let unnamed = json!({
        "no_set": false,
        "forgotten": [key("found")],
        "forgotten_cut": null,
        "waiting": [waits.clone()],
        "waiting_cut": null,
        "left": [],
        "left_cut": null,
        "named_to_forget": [],
        "named_to_forget_cut": null,
        "held_by_others": [],
        "held_by_others_cut": null,
        "removing": [],
        "removing_cut": null,
    });

    let (previewed, server) = project.mcp(&["mcp"], async |client| {
        crate::mcp::plan_preview(client, MACHINE).await
    });
    assert_eq!(server.code, Some(0), "{server}");
    assert_eq!(value(&previewed)["set_holds_unnamed"], unnamed, "{server}");
    // A preview forgot nothing: the next one lists the same.
    let (again, server) = project.mcp(&["mcp"], async |client| {
        crate::mcp::plan_preview(client, MACHINE).await
    });
    assert_eq!(value(&again)["set_holds_unnamed"], unnamed, "{server}");

    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let log = &applied.stderr;
    let forgotten = format!(
        "[set] the description stopped naming 1 thing(s) lusid found or changed, which an \
         apply forgets and leaves on the machine as lusid last left them: \
         {} (found)",
        key_of("directory", &target.join("found"))
    );
    let waiting = format!(
        "[set] the description stopped naming 1 thing(s) lusid made, which stay on the \
         machine and in the set, and wait on an undo their type has not built, or one a machine that is not booted cannot make: {WAITS} (made)"
    );
    let at = |said: &str| {
        log.find(said)
            .unwrap_or_else(|| panic!("{said}: {applied}"))
    };
    assert!(
        at(&forgotten) < at(&waiting) && at(&waiting) < at("[probe]"),
        "{applied}"
    );
    assert!(target.join("found").is_dir());

    let (run, _) = project.records().pop().expect("the last record");
    assert!(run.ends_with("-apply"), "{run}");
    let results = every_result(&project, &run);
    let said: Vec<&Value> = entries(&results)
        .into_iter()
        .filter(|entry| entry["event"] == "SetHoldsUnnamed")
        .collect();
    assert_eq!(said.len(), 1, "{results:?}");
    let mut entry = said[0].clone();
    let fields = entry.as_object_mut().expect("an entry is an object");
    assert!(fields.remove("seq").is_some() && fields.remove("at").is_some());
    let mut wanted = unnamed.clone();
    wanted["event"] = json!("SetHoldsUnnamed");
    wanted["shortened"] = json!([]);
    assert_eq!(entry, wanted);

    // The apply forgot the one and kept the other: the next preview
    // lists what waits alone.
    let (after, server) = project.mcp(&["mcp"], async |client| {
        crate::mcp::plan_preview(client, MACHINE).await
    });
    assert_eq!(
        value(&after)["set_holds_unnamed"],
        json!({
            "no_set": false,
            "forgotten": [],
            "forgotten_cut": null,
            "waiting": [waits],
            "waiting_cut": null,
            "left": [],
            "left_cut": null,
            "named_to_forget": [],
            "named_to_forget_cut": null,
            "held_by_others": [],
            "held_by_others_cut": null,
            "removing": [],
            "removing_cut": null,
        }),
        "{server}"
    );
}

/// A machine whose set holds a command lusid made, under a plan that
/// names it no more. The preview tool's result lists it as left, apart
/// from what waits, and writes nothing. An apply then drops its entry,
/// says in its plain log before its first probe that the thing is still
/// on the machine and that lusid tracks it no longer, and the events
/// tool gives its event as an entry with the key. What the command
/// installed stands, and the next preview says nothing of the set.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn the_events_tool_and_the_preview_tool_each_give_a_thing_that_is_left() {
    let project = ScratchProject::new();
    let target = project.target();
    let kept = named_directories(&project, &["kept"]);
    let with_a_command = format!(
        "{kept}  - module: \"@resource/command\"\n    id: \"tool\"\n    params:\n      \
         status: \"install\"\n      is_installed: \"test -e {0}/installed\"\n      \
         install: \"touch {0}/installed\"\n",
        target.display()
    );
    project.write_plan(&with_a_command);
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    project.write_plan(&kept);
    let unnamed = json!({
        "no_set": false,
        "forgotten": [],
        "forgotten_cut": null,
        "waiting": [],
        "waiting_cut": null,
        "left": [{ "key": "command:tool", "paths": ["tool"] }],
        "left_cut": null,
        "named_to_forget": [],
        "named_to_forget_cut": null,
        "held_by_others": [],
        "held_by_others_cut": null,
        "removing": [],
        "removing_cut": null,
    });

    for _ in 0..2 {
        // A preview drops nothing: the next one lists the same.
        let (previewed, server) = project.mcp(&["mcp"], async |client| {
            crate::mcp::plan_preview(client, MACHINE).await
        });
        assert_eq!(server.code, Some(0), "{server}");
        assert_eq!(value(&previewed)["set_holds_unnamed"], unnamed, "{server}");
    }

    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let log = &applied.stderr;
    let left = "[set] the description stopped naming 1 thing(s) lusid made and leaves, \
                which stay on the machine as they are, and which an apply drops from \
                the set, so lusid tracks them no longer: command:tool (tool)";
    let at = |said: &str| {
        log.find(said)
            .unwrap_or_else(|| panic!("{said}: {applied}"))
    };
    assert!(at(left) < at("[probe]"), "{applied}");
    assert!(target.join("installed").is_file(), "{applied}");

    let (run, _) = project.records().pop().expect("the last record");
    assert!(run.ends_with("-apply"), "{run}");
    let results = every_result(&project, &run);
    let said: Vec<&Value> = entries(&results)
        .into_iter()
        .filter(|entry| entry["event"] == "SetHoldsUnnamed")
        .collect();
    assert_eq!(said.len(), 1, "{results:?}");
    let mut entry = said[0].clone();
    let fields = entry.as_object_mut().expect("an entry is an object");
    assert!(fields.remove("seq").is_some() && fields.remove("at").is_some());
    let mut wanted = unnamed.clone();
    wanted["event"] = json!("SetHoldsUnnamed");
    wanted["shortened"] = json!([]);
    assert_eq!(entry, wanted);

    // The apply dropped the entry: the next preview has nothing to say.
    let (after, server) = project.mcp(&["mcp"], async |client| {
        crate::mcp::plan_preview(client, MACHINE).await
    });
    assert_eq!(value(&after)["set_holds_unnamed"], Value::Null, "{server}");
}

/// A machine whose set holds two directories lusid made, under a plan
/// that names neither any more and names the key of each to forget, so
/// it is refused nothing. The preview tool's result lists both as named
/// to forget, apart from what waits, and writes nothing. An apply then
/// drops both entries, says in its plain log before its first probe that
/// they are still on the machine and that lusid tracks them no longer,
/// and the events tool gives its event as an entry with the keys. Both
/// directories stand, and the next preview says nothing of the set.
#[test]
fn the_events_tool_and_the_preview_tool_each_give_a_key_the_plan_names_to_forget() {
    let project = ScratchProject::new();
    let target = project.target();
    project.write_plan(&named_directories(&project, &["made", "other"]));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let key = |name: &str| key_of("directory", &target.join(name));
    project.write_plan(&format!(
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nforget:\n  - {}\n  - {}\n\n\
         setup: (params, system) => []\n",
        text_in_a_plan(&key("made")),
        text_in_a_plan(&key("other"))
    ));
    let listed = |name: &str| json!({ "key": key(name), "paths": [name] });
    let unnamed = json!({
        "no_set": false,
        "forgotten": [],
        "forgotten_cut": null,
        "waiting": [],
        "waiting_cut": null,
        "left": [],
        "left_cut": null,
        "named_to_forget": [listed("made"), listed("other")],
        "named_to_forget_cut": null,
        "held_by_others": [],
        "held_by_others_cut": null,
        "removing": [],
        "removing_cut": null,
    });

    for _ in 0..2 {
        // A preview drops nothing: the next one lists the same.
        let (previewed, server) = project.mcp(&["mcp"], async |client| {
            crate::mcp::plan_preview(client, MACHINE).await
        });
        assert_eq!(server.code, Some(0), "{server}");
        assert_eq!(value(&previewed)["set_holds_unnamed"], unnamed, "{server}");
    }

    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let said = format!(
        "[set] the plan names 2 thing(s) to forget that its set holds, which stay on the \
         machine as they are, and which an apply drops from the set, so lusid tracks them no \
         longer: {} (made), {} (other)",
        key("made"),
        key("other")
    );
    assert!(applied.stderr.contains(&said), "{applied}");
    assert!(target.join("made").is_dir() && target.join("other").is_dir());

    let (run, _) = project.records().pop().expect("the last record");
    assert!(run.ends_with("-apply"), "{run}");
    let results = every_result(&project, &run);
    let said: Vec<&Value> = entries(&results)
        .into_iter()
        .filter(|entry| entry["event"] == "SetHoldsUnnamed")
        .collect();
    assert_eq!(said.len(), 1, "{results:?}");
    let mut entry = said[0].clone();
    let fields = entry.as_object_mut().expect("an entry is an object");
    assert!(fields.remove("seq").is_some() && fields.remove("at").is_some());
    let mut wanted = unnamed.clone();
    wanted["event"] = json!("SetHoldsUnnamed");
    wanted["shortened"] = json!([]);
    assert_eq!(entry, wanted);

    // The apply dropped the entries: the next preview has nothing to say.
    let (after, server) = project.mcp(&["mcp"], async |client| {
        crate::mcp::plan_preview(client, MACHINE).await
    });
    assert_eq!(value(&after)["set_holds_unnamed"], Value::Null, "{server}");
}

/// A machine with two sets: the run's own, which holds a directory
/// lusid made under a plan that names it no more, and another
/// description's, which holds that directory too. The preview tool's
/// result lists the key as one another set holds, with that set's name,
/// and writes nothing. An apply then drops it from its own set, says so
/// in its plain log before its first probe, and the events tool gives
/// its event as an entry with the key and the name. The directory
/// stands, and the other set is as it was.
#[test]
fn the_events_tool_and_the_preview_tool_each_give_a_key_another_set_holds_with_that_set_s_name() {
    let project = ScratchProject::new();
    let target = project.target();
    project.write_plan(&named_directories(&project, &["kept", "made"]));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    project.write_plan(&named_directories(&project, &["kept"]));
    let made = key_of("directory", &target.join("made"));
    let theirs = json!({
        "version": 2,
        "name": "wormfarm-nas",
        "plan": "nas.lusid",
        "entries": [{
            "key": made,
            "paths": ["shared"],
            "requires": [],
            "sudo": false,
            "first": { "thing": "found" },
        }],
    });
    let theirs = format!("{theirs}\n");
    let other = project.sets_of_a_run().join("wormfarm-nas.json");
    fs::write(&other, &theirs).expect("write the other set");
    // What a test makes in the scratch directory is the user's own on
    // Windows, and a set there is held to no mode.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        fs::set_permissions(&other, fs::Permissions::from_mode(0o644)).expect("set its mode");
    }
    let unnamed = json!({
        "no_set": false,
        "forgotten": [],
        "forgotten_cut": null,
        "waiting": [],
        "waiting_cut": null,
        "left": [],
        "left_cut": null,
        "named_to_forget": [],
        "named_to_forget_cut": null,
        "held_by_others": [{ "key": made, "paths": ["made"], "sets": ["wormfarm-nas"] }],
        "held_by_others_cut": null,
        "removing": [],
        "removing_cut": null,
    });

    for _ in 0..2 {
        // A preview drops nothing: the next one lists the same.
        let (previewed, server) = project.mcp(&["mcp"], async |client| {
            crate::mcp::plan_preview(client, MACHINE).await
        });
        assert_eq!(server.code, Some(0), "{server}");
        assert_eq!(value(&previewed)["set_holds_unnamed"], unnamed, "{server}");
    }

    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let log = &applied.stderr;
    let held = format!(
        "[set] the description stopped naming 1 thing(s) another set of the machine still \
         holds, which an apply drops from this run's set and never removes: \
         {made} (made), held by the set wormfarm-nas"
    );
    let at = |said: &str| {
        log.find(said)
            .unwrap_or_else(|| panic!("{said}: {applied}"))
    };
    assert!(at(&held) < at("[probe]"), "{applied}");
    assert!(target.join("made").is_dir());
    assert_eq!(fs::read_to_string(&other).expect("read the set"), theirs);

    let (run, _) = project.records().pop().expect("the last record");
    assert!(run.ends_with("-apply"), "{run}");
    let results = every_result(&project, &run);
    let said: Vec<&Value> = entries(&results)
        .into_iter()
        .filter(|entry| entry["event"] == "SetHoldsUnnamed")
        .collect();
    assert_eq!(said.len(), 1, "{results:?}");
    let mut entry = said[0].clone();
    let fields = entry.as_object_mut().expect("an entry is an object");
    assert!(fields.remove("seq").is_some() && fields.remove("at").is_some());
    let mut wanted = unnamed.clone();
    wanted["event"] = json!("SetHoldsUnnamed");
    wanted["shortened"] = json!([]);
    assert_eq!(entry, wanted);

    // The apply dropped the key: the next preview's set holds nothing
    // the plan stopped naming.
    let (after, server) = project.mcp(&["mcp"], async |client| {
        crate::mcp::plan_preview(client, MACHINE).await
    });
    assert_eq!(value(&after)["set_holds_unnamed"], json!(null), "{server}");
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
            "stood": null,
            "by": null,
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
        &json!({
            "events": [],
            "cut": null,
            "next": lines.len(),
            "ended": last["ended"],
            "waits": null,
        })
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
// Used by tests that rest on Unix alone.
#[cfg(unix)]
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
// Used by tests that rest on Unix alone.
#[cfg(unix)]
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
///
/// The record is long by the length of its lines, and holds few of them:
/// each line of a record is a write of the worker's, and a busy machine
/// is slow at each. An entry holds how much an operation printed and none
/// of it, so long lines fill no list. The output is under what the stream
/// holds of one before it cuts it.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_call_of_the_events_tool_over_a_record_of_many_times_one_result_s_bound_has_the_worker_write_no_more_than_its_window_and_the_lines_that_say_how_the_run_ended()
 {
    let project = ScratchProject::new();
    // 650 lines of 1,000 bytes and a newline, each a number.
    let long_lines = "seq -f '%01000g' 1 650";
    project.write_plan(&printing_plan(650).replace("seq 1 650", long_lines));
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
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const SHORT_SECRET: &str = "Zq7Xk9w";
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const CUT_SECRET: (&str, &str) = ("first-half-Kp3mVx8", "second-half-Tn6bQz4");
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const ENDED_SECRET: &str = "Hw4nLs9-ended-Bv2cJx6";

/// A project with three sealed secrets, whose plan writes each to a file
/// under its target and then runs a command that prints the first two
/// files as they are, and the third in the middle of a line, without its
/// last newline. Returns it with the identity that reads the secrets.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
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

// Rests on a secret, whose type is for Linux and macOS alone, and on
// `command`.
#[cfg(unix)]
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
            "atom": key_of("directory", &target.join("first")),
            "difference": "NoChange",
            "predicted": false,
            "item": null,
            "package": null,
            "approved": null,
            "found": null,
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

/// Call the output tool for the operation `operation` of the run `run` of
/// the project's machine, from the place `from`, for the chunks that hold
/// `matching` where it is given.
async fn operation_output(
    client: &McpClient,
    run: &str,
    operation: &str,
    from: u64,
    matching: Option<&str>,
) -> CallToolResult {
    let arguments = json!({
        "machine": MACHINE, "run": run, "operation": operation, "from": from, "matching": matching,
    });
    call_with(client, "operation_output", arguments).await
}

/// The one `OperationOutput` entry `run_events` gives of the run `run`,
/// then every result of the output tool for that entry's operation: asked
/// from the entry's `seq`, and then from each `next`, until a result is
/// `done`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
async fn output_of_the_one_operation_that_printed(
    client: &McpClient,
    run: &str,
    matching: Option<&str>,
) -> (Value, Vec<Value>) {
    let (mut from, mut entry) = (0, None);
    while entry.is_none() {
        let events = value(&run_events(client, MACHINE, run, from).await).clone();
        let entries = events["events"].as_array().expect("events is an array");
        let printed = |entry: &&Value| entry["event"] == "OperationOutput";
        entry = entries.iter().find(printed).cloned();
        assert!(entry.is_some() || !events["cut"].is_null(), "{events}");
        from = events["next"].as_u64().expect("a cursor");
    }
    let entry = entry.expect("an operation printed");
    let operation = entry["operation"].as_str().expect("an operation's name");
    let mut from = entry["seq"].as_u64().expect("the entry's place");
    let mut results = Vec::new();
    loop {
        let result = operation_output(client, run, operation, from, matching).await;
        let result = value(&result).clone();
        let within = result["output"].to_string().len();
        assert!(within <= MAX_LIST_BYTES, "{within} bytes");
        let next = result["next"].as_u64().expect("a result has its place");
        let done = result["done"] == true;
        assert!(done || next > from, "the place moves on: {result}");
        assert_eq!(result["cut"].is_null(), done, "{result}");
        from = next;
        results.push(result);
        if done {
            return (entry, results);
        }
    }
}

/// What `results` hold of the output `stream`, as one text.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn text_on(results: &[Value], stream: &str) -> String {
    let parts = results
        .iter()
        .flat_map(|result| result["output"].as_array().expect("output is an array"));
    parts
        .filter(|part| part["part"] == "text" && part["stream"] == stream)
        .map(|part| part["text"].as_str().expect("a text"))
        .collect()
}

// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn the_output_tool_returns_a_failed_operation_s_stderr_from_the_record_and_a_later_part_of_it_by_its_place()
 {
    let project = ScratchProject::new();
    let install = "echo starting; seq 1 3000 >&2; echo 'E: no such package' >&2; exit 1";
    project.write_plan(&printing_plan(3000).replace("seq 1 3000", install));
    let failed = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(failed.code, Some(1), "{failed}");
    let (run, lines) = only_record(&project);

    let ((entry, results), server) = project.mcp(&["mcp"], async |client| {
        output_of_the_one_operation_that_printed(client, &run, None).await
    });

    assert_eq!(server.code, Some(0), "{server}");
    let numbers: String = (1..=3000).map(|number| format!("{number}\n")).collect();
    assert_eq!(
        text_on(&results, "stderr"),
        format!("{numbers}E: no such package\n")
    );
    assert_eq!(text_on(&results, "stdout"), "starting\n");
    // The record's lines of the output are over one call's window, so the
    // later parts were each read by the place the result before gave.
    assert!(results.len() > 2, "{} results", results.len());
    for pair in results.windows(2) {
        assert_eq!(pair[1]["output"][0]["seq"], pair[0]["next"]);
    }
    // The last result ends one past the operation's end.
    let last = results.last().expect("a result");
    let complete = &lines[last["next"].as_u64().expect("a place") as usize - 1];
    assert_eq!(event_name(complete), "OperationApplyComplete", "{entry}");
    assert!(
        complete.to_string().contains("command failed"),
        "{complete}"
    );
}

// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn the_output_tool_returns_the_lines_of_an_operation_that_succeeded_that_match_a_pattern_and_none_where_none_matches()
 {
    let project = ScratchProject::new();
    project.write_plan(&printing_plan(3000));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let (run, _) = only_record(&project);

    let (((_, matched), (_, none)), server) = project.mcp(&["mcp"], async |client| {
        (
            output_of_the_one_operation_that_printed(client, &run, Some("299")).await,
            output_of_the_one_operation_that_printed(client, &run, Some("no such line")).await,
        )
    });

    assert_eq!(server.code, Some(0), "{server}");
    let texts: Vec<&str> = matched
        .iter()
        .flat_map(|result| result["output"].as_array().expect("output is an array"))
        .map(|part| part["text"].as_str().expect("a text"))
        .collect();
    let holding: Vec<String> = (1..=3000)
        .map(|number| format!("{number}\n"))
        .filter(|line| line.contains("299"))
        .collect();
    assert_eq!(texts, holding);
    assert!(texts.contains(&"1299\n") && texts.contains(&"2995\n"));
    // A read with a pattern goes through the record a window at a time
    // too, and a result with no match still says where the next starts.
    assert!(none.len() > 2, "{} results", none.len());
    for result in &none {
        assert_eq!(result["output"], json!([]), "{result}");
    }
}

/// The output tool returns the record's bytes, so what it holds of a
/// secret the run decrypted is what the stream wrote in its place. The
/// server's log holds each result again at debug, and no secret either.
// Rests on a secret, whose type is for Linux and macOS alone, and on
// `command`.
#[cfg(unix)]
#[test]
fn the_output_tool_returns_redacted_and_never_the_bytes_of_a_secret_the_stream_redacted_and_the_server_s_log_under_log_debug_holds_none()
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
    let (run, _) = only_record(&project);

    let ((_, results), server) = project.mcp(&["--log", "debug", "mcp"], async |client| {
        output_of_the_one_operation_that_printed(client, &run, None).await
    });

    assert_eq!(server.code, Some(0), "{server}");
    assert_eq!(
        text_on(&results, "stdout"),
        "<redacted><redacted>token=<redacted>;\n"
    );
    assert!(server.stderr.contains("DEBUG"), "{server}");
    for secret in [SHORT_SECRET, CUT_SECRET.0, CUT_SECRET.1, ENDED_SECRET] {
        assert!(!server.stdout.contains(secret), "{secret:?}: {server}");
        assert!(!server.stderr.contains(secret), "{secret:?}: {server}");
    }
}

/// The record holds what another operation printed, and none of it is
/// given for the one asked about.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn the_output_tool_returns_nothing_for_an_operation_the_record_does_not_hold() {
    let project = ScratchProject::new();
    project.write_plan(&printing_plan(3));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let (run, lines) = only_record(&project);

    let (no_operation, server) = project.mcp(&["mcp"], async |client| {
        operation_output(client, &run, "9.9", 0, None).await
    });

    assert_eq!(server.code, Some(0), "{server}");
    assert_eq!(
        value(&no_operation),
        &json!({ "output": [], "cut": null, "next": lines.len(), "done": false })
    );
}

/// A record of a stream of another version is refused by its version,
/// before any line of it is read: one from before the stream redacted
/// every secret whole among them, which may hold a secret in the clear.
#[test]
fn the_output_tool_refuses_a_record_another_version_of_lusid_wrote_a_text_that_is_no_operation_s_name_and_a_place_past_the_record()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let (run, lines) = only_record(&project);
    let past = lines.len() as u64 + 5;

    let ((no_name, no_place), server) = project.mcp(&["mcp"], async |client| {
        (
            operation_output(client, &run, "0", 0, None).await,
            operation_output(client, &run, "0.0", past, None).await,
        )
    });
    // The record as a worker of version 29 opened one.
    let file = project.only_record_file();
    let record = fs::read_to_string(&file).expect("read the record");
    let (version, rest) = record.split_once('\n').expect("a first line");
    let known = lines[0]["event"]["StreamVersion"]["version"].to_string();
    let older = version.replace(&format!("\"version\":{known}"), "\"version\":29");
    assert_ne!(older, version, "{version}");
    fs::write(&file, format!("{older}\n{rest}")).expect("write the record");
    let (another_version, again) = project.mcp(&["mcp"], async |client| {
        operation_output(client, &run, "0.0", 0, None).await
    });

    assert_eq!(server.code, Some(0), "{server}");
    assert_eq!(again.code, Some(0), "{again}");
    let refusal = |result: &CallToolResult| {
        assert_eq!(result.is_error, Some(true), "{result:?}");
        assert_eq!(result.structured_content, None, "{result:?}");
        text(result).to_owned()
    };
    assert_eq!(
        refusal(&no_name),
        "\"0\" is no operation's name: a name is an epoch of operations and a place in it, as 0.1"
    );
    assert_eq!(
        refusal(&no_place),
        format!(
            "the record of the run {run} holds no line {}, so {past} is no cursor of it: \
             ask from 0, or from the `next` of a result",
            past - 1
        )
    );
    let another_version = refusal(&another_version);
    assert!(
        another_version.contains(&format!(
            "the worker's stream is version 29, and this lusid reads version {known}"
        )),
        "{another_version}"
    );
}
