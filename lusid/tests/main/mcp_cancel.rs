//! The two tools of `lusid mcp` that cancel a run: `run_cancel`, which
//! reaches a machine itself and tells no run to stop without a person's
//! yes to an ask of the server's own, and `dev_run_cancel`, which takes
//! the way of a machine's dev VM alone and asks nobody.
//!
//! The client in each test plays the person, as it does for the apply
//! tool. A run to cancel is one the apply tool started, held at its gate
//! until the test lets it go. No test boots a VM: the function that says
//! whether a cancel asks, and which way it takes, is held in
//! `lusid/src/mcp/cancel.rs`.

use std::fs;

use rmcp::model::{CallToolRequestParams, CallToolResponse, CallToolResult, InputResponses};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use rmcp::{ServiceError, model::ErrorCode};
use serde_json::{Value, json};

use lusid_apply_stdio::{AppUpdate, RunEnding, Sequenced};

use crate::harness::{
    Gate, Held, MACHINE, McpClient, Person, ScratchProject, directory_plan, wait_until_over,
};
use crate::mcp::{NO_SUCH_RUN, call_with, text, two_epochs_plan, value};
use crate::mcp_apply::{apply, previewed, read_to_its_end};

/// The event a run here is held at: its first operation is out, the one
/// that makes the first of the plan's two directories.
const AT_THE_FIRST_CHANGE: &str = "OperationApplyStart";

/// A yes to each of the two asks a session here is handed: the apply
/// tool's and the cancel tool's, each of which reads its own box.
pub(crate) fn yes_to_both() -> Value {
    json!({ "action": "accept", "content": { "apply": true, "cancel": true } })
}

/// Call `run_cancel` for the run `run` of the project's machine. The
/// client answers the server's ask with whoever is at it, and sends the
/// call again.
pub(crate) async fn run_cancel(client: &McpClient, run: &str) -> CallToolResult {
    let arguments = json!({ "machine": MACHINE, "run": run });
    call_with(client, "run_cancel", arguments).await
}

/// One call of `run_cancel`, as it is, with no second call made for it.
async fn run_cancel_once(
    client: &McpClient,
    run: &str,
    answered: Option<(InputResponses, &str)>,
) -> CallToolResponse {
    let arguments = json!({ "machine": MACHINE, "run": run });
    let arguments = arguments.as_object().expect("an object").clone();
    let mut call = CallToolRequestParams::new("run_cancel").with_arguments(arguments);
    if let Some((responses, state)) = answered {
        call.input_responses = Some(responses);
        call.request_state = Some(state.to_owned());
    }
    client.call_tool_once(call).await.expect("call run_cancel")
}

/// The text of a result that is a tool error.
fn refusal(result: &CallToolResult) -> &str {
    assert_eq!(result.is_error, Some(true), "{result:?}");
    text(result)
}

/// The final event of the record at `record`.
fn final_event(record: &std::path::Path) -> Value {
    let record = fs::read_to_string(record).expect("read the record");
    let last = record.lines().last().expect("the record holds a line");
    let last: Sequenced = serde_json::from_str(last).expect("a record's line is an event");
    assert!(matches!(last.event, AppUpdate::RunEnded(_)), "{last:?}");
    serde_json::to_value(&last.event).expect("an event is JSON")
}

/// A project whose plan is of two epochs, with an apply of it that the
/// apply tool started and that is held with its first operation out. The
/// session that started it has ended, and the run is held still, until
/// what holds it is dropped. The gate goes after that, and lets go of any
/// run that waits at it still.
fn held_apply() -> (ScratchProject, String, Held, Gate) {
    let project = ScratchProject::new();
    project.write_plan(&two_epochs_plan(&project));
    let gate = project.gate();
    let person = Person::who_answers(yes_to_both());
    let hold = [gate.hold_at(AT_THE_FIRST_CHANGE)];
    let ((run, held), server) = project.mcp_asking(&person, &hold, async |client| {
        let digest = previewed(client).await;
        let applied = apply(client, &digest).await;
        let held = gate.held_meanwhile().await;
        let run = value(&applied)["run"].as_str().expect("the run's name");
        (run.to_owned(), held)
    });
    assert_eq!(server.code, Some(0), "{server}");
    (project, run, held, gate)
}

#[test]
fn a_held_run_the_apply_tool_started_is_canceled_by_its_handle_with_the_ask_answered_yes_and_ends_as_aborted_with_no_later_operation_run()
 {
    let project = ScratchProject::new();
    project.write_plan(&two_epochs_plan(&project));
    let gate = project.gate();
    let person = Person::who_answers(yes_to_both());
    let hold = [gate.hold_at(AT_THE_FIRST_CHANGE)];

    let ((run, canceled, again, results), server) =
        project.mcp_asking(&person, &hold, async |client| {
            let digest = previewed(client).await;
            let applied = apply(client, &digest).await;
            let held = gate.held_meanwhile().await;
            let run = value(&applied)["run"].as_str().expect("the run's name");
            let canceled = run_cancel(client, run).await;
            // A cancel sent twice is one cancel.
            let again = run_cancel(client, run).await;
            drop(held);
            wait_until_over(&project.record_file(run));
            let results = read_to_its_end(client, run).await;
            (run.to_owned(), canceled, again, results)
        });

    assert_eq!(server.code, Some(0), "{server}");
    // The run was in flight as the tool returned, and was told to stop.
    let told = json!({
        "run": run, "machine": MACHINE, "dev": false,
        "told": true, "ended": null, "in_flight": true,
        "owed": null, "owed_cut": null,
    });
    assert_eq!(*value(&canceled), told, "{server}");
    assert_eq!(*value(&again), told, "{server}");
    // The events tool says it ended as aborted, at the second epoch.
    let ended = &results.last().expect("a result")["ended"];
    assert_eq!(ended["how"], "aborted", "{ended}: {server}");
    assert_eq!(ended["epoch"], 2, "{ended}: {server}");
    // It says where in that epoch the run stood, and that a cancel
    // stopped it, as the final event does.
    assert_eq!(ended["stood"], "before its probes", "{ended}: {server}");
    assert_eq!(ended["by"], "cancel", "{ended}: {server}");
    assert_eq!(
        final_event(&project.record_file(&run)),
        json!({ "RunEnded": { "Aborted": {
            "resource_epoch": 1,
            "at": "Probes",
            "by": "Cancel",
        } } }),
    );
    // The operation that was out ran to its end, and none after it: the
    // second directory was not made, and the handler it has on Unix did
    // not fire.
    let target = project.target();
    assert!(target.is_dir(), "the first directory was made: {server}");
    let made: Vec<_> = fs::read_dir(&target).expect("read the target").collect();
    assert!(made.is_empty(), "{made:?}: {server}");
    // The person was asked about the apply, then about each cancel.
    let asked = person.asked();
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert_eq!(
        asked[1],
        format!(
            "lusid: cancel the run {run} of machine {MACHINE:?}?\n\
             It is this machine.\n\
             A yes tells the run to stop. It cuts nothing in the middle: what the run has out \
             runs to its own end, the run starts nothing more, and it ends as aborted.\n\
             What the run has changed stays changed, and a handler that its last change fires \
             may be left owed: the next apply fires it."
        ),
        "{server}"
    );
}

/// The server's own ask is what keeps a run from being told to stop: each
/// client here differs in what it does with that ask, and the run goes on.
#[test]
fn a_cancel_whose_ask_is_answered_with_a_no_or_not_answered_is_refused_and_the_held_run_let_go_succeeds()
 {
    let (project, run, held, _gate) = held_apply();
    let not_approved = |how: &str| {
        format!(
            "the call was refused: the cancel was not approved: {how}. No run was told to stop."
        )
    };

    // A person who answers the ask, and not with a yes.
    let answers = [
        (json!({ "action": "decline" }), "the ask was declined"),
        (
            json!({ "action": "cancel" }),
            "the ask was dismissed with no answer",
        ),
        // The form sent back as it came, and a yes to another tool's box.
        (
            json!({ "action": "accept", "content": { "cancel": false } }),
            "the form was submitted without `cancel` set to true",
        ),
        (
            json!({ "action": "accept", "content": { "apply": true } }),
            "the form was submitted without `cancel` set to true",
        ),
    ];
    for (answer, how) in answers {
        let person = Person::who_answers(answer);
        let (refused, server) =
            project.mcp_asking(&person, &[], async |client| run_cancel(client, &run).await);
        assert_eq!(server.code, Some(0), "{server}");
        assert_eq!(refusal(&refused), not_approved(how), "{server}");
        assert_eq!(person.asked().len(), 1, "the person was asked: {server}");
    }

    // A client that is handed the ask and does not answer it, one that
    // answers an ask the server never made, and one whose answer names
    // another run than its ask's.
    let person = Person::who_answers(yes_to_both());
    let ((unanswered, forged, misnamed, after_misnamed), server) =
        project.mcp_asking(&person, &[], async |client| {
            let said_yes = || InputResponses::from([("approve".to_owned(), json!(yes_to_both()))]);
            let unanswered = run_cancel_once(client, &run, None).await;
            let state = "0".repeat(32);
            let forged = run_cancel_once(client, &run, Some((said_yes(), &state))).await;
            let CallToolResponse::InputRequired(ask) = &unanswered else {
                panic!("a first call is asked: {unanswered:?}");
            };
            let state = ask.request_state.clone().expect("the ask has its state");
            let misnamed = run_cancel_once(client, NO_SUCH_RUN, Some((said_yes(), &state))).await;
            let after_misnamed = run_cancel_once(client, &run, Some((said_yes(), &state))).await;
            (unanswered, forged, misnamed, after_misnamed)
        });
    assert_eq!(server.code, Some(0), "{server}");
    let CallToolResponse::InputRequired(asked) = &unanswered else {
        panic!("the server answers the call with its ask: {unanswered:?}");
    };
    let requests = asked.input_requests.as_ref().expect("the ask");
    assert_eq!(requests.keys().collect::<Vec<_>>(), ["approve"], "{server}");
    let refused = |response: &CallToolResponse| {
        let CallToolResponse::Complete(result) = response else {
            panic!("an answer is refused, and not asked again: {response:?}");
        };
        refusal(result).to_owned()
    };
    let no_ask = |run: &str| {
        format!(
            "the call was refused: the call answers no ask that is open for the run {run} \
             of machine {MACHINE:?}. No run was told to stop."
        )
    };
    assert_eq!(refused(&forged), no_ask(&run), "{server}");
    // The answer that named another run closed its ask all the same.
    assert_eq!(refused(&misnamed), no_ask(NO_SUCH_RUN), "{server}");
    assert_eq!(refused(&after_misnamed), no_ask(&run), "{server}");
    assert_eq!(person.asked(), [""; 0], "this client showed nobody the ask");

    // The run is held still, and let go it succeeds: nobody told it to
    // stop.
    let record = project.record_file(&run);
    drop(held);
    wait_until_over(&record);
    assert_eq!(
        final_event(&record),
        serde_json::to_value(AppUpdate::RunEnded(RunEnding::Succeeded {
            had_changes: true
        }))
        .expect("an event is JSON"),
    );
    assert!(
        project.target().join("child").is_dir(),
        "the plan is applied"
    );
}

// Rests on a build for Linux, which alone holds the dev VM.
#[cfg(target_os = "linux")]
#[test]
fn each_cancel_tool_takes_the_machine_and_the_run_and_which_tool_it_is_says_whether_the_run_is_in_the_dev_vm()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    // Neither variable says where lusid's data directory is, so the way
    // of the dev VM stops where lusid looks for it, before any VM. Nobody
    // is at the client.
    let unset = ["HOME", "XDG_DATA_HOME"];
    let ((tools, in_the_vm, on_the_machine, refused), server) =
        project.mcp_without(&unset, &["mcp"], async |client| {
            let tools = client.list_all_tools().await.expect("list the tools");
            let named = json!({ "machine": MACHINE, "run": NO_SUCH_RUN });
            let in_the_vm = call_with(client, "dev_run_cancel", named.clone()).await;
            let call = CallToolRequestParams::new("run_cancel")
                .with_arguments(named.as_object().expect("an object").clone());
            let on_the_machine = client.call_tool(call).await;
            let mut refused = Vec::new();
            for tool in ["run_cancel", "dev_run_cancel"] {
                for more in [json!({ "dev": true }), json!({ "via": "local" })] {
                    let mut arguments = named.as_object().expect("an object").clone();
                    arguments.extend(more.as_object().expect("an object").clone());
                    refused.push(call_with(client, tool, Value::Object(arguments)).await);
                }
            }
            (tools, in_the_vm, on_the_machine, refused)
        });

    assert_eq!(server.code, Some(0), "{server}");
    let mut asked_about = Vec::new();
    for name in ["run_cancel", "dev_run_cancel"] {
        let tool = tools
            .iter()
            .find(|tool| tool.name == name)
            .unwrap_or_else(|| panic!("the server lists {name}: {server}"));
        let schema = serde_json::to_value(&tool.input_schema).expect("encode the schema");
        let properties: Vec<&str> = schema["properties"]
            .as_object()
            .expect("the schema has properties")
            .keys()
            .map(String::as_str)
            .collect();
        // Neither takes `dev`, or anything else that picks a way in.
        assert_eq!(properties, ["machine", "run"], "{name}: {schema}");
        assert_eq!(schema["required"], json!(["machine", "run"]), "{schema}");
        assert_eq!(schema["additionalProperties"], false, "{schema}");
        let meta = serde_json::to_value(&tool.meta).expect("encode the tool's _meta");
        if meta["anthropic/requiresUserInteraction"] == json!(true) {
            asked_about.push(name);
        }
    }
    // Each says what a cancel leaves, and what reaching the run stages.
    for name in ["run_cancel", "dev_run_cancel"] {
        let tool = tools.iter().find(|tool| tool.name == name);
        let description = tool.and_then(|tool| tool.description.as_deref());
        let description = description.unwrap_or_default();
        for sentence in [
            "A cancel cuts nothing in the middle.",
            "So the tool cannot end what is out: the run may go on after the tool returns, \
             for as long as its operation does, and a command that never ends holds the run.",
            "A cancel that comes while a change is out lets the change end \
             and starts no handler that the change fires: that handler is left owed, \
             and the next apply there fires it: one of `change_set_apply`, \
             or of `plan_rehearse` in the dev VM.",
            "A run that ends before it takes the cancel ends as it would have, \
             as `succeeded` among it.",
            "What reaching the run stages there is lusid's worker, and nothing else: \
             no plan and no secrets.",
        ] {
            assert!(
                description.contains(sentence),
                "{name} says {sentence:?}: {description:?}"
            );
        }
    }
    // The tool that reaches a machine itself is the one a client asks a
    // person about on every call.
    assert_eq!(asked_about, ["run_cancel"], "{server}");
    for refused in &refused {
        let refused = refusal(refused);
        assert!(
            refused.starts_with("failed to deserialize parameters: unknown field")
                && refused.ends_with("expected `machine` or `run`"),
            "{refused}"
        );
    }
    // The dev tool took the way of the dev VM, with nobody asked.
    let in_the_vm = refusal(&in_the_vm);
    assert!(
        in_the_vm.starts_with("the run was not told to stop: ")
            && in_the_vm
                .contains("failed to set up lusid's directories and HTTP client for the dev VM")
            && in_the_vm.ends_with(". No run was told to stop."),
        "{in_the_vm}"
    );
    // The other reaches the machine, and so asks: a client that declares
    // no form gets the protocol's error, before any worker.
    let Err(ServiceError::McpError(error)) = on_the_machine else {
        panic!("the call is the protocol's error: {on_the_machine:?}: {server}");
    };
    assert_eq!(error.code, ErrorCode(-32021), "{server}");
    assert_eq!(
        error.message,
        "nobody can be asked through this client: it declares no `elicitation` in form mode, \
         which is how the server asks a person. No run was told to stop.",
        "{server}"
    );
    assert!(!project.has_records_dir(), "no worker ran: {server}");
}

#[test]
fn a_cancel_of_a_run_that_has_ended_says_so_by_the_run_s_name_and_changes_nothing() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let person = Person::who_answers(yes_to_both());

    let ((run, record, over, none_kept, no_name), server) =
        project.mcp_asking(&person, &[], async |client| {
            let digest = previewed(client).await;
            let applied = apply(client, &digest).await;
            let run = value(&applied)["run"].as_str().expect("the run's name");
            wait_until_over(&project.record_file(run));
            let record = fs::read_to_string(project.record_file(run)).expect("read the record");
            let over = run_cancel(client, run).await;
            let none_kept = run_cancel(client, NO_SUCH_RUN).await;
            let no_name = run_cancel(client, "the last one").await;
            (run.to_owned(), record, over, none_kept, no_name)
        });

    assert_eq!(server.code, Some(0), "{server}");
    let over = value(&over);
    assert_eq!(over["run"], run.as_str(), "{over}");
    assert_eq!(over["told"], false, "{over}");
    assert_eq!(over["in_flight"], false, "{over}");
    assert_eq!(over["ended"]["how"], "succeeded", "{over}");
    assert_eq!(over["ended"]["had_changes"], true, "{over}");
    assert_eq!(over["owed"], json!([]), "nothing owed: {over}");
    assert_eq!(over["owed_cut"], Value::Null, "{over}");
    // The record and the target are as they were.
    assert_eq!(
        fs::read_to_string(project.record_file(&run)).expect("read the record"),
        record
    );
    assert!(project.target().is_dir(), "{server}");
    assert_eq!(
        refusal(&none_kept),
        format!(
            "the run was not told to stop: machine {MACHINE:?} keeps no record of the run \
             {NO_SUCH_RUN}. No run was told to stop."
        ),
        "{server}"
    );
    // A text that is no run's name is refused before anybody is asked.
    assert!(
        refusal(&no_name).ends_with(". No run was told to stop."),
        "{no_name:?}"
    );
    let asked = person.asked();
    assert_eq!(asked.len(), 3, "the apply and two cancels: {asked:?}");
}
