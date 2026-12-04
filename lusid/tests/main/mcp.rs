//! `lusid mcp` serves the Model Context Protocol on stdin and stdout, for
//! the scratch project. Each test starts the server and drives it with a
//! client.

use std::fs;

use rmcp::{
    model::{CallToolRequestParams, CallToolResult, ServerJsonRpcMessage},
    service::ClientLifecycleMode,
};
use serde_json::{Value, json};

use crate::harness::{
    FAILING_PROBE_PLAN, McpClient, NO_SUCH_PROGRAM, Run, ScratchProject, directory_plan,
};

/// What every tool of the server says in its description.
const CHANGES_NOTHING: &str = "Changes nothing a plan manages.";

/// The most bytes of JSON a tool returns as its list (`MAX_LIST_BYTES` in
/// `lusid/src/mcp/bound.rs`).
const MAX_LIST_BYTES: usize = 24 * 1024;

/// The most bytes of JSON one text of a previewed change takes
/// (`MAX_TEXT_BYTES` in `lusid/src/mcp/bound.rs`).
const MAX_TEXT_BYTES: usize = 4 * 1024;

/// Call the machines tool. Panics on a protocol error, and returns a tool
/// error as the result it is.
async fn machines_list(client: &McpClient) -> CallToolResult {
    client
        .call_tool(CallToolRequestParams::new("machines_list"))
        .await
        .expect("call the machines tool")
}

/// Call `tool`, one that reaches a machine, for `machine`, reached `via`.
/// Panics on a protocol error, and returns a tool error as the result it
/// is.
async fn call_for_machine(
    client: &McpClient,
    tool: &'static str,
    machine: &str,
    via: &str,
) -> CallToolResult {
    let arguments = json!({ "machine": machine, "via": via });
    let arguments = arguments.as_object().expect("an object").clone();
    client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
        .await
        .unwrap_or_else(|error| panic!("call {tool}: {error}"))
}

/// Call the plan tree tool for `machine`, reached `via`.
pub(crate) async fn plan_tree(client: &McpClient, machine: &str, via: &str) -> CallToolResult {
    call_for_machine(client, "plan_tree", machine, via).await
}

/// Call the preview tool for `machine`, reached `via`.
pub(crate) async fn plan_preview(client: &McpClient, machine: &str, via: &str) -> CallToolResult {
    call_for_machine(client, "plan_preview", machine, via).await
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
      path: "{}"
"#,
        project.target().display()
    )
}

/// The source of [`file_plan`]'s file, as the plan's `./hello.txt` resolves
/// against the plan file's directory: the `.` stays.
fn file_source(project: &ScratchProject) -> String {
    let directory = project.plan_file().with_file_name(".");
    format!("{}/hello.txt", directory.display())
}

/// What the preview shows for the write of [`file_plan`]'s file with
/// `contents`, where no file is at the target.
fn new_file_text(project: &ScratchProject, contents: &str) -> String {
    let mut text = format!(
        "path: {}\nsource: host path {}\n\n(no file)\n---\n",
        project.target().display(),
        file_source(project)
    );
    for line in contents.lines() {
        text.push_str(&format!("+ {line}\n"));
    }
    text
}

/// A plan of two epochs: the directory at the scratch target, then the
/// directory `child` in it, which requires the first.
fn two_epochs_plan(project: &ScratchProject) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "parent"
    params:
      state: "present"
      path: "{target}"
  - module: "@resource/directory"
    id: "child"
    requires: ["parent"]
    params:
      state: "present"
      path: "{target}/child"
"#,
        target = project.target().display()
    )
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
fn directories_plan(project: &ScratchProject, count: usize) -> String {
    let mut plan =
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n".to_owned();
    for index in 0..count {
        plan.push_str(&format!(
            "  - module: \"@resource/directory\"\n    id: \"d-{index:04}\"\n    params:\n      state: \"present\"\n      path: \"{}/d-{index:04}\"\n",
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
    assert_eq!(
        names,
        ["machines_list", "plan_preview", "plan_tree"],
        "{run}"
    );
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
    assert_eq!(tools.len(), 3, "{run}");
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
    // The stream's own tree, flat, from the root down: the root, the
    // plan's one item, and the item's one atom, each with its depth, which
    // is all a node holds of where it stands. The item carries its id, and
    // the root none.
    let nodes = value["nodes"].as_array().expect("nodes is an array");
    assert_eq!(nodes.len(), 3, "{run}");
    let branch = |depth: usize, meta: Value| json!({ "depth": depth, "meta": meta, "atom": null, "epoch": null });
    assert_eq!(nodes[0], branch(0, json!({})), "{run}");
    let item_id = json!({ "id": { "PlanItem": { "path": "directory", "plan_id": { "Path": project.plan_file() } } } });
    assert_eq!(nodes[1], branch(1, item_id), "{run}");
    let atom = &nodes[2];
    let fields: Vec<&String> = atom
        .as_object()
        .expect("a node is an object")
        .keys()
        .collect();
    assert_eq!(fields, ["atom", "depth", "epoch", "meta"], "{run}");
    assert_eq!(atom["depth"], 2, "{run}");
    assert_eq!(atom["epoch"], 0, "{run}");
    assert_eq!(
        atom["atom"],
        json!({
            "key": format!("directory:{}", project.target().display()),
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

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_tree(client, "scratch", "local").await
    });

    // The server goes on: the failure is the tool's, not the session's.
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(result.is_error, Some(true), "{result:?}");
    assert_eq!(result.structured_content, None, "{result:?}");
    let message = text(&result);
    // The mistake is on line 8 of `directory_plan`, and its value starts
    // at column 14.
    let place = format!("{}:8:14: ", project.plan_file().display());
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

#[test]
fn each_tool_that_reaches_a_machine_says_what_that_does_each_way() {
    let project = ScratchProject::new();

    let (tools, run) = project.mcp(&["mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools")
    });

    assert_eq!(run.code, Some(0), "{run}");
    // Each tool, the command its run is, and what it says of the run
    // whatever the way.
    let reaching = [
        (
            "plan_tree",
            "lusid dev parse",
            "The run only parses: it probes nothing and runs no operation.",
        ),
        (
            "plan_preview",
            "lusid dev apply",
            "The run probes the machine and runs no operation: \
             it is told no at the first epoch that asks to be applied, and ends there.",
        ),
    ];
    for (name, dev_command, of_the_run) in reaching {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("the server lists {name}: {run}"));
        let description = tool.description.as_deref().unwrap_or_default();
        // The ways it offers are the three its schema takes, and no other.
        let schema = serde_json::to_string(&tool.input_schema).expect("encode the schema");
        for way in ["local", "dev", "remote"] {
            assert!(schema.contains(&format!("\"{way}\"")), "{way}: {schema}");
        }
        let says = [
            CHANGES_NOTHING.to_owned(),
            of_the_run.to_owned(),
            // `local`.
            "`local` runs lusid's worker on this machine, \
             and writes the worker into lusid's cache directory here."
                .to_owned(),
            // `dev`.
            format!(
                "`dev` boots the machine's VM where it is not running, as `{dev_command}` does, \
                 and copies into it the worker, the plan directory, \
                 and the plan's secrets where it has any, which stay there. \
                 The secrets go with the VM's own key, which reads them. \
                 A VM that does not exist yet is made first, from a cloud image lusid downloads, \
                 and the VM is left running."
            ),
            // `remote`.
            "`remote` connects to the machine over SSH and stages lusid's own files \
             under /var/lib/lusid there, with sudo for a user other than root: \
             the worker, the plan directory, and the plan's secrets where it has any. \
             The secrets are cleared afterwards, and the worker and the plan directory stay."
                .to_owned(),
        ];
        for sentence in says {
            assert!(
                description.contains(&sentence),
                "{name} says {sentence:?}: {description:?}"
            );
        }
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

#[test]
fn the_preview_tool_returns_the_change_of_a_plan_that_would_write_a_file_and_leaves_the_target_as_it_was()
 {
    let project = ScratchProject::new();
    project.write_plan(&file_plan(&project, "hello\nworld\n"));
    assert!(!project.target().exists(), "nothing is at the target yet");

    let ((preview, tree), run) = project.mcp(&["mcp"], async |client| {
        (
            plan_preview(client, "scratch", "local").await,
            plan_tree(client, "scratch", "local").await,
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    let preview = value(&preview);
    assert_eq!(preview["cut"], Value::Null, "{run}");
    assert_eq!(preview["epoch"], 0, "{run}");
    assert_eq!(preview["epochs_total"], 1, "{run}");
    assert_eq!(preview["handlers_pending"], 0, "{run}");
    let changes = preview["changes"].as_array().expect("changes is an array");
    assert_eq!(changes.len(), 1, "{run}");
    let change = &changes[0];
    // The atom is named as the plan tree names it.
    let nodes = value(&tree)["nodes"].as_array().expect("nodes is an array");
    let atoms: Vec<&Value> = nodes
        .iter()
        .filter(|node| !node["atom"].is_null())
        .collect();
    assert_eq!(atoms.len(), 1, "the plan's one atom: {run}");
    assert_eq!(change["key"], atoms[0]["atom"]["key"], "{run}");
    assert_eq!(
        change["key"],
        format!("file:{}", project.target().display()),
        "{run}"
    );
    assert_eq!(change["paths"], atoms[0]["atom"]["paths"], "{run}");
    assert_eq!(change["paths"], json!(["hello"]), "{run}");
    assert_eq!(
        change["atom"],
        format!(
            "FileSourced({} -> {})",
            file_source(&project),
            project.target().display()
        ),
        "{run}"
    );
    assert_eq!(change["kind"], "Added", "{run}");
    let shown = new_file_text(&project, "hello\nworld\n");
    assert!(shown.ends_with("\n---\n+ hello\n+ world\n"), "{shown:?}");
    assert_eq!(change["change"], shown, "{run}");
    assert_eq!(change["shortened"], json!([]), "{run}");

    assert!(
        !project.target().exists(),
        "the file the plan manages was not written: {run}"
    );
}

#[test]
fn the_run_the_preview_tool_started_ended_as_aborted() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let (result, run) = project.mcp(&["--log", "info", "mcp"], async |client| {
        plan_preview(client, "scratch", "local").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(value(&result)["epoch"], 0, "the preview worked: {run}");
    // What the tool read, where it read it: the final event, and the exit
    // of a worker that was told no.
    let ended = run_ended_line(&run);
    assert!(
        ended.contains("\"aborted\""),
        "the final event says the run was aborted: {ended:?}"
    );
    assert!(
        ended.contains("lusid-apply exited with code 130"),
        "the worker exited as one that was told no: {ended:?}"
    );
}

#[test]
fn the_preview_tool_says_nothing_would_change_on_a_plan_already_applied() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let applied = project.lusid(&["--no-tui", "local", "apply", "-y"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert!(project.target().is_dir(), "{applied}");

    let (result, run) = project.mcp(&["--log", "info", "mcp"], async |client| {
        plan_preview(client, "scratch", "local").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    assert_eq!(value["changes"], json!([]), "{run}");
    assert_eq!(value["cut"], Value::Null, "{run}");
    assert_eq!(value["epoch"], Value::Null, "{run}");
    assert_eq!(value["epochs_total"], 1, "{run}");
    assert_eq!(
        value["covers"],
        "The whole plan: every atom of every epoch was probed, 1 in all, \
         and nothing would change.",
        "{run}"
    );
    // No epoch asked, so the run ended by itself.
    let ended = run_ended_line(&run);
    assert!(
        ended.contains("\"succeeded\"") && ended.contains("lusid-apply exited with code 0"),
        "{ended:?}"
    );
}

#[test]
fn the_preview_tool_covers_the_first_of_two_changing_epochs_and_says_so() {
    let project = ScratchProject::new();
    project.write_plan(&two_epochs_plan(&project));

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch", "local").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    assert_eq!(value["epoch"], 0, "{run}");
    assert_eq!(value["epochs_total"], 2, "{run}");
    let changes = value["changes"].as_array().expect("changes is an array");
    assert_eq!(changes.len(), 1, "the first epoch's one change: {run}");
    assert_eq!(
        changes[0]["atom"],
        format!("DirectoryPresent({})", project.target().display()),
        "{run}"
    );
    assert_eq!(
        value["covers"],
        "The first changing epoch only: epoch 0 of the plan's 2, counted from 0. \
         Every epoch before it was probed and would change nothing. \
         No epoch after it was probed, since what it would change \
         depends on this one being applied.",
        "{run}"
    );
    assert!(!project.target().exists(), "nothing was made: {run}");
}

#[test]
fn the_preview_tool_passes_an_epoch_that_would_change_nothing() {
    let project = ScratchProject::new();
    project.write_plan(&two_epochs_plan(&project));
    // The first epoch's directory is there already.
    fs::create_dir(project.target()).expect("make the target");

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch", "local").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    assert_eq!(value["epoch"], 1, "{run}");
    assert_eq!(value["epochs_total"], 2, "{run}");
    let changes = value["changes"].as_array().expect("changes is an array");
    assert_eq!(changes.len(), 1, "{run}");
    assert_eq!(
        changes[0]["atom"],
        format!("DirectoryPresent({}/child)", project.target().display()),
        "{run}"
    );
    assert!(
        !project.target().join("child").exists(),
        "nothing was made: {run}"
    );
}

#[test]
fn a_failed_probe_is_a_preview_tool_error_that_names_the_atom() {
    let project = ScratchProject::new();
    project.write_plan(FAILING_PROBE_PLAN);

    let ((preview, tree), run) = project.mcp(&["mcp"], async |client| {
        (
            plan_preview(client, "scratch", "local").await,
            plan_tree(client, "scratch", "local").await,
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(preview.is_error, Some(true), "{preview:?}");
    assert_eq!(preview.structured_content, None, "{preview:?}");
    // The plan's second atom, by its key in the plan tree.
    let nodes = value(&tree)["nodes"].as_array().expect("nodes is an array");
    let atoms: Vec<&Value> = nodes
        .iter()
        .filter(|node| !node["atom"].is_null())
        .collect();
    assert_eq!(atoms.len(), 2, "{run}");
    let message = text(&preview);
    assert!(
        message.starts_with(&format!(
            "the run failed (probe): atom {}: ",
            atoms[1]["atom"]["key"]
                .as_str()
                .expect("an atom's key is a string")
        )),
        "the error names the atom whose probe failed: {message:?}"
    );
    assert!(
        message.contains(NO_SUCH_PROGRAM),
        "the error holds the probe's own message: {message:?}"
    );
    assert!(
        message.contains("lusid-apply exited with code 1"),
        "the error says how the worker exited: {message:?}"
    );
}

#[test]
fn a_long_change_is_shortened_and_says_so() {
    let project = ScratchProject::new();
    // Over the bound on a whole list by itself.
    let contents = "a line of the file\n".repeat(2 * MAX_LIST_BYTES / 19);
    project.write_plan(&file_plan(&project, &contents));

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch", "local").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    assert_eq!(value["cut"], Value::Null, "the list holds its one change");
    let change = &value["changes"][0];
    let text = change["change"].as_str().expect("the change is text");
    let whole = new_file_text(&project, &contents);
    assert!(whole.starts_with(text), "the first of the text: {text:?}");
    let as_json = |text: &str| serde_json::to_string(text).expect("encode").len() - 2;
    assert!(as_json(text) <= MAX_TEXT_BYTES, "within the bound");
    // A newline is two bytes of JSON, so one character more may be two.
    assert!(as_json(text) + 2 > MAX_TEXT_BYTES, "cut at the bound");
    assert_eq!(
        change["shortened"],
        json!([{ "field": "change", "bytes": whole.len() }]),
        "the item says which text was cut, and its whole length"
    );
}

#[test]
fn a_preview_over_the_bound_is_cut_and_says_so() {
    let project = ScratchProject::new();
    let items = 400;
    project.write_plan(&directories_plan(&project, items));

    let (result, run) = project.mcp(&["mcp"], async |client| {
        plan_preview(client, "scratch", "local").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let value = value(&result);
    let changes = value["changes"].as_array().expect("changes is an array");
    assert_eq!(
        value["cut"],
        json!({ "returned": changes.len(), "total": items })
    );
    let bytes = |changes: &[Value]| serde_json::to_string(changes).expect("encode").len();
    assert!(
        bytes(changes) <= MAX_LIST_BYTES,
        "what is returned is within the bound"
    );
    // The changes are in the order of their atoms, and the names are of
    // one length, so the change left out first is no shorter than the last.
    let like_the_next = &changes[changes.len() - 1..];
    assert!(
        bytes(changes) + 1 + bytes(like_the_next) - 2 > MAX_LIST_BYTES,
        "one change more would be over it"
    );
    assert!(!project.target().exists(), "nothing was made: {run}");
}
