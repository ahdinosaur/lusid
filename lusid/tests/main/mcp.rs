//! `lusid mcp` serves the Model Context Protocol on stdin and stdout, for
//! the scratch project. Each test starts the server and drives it with a
//! client.

use std::fs;

use rmcp::{
    model::{CallToolRequestParams, CallToolResult, ServerJsonRpcMessage},
    service::ClientLifecycleMode,
};
use serde_json::{Value, json};

use crate::harness::{McpClient, ScratchProject, directory_plan};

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

/// Call the plan tree tool for `machine`, reached `via`. Panics on a
/// protocol error, and returns a tool error as the result it is.
async fn plan_tree(client: &McpClient, machine: &str, via: &str) -> CallToolResult {
    let arguments = json!({ "machine": machine, "via": via });
    let arguments = arguments.as_object().expect("an object").clone();
    client
        .call_tool(CallToolRequestParams::new("plan_tree").with_arguments(arguments))
        .await
        .expect("call the plan tree tool")
}

/// A plan that holds `count` directories present under the scratch target,
/// each an item of its own, with names of one length.
fn directories_plan(project: &ScratchProject, count: usize) -> String {
    let mut plan =
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n".to_owned();
    for index in 0..count {
        plan.push_str(&format!(
            "  - module: \"@resource/directory\"\n    params:\n      state: \"present\"\n      path: \"{}/d-{index:04}\"\n",
            project.target().display()
        ));
    }
    plan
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
    assert_eq!(names, ["machines_list", "plan_tree"], "{run}");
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
    assert_eq!(tools.len(), 2, "{run}");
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
    project.write_plan(&directory_plan(&project.target()));

    let (_, run) = project.mcp(&["--log", "debug", "mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools");
        machines_list(client).await;
        // A call that runs a worker, which logs at debug too.
        plan_tree(client, "scratch", "local").await;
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

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_tree(client, "scratch", "local").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    assert_eq!(value["cut"], Value::Null, "{run}");
    // The stream's own tree, flat: the root, the plan's one item, and the
    // item's one atom, each named by its index as the stream names it.
    let nodes = value["nodes"].as_array().expect("nodes is an array");
    assert_eq!(nodes.len(), 3, "{run}");
    let branch = |index: usize, parent: Value| json!({ "index": index, "parent": parent, "meta": {}, "atom": null, "epoch": null });
    assert_eq!(nodes[0], branch(0, Value::Null), "{run}");
    assert_eq!(nodes[1], branch(1, json!(0)), "{run}");
    let atom = &nodes[2];
    assert_eq!(atom["index"], 2, "{run}");
    assert_eq!(atom["parent"], 1, "{run}");
    assert_eq!(atom["epoch"], 0, "{run}");
    assert_eq!(
        atom["atom"],
        json!({ "Directory": { "Present": { "path": project.target() } } }),
        "{run}"
    );
    assert_eq!(
        atom["meta"]["id"]["SubItem"]["item_id"], "directory",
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

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_tree(client, "scratch", "local").await
    });

    // The server goes on: the failure is the tool's, not the session's.
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(result.is_error, Some(true), "{result:?}");
    assert_eq!(result.structured_content, None, "{result:?}");
    let message = text(&result);
    // The mistake is on line 7 of `directory_plan`, and its value starts
    // at column 14.
    let place = format!("{}:7:14: ", project.plan_file().display());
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

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_tree(client, "scratch", "local").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    let nodes = value["nodes"].as_array().expect("nodes is an array");
    // The root, then a branch and its one atom for each item.
    let total = 1 + 2 * items;
    assert_eq!(
        value["cut"],
        json!({ "returned": nodes.len(), "total": total })
    );
    for (index, node) in nodes.iter().enumerate() {
        assert_eq!(node["index"], index, "the first nodes, in the tree's order");
    }
    let bytes = |nodes: &[Value]| serde_json::to_string(nodes).expect("encode").len();
    assert!(
        bytes(nodes) <= MAX_LIST_BYTES,
        "what is returned is within the bound"
    );
    // The node left out first has the shape of the one two before it: a
    // branch follows an atom and an atom a branch, and the names are of one
    // length. An index only gains digits, so it is no shorter.
    let like_the_next = &nodes[nodes.len() - 2..nodes.len() - 1];
    assert!(
        bytes(nodes) + 1 + bytes(like_the_next) - 2 > MAX_LIST_BYTES,
        "one node more would be over it"
    );
}

#[test]
fn the_plan_tree_tool_says_what_reaching_a_machine_does_each_way() {
    let project = ScratchProject::new();

    let (tools, run) = project.mcp(&["mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools")
    });

    assert_eq!(run.code, Some(0), "{run}");
    let tool = tools
        .iter()
        .find(|tool| tool.name == "plan_tree")
        .unwrap_or_else(|| panic!("the server lists plan_tree: {run}"));
    let description = tool.description.as_deref().unwrap_or_default();
    // The ways it offers are the three its schema takes, and no other.
    let schema = serde_json::to_string(&tool.input_schema).expect("encode the schema");
    for way in ["local", "dev", "remote"] {
        assert!(schema.contains(&format!("\"{way}\"")), "{way}: {schema}");
    }
    let says = [
        CHANGES_NOTHING,
        // Whatever the way: the run only parses.
        "The run only parses: it probes nothing and runs no operation.",
        // `local`.
        "`local` runs lusid's worker on this machine, \
         and writes the worker into lusid's cache directory here.",
        // `dev`.
        "`dev` boots the machine's VM where it is not running, as `lusid dev parse` does, \
         and copies into it the worker, the plan directory, \
         and the plan's secrets where it has any, which stay there. \
         The secrets go with the VM's own key, which reads them. \
         A VM that does not exist yet is made first, from a cloud image lusid downloads, \
         and the VM is left running.",
        // `remote`.
        "`remote` connects to the machine over SSH and stages lusid's own files \
         under /var/lib/lusid there, with sudo for a user other than root: \
         the worker, the plan directory, and the plan's secrets where it has any. \
         The secrets are cleared afterwards, and the worker and the plan directory stay.",
    ];
    for sentence in says {
        assert!(
            description.contains(sentence),
            "plan_tree says {sentence:?}: {description:?}"
        );
    }
}

#[test]
fn the_plan_tree_tool_refuses_a_machine_it_cannot_reach_the_way_it_was_told() {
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
"#,
    );
    fs::write(project.config_file(), config).expect("write lusid.toml");

    let ((unknown, not_here, no_remote), run) = project.mcp(&["mcp"], async |client| {
        (
            plan_tree(client, "nowhere", "local").await,
            plan_tree(client, "elsewhere", "local").await,
            plan_tree(client, "elsewhere", "remote").await,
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
    let not_here = refusal(&not_here);
    assert!(
        not_here.starts_with(&format!(
            "{no_run}machine \"elsewhere\" is not this machine: "
        )) && not_here.contains("lusid-test-no-such-host"),
        "{not_here:?}"
    );
    assert!(
        refusal(&no_remote).starts_with(&format!(
            "{no_run}machine \"elsewhere\" is not configured for remote management"
        )),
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
        let call = || plan_tree(client, "scratch", "local");
        tokio::join!(call(), call(), call(), call(), call(), call())
    });

    assert_eq!(run.code, Some(0), "{run}");
    let (a, b, c, d, e, f) = results;
    for result in [a, b, c, d, e, f] {
        let nodes = value(&result)["nodes"].as_array().map(Vec::len);
        assert_eq!(nodes, Some(3), "{run}");
    }
}
