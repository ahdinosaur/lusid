//! `change_set_apply`, the one tool of `lusid mcp` that changes what a plan
//! manages: it applies the change set the session's own `plan_preview`
//! gave, after a person said yes to an ask of the server's own, and
//! returns the name of the run it started.
//!
//! The client in each test plays the person: it answers the server's ask,
//! or is one that cannot be asked. A test reads whether a run started from
//! the records the scratch machine keeps.
//!
//! The test of a call that returns while its run is held is in `held.rs`,
//! with the tests that hold a run.

use std::fs;

use rmcp::{
    ServiceError,
    model::{CallToolRequestParams, CallToolResponse, CallToolResult, ErrorCode, InputResponses},
    service::ClientLifecycleMode,
};
use serde_json::{Value, json};

use lusid_system::OsKind;

use crate::harness::{
    MACHINE, McpClient, Person, ScratchProject, directory_plan, key_of, wait_until_over,
};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::held::directory_with_a_handler_plan;
use crate::mcp::{CHANGES_NOTHING, call_with, directories_plan, plan_preview, text, value};
use crate::mcp_runs::{run_events, runs_list};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::preview::program_then_command;

/// A form accepted with its one field set: a yes.
pub(crate) fn yes() -> Value {
    json!({ "action": "accept", "content": { "apply": true } })
}

/// Preview the plan of the project's machine, and return the digest of the
/// change set the server now keeps for it.
pub(crate) async fn previewed(client: &McpClient) -> String {
    let preview = plan_preview(client, MACHINE).await;
    let digest = value(&preview)["digest"].as_str().expect("a digest");
    digest.to_owned()
}

/// Call the apply tool for the project's machine and the change set
/// `digest` names. The client answers the server's ask with whoever is at
/// it, and sends the call again.
pub(crate) async fn apply(client: &McpClient, digest: &str) -> CallToolResult {
    let arguments = json!({ "machine": MACHINE, "change_set": digest });
    call_with(client, "change_set_apply", arguments).await
}

/// One call of the apply tool, as it is, with no second call made for it:
/// what a client sends that drives the rounds itself.
pub(crate) async fn apply_once(
    client: &McpClient,
    digest: &str,
    answered: Option<(InputResponses, &str)>,
) -> CallToolResponse {
    let arguments = json!({ "machine": MACHINE, "change_set": digest });
    let arguments = arguments.as_object().expect("an object").clone();
    let mut call = CallToolRequestParams::new("change_set_apply").with_arguments(arguments);
    if let Some((responses, state)) = answered {
        call.input_responses = Some(responses);
        call.request_state = Some(state.to_owned());
    }
    client
        .call_tool_once(call)
        .await
        .expect("call the apply tool")
}

/// Every result of the events tool for the run `run`, read in this
/// session from its start until a result says the run ended and its list
/// is whole. The run is over: [`wait_until_over`] said so.
pub(crate) async fn read_to_its_end(client: &McpClient, run: &str) -> Vec<Value> {
    let mut results = Vec::new();
    let mut from = 0;
    loop {
        let result = value(&run_events(client, MACHINE, run, from).await).clone();
        let next = result["next"].as_u64().expect("a result has its cursor");
        let last = result["cut"].is_null() && !result["ended"].is_null();
        assert!(last || next > from, "the cursor moves on: {result}");
        from = next;
        results.push(result);
        if last {
            return results;
        }
    }
}

/// The names of the applies the project's machine keeps a record of.
pub(crate) fn applies(project: &ScratchProject) -> Vec<String> {
    let records = project.records().into_iter();
    let names = records.map(|(name, _)| name);
    names.filter(|name| name.ends_with("-apply")).collect()
}

/// The text of a result that is a tool error.
fn refusal(result: &CallToolResult) -> &str {
    assert_eq!(result.is_error, Some(true), "{result:?}");
    text(result)
}

#[test]
fn the_tools_list_keeps_the_reading_tools_apart_from_the_writing_ones_by_a_mark_on_every_tool() {
    let project = ScratchProject::new();

    let (tools, run) = project.mcp(&["mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools")
    });

    assert_eq!(run.code, Some(0), "{run}");
    let mut reading = Vec::new();
    let mut writing = Vec::new();
    for tool in &tools {
        let meta = serde_json::to_value(&tool.meta).expect("encode the tool's _meta");
        let description = tool.description.as_deref().unwrap_or_default();
        let says_it_changes_nothing = description.contains(CHANGES_NOTHING);
        match meta["lusid/kind"].as_str() {
            Some("reading") => {
                assert!(
                    says_it_changes_nothing,
                    "{} is a reading tool, and says it changes nothing a plan manages: {description:?}",
                    tool.name
                );
                reading.push(tool.name.as_ref());
            }
            Some("writing") => {
                assert!(
                    !says_it_changes_nothing,
                    "{} is a writing tool, and cannot say it changes nothing: {description:?}",
                    tool.name
                );
                assert!(
                    description.contains("Changes what a plan manages: this is a writing tool."),
                    "{} says that it writes: {description:?}",
                    tool.name
                );
                writing.push(tool.name.as_ref());
            }
            other => panic!(
                "{} carries one mark or the other, and has {other:?}: {meta}",
                tool.name
            ),
        }
    }
    assert_eq!(
        writing,
        [
            "change_set_apply",
            "dev_run_cancel",
            "plan_rehearse",
            "run_cancel"
        ],
        "{run}"
    );
    assert_eq!(
        reading,
        [
            "machines_list",
            "operation_output",
            "plan_preview",
            "plan_tree",
            "resource_types",
            "run_events",
            "runs_list"
        ],
        "each tool that only reads: {run}"
    );
}

#[test]
fn the_apply_tool_carries_the_mark_that_has_a_client_ask_a_person_on_every_call_and_takes_the_machine_dev_and_the_digest()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let ((tools, via), run) = project.mcp(&["mcp"], async |client| {
        let tools = client.list_all_tools().await.expect("list the tools");
        let via = json!({ "machine": MACHINE, "change_set": "sha256:0", "via": "local" });
        (tools, call_with(client, "change_set_apply", via).await)
    });

    assert_eq!(run.code, Some(0), "{run}");
    let asked_about: Vec<&str> = tools
        .iter()
        .filter(|tool| {
            let meta = serde_json::to_value(&tool.meta).expect("encode the tool's _meta");
            // The client reads the JSON `true`, and no other value.
            meta["anthropic/requiresUserInteraction"] == json!(true)
        })
        .map(|tool| tool.name.as_ref())
        .collect();
    // The two that reach a machine itself. `mcp_cancel.rs` holds the
    // cancel tool's.
    assert_eq!(asked_about, ["change_set_apply", "run_cancel"], "{run}");
    let tool = tools
        .iter()
        .find(|tool| tool.name == "change_set_apply")
        .expect("the server lists the apply tool");
    let schema = serde_json::to_value(&tool.input_schema).expect("encode the schema");
    let properties: Vec<&str> = schema["properties"]
        .as_object()
        .expect("the schema has properties")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(properties, ["change_set", "dev", "machine"], "{schema}");
    assert_eq!(schema["properties"]["dev"]["type"], "boolean", "{schema}");
    assert_eq!(
        schema["required"],
        json!(["machine", "change_set"]),
        "{schema}"
    );
    assert_eq!(schema["additionalProperties"], false, "{schema}");
    // No hint says the tool only reads, or that a call may be made twice.
    let annotations = serde_json::to_value(&tool.annotations).expect("encode the annotations");
    assert_eq!(annotations["readOnlyHint"], false, "{annotations}");
    assert_eq!(annotations["idempotentHint"], false, "{annotations}");
    assert_eq!(annotations["destructiveHint"], true, "{annotations}");
    // An argument that would pick a way in is none of the tool's.
    assert_eq!(
        refusal(&via),
        "failed to deserialize parameters: unknown field `via`, expected one of `machine`, `dev`, `change_set`"
    );
    assert!(!project.has_records_dir(), "no worker ran: {run}");
}

#[test]
fn the_server_s_ask_holds_the_machine_the_digest_the_counts_and_the_key_of_an_atom_that_changes() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let person = Person::who_answers(yes());

    let ((preview, applied), run) = project.mcp_asking(&person, &[], async |client| {
        let preview = plan_preview(client, MACHINE).await;
        let digest = value(&preview)["digest"].as_str().expect("a digest");
        let applied = apply(client, digest).await;
        if let Some(run) = value(&applied)["run"].as_str() {
            wait_until_over(&project.record_file(run));
        }
        (preview, applied)
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_ne!(applied.is_error, Some(true), "{applied:?}");
    let preview = value(&preview);
    let digest = preview["digest"].as_str().expect("a digest");
    let key = preview["entries"][0]["key"].as_str().expect("a key");
    let asked = person.asked();
    let [ask] = asked.as_slice() else {
        panic!("the person was asked once: {asked:?}");
    };
    // On Windows the harness starts each run as a standard user, so it is
    // of the user's side alone.
    let of_a_side = match OsKind::BUILT_FOR {
        OsKind::Linux | OsKind::Macos => "",
        OsKind::Windows => {
            "It is of the user's side alone: the apply leaves each atom of the machine's side.\n"
        }
    };
    assert_eq!(
        *ask,
        format!(
            "lusid: apply a change set to machine {MACHINE:?}?\n\
             It is this machine.\n\
             Change set {digest}\n\
             1 of 1 atom(s) would change, 0 handler(s) would fire.\n\
             {of_a_side}\
             The atoms that would change:\n\
             added {key}\n\
             A yes starts the apply, held to exactly this change set: \
             it stops before any change that is not in it."
        ),
        "{run}"
    );
    assert!(
        key.ends_with(&project.target().display().to_string()),
        "{key}"
    );
}

#[test]
fn an_apply_with_no_approved_change_set_is_refused_and_no_run_starts() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let person = Person::who_answers(yes());
    let other = format!("sha256:{}", "0".repeat(64));

    let ((none_kept, digest, another, nowhere), run) =
        project.mcp_asking(&person, &[], async |client| {
            // Before any preview, the server keeps none.
            let none_kept = apply(client, &other).await;
            let digest = previewed(client).await;
            // A digest that is not the one the preview gave.
            let another = apply(client, &other).await;
            let nowhere = json!({ "machine": "nowhere", "change_set": digest });
            let nowhere = call_with(client, "change_set_apply", nowhere).await;
            (none_kept, digest, another, nowhere)
        });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        refusal(&none_kept),
        format!(
            "the call was refused: no change set is kept for machine {MACHINE:?}: \
             call `plan_preview` for it first. \
             No run was started."
        ),
        "{run}"
    );
    assert_eq!(
        refusal(&another),
        format!(
            "the call was refused: the change set kept for machine {MACHINE:?} is {digest}, \
             and the call names {other}. \
             No run was started."
        ),
        "{run}"
    );
    assert!(
        refusal(&nowhere).ends_with("machine id not found: nowhere. No run was started."),
        "{nowhere:?}"
    );
    // Nobody was asked about a change set the server does not keep.
    assert_eq!(person.asked(), [""; 0], "{run}");
    assert_eq!(
        applies(&project),
        [""; 0],
        "the machine holds no new record"
    );
    assert_eq!(project.records().len(), 1, "the preview's record alone");
    assert!(!project.target().exists(), "{run}");
}

#[test]
fn an_apply_of_the_change_set_the_preview_returned_with_the_ask_answered_yes_returns_a_handle_and_the_run_succeeds()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let person = Person::who_answers(yes());

    let ((digest, applied, results, listing), run) =
        project.mcp_asking(&person, &[], async |client| {
            let digest = previewed(client).await;
            let applied = apply(client, &digest).await;
            let handle = value(&applied)["run"].as_str().expect("the run's name");
            wait_until_over(&project.record_file(handle));
            let results = read_to_its_end(client, handle).await;
            (digest, applied, results, runs_list(client, MACHINE).await)
        });

    assert_eq!(run.code, Some(0), "{run}");
    let applied = value(&applied);
    let handle = applied["run"].as_str().expect("the run's name");
    assert_eq!(
        *applied,
        json!({ "run": handle, "machine": MACHINE, "dev": false, "change_set": digest }),
        "{run}"
    );
    assert_eq!(applies(&project), [handle], "the one apply: {run}");
    let ended = &results.last().expect("a result")["ended"];
    assert_eq!(ended["how"], "succeeded", "{ended}: {run}");
    assert_eq!(ended["had_changes"], true, "{ended}: {run}");
    assert!(
        project.target().is_dir(),
        "the target is as the plan wants it"
    );
    // The record says which change set the run was approved as.
    let listed = &value(&listing)["runs"][0];
    assert_eq!(listed["run"], handle, "{listed}");
    assert_eq!(listed["change_set"], digest.as_str(), "{listed}");
    assert_eq!(person.asked().len(), 1, "one ask for the one call: {run}");
}

/// An apply left the handler of `conf` owed: its change was made and the
/// handler failed. Then the plan's handler is mended. The preview tool
/// returns the owed handler in its change set, with the run that left it,
/// though no atom would change, and the ask of the apply tool names it.
/// On a yes the apply fires it, and leaves nothing owed.
// Rests on an `on_change`, which a plan for Windows takes none of: no
// operation is for it yet.
#[cfg(unix)]
#[test]
fn the_preview_tool_returns_a_handler_left_owed_and_the_apply_tool_shows_it_in_its_ask_and_fires_it()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_with_a_handler_plan(&project.target(), "false"));
    let first = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(first.code, Some(1), "the handler failed: {first}");
    let (left_by, _) = project.records().remove(0);
    let reloaded = project.target().join("reloaded");
    let reloads = format!("touch {}", reloaded.display());
    project.write_plan(&directory_with_a_handler_plan(&project.target(), &reloads));
    let person = Person::who_answers(yes());

    let ((preview, results), run) = project.mcp_asking(&person, &[], async |client| {
        let preview = plan_preview(client, MACHINE).await;
        let digest = value(&preview)["digest"].as_str().expect("a digest");
        let applied = apply(client, digest).await;
        let handle = value(&applied)["run"].as_str().expect("the run's name");
        wait_until_over(&project.record_file(handle));
        (preview, read_to_its_end(client, handle).await)
    });

    assert_eq!(run.code, Some(0), "{run}");
    let preview = value(&preview);
    assert_eq!(
        preview["counts"],
        json!({ "atoms": 1, "would_change": 0, "unknown": 0, "failed": 0, "handlers": 1, "removals": 0 }),
        "{run}"
    );
    let target = project.target().display().to_string();
    let handler = preview["entries"]
        .as_array()
        .expect("entries is an array")
        .iter()
        .find(|entry| entry["entry"] == "handler")
        .expect("the owed handler is an entry");
    assert_eq!(
        *handler,
        json!({
            "entry": "handler",
            "item": "conf",
            "atoms": [format!("directory:{target}")],
            "operations": format!("Command({reloads})"),
            "left_offline": "",
            "owed": left_by,
            "shortened": [],
        }),
        "{run}"
    );
    let asked = person.asked();
    let [ask] = &asked[..] else {
        panic!("one ask: {asked:?}");
    };
    assert!(
        ask.contains("0 of 1 atom(s) would change, 1 handler(s) would fire."),
        "{ask}"
    );
    assert!(
        ask.contains(&format!(
            "The handlers left owed that it would fire:\nconf (left owed by the run {left_by})"
        )),
        "{ask}"
    );
    let ended = &results.last().expect("a result")["ended"];
    assert_eq!(ended["how"], "succeeded", "{ended}: {run}");
    assert_eq!(ended["had_changes"], true, "{ended}: {run}");
    assert_eq!(ended["owed"], json!([]), "{ended}: {run}");
    assert!(reloaded.exists(), "the owed handler fired: {run}");
}

/// The server's own ask is what keeps a run from starting: each client
/// here differs in what it does with that ask, and none gets a run.
#[test]
fn an_apply_whose_ask_is_answered_with_a_no_or_not_answered_is_refused_and_no_run_starts() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let not_approved = |how: &str| {
        format!("the call was refused: the apply was not approved: {how}. No run was started.")
    };

    // A person who answers the ask, and not with a yes.
    let answers = [
        (json!({ "action": "decline" }), "the ask was declined"),
        (
            json!({ "action": "cancel" }),
            "the ask was dismissed with no answer",
        ),
        // The form sent back as it came, its box not ticked.
        (
            json!({ "action": "accept", "content": { "apply": false } }),
            "the form was submitted without `apply` set to true",
        ),
    ];
    for (answer, how) in answers {
        let person = Person::who_answers(answer);
        let (refused, run) = project.mcp_asking(&person, &[], async |client| {
            let digest = previewed(client).await;
            apply(client, &digest).await
        });
        assert_eq!(run.code, Some(0), "{run}");
        assert_eq!(refusal(&refused), not_approved(how), "{run}");
        assert_eq!(person.asked().len(), 1, "the person was asked: {run}");
    }

    // A client that is handed the ask and does not answer it, and one that
    // answers an ask the server never made, with a state of its own.
    let person = Person::who_answers(yes());
    let ((unanswered, forged, unasked), run) = project.mcp_asking(&person, &[], async |client| {
        let digest = previewed(client).await;
        let unanswered = apply_once(client, &digest, None).await;
        let said_yes = InputResponses::from([("approve".to_owned(), yes())]);
        let state = "0".repeat(32);
        let forged = apply_once(client, &digest, Some((said_yes.clone(), &state))).await;
        // That call closed the ask that was open. A yes that comes with no
        // state answers nothing: the call is asked, as a first call is.
        let mut unasked = CallToolRequestParams::new("change_set_apply").with_arguments(
            json!({ "machine": MACHINE, "change_set": digest })
                .as_object()
                .expect("an object")
                .clone(),
        );
        unasked.input_responses = Some(said_yes);
        let unasked = client.call_tool_once(unasked).await.expect("call the tool");
        (unanswered, forged, unasked)
    });
    assert_eq!(run.code, Some(0), "{run}");
    for asked in [&unanswered, &unasked] {
        let CallToolResponse::InputRequired(asked) = asked else {
            panic!("the server answers the call with its ask: {asked:?}");
        };
        let requests = asked.input_requests.as_ref().expect("the ask");
        assert_eq!(requests.keys().collect::<Vec<_>>(), ["approve"], "{run}");
        assert!(
            asked.request_state.is_some(),
            "the ask has its state: {run}"
        );
    }
    let CallToolResponse::Complete(forged) = forged else {
        panic!("an answer to no ask is refused: {forged:?}");
    };
    assert_eq!(
        refusal(&forged),
        format!(
            "the call was refused: the call answers no ask that is open for machine {MACHINE:?}. \
             No run was started."
        ),
        "{run}"
    );
    assert_eq!(person.asked(), [""; 0], "this client showed nobody the ask");

    // A client on a revision before the ask, with a person at it.
    let person = Person::who_answers(yes());
    let initialize = ClientLifecycleMode::Initialize;
    let (earlier, run) = project.mcp_as(
        person.clone(),
        &[],
        &[],
        &["mcp"],
        initialize,
        async |client| {
            let digest = previewed(client).await;
            apply(client, &digest).await
        },
    );
    assert_eq!(run.code, Some(0), "{run}");
    let earlier = refusal(&earlier);
    assert!(
        earlier.starts_with("nobody can be asked through this client: it speaks MCP revision 20")
            && earlier.ends_with("which revision 2026-07-28 brought. No run was started."),
        "{earlier}: {run}"
    );
    assert_eq!(person.asked(), [""; 0], "{run}");

    assert_eq!(
        applies(&project),
        [""; 0],
        "the machine holds no new record"
    );
    assert!(!project.target().exists(), "the target is as it was");
}

/// A client on revision 2026-07-28 that declares no way to ask a person
/// gets the protocol's error for a missing capability, which the protocol
/// has as a MUST, and no tool error.
#[test]
fn an_apply_from_a_client_that_declares_no_form_is_the_protocol_s_error_for_a_missing_capability_and_no_run_starts()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let (refused, run) = project.mcp(&["mcp"], async |client| {
        let digest = previewed(client).await;
        let arguments = json!({ "machine": MACHINE, "change_set": digest });
        let arguments = arguments.as_object().expect("an object").clone();
        let call = CallToolRequestParams::new("change_set_apply").with_arguments(arguments);
        client.call_tool(call).await
    });
    assert_eq!(run.code, Some(0), "{run}");
    let Err(ServiceError::McpError(error)) = refused else {
        panic!("the call is the protocol's error: {refused:?}: {run}");
    };
    assert_eq!(error.code, ErrorCode(-32021), "{run}");
    assert_eq!(
        error.message,
        "nobody can be asked through this client: it declares no `elicitation` in form mode, \
         which is how the server asks a person. No run was started.",
        "{run}"
    );
    assert_eq!(
        error.data,
        Some(json!({ "requiredCapabilities": { "elicitation": { "form": {} } } })),
        "{run}"
    );
    assert_eq!(
        applies(&project),
        [""; 0],
        "the machine holds no new record"
    );
    assert!(!project.target().exists(), "the target is as it was");
}

#[test]
fn with_the_target_changed_after_the_preview_the_run_ends_as_not_as_approved_and_the_events_tool_s_last_result_says_so()
 {
    let project = ScratchProject::new();
    let target = project.target();
    // Two directories, of which the first is there already: the preview
    // answers that it would not change, which is no prediction.
    project.write_plan(&directories_plan(&project, 2));
    fs::create_dir_all(target.join("d-0000")).expect("make the first directory");
    let person = Person::who_answers(yes());

    let ((applied, results), run) = project.mcp_asking(&person, &[], async |client| {
        let digest = previewed(client).await;
        // The machine moves after the preview: the first directory goes.
        fs::remove_dir(target.join("d-0000")).expect("remove the first directory");
        let applied = apply(client, &digest).await;
        let handle = value(&applied)["run"].as_str().expect("the run's name");
        wait_until_over(&project.record_file(handle));
        (applied.clone(), read_to_its_end(client, handle).await)
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_ne!(applied.is_error, Some(true), "the run started: {applied:?}");
    let ended = &results.last().expect("a result")["ended"];
    assert_eq!(ended["how"], "failed", "{ended}: {run}");
    assert_eq!(ended["kind"], "not-as-approved", "{ended}: {run}");
    assert_eq!(ended["epoch"], 1, "{ended}: {run}");
    let moved = key_of("directory", &target.join("d-0000"));
    assert_eq!(
        ended["differences"],
        json!([{
            "atom": moved,
            "difference": "Change",
            "predicted": false,
            "item": null,
            "package": null,
            "approved": null,
            "found": null,
        }]),
        "{ended}: {run}"
    );
    // The run stopped before any change: neither directory was made.
    let held: Vec<_> = fs::read_dir(&target).expect("read the target").collect();
    assert!(held.is_empty(), "{held:?}: {run}");
}

/// Nobody watches the tool's run, so nobody answers it: a change the
/// preview could not know is not in the approval, as the ask said.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn an_unknown_that_turns_out_to_change_ends_the_tool_s_run_as_needing_approval_as_the_ask_said_it_would()
 {
    // The plan writes a program, then probes a command through it.
    let project = program_then_command("{tool}");
    let person = Person::who_answers(yes());

    let (results, run) = project.mcp_asking(&person, &[], async |client| {
        let digest = previewed(client).await;
        let applied = apply(client, &digest).await;
        let handle = value(&applied)["run"].as_str().expect("the run's name");
        wait_until_over(&project.record_file(handle));
        read_to_its_end(client, handle).await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let asked = person.asked();
    assert!(
        asked[0].contains(
            "An unknown atom that turns out to change is not in this approval: \
             the run stops there, as one that needs approval."
        ),
        "{asked:?}"
    );
    let ended = &results.last().expect("a result")["ended"];
    assert_eq!(ended["how"], "needs-approval", "{ended}: {run}");
    assert_eq!(ended["ask"], "unknown", "{ended}: {run}");
    // The program the approval held was written, and the command was not
    // run.
    assert!(project.target().join("tool").exists(), "{run}");
}

/// The state of a fresh ask about the change set `digest` names.
async fn asked(client: &McpClient, digest: &str) -> String {
    let CallToolResponse::InputRequired(ask) = apply_once(client, digest, None).await else {
        panic!("a first call is asked");
    };
    ask.request_state.expect("the ask has its state")
}

/// A yes to the server's ask, as a client's second call carries it.
fn said_yes() -> InputResponses {
    InputResponses::from([("approve".to_owned(), yes())])
}

/// The refusal of `response`, a call that brought an answer.
fn refused(response: &CallToolResponse) -> &str {
    let CallToolResponse::Complete(result) = response else {
        panic!("an answer is refused, and not asked again: {response:?}");
    };
    refusal(result)
}

/// The refusal of a yes whose ask was closed by an answer before it.
fn closed() -> String {
    format!(
        "the call was refused: the call answers no ask that is open for machine {MACHINE:?}. \
         No run was started."
    )
}

/// A yes is to what its ask showed, once: an answer that names another
/// machine, or comes when `lusid.toml` does not read, starts nothing, and
/// has closed its ask all the same.
#[test]
fn an_answer_that_names_another_machine_or_comes_when_lusid_toml_does_not_read_is_refused_and_its_ask_is_closed()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let config = fs::read_to_string(project.config_file()).expect("read lusid.toml");
    let person = Person::who_answers(yes());

    let ((unread, after_unread, misnamed, after_misnamed), run) =
        project.mcp_asking(&person, &[], async |client| {
            let digest = previewed(client).await;

            // An answer whose call names another machine than its ask's.
            let state = asked(client, &digest).await;
            let other = json!({ "machine": "nowhere", "change_set": digest });
            let other = other.as_object().expect("an object").clone();
            let mut other = CallToolRequestParams::new("change_set_apply").with_arguments(other);
            other.input_responses = Some(said_yes());
            other.request_state = Some(state.clone());
            let misnamed = client.call_tool_once(other).await.expect("call the tool");
            let after_misnamed = apply_once(client, &digest, Some((said_yes(), &state))).await;

            // Between the ask and its answer, the file stops loading.
            let state = asked(client, &digest).await;
            fs::write(project.config_file(), "no table").expect("write lusid.toml");
            let unread = apply_once(client, &digest, Some((said_yes(), &state))).await;
            fs::write(project.config_file(), &config).expect("write lusid.toml");
            let after_unread = apply_once(client, &digest, Some((said_yes(), &state))).await;

            (unread, after_unread, misnamed, after_misnamed)
        });

    assert_eq!(run.code, Some(0), "{run}");
    let unread = refused(&unread);
    assert!(
        unread.starts_with("the project gives no way in to the machine: ")
            && unread.ends_with(". No run was started."),
        "{unread}: {run}"
    );
    // The answer closed its ask, so the same yes under the same state
    // counts for nothing once the file is as it was.
    assert_eq!(refused(&after_unread), closed(), "{run}");
    // So did the answer that named another machine: the ask is found by
    // its state, whatever the call names.
    assert!(
        refused(&misnamed).ends_with("machine id not found: nowhere. No run was started."),
        "{run}"
    );
    assert_eq!(refused(&after_misnamed), closed(), "{run}");
    assert_eq!(
        applies(&project),
        [""; 0],
        "the machine holds no new record"
    );
    assert!(!project.target().exists(), "the target is as it was");
}

/// So does an answer that comes once the machine's entry has changed how
/// it is reached: here it gains a `remote`, at another host.
// Rests on a build for Linux, which alone reaches a machine over SSH.
#[cfg(target_os = "linux")]
#[test]
fn an_answer_that_comes_once_the_machine_is_reached_another_way_is_refused_and_its_ask_is_closed() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let config = fs::read_to_string(project.config_file()).expect("read lusid.toml");
    let person = Person::who_answers(yes());

    let ((moved, after_moved), run) = project.mcp_asking(&person, &[], async |client| {
        let digest = previewed(client).await;
        let state = asked(client, &digest).await;
        let elsewhere = format!("{config}remote = {{ host = \"elsewhere.lan\" }}\n");
        fs::write(project.config_file(), elsewhere).expect("write lusid.toml");
        let moved = apply_once(client, &digest, Some((said_yes(), &state))).await;
        fs::write(project.config_file(), &config).expect("write lusid.toml");
        let after_moved = apply_once(client, &digest, Some((said_yes(), &state))).await;
        (moved, after_moved)
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        refused(&moved),
        format!(
            "the call was refused: machine {MACHINE:?} is no longer reached as the ask said: \
             the ask said \
             \"It is this machine.\", and its entry now says \
             \"It is reached over SSH, at root@elsewhere.lan:22.\". No run was started."
        ),
        "{run}"
    );
    assert_eq!(refused(&after_moved), closed(), "{run}");
    assert_eq!(
        applies(&project),
        [""; 0],
        "the machine holds no new record"
    );
    assert!(!project.target().exists(), "the target is as it was");
}
