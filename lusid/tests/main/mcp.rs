//! `lusid mcp` serves the Model Context Protocol on stdin and stdout, for
//! the scratch project. Each test starts the server and drives it with a
//! client.

use std::fs;

use rmcp::{
    model::{CallToolRequestParams, CallToolResult, ServerJsonRpcMessage},
    service::ClientLifecycleMode,
};
use serde_json::{Value, json};

use crate::harness::{McpClient, ScratchProject};

/// What every tool of the server says in its description.
const CHANGES_NOTHING: &str = "Changes nothing a plan manages.";

/// The most bytes of JSON the machines tool returns as its list
/// (`MAX_LIST_BYTES` in `lusid/src/mcp/bound.rs`).
const MAX_LIST_BYTES: usize = 24 * 1024;

/// Call the machines tool. Panics on a protocol error, and returns a tool
/// error as the result it is.
async fn machines_list(client: &McpClient) -> CallToolResult {
    client
        .call_tool(CallToolRequestParams::new("machines_list"))
        .await
        .expect("call the machines tool")
}

/// The text of `result`, which is one text block.
fn text(result: &CallToolResult) -> &str {
    match result.content.as_slice() {
        [block] => &block.as_text().expect("the block is text").text,
        blocks => panic!("expected one block, got {blocks:?}"),
    }
}

/// The value of a result that is no error: its structured content, which
/// its text holds too.
fn value(result: &CallToolResult) -> &Value {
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
plan = "/elsewhere/web.lusid"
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

#[test]
fn a_client_lists_the_tools_and_each_says_it_changes_nothing_a_plan_manages() {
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
    assert_eq!(names, ["machines_list"], "{run}");
    for tool in &tools {
        let description = tool.description.as_deref().unwrap_or_default();
        assert!(
            description.contains(CHANGES_NOTHING),
            "{} says it changes nothing a plan manages: {description:?}",
            tool.name
        );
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

    let ((tools, result), run) =
        project.mcp_with(&["mcp"], ClientLifecycleMode::Initialize, async |client| {
            let tools = client.list_all_tools().await.expect("list the tools");
            (tools, machines_list(client).await)
        });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(tools.len(), 1, "{run}");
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
fn the_machines_tool_returns_what_machines_list_json_prints() {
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

    let (_, run) = project.mcp(&["--log", "debug", "mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools");
        machines_list(client).await;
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
    // An answer each to `server/discover`, `tools/list` and the two calls.
    assert_eq!(messages.len(), 4, "{run}");
    for message in &messages {
        assert!(
            matches!(message, ServerJsonRpcMessage::Response(_)),
            "{message:?} is an answer: {run}"
        );
    }
}
