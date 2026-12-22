//! `plan_rehearse`, the tool of `lusid mcp` that applies a machine's plan
//! in the machine's dev VM, with nobody asked: what the server lists of
//! it, and what it refuses before any VM.
//!
//! No test here boots a VM. What the tool does once its VM is up, and
//! where it is not, is held with a stand-in for the VM in
//! `lusid/src/mcp/rehearse.rs`.

use serde_json::json;

// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::harness::PLAN_NAME;
use crate::harness::{MACHINE, ScratchProject, directory_plan};
use crate::mcp::{call_with, text};

/// Every tool error the tool makes itself ends so.
const NO_RUN: &str = "No run was started.";

#[test]
fn the_rehearsal_tool_is_listed_as_a_writing_tool_without_the_mark_that_asks_a_person_and_says_it_changes_the_dev_vm_alone()
 {
    let project = ScratchProject::new();

    let (tools, run) = project.mcp(&["mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools")
    });

    assert_eq!(run.code, Some(0), "{run}");
    let tool = tools
        .iter()
        .find(|tool| tool.name == "plan_rehearse")
        .expect("the server lists the rehearsal tool");
    let meta = serde_json::to_value(&tool.meta).expect("encode the tool's _meta");
    // The kind, and nothing else: a client asks about every call of a
    // tool that carries `anthropic/requiresUserInteraction`.
    assert_eq!(meta, json!({ "lusid/kind": "writing" }), "{run}");
    let description = tool.description.as_deref().unwrap_or_default();
    for sentence in [
        "Changes what a plan manages: this is a writing tool.",
        "The apply changes the machine's dev VM and nothing else: \
         the machine itself is never reached, and no argument of this tool picks a way in.",
        "Nobody is asked: each epoch is approved as it comes, as `lusid apply <machine> --dev --yes` approves it.",
    ] {
        assert!(
            description.contains(sentence),
            "the tool says {sentence:?}: {description:?}"
        );
    }
    let annotations = serde_json::to_value(&tool.annotations).expect("encode the annotations");
    assert_eq!(annotations["readOnlyHint"], false, "{annotations}");
    assert_eq!(annotations["idempotentHint"], false, "{annotations}");
}

#[test]
fn the_rehearsal_tool_takes_the_machine_and_a_selection_and_nothing_that_picks_a_way_in() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let ((tools, dev, via), run) = project.mcp(&["mcp"], async |client| {
        let tools = client.list_all_tools().await.expect("list the tools");
        // The flag of the other tools that reach a machine, and a way in
        // by its name: neither is this tool's to take.
        let dev = json!({ "machine": MACHINE, "dev": false });
        let via = json!({ "machine": MACHINE, "via": "local" });
        (
            tools,
            call_with(client, "plan_rehearse", dev).await,
            call_with(client, "plan_rehearse", via).await,
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    let tool = tools
        .iter()
        .find(|tool| tool.name == "plan_rehearse")
        .expect("the server lists the rehearsal tool");
    let schema = serde_json::to_value(&tool.input_schema).expect("encode the schema");
    let properties: Vec<&str> = schema["properties"]
        .as_object()
        .expect("the schema has properties")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(properties, ["machine", "select"], "{schema}");
    assert_eq!(schema["required"], json!(["machine"]), "{schema}");
    assert_eq!(schema["additionalProperties"], false, "{schema}");
    for (argument, call) in [("dev", dev), ("via", via)] {
        assert_eq!(call.is_error, Some(true), "{argument}: {call:?}");
        assert_eq!(
            text(&call),
            format!(
                "failed to deserialize parameters: unknown field `{argument}`, \
                 expected `machine` or `select`"
            ),
            "{run}"
        );
    }
    assert!(!project.has_records_dir(), "no worker ran: {run}");
    assert!(!project.target().exists(), "{run}");
}

#[test]
fn the_rehearsal_tool_refuses_a_machine_lusid_toml_does_not_hold_by_its_name() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let (nowhere, run) = project.mcp(&["mcp"], async |client| {
        call_with(client, "plan_rehearse", json!({ "machine": "nowhere" })).await
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(nowhere.is_error, Some(true), "{nowhere:?}");
    assert_eq!(
        text(&nowhere),
        format!(
            "the project gives no dev VM to rehearse in: machine id not found: nowhere. {NO_RUN}"
        ),
        "{run}"
    );
    assert!(!project.has_records_dir(), "no worker ran: {run}");
}

/// The tool takes the dev VM's way and no other: with no directory a VM is
/// kept under, the call stops where lusid looks for it, before any VM, and
/// nothing runs on this machine, which the entry names. A boot that failed
/// is the error of the call that found it, and the next call boots anew.
// Rests on a build for Linux, which alone holds the dev VM.
#[cfg(target_os = "linux")]
#[test]
fn the_rehearsal_tool_goes_by_the_dev_vm_for_a_machine_that_is_this_one() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    // Neither variable says where lusid's data directory is.
    let (calls, run) = project.mcp_without(&["HOME", "XDG_DATA_HOME"], &["mcp"], async |client| {
        let first = call_with(client, "plan_rehearse", json!({ "machine": MACHINE })).await;
        let next = call_with(client, "plan_rehearse", json!({ "machine": MACHINE })).await;
        [first, next]
    });

    assert_eq!(run.code, Some(0), "{run}");
    for called in calls {
        assert_eq!(called.is_error, Some(true), "{called:?}");
        let refusal = text(&called);
        assert!(
            refusal.starts_with(&format!(
                "the dev VM of machine {MACHINE:?} did not come up: \
                 failed to set up lusid's directories and HTTP client for the dev VM"
            )) && refusal.ends_with(NO_RUN),
            "{refusal:?}"
        );
    }
    assert!(!project.has_records_dir(), "no worker ran: {run}");
    assert!(!project.target().exists(), "{run}");
}

/// The tool picks no way by the entry, so its refusal of a Mac is made
/// where the dev VM would be: by name, before any VM and any worker.
// Rests on a build for Linux, which alone holds the dev VM, and so refuses
// it for a Mac by the Mac's words.
#[cfg(target_os = "linux")]
#[test]
fn the_rehearsal_tool_refuses_a_macos_entry_by_name_before_any_vm() {
    let project = ScratchProject::with_config(&format!(
        r#"[machines.mac]
hostname = "lusid-test-another-machine"
arch = "aarch64"
os = {{ type = "macos", macos = 15 }}
plan = "./{PLAN_NAME}"
set = "lusid-test"
"#
    ));
    project.write_plan(&directory_plan(&project.target()));

    let (called, run) = project.mcp(&["mcp"], async |client| {
        call_with(client, "plan_rehearse", json!({ "machine": "mac" })).await
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(called.is_error, Some(true), "{called:?}");
    let refusal = text(&called);
    assert!(
        refusal.starts_with(
            "the project gives no dev VM to rehearse in: machine \"mac\" declares macOS, and \
             lusid has no dev VM for a Mac: lusid applies a Mac's description only on that Mac"
        ) && refusal.ends_with(NO_RUN),
        "{refusal:?}"
    );
    assert!(!project.has_records_dir(), "no worker ran: {run}");
    assert!(!project.target().exists(), "{run}");
}

/// A Windows entry is refused where a Mac's is: where the dev VM would
/// be, by name, before any VM and any worker.
// Rests on a build for Linux, which alone holds the dev VM, and so refuses
// it for a Windows entry by that entry's words.
#[cfg(target_os = "linux")]
#[test]
fn the_rehearsal_tool_refuses_a_windows_entry_by_name_before_any_vm() {
    let project = ScratchProject::with_config(&format!(
        r#"[machines.desk]
hostname = "lusid-test-another-machine"
arch = "x86-64"
os = {{ type = "windows", windows = 11 }}
plan = "./{PLAN_NAME}"
set = "lusid-test"
"#
    ));
    project.write_plan(&directory_plan(&project.target()));

    let (called, run) = project.mcp(&["mcp"], async |client| {
        call_with(client, "plan_rehearse", json!({ "machine": "desk" })).await
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(called.is_error, Some(true), "{called:?}");
    let refusal = text(&called);
    assert!(
        refusal.starts_with(
            "the project gives no dev VM to rehearse in: machine \"desk\" declares Windows, \
             and lusid has no dev VM for a Windows machine: lusid applies a Windows machine's \
             description only on that machine"
        ) && refusal.ends_with(NO_RUN),
        "{refusal:?}"
    );
    assert!(!project.has_records_dir(), "no worker ran: {run}");
    assert!(!project.target().exists(), "{run}");
}
