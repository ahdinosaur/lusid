//! `lusid mcp` serves the Model Context Protocol on stdin and stdout, for
//! the scratch project. Each test starts the server and drives it with a
//! client.

use std::fs;

use rmcp::{
    model::{CallToolRequestParams, CallToolResult, ServerJsonRpcMessage, Tool},
    service::ClientLifecycleMode,
};
use serde_json::{Value, json};

use lusid_system::{Arch, Linux, Os, OsKind};

use crate::approved_apply::on_change;
use crate::harness::{
    MACHINE, McpClient, PLAN_NAME, Person, ProbeFails, Run, ScratchProject, a_file_s_probe_fails,
    directory_plan, failing_probe_plan_beside_directory, in_a_plan, key_of, not_this_machine,
};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::harness::{a_command_s_probe_fails, discover, wait_until_over};
use crate::mcp_apply::{apply, yes};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::mcp_apply::{previewed, read_to_its_end};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::mcp_runs::runs_list;
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::preview::program_then_command;
use crate::preview::{change_set, is_a_digest};
use crate::selection::{key, parts_project};

/// What every reading tool of the server says in its description, and no
/// writing tool can.
pub(crate) const CHANGES_NOTHING: &str = "Changes nothing a plan manages.";

/// The most bytes of JSON a tool returns as its list (`MAX_LIST_BYTES` in
/// `lusid/src/mcp/bound.rs`).
pub(crate) const MAX_LIST_BYTES: usize = 24 * 1024;

/// The most bytes of JSON one text of a preview's entry takes
/// (`MAX_TEXT_BYTES` in `lusid/src/mcp/bound.rs`).
const MAX_TEXT_BYTES: usize = 4 * 1024;

/// The most bytes of JSON a tool error's text takes (`MAX_ERROR_BYTES` in
/// `lusid/src/mcp/bound.rs`).
const MAX_ERROR_BYTES: usize = 4 * 1024;

/// Call the machines tool. Panics on a protocol error, and returns a tool
/// error as the result it is.
async fn machines_list(client: &McpClient) -> CallToolResult {
    client
        .call_tool(CallToolRequestParams::new("machines_list"))
        .await
        .expect("call the machines tool")
}

/// Call `tool` with `arguments`, which must be a JSON object. Panics on a
/// protocol error, and returns a tool error as the result it is.
pub(crate) async fn call_with(
    client: &McpClient,
    tool: &'static str,
    arguments: Value,
) -> CallToolResult {
    let arguments = arguments.as_object().expect("an object").clone();
    client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
        .await
        .unwrap_or_else(|error| panic!("call {tool}: {error}"))
}

/// Call `tool`, one that reaches a machine, for `machine` itself, with no
/// `dev`, as [`call_with`] does.
async fn call_for_machine(client: &McpClient, tool: &'static str, machine: &str) -> CallToolResult {
    call_with(client, tool, json!({ "machine": machine })).await
}

/// Call the plan tree tool for `machine`.
pub(crate) async fn plan_tree(client: &McpClient, machine: &str) -> CallToolResult {
    call_for_machine(client, "plan_tree", machine).await
}

/// Call the preview tool for `machine`.
pub(crate) async fn plan_preview(client: &McpClient, machine: &str) -> CallToolResult {
    call_for_machine(client, "plan_preview", machine).await
}

/// A plan that holds a file at the scratch target with `contents`, which
/// this writes to `hello.txt` beside the plan file.
fn file_plan(project: &ScratchProject, contents: &str) -> String {
    fs::write(file_source(project), contents).expect("write the file's source");
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "hello"
    params:
      state: "sourced"
      source: "./hello.txt"
      path: {}
"#,
        in_a_plan(&project.target())
    )
}

/// The source of [`file_plan`]'s file, as the plan's `./hello.txt` resolves
/// against the plan file's directory: the `.` goes.
fn file_source(project: &ScratchProject) -> String {
    let source = project.plan_file().with_file_name("hello.txt");
    source.display().to_string()
}

/// What the preview shows for the write of [`file_plan`]'s file with
/// `contents`, where no file is at the target. The source is shown by its
/// name, its place in the project, where the plan file is `plan.lusid`.
fn new_file_text(project: &ScratchProject, contents: &str) -> String {
    let mut text = format!(
        "path: {}\nsource: host path hello.txt\n\n(no file)\n---\n",
        project.target().display(),
    );
    for line in contents.lines() {
        text.push_str(&format!("+ {line}\n"));
    }
    text
}

/// A plan of two epochs: the directory at the scratch target, then the
/// directory `child` in it, which requires the first. On Unix a change to
/// the child fires a handler ([`on_change`]).
pub(crate) fn two_epochs_plan(project: &ScratchProject) -> String {
    let target = project.target();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "parent"
    params:
      state: "present"
      path: {parent}
  - module: "@resource/directory"
    id: "child"
    requires: ["parent"]
    params:
      state: "present"
      path: {child}
{on_change}"#,
        parent = in_a_plan(&target),
        child = in_a_plan(&target.join("child")),
        on_change = on_change(&target),
    )
}

/// The entries the preview tool gives of the handlers of
/// [`two_epochs_plan`], where the child would change: the one [`on_change`]
/// hangs on Unix, and none on Windows.
#[cfg(unix)]
fn handler_entries(project: &ScratchProject) -> Vec<Value> {
    let target = project.target();
    vec![json!({
        "entry": "handler",
        "item": "child",
        "left_offline": "",
        "atoms": [key_of("directory", &target.join("child"))],
        "operations": format!("Command(touch {}/fired)", target.display()),
        "owed": null,
        "shortened": [],
    })]
}

#[cfg(windows)]
fn handler_entries(_project: &ScratchProject) -> Vec<Value> {
    Vec::new()
}

/// What `covers` says of a preview's side, after which atoms it answers
/// for: nothing on Linux and on a Mac, whose run here is of both sides. On
/// Windows the harness starts the run as a standard user, so it is of the
/// user's side.
fn covers_of_a_side() -> &'static str {
    match OsKind::BUILT_FOR {
        OsKind::Linux | OsKind::Macos => "",
        OsKind::Windows => {
            "It is of the user's side alone: it holds no answer for an atom of the machine's side, \
             which an apply of it leaves. "
        }
    }
}

/// How `covers` opens for a preview of a plan's `atoms` atoms with no
/// selection, with what it says of the side ([`covers_of_a_side`]).
fn covers_every_atom(atoms: usize) -> String {
    let which = match OsKind::BUILT_FOR {
        OsKind::Linux | OsKind::Macos => "The whole plan: an answer for each of its",
        OsKind::Windows => "The plan's atoms of the user's side: an answer for each of those",
    };
    format!("{which} {atoms} atom(s). {}", covers_of_a_side())
}

/// The line of the server's log, at `--log info`, that says how a tool's
/// run ended, as the tool read it: the run's final event, and how its
/// worker exited.
fn run_ended_line(run: &Run) -> &str {
    let mut lines = run
        .stderr
        .lines()
        .filter(|line| line.contains("a tool's run ended"));
    match (lines.next(), lines.next()) {
        (Some(line), None) => line,
        _ => panic!("the log holds one line for the one run: {run}"),
    }
}

/// A plan that holds `count` directories present under the scratch target,
/// each an item of its own, with names of one length.
pub(crate) fn directories_plan(project: &ScratchProject, count: usize) -> String {
    let mut plan =
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n".to_owned();
    for index in 0..count {
        plan.push_str(&format!(
            "  - module: \"@resource/directory\"\n    id: \"d-{index:04}\"\n    params:\n      state: \"present\"\n      path: {}\n",
            in_a_plan(&project.target().join(format!("d-{index:04}")))
        ));
    }
    plan
}

/// The text of `result`, which is one text block.
pub(crate) fn text(result: &CallToolResult) -> &str {
    match result.content.as_slice() {
        [block] => &block.as_text().expect("the block is text").text,
        blocks => panic!("expected one block, got {blocks:?}"),
    }
}

/// The value of a result that is no error: its structured content, which
/// its text holds too.
pub(crate) fn value(result: &CallToolResult) -> &Value {
    assert_ne!(result.is_error, Some(true), "{result:?}");
    let value = result
        .structured_content
        .as_ref()
        .unwrap_or_else(|| panic!("the result has structured content: {result:?}"));
    let in_text: Value = serde_json::from_str(text(result)).expect("the text is JSON");
    assert_eq!(&in_text, value, "the text holds the same value");
    value
}

/// Add `count` machines to the project's `lusid.toml`, each with a `remote`.
fn add_machines(project: &ScratchProject, count: usize) {
    let mut config = fs::read_to_string(project.config_file()).expect("read lusid.toml");
    for index in 0..count {
        config.push_str(&format!(
            r#"
[machines.web-{index:04}]
hostname = "web-{index:04}"
arch = "aarch64"
os = {{ type = "linux", linux = "arch" }}
plan = "./plans/web.lusid"
set = "lusid-test"
remote = {{ host = "web-{index:04}.lan" }}
"#
        ));
    }
    fs::write(project.config_file(), config).expect("write lusid.toml");
}

/// What `lusid machines list --json` prints for the project.
fn machines_list_json(project: &ScratchProject) -> Value {
    let run = project.lusid(&["machines", "list", "--json"]);
    assert_eq!(run.code, Some(0), "{run}");
    serde_json::from_str(&run.stdout).expect("stdout is one JSON value")
}

/// Which tool is of which kind is held in `mcp_apply.rs`, by the mark every
/// tool carries.
#[test]
fn a_client_lists_the_tools_and_each_that_returns_a_list_says_what_the_list_is_bounded_to() {
    let project = ScratchProject::new();

    let ((server, tools), run) = project.mcp(&["mcp"], async |client| {
        let server = client.peer_info().and_then(|info| info.server_info.clone());
        (
            server,
            client.list_all_tools().await.expect("list the tools"),
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    let server = server.map(|server| (server.name, server.version));
    let lusid = ("lusid".to_owned(), env!("CARGO_PKG_VERSION").to_owned());
    assert_eq!(server, Some(lusid), "the server names itself: {run}");
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();
    assert_eq!(
        names,
        [
            "change_set_apply",
            "dev_run_cancel",
            "machines_list",
            "operation_output",
            "plan_preview",
            "plan_rehearse",
            "plan_tree",
            "resource_types",
            "run_cancel",
            "run_events",
            "runs_list"
        ],
        "{run}"
    );
    let error_bound = format!(
        "A tool error's text is at most {} KiB: ",
        MAX_ERROR_BYTES / 1024
    );
    for tool in &tools {
        let description = tool.description.as_deref().unwrap_or_default();
        // A description is one text, put together from parts.
        assert!(
            !description.contains("  ") && !description.contains('\n'),
            "{} has a description with single spaces between its words: {description:?}",
            tool.name
        );
        assert!(
            description.contains(&error_bound),
            "{} says what its error is bounded to: {description:?}",
            tool.name
        );
    }
    // Each tool that starts an apply returns a run's name, and each that
    // cancels a run how the run stands: neither returns a list.
    let no_list = [
        "change_set_apply",
        "plan_rehearse",
        "run_cancel",
        "dev_run_cancel",
    ];
    let lists = |tool: &&Tool| !no_list.contains(&&*tool.name);
    for tool in tools.iter().filter(lists) {
        let description = tool.description.as_deref().unwrap_or_default();
        assert!(
            description.contains(&format!("{} KiB", MAX_LIST_BYTES / 1024)),
            "{} says what its list is bounded to: {description:?}",
            tool.name
        );
    }
}

#[test]
fn a_client_that_opens_with_initialize_is_served_too() {
    let project = ScratchProject::new();

    let ((tools, result), run) = project.mcp_with(
        &[],
        &[],
        &["mcp"],
        ClientLifecycleMode::Initialize,
        async |client| {
            let tools = client.list_all_tools().await.expect("list the tools");
            (tools, machines_list(client).await)
        },
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(tools.len(), 11, "{run}");
    assert_eq!(value(&result)["machines"][0]["id"], "scratch", "{run}");
}

#[test]
fn a_client_that_asks_for_nothing_ends_the_server_cleanly() {
    let project = ScratchProject::new();

    // A stdin that is closed from the start.
    let closed = project.lusid(&["mcp"]);
    // A client that sends `server/discover` and nothing after it.
    let ((), discovered) = project.mcp(&["mcp"], async |_| ());

    assert_eq!(closed.code, Some(0), "{closed}");
    assert_eq!(closed.stdout, "", "{closed}");
    assert_eq!(discovered.code, Some(0), "{discovered}");
    assert_eq!(discovered.stdout.lines().count(), 1, "{discovered}");
}

#[test]
fn the_machines_tool_returns_what_machines_list_json_prints_each_plan_by_its_name() {
    let project = ScratchProject::new();
    add_machines(&project, 2);
    let listed = machines_list_json(&project);

    let (result, run) = project.mcp(&["mcp"], machines_list);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(listed.as_array().map(Vec::len), Some(3), "{listed}");
    assert_eq!(
        value(&result),
        &json!({ "machines": listed, "cut": null }),
        "{run}"
    );
    let plans: Vec<&Value> = value(&result)["machines"]
        .as_array()
        .expect("machines is an array")
        .iter()
        .map(|machine| &machine["plan"])
        .collect();
    assert_eq!(
        plans,
        [
            &json!(PLAN_NAME),
            &json!("plans/web.lusid"),
            &json!("plans/web.lusid")
        ],
        "{run}"
    );
}

#[test]
fn a_machines_list_over_the_bound_is_cut_and_says_so() {
    let project = ScratchProject::new();
    add_machines(&project, 400);
    let listed = machines_list_json(&project);
    let listed = listed.as_array().expect("the machines are an array");
    assert!(
        serde_json::to_string(listed).expect("encode").len() > MAX_LIST_BYTES,
        "the whole list is over the bound"
    );

    let (result, run) = project.mcp(&["mcp"], machines_list);

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    let machines = value["machines"].as_array().expect("machines is an array");
    assert_eq!(
        value["cut"],
        json!({ "returned": machines.len(), "total": 401 })
    );
    assert_eq!(machines[..], listed[..machines.len()], "the first machines");
    let fits = |count: usize| {
        serde_json::to_string(&listed[..count])
            .expect("encode")
            .len()
            <= MAX_LIST_BYTES
    };
    assert!(fits(machines.len()), "what is returned is within the bound");
    assert!(
        !fits(machines.len() + 1),
        "one machine more would be over it"
    );
}

/// The resource types `resource/src/resources/mod.rs` declares, each by
/// the id a plan names it by: a module's name with `-` for each `_`.
fn declared_resource_types() -> Vec<String> {
    include_str!("../../../resource/src/resources/mod.rs")
        .lines()
        .filter_map(|line| line.strip_prefix("pub mod ")?.strip_suffix(';'))
        .map(|module| module.replace('_', "-"))
        .collect()
}

/// The names of the params under `key` of a shape, `required` or
/// `optional`, each of which has a type and says what it means.
fn param_names<'shape>(shape: &'shape Value, key: &str) -> Vec<&'shape str> {
    let params = shape[key].as_array().expect("an array of params");
    params
        .iter()
        .map(|param| {
            for word in ["type", "means"] {
                let said = param[word].as_str().unwrap_or_default();
                assert!(!said.is_empty(), "{param} has its {word}");
            }
            param["name"].as_str().expect("a param has a name")
        })
        .collect()
}

#[test]
fn the_resource_types_tool_lists_every_type_and_each_state_of_a_file_with_its_params() {
    let project = ScratchProject::new();

    let (result, run) = project.mcp(&["mcp"], async |client| {
        // The tool reads no project: it answers over a `lusid.toml` that
        // no longer loads.
        fs::write(project.config_file(), "machines = 7\n").expect("write lusid.toml");
        client
            .call_tool(CallToolRequestParams::new("resource_types"))
            .await
            .expect("call the resource types tool")
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    let types = value["resource_types"].as_array().expect("an array");
    let ids: Vec<&str> = types
        .iter()
        .map(|entry| entry["resource_type"].as_str().expect("a type has an id"))
        .collect();
    // Every type together is over the list's bound, so the list holds
    // the first types and `others` names the rest, each by its id.
    let others: Vec<&str> = value["others"]
        .as_array()
        .expect("an array")
        .iter()
        .map(|id| id.as_str().expect("an id"))
        .collect();
    assert_eq!(
        [ids.clone(), others].concat(),
        declared_resource_types(),
        "{run}"
    );
    assert_eq!(
        value["cut"],
        json!({ "returned": ids.len(), "total": declared_resource_types().len() }),
        "{run}"
    );

    let file = types
        .iter()
        .find(|entry| entry["resource_type"] == "file")
        .expect("the list holds the file type");
    let shapes: Vec<(&Value, Vec<&str>, Vec<&str>)> = file["shapes"]
        .as_array()
        .expect("an array of shapes")
        .iter()
        .map(|shape| {
            assert_eq!(shape["when"]["param"], "state", "{shape}");
            (
                &shape["when"]["is"],
                param_names(shape, "required"),
                param_names(shape, "optional"),
            )
        })
        .collect();
    let all = vec!["mode", "user", "group", "sudo"];
    assert_eq!(
        shapes,
        [
            (&json!("sourced"), vec!["source", "path"], all.clone()),
            (&json!("linked"), vec!["source", "path"], vec!["sudo"]),
            (&json!("present"), vec!["path"], all),
            (&json!("absent"), vec!["path"], vec!["sudo"]),
        ]
    );
    let sourced = &file["shapes"][0];
    assert_eq!(sourced["required"][0]["type"], "host-path", "{sourced}");
    assert_eq!(sourced["required"][1]["type"], "target-path", "{sourced}");

    // No machine was reached: no worker ran, so none kept a record.
    assert!(!project.has_records_dir(), "{run}");
    assert!(!project.target().exists(), "{run}");
}

#[test]
fn the_machines_tool_reads_lusid_toml_as_it_stands_at_the_call() {
    let project = ScratchProject::new();

    let ((before, after, broken), run) = project.mcp(&["mcp"], async |client| {
        let before = machines_list(client).await;
        add_machines(&project, 1);
        let after = machines_list(client).await;
        fs::write(project.config_file(), "machines = 7\n").expect("write lusid.toml");
        let broken = machines_list(client).await;
        (before, after, broken)
    });

    assert_eq!(run.code, Some(0), "{run}");
    let ids = |result: &CallToolResult| -> Vec<Value> {
        let machines = value(result)["machines"].as_array().expect("an array");
        machines
            .iter()
            .map(|machine| machine["id"].clone())
            .collect()
    };
    assert_eq!(ids(&before), ["scratch"], "{run}");
    assert_eq!(ids(&after), ["scratch", "web-0000"], "{run}");
    assert_eq!(broken.is_error, Some(true), "{broken:?}");
    assert_eq!(broken.structured_content, None, "{broken:?}");
    let message = text(&broken);
    assert!(
        message.contains("failed to parse machines file")
            && message.contains(&project.config_file().display().to_string()),
        "the error says what failed and names the file: {message:?}"
    );
}

#[test]
fn every_line_on_stdout_is_a_protocol_message_under_log_debug() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let (_, run) = project.mcp(&["--log", "debug", "mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools");
        machines_list(client).await;
        // A call that runs a worker, which logs at debug too.
        plan_tree(client, "scratch").await;
        fs::write(project.config_file(), "machines = 7\n").expect("write lusid.toml");
        machines_list(client).await;
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert!(
        run.stderr.contains("DEBUG"),
        "the log is at debug, on stderr: {run}"
    );
    assert!(run.stdout.ends_with('\n'), "stdout is whole lines: {run}");
    let messages: Vec<ServerJsonRpcMessage> = run
        .stdout
        .lines()
        .map(|line| {
            serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("{line:?} is no protocol message ({error}): {run}"))
        })
        .collect();
    // An answer each to `server/discover`, `tools/list` and the three calls.
    assert_eq!(messages.len(), 5, "{run}");
    for message in &messages {
        assert!(
            matches!(message, ServerJsonRpcMessage::Response(_)),
            "{message:?} is an answer: {run}"
        );
    }
}

#[test]
fn the_plan_tree_tool_returns_the_tree_of_a_scratch_plan_and_leaves_the_target_as_it_was() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    assert!(!project.target().exists(), "nothing is at the target yet");

    let (result, run) = project.mcp(&["mcp"], async |client| plan_tree(client, "scratch").await);

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    assert_eq!(value["cut"], Value::Null, "{run}");
    // The stream's own tree, flat, from the root down: the root, the
    // plan's one item, and the item's one atom, each with its depth, which
    // is all a node holds of where it stands. The item carries its id, and
    // the root none.
    let nodes = value["nodes"].as_array().expect("nodes is an array");
    assert_eq!(nodes.len(), 3, "{run}");
    let branch = |depth: usize, meta: Value| json!({ "depth": depth, "meta": meta, "atom": null, "epoch": null });
    assert_eq!(nodes[0], branch(0, json!({})), "{run}");
    let item_id =
        json!({ "id": { "PlanItem": { "path": "directory", "plan_id": { "Path": PLAN_NAME } } } });
    assert_eq!(nodes[1], branch(1, item_id), "{run}");
    let atom = &nodes[2];
    let fields: Vec<&String> = atom
        .as_object()
        .expect("a node is an object")
        .keys()
        .collect();
    assert_eq!(fields, ["atom", "depth", "epoch", "meta"], "{run}");
    assert_eq!(atom["depth"], 2, "{run}");
    // The plan's first epoch, counted from 1.
    assert_eq!(atom["epoch"], 1, "{run}");
    assert_eq!(
        atom["atom"],
        json!({
            "key": key_of("directory", &project.target()),
            "paths": ["directory"],
            "resource": { "Directory": { "Present": { "path": project.target() } } },
        }),
        "the atom as the stream's tree holds it: {run}"
    );
    assert_eq!(
        atom["meta"]["id"],
        json!({ "SubItem": { "scope": { "Atoms": "directory" }, "item_id": "directory" } }),
        "the atom's own id, as the stream holds it: {run}"
    );

    assert!(
        !project.target().exists(),
        "the directory the plan manages was not made: {run}"
    );
}

#[test]
fn a_plan_mistake_is_a_tool_error_with_the_message_the_file_and_the_place() {
    let project = ScratchProject::new();
    // The mistake: no directory has the state "presnt".
    project.write_plan(&directory_plan(&project.target()).replace("present", "presnt"));

    let (result, run) = project.mcp(&["mcp"], async |client| plan_tree(client, "scratch").await);

    // The server goes on: the failure is the tool's, not the session's.
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(result.is_error, Some(true), "{result:?}");
    assert_eq!(result.structured_content, None, "{result:?}");
    let message = text(&result);
    // The mistake is on line 8 of `directory_plan`, and its value starts
    // at column 14.
    let place = format!("{PLAN_NAME}:8:14: ");
    assert!(
        message.starts_with("the run failed (plan): ") && message.contains(&place),
        "the error names the file and the place: {message:?}"
    );
    assert!(
        message.contains("presnt"),
        "the error holds the plan error's message: {message:?}"
    );
    assert!(
        message.contains("lusid-apply exited with code 1"),
        "the error says how the worker exited: {message:?}"
    );
}

#[test]
fn a_plan_tree_over_the_bound_is_cut_and_says_so() {
    let project = ScratchProject::new();
    let items = 400;
    project.write_plan(&directories_plan(&project, items));

    let (result, run) = project.mcp(&["mcp"], async |client| plan_tree(client, "scratch").await);

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    let nodes = value["nodes"].as_array().expect("nodes is an array");
    // The root, then a branch and its one atom for each item.
    let total = 1 + 2 * items;
    assert_eq!(
        value["cut"],
        json!({ "returned": nodes.len(), "total": total })
    );
    // The first nodes, in the tree's order: the root, then each item's
    // branch and its atom.
    assert_eq!(nodes[0]["depth"], 0);
    for (place, node) in nodes.iter().enumerate().skip(1) {
        let item = format!("d-{:04}", (place - 1) / 2);
        if place % 2 == 1 {
            assert_eq!(node["meta"]["id"]["PlanItem"]["path"], item);
        } else {
            assert_eq!(node["atom"]["paths"], json!([item]));
        }
    }
    let bytes = |nodes: &[Value]| serde_json::to_string(nodes).expect("encode").len();
    assert!(
        bytes(nodes) <= MAX_LIST_BYTES,
        "what is returned is within the bound"
    );
    // The node left out first has the shape of the one two before it: a
    // branch follows an atom and an atom a branch, and the names are of one
    // length, so it is no shorter.
    let like_the_next = &nodes[nodes.len() - 2..nodes.len() - 1];
    assert!(
        bytes(nodes) + 1 + bytes(like_the_next) - 2 > MAX_LIST_BYTES,
        "one node more would be over it"
    );
}

/// The length of `text` as JSON, between its quotes: what a tool error's
/// bound counts.
fn json_bytes(text: &str) -> usize {
    serde_json::to_string(text).expect("encode").len() - 2
}

/// The parts of a tool error that was cut: its first, how many bytes were
/// left out of how many, and its last. Panics where `text` says nothing of
/// a cut.
fn cut_error(text: &str) -> (&str, usize, usize, &str) {
    let said = "the error says it was cut";
    let (first, rest) = text.split_once("\n[cut: ").expect(said);
    let (note, last) = rest.split_once("]\n").expect(said);
    let (left_out, rest) = note.split_once(" of the ").expect(said);
    let whole = rest
        .strip_suffix(" bytes of this error were left out here")
        .expect(said);
    let number = |digits: &str| digits.parse().expect("a number of bytes");
    (first, number(left_out), number(whole), last)
}

#[test]
fn a_tool_error_over_its_bound_is_cut_to_it_and_says_how_much_was_left_out() {
    let project = ScratchProject::new();
    // The mistake: no directory has this state, and the plan error quotes
    // it, so the error is over the bound on a whole list by itself.
    let state = "x".repeat(40_000);
    project.write_plan(&directory_plan(&project.target()).replace("present", &state));

    let ((tree, preview), run) = project.mcp(&["--log", "warn", "mcp"], async |client| {
        (
            plan_tree(client, "scratch").await,
            plan_preview(client, "scratch").await,
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    for (tool, result) in [("plan_tree", &tree), ("plan_preview", &preview)] {
        assert_eq!(result.is_error, Some(true), "{tool}: {result:?}");
        assert_eq!(result.structured_content, None, "{tool}: {result:?}");
        let message = text(result);
        assert!(
            json_bytes(message) <= MAX_ERROR_BYTES,
            "{tool}: {} bytes",
            json_bytes(message)
        );
        let (first, left_out, whole, last) = cut_error(message);
        assert!(whole > state.len(), "{tool}: the whole was {whole} bytes");
        assert_eq!(
            first.len() + left_out + last.len(),
            whole,
            "{tool}: what is returned and what was left out are the whole"
        );
        assert!(
            first.starts_with("the run failed (plan): "),
            "{tool}: the error opens as it did: {first:?}"
        );
        assert!(
            last.ends_with(
                "; expected one of: [\"sourced\", \"linked\", \"present\", \"absent\"] \
                 (lusid-apply exited with code 1)"
            ),
            "{tool}: the error ends as it did: {last:?}"
        );
    }
    // The server's own log holds the whole of each, at `warn`: no bound
    // holds that line. The worker logs the plan error too, and `lusid`
    // passes its lines on, but a worker that carries on waits on no write
    // to its log, so a line of its own this long may be cut, and then the
    // next line of the log follows it with no newline between.
    for tool in ["plan_tree", "plan_preview"] {
        // The field's value as the log writes it, in its quotes. The log
        // colors the field's name, so `tool=` does not come right before.
        let named = format!("{tool:?}");
        assert!(
            run.stderr.lines().any(|line| {
                line.contains("a tool failed") && line.contains(&named) && line.contains(&state)
            }),
            "the server's log holds the error of {tool} whole"
        );
    }
}

/// An argument that does not read is answered by `rmcp`, in a tool error
/// that repeats the caller's value. It is cut as the server's own are.
#[test]
fn a_tool_error_for_an_argument_that_does_not_read_is_cut_to_the_bound_too() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let dev = "x".repeat(40_000);

    let (result, run) = project.mcp(&["mcp"], async |client| {
        call_with(
            client,
            "plan_tree",
            json!({ "machine": "scratch", "dev": dev }),
        )
        .await
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(result.is_error, Some(true), "{result:?}");
    let message = text(&result);
    assert!(
        json_bytes(message) <= MAX_ERROR_BYTES,
        "{} bytes",
        json_bytes(message)
    );
    let (first, left_out, whole, last) = cut_error(message);
    assert!(whole > dev.len(), "the whole was {whole} bytes");
    assert_eq!(first.len() + left_out + last.len(), whole);
    assert!(
        first.starts_with("failed to deserialize parameters: invalid type: string \"xxx"),
        "the error opens with the library's words: {first:?}"
    );
    assert!(
        last.ends_with("expected a boolean"),
        "the error ends with what was expected: {last:?}"
    );
    assert!(!project.target().exists(), "no run started: {run}");
}

/// What a tool that takes `dev` says of the wait a call makes on its dev
/// VM's boot.
const DEV_VM_WAIT: &str = "A call that reaches a dev VM first waits up to 180 seconds for the VM to be ready. \
     The server boots a VM that is not running, and makes one that does not exist yet, \
     from a cloud image lusid downloads, which can take minutes. \
     The boot is the server's, and goes on whatever becomes of the call. \
     One VM boots at a time in a session. \
     Where the VM is not ready by then, nothing is started in it, \
     and a later call waits on the same boot.";

/// What a reading tool that takes `dev` says of a result where its dev VM
/// is not up.
const DEV_VM_NOT_UP: &str = "Where the VM is not ready within the wait, `vm` is `booting`, \
     or `waiting` where its boot has not begun since another VM of the session is booting, \
     and every other key of the result is null: that is a result, and no tool error. \
     Call again until `vm` is `up`.";

#[test]
fn each_tool_that_reaches_a_machine_says_what_that_does_each_way() {
    let project = ScratchProject::new();

    let (tools, run) = project.mcp(&["mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools")
    });

    assert_eq!(run.code, Some(0), "{run}");
    // Each tool, and what it says of the run whatever the way.
    let reaching = [
        (
            "plan_tree",
            "The run only parses: it probes nothing and runs no operation.",
        ),
        (
            "plan_preview",
            "The run is a preview: it probes every atom of every epoch and runs no operation. \
             A probe reads the machine, and the probe of a `@resource/command` atom runs \
             the command the plan gives it as `is_installed`. \
             The probe of a `@resource/pacman-upgrade` atom fetches pacman's databases into a \
             directory of lusid's own, under `sudo`, and leaves the machine's own as they were.",
        ),
    ];
    // The three tools that read a machine's records start no run, and each
    // says what its read stages: the worker, and nothing else.
    for name in ["runs_list", "run_events", "operation_output"] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("the server lists {name}: {run}"));
        let description = tool.description.as_deref().unwrap_or_default();
        let says = [
            CHANGES_NOTHING,
            "How the machine is reached is read from its entry, as `lusid runs <machine>` \
             reads it: over SSH where the entry has a `remote`, and else on this machine, \
             which must then be the machine named.",
            "The read starts lusid's worker there to read the records: it runs no plan, \
             is no run, keeps no record of its own, and takes nothing from a run in flight.",
            "What reaching the machine stages there is lusid's worker, and nothing else: \
             no plan and no secrets.",
            // This machine.
            "On this machine, the read writes lusid's worker into lusid's cache directory here.",
            // The dev VM.
            "In the dev VM, which the call waited on, it copies the worker into the VM. \
             The VM is left running.",
            DEV_VM_WAIT,
            DEV_VM_NOT_UP,
            // Over SSH.
            "Over SSH, it connects to the machine and puts the worker under /var/lib/lusid there, \
             with sudo for a user other than root, and sets whose that directory and \
             lusid's stage in it are. \
             A host key seen for the first time is added to ~/.ssh/known_hosts here.",
        ];
        for sentence in says {
            assert!(
                description.contains(sentence),
                "{name} says {sentence:?}: {description:?}"
            );
        }
    }
    for (name, of_the_run) in reaching {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("the server lists {name}: {run}"));
        let description = tool.description.as_deref().unwrap_or_default();
        let says = [
            CHANGES_NOTHING,
            of_the_run,
            // How the way is picked.
            "How the machine is reached is read from its entry, as `lusid preview <machine>` \
             reads it: over SSH where the entry has a `remote`, and else on this machine, \
             which must then be the machine named.",
            // This machine.
            "On this machine, the run writes lusid's worker into lusid's cache directory here.",
            // The dev VM.
            "In the dev VM, which the call waited on, \
             it copies into the VM the worker, and into a directory of the run's own \
             the plan's secrets where it has any. \
             The secrets go with the VM's own key, which reads them. \
             For an entry with a `remote` it copies into that directory the plan directory \
             and what the plan reads of the project outside it too, \
             and the run refuses a `linked` item, whose link would lead into that copy. \
             The VM of an entry with no `remote` mounts the project read-only, \
             at the path it has on this machine, and the run reads it there: \
             a `linked` item holds, and a plan that reads a file \
             a symlink leads to outside the project is a tool error. \
             The run removes its directory at its end, and the worker stays. \
             The VM is left running.",
            DEV_VM_WAIT,
            DEV_VM_NOT_UP,
            // Over SSH.
            "Over SSH, it connects to the machine and stages lusid's own files \
             under /var/lib/lusid there, with sudo for a user other than root: \
             the worker, and in a directory of the run's own the plan directory, \
             what the plan reads of the project outside that directory, \
             and the plan's secrets where it has any. \
             The run refuses a `linked` item there too. \
             The run removes its directory at its end, and the worker stays.",
        ];
        for sentence in says {
            assert!(
                description.contains(sentence),
                "{name} says {sentence:?}: {description:?}"
            );
        }
    }
}

/// The name of a run that no machine here keeps a record of.
pub(crate) const NO_SUCH_RUN: &str = "20261206-023643-123-apply";

/// Each tool that reaches a machine takes the machine and `dev`, the name
/// of the verbs' flag for the dev VM, and beside them only what is its
/// own: `via` is a tool error before any run, as any argument the tool
/// does not take is.
#[test]
fn each_tool_that_reaches_a_machine_takes_the_machine_and_dev_and_refuses_via() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    // Each tool, what it takes beside the machine and `dev`, and what it
    // must be handed of that.
    // Then what it says it takes, where it is handed `via`.
    let two = "`machine` or `dev`";
    let reaching: [(&'static str, &[&str], Value, &str); 5] = [
        ("plan_tree", &[], json!({}), two),
        (
            "plan_preview",
            &["select"],
            json!({}),
            "one of `machine`, `dev`, `select`",
        ),
        (
            "runs_list",
            &["before"],
            json!({}),
            "one of `machine`, `dev`, `before`",
        ),
        (
            "run_events",
            &["from", "run"],
            json!({ "run": NO_SUCH_RUN }),
            "one of `machine`, `dev`, `run`, `from`",
        ),
        (
            "operation_output",
            &["from", "matching", "operation", "run"],
            json!({ "run": NO_SUCH_RUN, "operation": "0.0" }),
            "one of `machine`, `dev`, `run`, `operation`, `from`, `matching`",
        ),
    ];
    let with = |own: &Value, more: Value| {
        let mut arguments = own.as_object().expect("an object").clone();
        arguments.extend(more.as_object().expect("an object").clone());
        Value::Object(arguments)
    };

    let ((tools, calls), run) = project.mcp(&["mcp"], async |client| {
        let tools = client.list_all_tools().await.expect("list the tools");
        let mut calls = Vec::new();
        for (tool, _, own, expected) in &reaching {
            let dev_false = with(own, json!({ "machine": "scratch", "dev": false }));
            // A machine `lusid.toml` does not hold, in its dev VM: the
            // argument is taken, and the machine is looked up first.
            let dev_true = with(own, json!({ "machine": "nowhere", "dev": true }));
            let via = with(own, json!({ "machine": "scratch", "via": "local" }));
            calls.push((
                *tool,
                *expected,
                call_with(client, tool, dev_false).await,
                call_with(client, tool, dev_true).await,
                call_with(client, tool, via).await,
            ));
        }
        (tools, calls)
    });

    assert_eq!(run.code, Some(0), "{run}");
    for (name, takes, own, _) in &reaching {
        let tool = tools
            .iter()
            .find(|tool| tool.name == *name)
            .unwrap_or_else(|| panic!("the server lists {name}: {run}"));
        let schema = serde_json::to_value(&tool.input_schema).expect("encode the schema");
        let properties: Vec<&str> = schema["properties"]
            .as_object()
            .unwrap_or_else(|| panic!("{name}: {schema}"))
            .keys()
            .map(String::as_str)
            .collect();
        let mut expected = [&["dev", "machine"], *takes].concat();
        expected.sort_unstable();
        assert_eq!(properties, expected, "{name}: {schema}");
        assert_eq!(
            schema["properties"]["dev"]["type"], "boolean",
            "{name}: {schema}"
        );
        let mut required: Vec<&str> = own
            .as_object()
            .expect("an object")
            .keys()
            .map(String::as_str)
            .collect();
        required.insert(0, "machine");
        // In any order: the schema lists them as the tool's arguments are
        // declared.
        required.sort_unstable();
        let mut schema_requires: Vec<&str> = schema["required"]
            .as_array()
            .unwrap_or_else(|| panic!("{name}: {schema}"))
            .iter()
            .filter_map(Value::as_str)
            .collect();
        schema_requires.sort_unstable();
        assert_eq!(schema_requires, required, "{name}: {schema}");
        assert_eq!(schema["additionalProperties"], false, "{name}: {schema}");
    }
    for (tool, expected, dev_false, dev_true, via) in calls {
        if matches!(tool, "run_events" | "operation_output") {
            // The machine was reached, and keeps no record of the run.
            assert!(
                text(&dev_false).ends_with(&format!("keeps no record of the run {NO_SUCH_RUN}")),
                "{tool}: {dev_false:?}"
            );
        } else {
            assert_ne!(dev_false.is_error, Some(true), "{tool}: {dev_false:?}");
        }

        assert_eq!(dev_true.is_error, Some(true), "{tool}: {dev_true:?}");
        assert!(
            text(&dev_true).ends_with("machine id not found: nowhere"),
            "{tool}: {dev_true:?}"
        );

        assert_eq!(via.is_error, Some(true), "{tool}: {via:?}");
        assert_eq!(
            text(&via),
            format!("failed to deserialize parameters: unknown field `via`, expected {expected}"),
            "{tool}"
        );
    }
    assert!(!project.target().exists(), "{run}");
}

/// `dev: true` takes the machine's dev VM in place of the machine, as the
/// verbs' `--dev` does: with no directory a VM is kept under, the run stops
/// where lusid looks for it, before any VM, and nothing runs here. The
/// same machine with no `dev` starts its worker here, which fails with no
/// home to run in.
// Rests on a build for Linux, which alone holds the dev VM.
#[cfg(target_os = "linux")]
#[test]
fn dev_takes_the_way_of_the_dev_vm_in_place_of_the_machine() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    // Neither variable says where lusid's data directory is.
    let (calls, run) = project.mcp_without(&["HOME", "XDG_DATA_HOME"], &["mcp"], async |client| {
        let mut calls = Vec::new();
        let reaching = [
            "plan_tree",
            "plan_preview",
            "runs_list",
            "run_events",
            "operation_output",
        ];
        for tool in reaching {
            let own = match tool {
                "run_events" => json!({ "run": NO_SUCH_RUN }),
                "operation_output" => json!({ "run": NO_SUCH_RUN, "operation": "0.0" }),
                _ => json!({}),
            };
            let with_its_own = |mut arguments: Value| {
                let own = own.as_object().expect("an object").clone();
                arguments.as_object_mut().expect("an object").extend(own);
                arguments
            };
            let dev = json!({ "machine": MACHINE, "dev": true });
            let here = json!({ "machine": MACHINE });
            let dev = call_with(client, tool, with_its_own(dev)).await;
            let here = call_with(client, tool, with_its_own(here)).await;
            calls.push((tool, dev, here));
        }
        calls
    });

    assert_eq!(run.code, Some(0), "{run}");
    for (tool, dev, here) in calls {
        assert_eq!(dev.is_error, Some(true), "{tool}: {dev:?}");
        assert!(
            text(&dev)
                .contains("failed to set up lusid's directories and HTTP client for the dev VM"),
            "{tool}: {dev:?}"
        );
        if matches!(tool, "plan_tree" | "plan_preview") {
            assert!(
                text(&here).ends_with("(lusid-apply exited with code 2)"),
                "{tool}: {here:?}"
            );
        } else {
            // The worker of a read started here too, and finds no
            // directory its records are kept under.
            assert_eq!(
                text(&here),
                format!(
                    "the records of machine {MACHINE:?} were not read: \
                     lusid-apply exited with code 2"
                ),
                "{tool}"
            );
        }
    }
    assert!(!project.target().exists(), "{run}");
}

#[test]
fn the_plan_tree_tool_refuses_a_machine_it_cannot_reach() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    // A machine that is not this one, with no `remote`.
    let mut config = fs::read_to_string(project.config_file()).expect("read lusid.toml");
    config.push_str(
        r#"
[machines.elsewhere]
hostname = "lusid-test-no-such-host"
arch = "aarch64"
os = { type = "linux", linux = "arch" }
plan = "./plan.lusid"
set = "lusid-test"
"#,
    );
    fs::write(project.config_file(), config).expect("write lusid.toml");

    let ((unknown, not_here), run) = project.mcp(&["mcp"], async |client| {
        (
            plan_tree(client, "nowhere").await,
            plan_tree(client, "elsewhere").await,
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    let refusal = |result: &CallToolResult| {
        assert_eq!(result.is_error, Some(true), "{result:?}");
        text(result).to_owned()
    };
    // No run began, so none reached its final event.
    let no_run = "the run did not reach its final event: ";
    assert_eq!(
        refusal(&unknown),
        format!("{no_run}machine id not found: nowhere"),
        "{run}"
    );
    // The words the command line gives the entry in the build under
    // test, which name no flag. lusid has no image of an Arch on
    // aarch64, so no build offers the entry its dev VM.
    assert_eq!(
        refusal(&not_here),
        format!(
            "{no_run}{}",
            not_this_machine(
                "elsewhere",
                "lusid-test-no-such-host",
                Arch::Aarch64,
                &Os::Linux(Linux::Arch)
            )
        ),
        "{run}"
    );
}

#[test]
fn calls_made_at_once_each_get_the_tree() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    // Each run writes the worker to one path in lusid's cache and then
    // starts it, so runs that overlapped would start a file half written.
    let (results, run) = project.mcp(&["mcp"], async |client| {
        let call = || plan_tree(client, "scratch");
        tokio::join!(call(), call(), call(), call(), call(), call())
    });

    assert_eq!(run.code, Some(0), "{run}");
    let (a, b, c, d, e, f) = results;
    for result in [a, b, c, d, e, f] {
        let nodes = value(&result)["nodes"].as_array().map(Vec::len);
        assert_eq!(nodes, Some(3), "{run}");
    }
}

#[test]
fn the_preview_tool_returns_the_change_set_of_a_plan_of_two_epochs_and_leaves_the_target_as_it_was()
{
    let project = ScratchProject::new();
    project.write_plan(&two_epochs_plan(&project));
    assert!(!project.target().exists(), "nothing is at the target yet");

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    let target = project.target();
    let child = target.join("child");
    // The changes of both epochs, then the handler the second one fires,
    // where the plan hangs one.
    // The child was probed with no parent there, and its change is
    // predicted all the same, and marked.
    let mut entries = vec![
        json!({
            "entry": "atom",
            "key": key_of("directory", &target),
            "paths": ["parent"],
            "resource_type": "directory",
            "follows_a_change": false,
            "pulled_in": false,
            "answer": "Change",
            "kind": "Added",
            "left_offline": null,
            "waits_on": [],
            "error": null,
            "change": format!("Directory::Create(path = {})", target.display()),
            "shortened": [],
        }),
        json!({
            "entry": "atom",
            "key": key_of("directory", &child),
            "paths": ["child"],
            "resource_type": "directory",
            "follows_a_change": true,
            "pulled_in": false,
            "answer": "Change",
            "kind": "Added",
            "left_offline": null,
            "waits_on": [],
            "error": null,
            "change": format!("Directory::Create(path = {})", child.display()),
            "shortened": [],
        }),
    ];
    let handlers = handler_entries(&project);
    let fired = handlers.len();
    entries.extend(handlers);
    assert_eq!(value["entries"], json!(entries), "{run}");
    assert_eq!(value["cut"], Value::Null, "{run}");
    assert_eq!(
        value["counts"],
        json!({ "atoms": 2, "would_change": 2, "unknown": 0, "failed": 0, "handlers": fired, "removals": 0 }),
        "{run}"
    );
    let digest = value["digest"].as_str().expect("the digest is a string");
    assert!(is_a_digest(digest), "{digest:?}: {run}");
    assert_eq!(
        value["covers"],
        format!(
            "{}2 atom(s) would change. \
             The digest and the counts are of the whole change set, \
             whatever was cut from the list.",
            covers_every_atom(2)
        ),
        "{run}"
    );

    assert!(!project.target().exists(), "nothing was made: {run}");
}

#[test]
fn the_digest_the_preview_tool_returns_is_the_one_lusid_s_own_preview_gives() {
    let project = ScratchProject::new();
    project.write_plan(&two_epochs_plan(&project));
    // The digest of the tool's preview and of lusid's own, for the plan
    // and the target as they stand.
    let both = || {
        let (result, run) = project.mcp(&["mcp"], async |client| {
            plan_preview(client, "scratch").await
        });
        assert_eq!(run.code, Some(0), "{run}");
        let of_tool = value(&result)["digest"]
            .as_str()
            .unwrap_or_else(|| panic!("the digest is a string: {run}"))
            .to_owned();
        let own = project.lusid(&["preview", MACHINE, "--json"]);
        assert_eq!(own.code, Some(0), "{own}");
        (of_tool, change_set(&own).digest().to_owned())
    };

    let (of_tool, of_lusid) = both();
    // The first epoch's directory is there now, so the change set is
    // another, and so is its digest.
    fs::create_dir(project.target()).expect("make the target");
    let (of_tool_after, of_lusid_after) = both();

    assert_eq!(of_tool, of_lusid);
    assert_eq!(of_tool_after, of_lusid_after);
    assert_ne!(of_tool, of_tool_after, "a digest names one change set");
}

// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn an_atom_the_change_set_marks_unknown_comes_back_from_the_preview_tool_as_unknown() {
    // The plan writes a program and then probes a command through it, so
    // the command's probe cannot be started until the program is applied.
    let project = program_then_command("{tool}");

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let target = project.target().display().to_string();
    let value = value(&result);
    let entries = value["entries"].as_array().expect("entries is an array");
    let unknown: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry["answer"] == "Unknown")
        .collect();
    assert_eq!(
        unknown,
        [&json!({
            "entry": "atom",
            "key": "command:check",
            "paths": ["check"],
            "resource_type": "command",
            "follows_a_change": true,
            "pulled_in": false,
            "answer": "Unknown",
            "kind": null,
            "left_offline": null,
            "waits_on": [
                format!("file:{target}/tool"),
                format!("file.mode:{target}/tool"),
            ],
            "error": null,
            "change": null,
            "shortened": [],
        })],
        "{run}"
    );
    assert_eq!(
        value["counts"],
        json!({ "atoms": 4, "would_change": 3, "unknown": 1, "failed": 0, "handlers": 0, "removals": 0 }),
        "{run}"
    );
    assert_eq!(
        value["covers"],
        "The whole plan: an answer for each of its 4 atom(s). \
         3 atom(s) would change, 1 unknown. \
         The digest and the counts are of the whole change set, \
         whatever was cut from the list.",
        "{run}"
    );
    assert!(!project.target().exists(), "nothing was made: {run}");
}

#[test]
fn the_preview_tool_lists_an_atom_that_would_not_change_after_those_that_would() {
    let project = ScratchProject::new();
    project.write_plan(&two_epochs_plan(&project));
    // The first epoch's directory is there already.
    fs::create_dir(project.target()).expect("make the target");

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    let entries = value["entries"].as_array().expect("entries is an array");
    // The parent's key is first in the order of the keys, and it would not
    // change, so it stands last: after the child, and after the handler
    // where the plan hangs one.
    let text = |value: &Value| value.as_str().expect("a text").to_owned();
    let listed: Vec<[String; 2]> = entries
        .iter()
        .map(|entry| match entry["entry"].as_str() {
            Some("atom") => [text(&entry["paths"][0]), text(&entry["answer"])],
            _ => [text(&entry["item"]), text(&entry["entry"])],
        })
        .collect();
    let handlers = handler_entries(&project).len();
    let mut wanted = vec![["child", "Change"]];
    wanted.extend(vec![["child", "handler"]; handlers]);
    wanted.push(["parent", "NoChange"]);
    assert_eq!(listed, wanted, "{run}");
    // Nothing would change ahead of the child, so its answer is what an
    // apply would find.
    assert_eq!(entries[0]["follows_a_change"], false, "{run}");
    let last = entries.last().expect("the parent's entry");
    assert_eq!(last["kind"], Value::Null, "{run}");
    assert_eq!(last["change"], Value::Null, "{run}");
    assert_eq!(
        value["counts"],
        json!({ "atoms": 2, "would_change": 1, "unknown": 0, "failed": 0, "handlers": handlers, "removals": 0 }),
        "{run}"
    );
    assert!(
        !project.target().join("child").exists(),
        "nothing was made: {run}"
    );
}

#[test]
fn the_preview_tool_shows_a_file_s_write_as_a_diff_and_names_its_atom_as_the_plan_tree_does() {
    let project = ScratchProject::new();
    project.write_plan(&file_plan(&project, "hello\nworld\n"));
    assert!(!project.target().exists(), "nothing is at the target yet");

    let ((preview, tree), run) = project.mcp(&["mcp"], async |client| {
        (
            plan_preview(client, "scratch").await,
            plan_tree(client, "scratch").await,
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    let preview = value(&preview);
    assert_eq!(preview["cut"], Value::Null, "{run}");
    let entries = preview["entries"].as_array().expect("entries is an array");
    assert_eq!(entries.len(), 1, "{run}");
    let entry = &entries[0];
    // The atom is named as the plan tree names it.
    let nodes = value(&tree)["nodes"].as_array().expect("nodes is an array");
    let atoms: Vec<&Value> = nodes
        .iter()
        .filter(|node| !node["atom"].is_null())
        .collect();
    assert_eq!(atoms.len(), 1, "the plan's one atom: {run}");
    assert_eq!(entry["key"], atoms[0]["atom"]["key"], "{run}");
    assert_eq!(entry["key"], key_of("file", &project.target()), "{run}");
    assert_eq!(entry["paths"], atoms[0]["atom"]["paths"], "{run}");
    assert_eq!(entry["paths"], json!(["hello"]), "{run}");
    assert_eq!(entry["resource_type"], "file", "{run}");
    assert_eq!(entry["answer"], "Change", "{run}");
    assert_eq!(entry["kind"], "Added", "{run}");
    let shown = new_file_text(&project, "hello\nworld\n");
    assert!(shown.ends_with("\n---\n+ hello\n+ world\n"), "{shown:?}");
    assert_eq!(entry["change"], shown, "{run}");
    assert_eq!(entry["shortened"], json!([]), "{run}");

    assert!(
        !project.target().exists(),
        "the file the plan manages was not written: {run}"
    );
}

#[test]
fn the_run_the_preview_tool_started_asked_nothing_and_ended_as_succeeded() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let (result, run) = project.mcp(&["--log", "info", "mcp"], async |client| {
        plan_preview(client, "scratch").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        value(&result)["counts"]["would_change"],
        1,
        "the plan would change the machine: {run}"
    );
    // What the tool read, where it read it: the final event, and the exit
    // of a worker that ran to its end. A run that asks is told no by the
    // reader of its events, and ends as aborted with a worker that exits
    // 130.
    let ended = run_ended_line(&run);
    assert!(
        ended.contains("\"succeeded\"") && ended.contains("lusid-apply exited with code 0"),
        "{ended:?}"
    );
    assert!(!project.target().exists(), "nothing was made: {run}");
}

#[test]
fn the_preview_tool_says_nothing_would_change_on_a_plan_already_applied() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert!(project.target().is_dir(), "{applied}");

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    assert_eq!(
        value["covers"],
        format!(
            "{}Nothing would change. \
             The digest and the counts are of the whole change set, \
             whatever was cut from the list.",
            covers_every_atom(1)
        ),
        "{run}"
    );
    assert_eq!(
        value["counts"],
        json!({ "atoms": 1, "would_change": 0, "unknown": 0, "failed": 0, "handlers": 0, "removals": 0 }),
        "{run}"
    );
    // The plan's one atom is listed all the same, with its answer.
    assert_eq!(
        value["entries"],
        json!([{
            "entry": "atom",
            "key": key_of("directory", &project.target()),
            "paths": ["directory"],
            "resource_type": "directory",
            "follows_a_change": false,
            "pulled_in": false,
            "answer": "NoChange",
            "kind": null,
            "left_offline": null,
            "waits_on": [],
            "error": null,
            "change": null,
            "shortened": [],
        }]),
        "{run}"
    );
    assert_eq!(value["cut"], Value::Null, "{run}");
    let digest = value["digest"].as_str().expect("the digest is a string");
    assert!(is_a_digest(digest), "{digest:?}: {run}");
    // The set the apply left names this plan file.
    assert_eq!(value["set_names_another_plan"], Value::Null, "{run}");
}

/// A machine whose set was last written by another plan file than the
/// entry's: the preview tool's result says so, with the set and both
/// files, and so does the plain log of `lusid preview`, in a line of its
/// own before its first probe. Neither is refused anything.
#[test]
fn the_preview_tool_and_the_plain_log_each_say_that_the_set_names_another_plan_file() {
    let project = ScratchProject::new();
    let plan = directory_plan(&project.target());
    project.write_plan(&plan);
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    // The entry takes another plan file, under the same set's name.
    project.write_at("other.lusid", &plan);
    project.plan_at("./other.lusid");

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        value(&result)["set_names_another_plan"],
        json!({ "set": "lusid-test", "named": "plan.lusid", "plan": "other.lusid" }),
        "{run}"
    );

    let previewed = project.lusid(&["--no-tui", "preview", MACHINE]);
    assert_eq!(previewed.code, Some(0), "{previewed}");
    let said = "[set] the set lusid-test was last written by the plan file plan.lusid, \
                and this run's plan file is other.lusid: \
                two descriptions were given one set's name, or the plan file moved";
    let log = &previewed.stderr;
    let at = log.find(said).unwrap_or_else(|| panic!("{previewed}"));
    let probe = log.find("[probe]").unwrap_or_else(|| panic!("{previewed}"));
    assert!(
        at < probe,
        "the line is before the first probe: {previewed}"
    );
}

/// Hold the preview tool to what it returns where the probe of `fails`
/// fails. The preview goes on past it, and the tool returns its change
/// set: the atom's entry is `Failed` with the probe's message, and
/// `counts` says how many failed. The server keeps no such change set, so
/// the apply tool is handed none.
fn a_preview_past_a_failed_probe_is_returned_and_not_kept(
    project: &ScratchProject,
    fails: &ProbeFails,
) {
    // The plan's other atom, the directory, is there already.
    fs::create_dir(project.target()).expect("make the target");
    project.write_plan(&failing_probe_plan_beside_directory(project, fails));

    let person = Person::who_answers(yes());
    let ((preview, applied), run) = project.mcp_asking(&person, &[], async |client| {
        let preview = plan_preview(client, MACHINE).await;
        let digest = value(&preview)["digest"].as_str().expect("a digest");
        let applied = apply(client, digest).await;
        (preview, applied)
    });

    assert_eq!(run.code, Some(0), "{run}");
    let preview = value(&preview);
    assert_eq!(preview["counts"]["failed"], 1, "{run}");
    assert_eq!(preview["counts"]["atoms"], 2, "{run}");
    let failed = &preview["entries"][0];
    assert_eq!(failed["key"], fails.key.as_str(), "{run}");
    assert_eq!(failed["answer"], "Failed", "{run}");
    let error = failed["error"].as_str().expect("the probe's message");
    assert!(error.contains(&fails.says), "{run}");
    assert_eq!(preview["entries"][1]["answer"], "NoChange", "{run}");
    let covers = preview["covers"].as_str().expect("what it covers");
    assert!(covers.contains("The probe of 1 atom(s) failed"), "{run}");
    // No run starts for a digest the server does not keep, and nobody
    // is asked.
    assert_eq!(applied.is_error, Some(true), "{applied:?}");
    assert!(person.asked().is_empty(), "{:?}", person.asked());
}

#[test]
fn the_preview_tool_returns_the_change_set_of_a_preview_that_went_on_past_a_failed_probe_and_the_server_keeps_none()
 {
    let project = ScratchProject::new();
    let fails = a_file_s_probe_fails(&project);
    a_preview_past_a_failed_probe_is_returned_and_not_kept(&project, &fails);
}

/// A probe may meet a program that is not there before what its atom
/// requires is applied, and its atom is then unknown. This atom requires
/// nothing, so it has failed.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn the_preview_tool_returns_an_atom_whose_probe_names_a_program_on_no_machine_as_failed_and_the_server_keeps_no_change_set()
 {
    let fails = a_command_s_probe_fails();
    a_preview_past_a_failed_probe_is_returned_and_not_kept(&ScratchProject::new(), &fails);
}

#[test]
fn a_long_change_is_shortened_and_says_so() {
    let project = ScratchProject::new();
    // Over the bound on a whole list by itself.
    let contents = "a line of the file\n".repeat(2 * MAX_LIST_BYTES / 19);
    project.write_plan(&file_plan(&project, &contents));

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    assert_eq!(value["cut"], Value::Null, "the list holds its one entry");
    let entry = &value["entries"][0];
    let text = entry["change"].as_str().expect("the change is text");
    let whole = new_file_text(&project, &contents);
    assert!(whole.starts_with(text), "the first of the text: {text:?}");
    assert!(json_bytes(text) <= MAX_TEXT_BYTES, "within the bound");
    // A newline is two bytes of JSON, so one character more may be two.
    assert!(json_bytes(text) + 2 > MAX_TEXT_BYTES, "cut at the bound");
    assert_eq!(
        entry["shortened"],
        json!([{ "field": "change", "bytes": whole.len() }]),
        "the entry says which text was cut, and its whole length"
    );
}

#[test]
fn a_preview_cut_to_its_bound_says_so_and_still_carries_the_digest_of_the_whole_change_set() {
    let project = ScratchProject::new();
    let items = 400;
    project.write_plan(&directories_plan(&project, items));
    // The change set whole, as lusid's own preview gives it.
    let own = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(own.code, Some(0), "{own}");
    let whole = change_set(&own);
    assert_eq!(whole.answers().len(), items, "{own}");

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    let entries = value["entries"].as_array().expect("entries is an array");
    assert!(entries.len() < items, "the list was cut: {run}");
    assert_eq!(
        value["cut"],
        json!({ "returned": entries.len(), "total": items })
    );
    let bytes = |entries: &[Value]| serde_json::to_string(entries).expect("encode").len();
    // What the result says of the machine's set comes out of the list's
    // room: here that the machine has no set yet.
    let of_the_set = &value["set_holds_unnamed"];
    assert_eq!(of_the_set["no_set"], true, "{run}");
    let of_the_set = serde_json::to_string(of_the_set).expect("encode").len();
    assert!(
        bytes(entries) + of_the_set <= MAX_LIST_BYTES,
        "what is returned is within the bound"
    );
    // The entries are in the order of their keys, and the names are of one
    // length, so the entry left out first is no shorter than the last.
    let like_the_next = &entries[entries.len() - 1..];
    assert!(
        bytes(entries) + 1 + bytes(like_the_next) - 2 + of_the_set > MAX_LIST_BYTES,
        "one entry more would be over it"
    );
    // The digest and the counts are of all 400 atoms, and not of the
    // entries the list holds.
    assert_eq!(value["digest"], whole.digest(), "{run}");
    assert_eq!(
        value["counts"],
        json!({ "atoms": items, "would_change": items, "unknown": 0, "failed": 0, "handlers": 0, "removals": 0 }),
        "{run}"
    );
    assert!(!project.target().exists(), "nothing was made: {run}");
}

#[test]
fn the_preview_tool_with_a_selection_returns_the_change_set_of_that_part_with_what_was_pulled_in_marked()
 {
    let project = parts_project();
    // The change set of the same part, as lusid's own preview gives it.
    let own = project.lusid(&["preview", MACHINE, "--select", "conf", "--json"]);
    assert_eq!(own.code, Some(0), "{own}");
    let own = change_set(&own);

    let ((part, nothing_named, no_name), run) = project.mcp(&["mcp"], async |client| {
        let select = |names: Value| json!({ "machine": MACHINE, "select": names });
        (
            call_with(client, "plan_preview", select(json!(["conf"]))).await,
            call_with(
                client,
                "plan_preview",
                select(json!(["conf", "no-such-item"])),
            )
            .await,
            call_with(client, "plan_preview", select(json!(["web//index"]))).await,
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    let part = value(&part);
    // `conf`, which the name names, and `base`, which it requires: no
    // other atom of the plan's six has an entry. `base` is pulled in, and
    // `conf` follows its change.
    let entries: Vec<Value> = part["entries"]
        .as_array()
        .expect("entries is an array")
        .iter()
        .map(|entry| {
            json!({
                "entry": entry["entry"],
                "key": entry["key"],
                "paths": entry["paths"],
                "answer": entry["answer"],
                "follows_a_change": entry["follows_a_change"],
                "pulled_in": entry["pulled_in"],
            })
        })
        .collect();
    let entry = |resource_type: &str, name: &str, item: &str, follows: bool, pulled_in: bool| {
        json!({
            "entry": "atom",
            "key": key(&project, resource_type, name),
            "paths": [item],
            "answer": "Change",
            "follows_a_change": follows,
            "pulled_in": pulled_in,
        })
    };
    assert_eq!(
        entries,
        [
            entry("directory", "base", "base", false, true),
            entry("file", "base/conf", "conf", true, false),
        ],
        "{run}"
    );
    assert_eq!(part["selection"], json!(["conf"]), "{run}");
    assert_eq!(
        part["counts"],
        json!({ "atoms": 2, "would_change": 2, "unknown": 0, "failed": 0, "handlers": 0, "removals": 0 }),
        "{run}"
    );
    assert_eq!(
        part["covers"],
        format!(
            "The part of the plan that conf selects: an answer for each of its 2 atom(s), \
             1 of them pulled in because a selected atom requires them. \
             {}2 atom(s) would change. \
             The digest and the counts are of the whole change set, \
             whatever was cut from the list.",
            covers_of_a_side()
        ),
        "{run}"
    );
    assert_eq!(
        part["digest"],
        own.digest(),
        "the digest of that part: {run}"
    );
    assert_eq!(part["cut"], Value::Null, "{run}");

    // A name that names nothing ends the run before any probe.
    assert_eq!(nothing_named.is_error, Some(true), "{nothing_named:?}");
    let message = text(&nothing_named);
    assert!(
        message.starts_with("the run failed (selection): ") && message.contains("no-such-item"),
        "{message:?}"
    );
    // A text that is no name is refused before any run.
    assert_eq!(no_name.is_error, Some(true), "{no_name:?}");
    assert!(
        text(&no_name).starts_with("\"web//index\" is no name of a selection: "),
        "{no_name:?}"
    );
    assert_eq!(
        crate::approved_apply::holds(&project.target()),
        [""; 0],
        "a preview makes nothing: {run}"
    );
}

/// The plaintext of the secret [`secrets_project`] seals, which its plan
/// names as a `@resource/secret`. It reads the same in JSON as it does
/// here, so a search for it finds it in a protocol message too.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const SEALED_SECRET: &str = "Kp3mVx8-sealed-Tn6bQz4";

/// The text of the file [`secrets_project`] keeps in the secrets directory
/// as it is, which its plan takes as a file's source. No run decrypts it,
/// so the worker's redactor does not hold it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const KEPT_SECRET: &str = "Wd5rHj2-kept-Lc9fGs7";

/// A project with a sealed secret and a file kept in its secrets
/// directory, whose plan writes each to a file under its target, `token`
/// and `kept`, and then holds `items`, more items of the plan, in which
/// `{target}` stands for the target. Returns it with the identity that
/// reads the secret.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn secrets_project(items: &str) -> (ScratchProject, String) {
    let project = ScratchProject::new();
    let identity = project.seal_secrets(&[("token", SEALED_SECRET)]);
    project.write_at("secrets/kept", KEPT_SECRET);
    let target = project.target().display().to_string();
    let items = items.replace("{target}", &target);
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
    id: "sealed"
    params:
      name: "token"
      path: "{target}/token"
    requires: ["dir"]
  - module: "@resource/file"
    id: "kept"
    params:
      state: "sourced"
      source: "./secrets/kept"
      path: "{target}/kept"
    requires: ["dir"]
{items}"#
    ));
    (project, identity.display().to_string())
}

/// Panics where the server wrote either secret of [`secrets_project`], in
/// a protocol message or in its log, which holds its workers' logs too.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn holds_no_secret(server: &Run) {
    let at_debug = |target: &str| {
        let mut lines = server.stderr.lines();
        lines.any(|line| line.contains("DEBUG") && line.contains(target))
    };
    assert!(
        at_debug("rmcp::service") && at_debug("lusid_apply"),
        "the log is at debug, the server's own and a worker's, on stderr: {server}"
    );
    for secret in [SEALED_SECRET, KEPT_SECRET] {
        assert!(
            !server.stdout.contains(secret),
            "{secret:?} is on the server's stdout: {server}"
        );
        assert!(
            !server.stderr.contains(secret),
            "{secret:?} is on the server's stderr: {server}"
        );
    }
}

// Rests on a secret, whose type is for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn neither_the_plan_tree_nor_the_preview_tool_writes_a_secret_s_plaintext_in_a_result_or_in_the_server_s_log_under_log_debug()
 {
    let (project, identity) = secrets_project("");

    let ((tree, preview), server) = project.mcp(
        &["--identity", &identity, "--log", "debug", "mcp"],
        async |client| {
            (
                plan_tree(client, MACHINE).await,
                plan_preview(client, MACHINE).await,
            )
        },
    );

    assert_eq!(server.code, Some(0), "{server}");
    holds_no_secret(&server);
    // Each tool read the plan: the tree holds both files, and the preview
    // read both secrets, since it gives the length of each.
    let target = project.target();
    let keys: Vec<&str> = value(&tree)["nodes"]
        .as_array()
        .expect("nodes is an array")
        .iter()
        .filter_map(|node| node["atom"]["key"].as_str())
        .collect();
    for name in ["token", "kept"] {
        let key = format!("file:{}/{name}", target.display());
        assert!(keys.contains(&key.as_str()), "{key} is in {keys:?}");
    }
    let entries = value(&preview)["entries"]
        .as_array()
        .expect("entries is an array");
    for (name, secret) in [("token", SEALED_SECRET), ("kept", KEPT_SECRET)] {
        let key = format!("file:{}/{name}", target.display());
        let entry = entries
            .iter()
            .find(|entry| entry["key"] == key.as_str())
            .unwrap_or_else(|| panic!("the entry of {key}: {server}"));
        let change = entry["change"].as_str().expect("a change is text");
        let placeholder = format!("+ <redacted: {} bytes>", secret.len());
        assert!(change.contains(&placeholder), "{change:?}: {server}");
    }
}

/// Have the session wait until the run `run` of `project` is over, with
/// the server's stdout and stderr read meanwhile: at debug a worker logs
/// more than a pipe holds, and would wait on a log nobody reads.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
async fn over(project: &ScratchProject, run: &str) {
    let record = project.record_file(run);
    tokio::task::spawn_blocking(move || wait_until_over(&record))
        .await
        .expect("wait until the run is over");
}

/// The line the server logs once it has read an apply's stream and its
/// worker's log to their end.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const WATCHED_TO_ITS_END: &str = "the server stopped watching an apply";

/// The run reads both secrets, writes each to its file, and then fails in
/// a command that prints both files, so the stream holds the text of the
/// file kept in the secrets directory, which no redactor knows.
// Rests on a secret, whose type is for Linux and macOS alone, and on
// `command`.
#[cfg(unix)]
#[test]
fn no_tool_that_starts_or_reads_a_run_writes_a_secret_s_plaintext_in_a_result_or_in_the_server_s_log_under_log_debug_over_a_run_that_fails_after_it_printed_the_secrets()
 {
    let (project, identity) = secrets_project(
        r#"  - module: "@resource/command"
    id: "fails"
    params:
      status: "install"
      is_installed: "false"
      install: "cat {target}/token {target}/kept; cat {target}/token {target}/kept >&2; exit 1"
    requires: ["sealed", "kept"]
"#,
    );
    let person = Person::who_answers(yes());

    let ((results, listing), server) = project.mcp_logged(
        person,
        &[],
        &[],
        &["--identity", &identity, "--log", "debug", "mcp"],
        discover(),
        async |client, log| {
            let digest = previewed(client).await;
            let applied = apply(client, &digest).await;
            let run = value(&applied)["run"].as_str().expect("the run's name");
            over(&project, run).await;
            // The server's task that watches the apply follows its record,
            // and may see the run end a poll after the lock says so. A
            // server whose stdin closes before then exits with the line
            // unwritten, and may cut the worker's log.
            log.holds(WATCHED_TO_ITS_END).await;
            let results = read_to_its_end(client, run).await;
            let listing = runs_list(client, MACHINE).await;
            (results, value(&listing).clone())
        },
    );

    assert_eq!(server.code, Some(0), "{server}");
    holds_no_secret(&server);
    // The log holds the apply's worker to its end.
    assert!(server.stderr.contains(WATCHED_TO_ITS_END), "{server}");
    // The run wrote both secrets, printed them and failed.
    let written = |name: &str| fs::read_to_string(project.target().join(name)).expect("read it");
    assert_eq!(written("token"), SEALED_SECRET, "{server}");
    assert_eq!(written("kept"), KEPT_SECRET, "{server}");
    let printed = (SEALED_SECRET.len() + KEPT_SECRET.len()) as u64;
    let output: Vec<&Value> = results
        .iter()
        .flat_map(|result| result["events"].as_array().expect("events is an array"))
        .filter(|entry| entry["event"] == "OperationOutput")
        .collect();
    assert_eq!(output.len(), 1, "one operation printed: {output:?}");
    // The stream holds `<redacted>` in the place of the sealed secret, so
    // the count is of what the stream holds.
    let on_the_stream = ("<redacted>".len() + KEPT_SECRET.len()) as u64;
    assert_ne!(
        printed, on_the_stream,
        "the two counts differ, so the count below is of the redacted output"
    );
    assert_eq!(output[0]["stdout"]["bytes"], on_the_stream, "{output:?}");
    assert_eq!(output[0]["stderr"]["bytes"], on_the_stream, "{output:?}");
    let ended = &results.last().expect("a result")["ended"];
    assert_eq!(ended["how"], "failed", "{ended}: {server}");
    let message = ended["message"].as_str().expect("a failed run's message");
    assert!(message.contains("command failed"), "{message:?}");
    assert_eq!(listing["runs"][0]["ended"]["how"], "failed", "{listing}");
}

/// A plan can put a staged secret in an error by naming its plaintext: a
/// failed command's error holds the command's text, and a failed probe's
/// the program it could not start. A result holds the plan's own text as
/// the plan writes it, so this reads the errors alone.
// Rests on a secret, whose type is for Linux and macOS alone, and on
// `command`.
#[cfg(unix)]
#[test]
fn an_error_s_message_in_a_result_of_run_events_and_of_plan_preview_holds_redacted_in_the_place_of_a_staged_secret()
 {
    let project = ScratchProject::new();
    let identity = project.seal_secrets(&[("token", SEALED_SECRET)]);
    let identity = identity.display().to_string();
    let command_plan = |is_installed: &str, install: &str| {
        format!(
            r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "fails"
    params:
      status: "install"
      is_installed: "{is_installed}"
      install: "{install}"
"#
        )
    };
    project.write_plan(&command_plan(
        "false",
        &format!("test {SEALED_SECRET} = other"),
    ));
    let person = Person::who_answers(yes());

    let ((results, preview), server) = project.mcp_as(
        person,
        &[],
        &[],
        &["--identity", &identity, "mcp"],
        discover(),
        async |client| {
            let digest = previewed(client).await;
            let applied = apply(client, &digest).await;
            let run = value(&applied)["run"].as_str().expect("the run's name");
            over(&project, run).await;
            let results = read_to_its_end(client, run).await;
            // A probe that cannot start its program, whose name holds the
            // secret.
            project.write_plan(&command_plan(
                &format!("no-such-program-{SEALED_SECRET}"),
                "true",
            ));
            (results, plan_preview(client, MACHINE).await)
        },
    );

    assert_eq!(server.code, Some(0), "{server}");
    // The run's failed operation, its failed atom and its ending.
    let mut said: Vec<&str> = results
        .iter()
        .flat_map(|result| result["events"].as_array().expect("events is an array"))
        .filter_map(|entry| entry["error"].as_str())
        .collect();
    assert_eq!(said.len(), 2, "{said:?}: {server}");
    let ended = &results.last().expect("a result")["ended"];
    said.push(ended["message"].as_str().expect("a failed run's message"));
    for said in &said {
        assert!(said.contains("test <redacted> = other"), "{said:?}");
    }
    // The message of the preview's failed probe, in the tool's result.
    said.push(text(&preview));
    assert!(
        said[3].contains("no-such-program-<redacted>"),
        "{:?}",
        said[3]
    );
    for said in said {
        assert!(!said.contains(SEALED_SECRET), "{said:?}");
    }
}
