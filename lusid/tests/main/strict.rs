//! A machine whose entry says its box is strict is reached by sessions of
//! the one command the box's sshd allows, its own worker's, and nothing is
//! staged there: `lusid preview`, `lusid apply`, `lusid runs` and the MCP
//! server's tools each go through it.
//!
//! No sshd is here. The harness's [`StandInBox`](crate::harness::StandInBox)
//! stands where a forced command stands: whatever the `lusid` under test
//! asks of the machine behind SSH, the worker built for these tests is
//! started in its place, with the words a box's image would write, and no
//! upload is taken. So a road that staged a file or ran another command
//! would fail here, and a road that left a short command's stdin open
//! would hang. What only a real sshd proves is in `lusid/README.md`,
//! "Reaching a machine".

use std::fs;

use lusid_apply_stdio::{AppUpdate, RunEnding, STREAM_VERSION};
use serde_json::Value;

use crate::harness::{
    MACHINE, McpClient, Person, ScratchProject, built_worker, directory_plan, ending, events,
    wait_until_over,
};
use crate::mcp::{call_with, plan_tree, two_epochs_plan, value};
use crate::mcp_apply::{apply, previewed, read_to_its_end};
use crate::mcp_cancel::{run_cancel, yes_to_both};
use crate::mcp_runs::{run_events, runs_list};
use crate::preview::would_change;

/// A project whose machine is a strict box behind SSH, with a plan that
/// makes the directory at the scratch target.
fn strict_project() -> ScratchProject {
    let project = ScratchProject::new();
    project.behind_ssh(true);
    project.write_plan(&directory_plan(&project.target()));
    project
}

/// Whether lusid put a file in its cache, where it stages a worker of its
/// own for a run on this machine. The box here takes no upload, so a
/// file staged there would fail the run.
fn staged_a_worker(project: &ScratchProject) -> bool {
    fn holds_a_file(dir: &std::path::Path) -> bool {
        let Ok(entries) = fs::read_dir(dir) else {
            return false;
        };
        entries.flatten().any(|entry| {
            let path = entry.path();
            if path.is_dir() {
                holds_a_file(&path)
            } else {
                true
            }
        })
    }
    holds_a_file(&project.cache())
}

#[test]
fn a_preview_and_an_apply_of_a_scratch_project_through_the_stand_in_for_a_strict_box_s_forced_command_show_the_change_set_and_apply_it()
 {
    let project = strict_project();
    let strict_box = project.strict_box();
    let env = strict_box.env();

    // The preview shows the change, in the plain log and as the change
    // set of the stream, and changes nothing.
    let preview = project.lusid_in(&env, &["preview", MACHINE]);
    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(would_change(&preview).len(), 1, "{preview}");
    let preview = project.lusid_in(&env, &["preview", MACHINE, "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let change_sets = events(&preview)
        .into_iter()
        .filter(|event| matches!(event, AppUpdate::ChangeSet(_)))
        .count();
    assert_eq!(change_sets, 1, "{preview}");
    assert!(!project.target().exists(), "a preview changes nothing");

    // The apply held to that change set makes the change.
    let kept = project.keep("preview.jsonl", &preview.stdout);
    let kept = kept.display().to_string();
    let applied = project.lusid_in(&env, &["apply", MACHINE, "--change-set", &kept, "--json"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(
        ending(&applied),
        RunEnding::Succeeded { had_changes: true },
        "{applied}"
    );
    assert!(project.target().is_dir(), "the target is as the plan wants");

    // And an apply with a yes, of a plan that is as the machine is.
    let again = project.lusid_in(&env, &["apply", MACHINE, "--yes"]);
    assert_eq!(again.code, Some(0), "{again}");

    // Each run is the box's own: it kept the records, each session's
    // files went at the run's end, and lusid staged no worker.
    let kinds: Vec<String> = project
        .records()
        .into_iter()
        .map(|(name, _)| name.rsplit('-').next().unwrap_or_default().to_owned())
        .collect();
    assert_eq!(kinds, ["preview", "preview", "apply", "apply"]);
    assert_eq!(strict_box.sessions(), Vec::<std::path::PathBuf>::new());
    assert!(!staged_a_worker(&project), "lusid staged a worker");
    // Each run is two sessions: the one that starts it, and the one that
    // follows it.
    assert_eq!(strict_box.starts(), 8);
}

#[test]
fn a_box_s_worker_of_another_version_ends_lusid_with_a_refusal_that_names_both_versions_with_nothing_changed()
 {
    let project = strict_project();
    let other = STREAM_VERSION + 1;
    let received = project.keep("received", "");
    // A worker of another version: it says its version as it starts, and
    // keeps whatever it is sent.
    let script = format!(
        "echo '{{\"seq\":0,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"StreamVersion\":{{\"version\":{other}}}}}}}'\n\
         cat > {}",
        shell_words::quote(&received.to_string_lossy())
    );
    let other_box = project.box_that_runs(&script);

    for args in [
        &["apply", MACHINE, "--yes"][..],
        &["preview", MACHINE],
        &["runs", MACHINE],
    ] {
        let refused = project.lusid_in(&other_box.env(), args);

        assert_eq!(refused.code, Some(1), "{refused}");
        assert!(
            refused.stderr.contains(&format!(
                "speaks version {other} of the stream, and this lusid speaks version \
                 {STREAM_VERSION}"
            )),
            "{refused}"
        );
        assert!(
            refused.stderr.contains("lusid sent it nothing"),
            "{refused}"
        );
    }

    // The box was sent nothing, and nothing was changed.
    assert_eq!(fs::read(&received).expect("read what the box kept"), b"");
    assert_eq!(other_box.starts(), 3);
    assert!(!project.target().exists());
    assert!(!project.has_records_dir());
}

/// Every tool that reaches a machine, in one session with a person who
/// says yes: the tree, the preview, the apply, the cancel of that apply
/// while it is held, the events, the listing and an operation's output.
#[test]
fn each_mcp_tool_that_reaches_a_machine_called_for_a_strict_entry_stages_nothing_and_goes_through_the_box_s_one_command()
 {
    let project = ScratchProject::new();
    project.behind_ssh(true);
    project.write_plan(&two_epochs_plan(&project));
    let strict_box = project.strict_box();
    let gate = project.gate();
    let person = Person::who_answers(yes_to_both());
    let mut env = strict_box.env();
    env.push(gate.hold_at("OperationApplyStart"));

    let drive = async |client: &McpClient| {
        let tree = plan_tree(client, MACHINE).await;
        let digest = previewed(client).await;
        let applied = apply(client, &digest).await;
        let held = gate.held_meanwhile().await;
        let run = value(&applied)["run"].as_str().expect("the run's name");
        let canceled = run_cancel(client, run).await;
        drop(held);
        wait_until_over(&project.record_file(run));
        let results = read_to_its_end(client, run).await;
        let listing = runs_list(client, MACHINE).await;
        let first = value(&run_events(client, MACHINE, run, 0).await).clone();
        let operation = first["events"]
            .as_array()
            .expect("events is an array")
            .iter()
            .find(|entry| entry["event"] == "OperationApplyStart")
            .expect("an operation started")
            .clone();
        let output = call_with(
            client,
            "operation_output",
            serde_json::json!({
                "machine": MACHINE, "run": run,
                "operation": operation["operation"], "from": operation["seq"],
            }),
        )
        .await;
        let output = value(&output).clone();
        (
            value(&tree).clone(),
            run.to_owned(),
            value(&canceled).clone(),
            results,
            value(&listing).clone(),
            output,
        )
    };
    let ((tree, run, canceled, results, listing, output), server) =
        project.mcp_asking(&person, &env, drive);

    assert_eq!(server.code, Some(0), "{server}");
    assert!(tree.is_object(), "{tree}");
    assert_eq!(canceled["told"], true, "{canceled}: {server}");
    let ended: &Value = &results.last().expect("a result")["ended"];
    assert_eq!(ended["how"], "aborted", "{ended}: {server}");
    assert_eq!(ended["by"], "cancel", "{ended}: {server}");
    assert_eq!(listing["runs"][0]["run"], run.as_str(), "{listing}");
    assert!(output.is_object(), "{output}");
    // The person was asked where the box is reached, as a strict box.
    let asked = person.asked();
    assert!(
        asked[0].contains("It is a strict box, reached over SSH, at root@box.invalid:22."),
        "{asked:?}"
    );
    // Every start the server made on the box was the box's one command:
    // the stand-in starts no other and takes no upload, and lusid staged
    // no worker of its own.
    assert!(strict_box.starts() >= 8, "{} starts", strict_box.starts());
    assert_eq!(strict_box.sessions(), Vec::<std::path::PathBuf>::new());
    assert!(!staged_a_worker(&project), "lusid staged a worker");
}

#[test]
fn lusid_runs_lists_and_shows_a_strict_box_s_runs_through_the_box_s_one_command() {
    let project = strict_project();
    let strict_box = project.strict_box();
    let env = strict_box.env();
    let applied = project.lusid_in(&env, &["apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let (run, _) = project.records().remove(0);
    let before = strict_box.starts();

    let listing = project.lusid_in(&env, &["runs", MACHINE]);
    let shown = project.lusid_in(&env, &["runs", MACHINE, &run, "--json"]);

    assert_eq!(listing.code, Some(0), "{listing}");
    assert!(listing.stdout.contains(&run), "{listing}");
    assert!(
        listing.stdout.contains("succeeded: changes applied"),
        "{listing}"
    );
    assert_eq!(shown.code, Some(0), "{shown}");
    assert_eq!(
        ending(&shown),
        RunEnding::Succeeded { had_changes: true },
        "{shown}"
    );
    // A read is one session, and no run: no record was kept of either.
    assert_eq!(strict_box.starts(), before + 2);
    assert_eq!(project.records().len(), 1);
    assert!(!staged_a_worker(&project), "lusid staged a worker");
}

/// The remote way's first step is a short command. A strict box answers
/// it with its own worker, which waits for an opening. The step ends its
/// stdin, so the worker refuses the session, and `lusid` ends with that.
#[test]
fn a_plain_entry_whose_box_answers_its_first_step_with_the_box_s_own_worker_is_refused_and_lusid_ends_with_that_refusal()
 {
    let project = ScratchProject::new();
    project.behind_ssh(false);
    project.write_plan(&directory_plan(&project.target()));
    let strict_box = project.strict_box();

    for args in [&["apply", MACHINE, "--yes"][..], &["runs", MACHINE]] {
        let refused = project.lusid_in(&strict_box.env(), args);

        assert_eq!(refused.code, Some(1), "{refused}");
        assert!(refused.stderr.contains("it is a strict box"), "{refused}");
        assert!(
            refused
                .stderr
                .contains("Add `strict = true` to the entry's `remote`"),
            "{refused}"
        );
        // The box's own words: its worker found no opening.
        assert!(
            refused
                .stderr
                .contains("the session does not open with the sender's version"),
            "{refused}"
        );
    }

    // One step each, and nothing staged or changed.
    assert_eq!(strict_box.starts(), 2);
    assert_eq!(strict_box.sessions(), Vec::<std::path::PathBuf>::new());
    assert!(!project.target().exists());
    assert!(!project.has_records_dir());
}

#[test]
fn a_strict_entry_whose_box_has_no_worker_that_knows_session_is_refused_by_name_and_so_is_lusid_ssh_to_a_strict_entry()
 {
    let project = strict_project();
    // A box that is not strict hands the command to a shell, which finds
    // no worker on its path, or finds one that knows no such flag.
    let worker = built_worker();
    let boxes = [
        (
            "echo 'sh: 1: lusid-apply: not found' >&2\nexit 127".to_owned(),
            "exit Some(127)",
            "lusid-apply: not found",
        ),
        (
            format!(
                "exec {} --a-flag-this-worker-does-not-know",
                shell_words::quote(&worker.to_string_lossy())
            ),
            "exit Some(2)",
            "unexpected argument",
        ),
    ];
    for (script, exit, said) in boxes {
        let plain_box = project.box_that_runs(&script);

        let refused = project.lusid_in(&plain_box.env(), &["apply", MACHINE, "--yes"]);

        assert_eq!(refused.code, Some(1), "{refused}");
        assert!(
            refused.stderr.contains(&format!(
                "the entry of machine {MACHINE:?} says its box is strict"
            )),
            "{refused}"
        );
        assert!(refused.stderr.contains("and the box is not"), "{refused}");
        assert!(refused.stderr.contains(exit), "{refused}");
        assert!(refused.stderr.contains(said), "{refused}");
        assert!(!project.target().exists());
    }

    // A strict box opens no shell, and none is asked for: no door is
    // open here, so a connection would be to an address that is none.
    let ssh = project.lusid(&["ssh", MACHINE]);
    assert_eq!(ssh.code, Some(1), "{ssh}");
    assert!(
        ssh.stderr
            .contains(&format!("machine {MACHINE:?} is a strict box")),
        "{ssh}"
    );
    assert!(ssh.stderr.contains("opens no shell on it"), "{ssh}");
}
