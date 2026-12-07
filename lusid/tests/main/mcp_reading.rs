//! `lusid mcp --reading`, the server that serves the reading tools alone:
//! it lists no writing tool, and a call of one is a call of a tool it does
//! not have.
//!
//! What is served under the flag is read off the mark every tool carries,
//! `lusid/kind`, which `mcp_apply.rs` holds on every tool.

use rmcp::{
    ErrorData, ServiceError,
    model::{CallToolRequestParams, Tool},
};
use serde_json::{Value, json};

use crate::harness::{MACHINE, McpClient, Person, ScratchProject, directory_plan, discover};
use crate::mcp::{plan_preview, value};
use crate::mcp_apply::{applies, previewed, yes};

/// The kind a tool's `_meta` gives it, as the tools list has it.
fn kind(tool: &Tool) -> Value {
    let meta = serde_json::to_value(&tool.meta).expect("encode the tool's _meta");
    meta["lusid/kind"].clone()
}

/// The protocol's error for a call of `tool` with `arguments`, from a
/// client that drives an ask to its answer. Panics where the call has a
/// result.
async fn refused(client: &McpClient, tool: &'static str, arguments: Value) -> ErrorData {
    let arguments = arguments.as_object().expect("an object").clone();
    let call = CallToolRequestParams::new(tool).with_arguments(arguments);
    match client.call_tool(call).await {
        Err(ServiceError::McpError(error)) => error,
        other => panic!("a call of {tool} is the protocol's error: {other:?}"),
    }
}

#[test]
fn the_server_under_reading_lists_each_reading_tool_the_server_lists_and_no_writing_tool() {
    let project = ScratchProject::new();
    let list = async |client: &McpClient| client.list_all_tools().await.expect("list the tools");

    let (all, run) = project.mcp(&["mcp"], list);
    assert_eq!(run.code, Some(0), "{run}");
    let (served, run) = project.mcp(&["mcp", "--reading"], list);
    assert_eq!(run.code, Some(0), "{run}");

    let reading: Vec<&Tool> = all
        .iter()
        .filter(|tool| kind(tool) == json!("reading"))
        .collect();
    assert!(
        all.iter().any(|tool| kind(tool) == json!("writing")),
        "the server without the flag lists a writing tool to leave out"
    );
    // Each tool as the server without the flag lists it, its description
    // and its marks with it.
    let served: Vec<&Tool> = served.iter().collect();
    assert_eq!(served, reading, "{run}");
}

#[test]
fn a_call_of_a_writing_tool_under_reading_is_answered_as_a_call_of_a_tool_the_server_does_not_have()
{
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let person = Person::who_answers(yes());
    let args = ["mcp", "--reading"];

    let ((apply, rehearse, none), run) = project.mcp_as(
        person.clone(),
        &[],
        &[],
        &args,
        discover(),
        async |client| {
            let digest = previewed(client).await;
            let apply = json!({ "machine": MACHINE, "change_set": digest });
            let apply = refused(client, "change_set_apply", apply).await;
            let rehearse = json!({ "machine": MACHINE });
            let rehearse = refused(client, "plan_rehearse", rehearse).await;
            let none = refused(client, "no_such_tool", json!({ "machine": MACHINE })).await;
            (apply, rehearse, none)
        },
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(apply, none, "{run}");
    assert_eq!(rehearse, none, "{run}");
    assert_eq!(person.asked(), [""; 0], "nobody was asked: {run}");
    assert_eq!(
        applies(&project),
        [""; 0],
        "the machine holds no apply's record: {run}"
    );
    assert_eq!(project.records().len(), 1, "the preview's record alone");
    assert!(!project.target().exists(), "the target is as it was");
}

#[test]
fn a_preview_under_reading_returns_the_digest_of_its_change_set_as_without_it() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let digest = async |client: &McpClient| {
        let preview = plan_preview(client, MACHINE).await;
        assert_ne!(preview.is_error, Some(true), "{preview:?}");
        value(&preview)["digest"].clone()
    };

    let (without, run) = project.mcp(&["mcp"], digest);
    assert_eq!(run.code, Some(0), "{run}");
    let (under, run) = project.mcp(&["mcp", "--reading"], digest);
    assert_eq!(run.code, Some(0), "{run}");

    assert!(
        under
            .as_str()
            .is_some_and(|digest| digest.starts_with("sha256:")),
        "{under}"
    );
    assert_eq!(under, without, "{run}");
}
