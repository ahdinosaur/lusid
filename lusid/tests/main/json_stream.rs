//! Under `--json` the worker's event stream is `lusid`'s stdout, one JSON
//! object per line, and nothing else is written there. `lusid`'s own log
//! lines and the worker's are on stderr.

use std::{fs, path::Path};

use lusid_apply_stdio::{
    AppUpdate, AppView, LeafState, ResourcesNode, RunEnding, RunErrorKind, STREAM_VERSION,
    SourcePosition,
};
use lusid_resource::AtomKey;
use serde_json::Value;

use crate::harness::{
    FAILING_PROBE_PLAN, MACHINE, NO_SUCH_PROGRAM, PLAN_NAME, Run, ScratchProject, directory_plan,
    ending, events, lines, opening, version_opening,
};

/// A plan whose one command exits non-zero, and needs no root: the probe
/// says "not installed", so the apply runs `install`.
const FAILING_COMMAND_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "fails"
    params:
      status: "install"
      is_installed: "false"
      install: "exit 1"
"#;

/// A plan whose one command writes to both of its pipes at once, and needs
/// no root. The worker reads the two together, so their events are written
/// from two futures that run at once.
const NOISY_COMMAND_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "noisy"
    params:
      status: "install"
      is_installed: "false"
      install: "i=0; while [ $i -lt 40 ]; do echo out; echo err >&2; i=$((i+1)); done"
"#;

#[test]
fn json_stdout_is_one_json_object_per_line_and_the_log_lines_are_on_stderr() {
    for args in [
        &["--log", "debug", "apply", MACHINE, "-y", "--json"][..],
        &["--log", "debug", "preview", MACHINE, "--json"][..],
    ] {
        // A project of its own each, so that `lusid` extracts its worker
        // both times, and logs that it did.
        let project = ScratchProject::new();
        project.write_plan(&directory_plan(&project.target()));

        let run = project.lusid(args);

        assert_eq!(run.code, Some(0), "{args:?}: {run}");
        assert!(events(&run).len() > 1, "{args:?}: {run}");
        // A log line of `lusid`'s own, and two of the worker's.
        for logged in ["extracted embedded lusid-apply", "parsed cli", "starting"] {
            assert!(
                run.stderr.lines().any(|line| line.contains(logged)),
                "{args:?}: a log line with {logged:?} on stderr: {run}"
            );
        }
        // The digest is the plain renderer's, which the flag stands in for.
        assert!(
            !run.stderr.lines().any(|line| line.starts_with("run ")),
            "{args:?}: {run}"
        );
    }
}

#[test]
fn json_stream_opens_with_the_version_and_numbers_its_events_by_one_to_the_final_event() {
    // Each way a stream runs: an apply that changes something, one that
    // changes nothing, a preview, a command whose output is written from two
    // futures at once, a command that fails, a probe that fails beside one
    // whose answer is never sent, and a plan that does not load, whose stream
    // is the version and the final event alone.
    type Plan = fn(&ScratchProject) -> String;
    let directory: Plan = |project| directory_plan(&project.target());
    let mistake: Plan = |project| directory_plan(&project.target()).replace("present", "presnt");
    let noisy: Plan = |_| NOISY_COMMAND_PLAN.to_string();
    let failing: Plan = |_| FAILING_COMMAND_PLAN.to_string();
    let failing_probe: Plan = |_| FAILING_PROBE_PLAN.to_string();
    let apply = &["apply", MACHINE, "-y", "--json"][..];
    let preview = &["preview", MACHINE, "--json"][..];
    let cases: [(&str, Plan, &[&[&str]], usize); 6] = [
        ("a directory, applied twice", directory, &[apply, apply], 0),
        ("a directory, previewed", directory, &[preview], 0),
        ("a noisy command", noisy, &[apply], 80),
        ("a failing command", failing, &[apply], 0),
        ("a failing probe", failing_probe, &[apply], 0),
        ("a plan mistake", mistake, &[apply, preview], 0),
    ];
    for (name, plan, runs, output_events) in cases {
        let project = ScratchProject::new();
        project.write_plan(&plan(&project));
        for args in runs {
            let run = project.lusid(args);
            let lines = lines(&run);

            // The first line is the version, as the worker writes it.
            assert_eq!(
                opening(&run),
                version_opening(STREAM_VERSION),
                "{name}, {args:?}: {run}"
            );
            let versions = lines
                .iter()
                .filter(|line| matches!(line.event, AppUpdate::StreamVersion { .. }))
                .count();
            assert_eq!(versions, 1, "{name}, {args:?}: one version: {run}");

            // The numbers count the lines from 0, so none is missing, none
            // is written twice and none is out of order. The last line is
            // the final event, so it carries the highest.
            let numbers: Vec<u64> = lines.iter().map(|line| line.seq).collect();
            let counted: Vec<u64> = (0..lines.len() as u64).collect();
            assert_eq!(numbers, counted, "{name}, {args:?}: {run}");
            assert!(
                matches!(lines.last().unwrap().event, AppUpdate::RunEnded(_)),
                "{name}, {args:?}: {run}"
            );

            // The case ran what it is here for.
            let output = lines
                .iter()
                .filter(|line| {
                    matches!(
                        line.event,
                        AppUpdate::OperationApplyStdout { .. }
                            | AppUpdate::OperationApplyStderr { .. }
                    )
                })
                .count();
            assert_eq!(output, output_events, "{name}, {args:?}: {run}");
        }
    }
}

#[test]
fn json_stream_of_a_failed_command_reports_the_step_failed_and_ends_naming_the_atom() {
    let project = ScratchProject::new();
    project.write_plan(FAILING_COMMAND_PLAN);

    let run = project.lusid(&["apply", MACHINE, "-y", "--json"]);

    assert_eq!(run.code, Some(1), "{run}");
    let events = events(&run);
    // The step is reported failed: the operation, then its atom.
    let failed_operations = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                AppUpdate::OperationApplyComplete { error: Some(_), .. }
            )
        })
        .count();
    assert_eq!(failed_operations, 1, "{run}");
    let failed_atoms: Vec<AtomKey> = events
        .iter()
        .filter_map(|event| match event {
            AppUpdate::ResourceApplyFailed { atom, .. } => Some(atom.clone()),
            _ => None,
        })
        .collect();
    // The plan's one atom, by its key: a command's key is its path.
    assert_eq!(failed_atoms, [AtomKey::new("command", "fails")], "{run}");

    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run ended failed: {run}");
    };
    assert_eq!(
        error.kind,
        RunErrorKind::Operation {
            atoms: failed_atoms
        },
        "{run}"
    );
    assert!(
        error
            .message
            .contains("command failed: sh -c 'exit 1' (exit status: 1)"),
        "{run}"
    );
}

/// A failed command's error holds the command's text, so a command that
/// names a staged secret's plaintext puts it in the error. No run of
/// lusid's own makes a command it captures print a secret, and this is
/// the error a plan can put one in.
#[test]
fn an_error_s_message_holds_redacted_in_the_place_of_a_staged_secret_on_the_stream_and_in_the_worker_s_log_line_for_the_error()
 {
    const SECRET: &str = "Kp3mVx8-token-Tn6bQz4";
    let project = ScratchProject::new();
    let identity = project.seal_secrets(&[("token", SECRET)]);
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "fails"
    params:
      status: "install"
      is_installed: "false"
      install: "test {SECRET} = other"
"#
    ));

    let identity = identity.display().to_string();
    let run = project.lusid(&["--identity", &identity, "apply", MACHINE, "-y", "--json"]);

    assert_eq!(run.code, Some(1), "{run}");
    let message = "command failed: sh -c 'test <redacted> = other' (exit status: 1)";
    // The three events that hold an error's text: an operation's end, an
    // atom's failure and the final event.
    let said: Vec<String> = events(&run)
        .into_iter()
        .filter_map(|event| match event {
            AppUpdate::OperationApplyComplete { error, .. } => error,
            AppUpdate::ResourceApplyFailed { error, .. } => Some(error),
            AppUpdate::RunEnded(RunEnding::Failed { error }) => Some(error.message),
            _ => None,
        })
        .collect();
    assert_eq!(said.len(), 3, "{run}");
    for said in &said {
        assert!(said.contains(message), "{said:?}: {run}");
        assert!(!said.contains(SECRET), "{said:?}: {run}");
    }
    // The worker's own log line for the error. Its log holds the
    // command's text elsewhere, as the stream does.
    let logged = run
        .stderr
        .lines()
        .find(|line| line.contains("ERROR") && line.contains("command failed"))
        .unwrap_or_else(|| panic!("the worker's own log line for its error: {run}"));
    assert!(logged.contains(message), "{run}");
    assert!(!logged.contains(SECRET), "{run}");
}

/// Two commands in one epoch. The first's probe sleeps for a second and
/// then writes the file at `marker`. The second's names a program that
/// does not exist, so it fails at once, while the first is still out.
fn slow_probe_beside_a_failing_one_plan(marker: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "slow"
    params:
      status: "install"
      is_installed: "sh -c 'sleep 1; touch {}; true'"
      install: "true"
  - module: "@resource/command"
    id: "not-found"
    params:
      status: "install"
      is_installed: "{NO_SUCH_PROGRAM}"
      install: "true"
"#,
        marker.display()
    )
}

/// A probe's command does not outlive the run: where another probe of its
/// epoch failed, it has still ended by the time `lusid` exits. So its
/// marker is there at the exit, and nothing writes it after.
#[test]
fn failed_probe_leaves_no_other_probe_of_its_epoch_running_after_the_exit() {
    let project = ScratchProject::new();
    let marker = project.target();
    project.write_plan(&slow_probe_beside_a_failing_one_plan(&marker));

    let run = project.lusid(&["apply", MACHINE, "-y", "--json"]);
    let there_at_the_exit = marker.exists();

    assert_eq!(run.code, Some(1), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run ended failed: {run}");
    };
    let RunErrorKind::Probe { atom } = error.kind else {
        panic!("the run failed on a probe, not {:?}: {run}", error.kind);
    };
    assert_eq!(atom, AtomKey::new("command", "not-found"), "{run}");

    assert!(
        there_at_the_exit,
        "the slow probe's command had not ended when lusid exited: {run}"
    );
}

#[test]
fn json_stream_of_a_failed_probe_ends_naming_its_atom_and_folds_to_that_atom_failed() {
    let project = ScratchProject::new();
    project.write_plan(FAILING_PROBE_PLAN);

    let run = project.lusid(&["apply", MACHINE, "-y", "--json"]);

    assert_eq!(run.code, Some(1), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run ended failed: {run}");
    };
    let RunErrorKind::Probe { atom } = error.kind else {
        panic!("a probe's error, with its atom: {run}");
    };
    assert_eq!(atom, AtomKey::new("command", "not-found"), "{run}");
    assert!(error.message.contains(NO_SUCH_PROGRAM), "{run}");

    let events = events(&run);
    // The probe ended the run before any operation.
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AppUpdate::OperationsApplyEpochAdded { .. })),
        "{run}"
    );

    // The stream folds, as a renderer folds it, to the named atom failed
    // with the error. The other atom's probe was started and no answer
    // of it was sent: it is held as `ProbeCut`, neither failed nor still
    // probing.
    let view = events
        .into_iter()
        .try_fold(AppView::default(), AppView::update)
        .unwrap_or_else(|refusal| panic!("the stream folds ({refusal}): {run}"));
    let tree = view.resources.as_ref().expect("the atoms tree");
    let mut cut_short = 0;
    for node in &tree.nodes {
        let Some(ResourcesNode::Leaf { key, state, .. }) = node else {
            continue;
        };
        if *key == atom {
            let LeafState::ProbeFailed {
                resource,
                error: held,
            } = state
            else {
                panic!("atom {atom} is held failed, not {state:?}: {run}");
            };
            assert!(resource.to_string().contains(NO_SUCH_PROGRAM), "{run}");
            assert_eq!(held, &error.message, "{run}");
        } else {
            assert!(
                matches!(state, LeafState::ProbeCut { .. }),
                "atom {key} is {state:?}: {run}"
            );
            cut_short += 1;
        }
    }
    assert_eq!(cut_short, 1, "the plan's other atom: {run}");
}

#[test]
fn json_stream_of_a_plan_mistake_ends_with_the_error_and_its_place() {
    let project = ScratchProject::new();
    // The mistake: no directory has the state "presnt".
    project.write_plan(&directory_plan(&project.target()).replace("present", "presnt"));

    for args in [
        &["apply", MACHINE, "-y", "--json"][..],
        &["preview", MACHINE, "--json"][..],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        let RunEnding::Failed { error } = ending(&run) else {
            panic!("{args:?}: the run ended failed: {run}");
        };
        let RunErrorKind::Plan {
            file,
            span: Some(span),
        } = error.kind
        else {
            panic!("{args:?}: a plan error with its place: {run}");
        };
        assert_eq!(file, PLAN_NAME, "{args:?}: {run}");
        // The mistake is on line 8 of `directory_plan`, and its value
        // starts at column 14.
        assert_eq!(
            span.start,
            SourcePosition {
                line: 8,
                column: 14
            },
            "{args:?}: {run}"
        );
        assert!(error.message.contains("presnt"), "{args:?}: {run}");
    }
}

/// A plan whose one item declares no `id`. The item is the object from
/// line 5, column 5.
const ITEM_WITH_NO_ID_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    params:
      status: "install"
      is_installed: "true"
      install: "true"
"#;

/// A plan whose one item calls the nested plan `nested.lusid` and declares
/// no `id`. The item is the object from line 5, column 5.
const CALL_WITH_NO_ID_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "nested.lusid"
"#;

/// A nested plan with nothing wrong in it, for [`CALL_WITH_NO_ID_PLAN`] to
/// call.
const NESTED_PLAN: &str = r#"name: "nested"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "nothing"
    params:
      status: "install"
      is_installed: "true"
      install: "true"
"#;

/// Run `lusid` over `project` to apply, and to preview, and hold that each run
/// exits non-zero with a final event that is a plan error naming an item
/// with no `id` at line 5, column 5 of the project's plan file.
fn assert_item_with_no_id_is_placed(project: &ScratchProject) {
    for args in [
        &["apply", MACHINE, "-y", "--json"][..],
        &["preview", MACHINE, "--json"][..],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        let RunEnding::Failed { error } = ending(&run) else {
            panic!("{args:?}: the run ended failed: {run}");
        };
        assert!(error.message.contains("\"id\""), "{args:?}: {run}");
        let RunErrorKind::Plan {
            file,
            span: Some(span),
        } = error.kind
        else {
            panic!("{args:?}: a plan error with its place: {run}");
        };
        assert_eq!(file, PLAN_NAME, "{args:?}: {run}");
        assert_eq!(
            span.start,
            SourcePosition { line: 5, column: 5 },
            "{args:?}: {run}"
        );
    }
}

#[test]
fn json_stream_of_a_plan_item_with_no_id_ends_with_a_plan_error_at_the_item() {
    let project = ScratchProject::new();
    project.write_plan(ITEM_WITH_NO_ID_PLAN);

    assert_item_with_no_id_is_placed(&project);
}

#[test]
fn json_stream_of_a_nested_plan_call_with_no_id_ends_with_a_plan_error_at_the_call() {
    let project = ScratchProject::new();
    project.write_plan(CALL_WITH_NO_ID_PLAN);
    project.write_nested_plan("nested.lusid", NESTED_PLAN);

    assert_item_with_no_id_is_placed(&project);
}

/// A plan with a file item that sets a mode, so the item makes two atoms
/// with an id of the resource's own between them, and a call of the nested
/// plan `nested.lusid`. The file is at `path`.
fn file_with_a_mode_and_a_nested_call_plan(path: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "conf"
    params:
      state: "present"
      path: "{}"
      mode: 0o644
  - module: "nested.lusid"
    id: "nested"
"#,
        path.display()
    )
}

#[test]
fn json_stream_of_two_previews_of_one_plan_sends_equal_resources_node_events() {
    let project = ScratchProject::new();
    project.write_plan(&file_with_a_mode_and_a_nested_call_plan(&project.target()));
    project.write_nested_plan("nested.lusid", NESTED_PLAN);

    // The events as the bytes on the wire say them, so nothing a reader
    // skips is left out of the comparison.
    let resources_nodes = |run: &Run| -> Vec<Value> {
        run.stdout
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("a line is JSON"))
            .filter_map(|line| line["event"].get("ResourcesNode").cloned())
            .collect()
    };
    let first = project.lusid(&["preview", MACHINE, "--json"]);
    let second = project.lusid(&["preview", MACHINE, "--json"]);

    assert_eq!(first.code, Some(0), "{first}");
    assert_eq!(second.code, Some(0), "{second}");
    let nodes = resources_nodes(&first);
    assert_eq!(nodes.len(), 1, "one tree of atoms: {first}");
    assert_eq!(nodes, resources_nodes(&second), "{first}\n{second}");

    // The tree holds what a random scope would change: the file's own id,
    // which its mode waits on, under a scope built from the item's path.
    let tree = nodes[0].to_string();
    let scoped = r#"{"SubItem":{"item_id":"file","scope":{"Atoms":"conf"}}}"#;
    assert_eq!(tree.matches(scoped).count(), 2, "{first}");
    assert!(tree.contains(r#""path":"nested/nothing""#), "{first}");
}

#[test]
fn json_stream_of_a_clean_apply_ends_succeeded_and_a_second_says_nothing_changed() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let first = project.lusid(&["apply", MACHINE, "-y", "--json"]);
    assert_eq!(first.code, Some(0), "{first}");
    assert!(project.target().is_dir(), "{first}");
    assert_eq!(
        ending(&first),
        RunEnding::Succeeded { had_changes: true },
        "{first}"
    );

    let second = project.lusid(&["apply", MACHINE, "-y", "--json"]);
    assert_eq!(second.code, Some(0), "{second}");
    assert_eq!(
        ending(&second),
        RunEnding::Succeeded { had_changes: false },
        "{second}"
    );
}

#[test]
fn unreadable_config_exits_non_zero_with_the_error_on_stderr_and_nothing_on_stdout() {
    // Each way a `lusid.toml` cannot be read, with what the error says:
    // one that is not there, and one that is not TOML.
    let cases = [
        (None, "failed to read machines file "),
        (Some("machines = ["), "failed to parse machines file "),
    ];
    for (config, message) in cases {
        for args in [
            &["apply", MACHINE, "-y", "--json"][..],
            &["--no-tui", "apply", MACHINE, "-y"][..],
            &["machines", "list"][..],
            &["machines", "list", "--json"][..],
        ] {
            let project = ScratchProject::new();
            project.write_plan(&directory_plan(&project.target()));
            match config {
                None => fs::remove_file(project.config_file()).expect("remove lusid.toml"),
                Some(config) => fs::write(project.config_file(), config).expect("write lusid.toml"),
            }

            let run = project.lusid(args);

            assert_eq!(run.code, Some(1), "{args:?}: {run}");
            assert_eq!(run.stdout, "", "{args:?}: {run}");
            let config_file = project.config_file().display().to_string();
            assert!(
                run.stderr
                    .lines()
                    .any(|line| line.contains(message) && line.contains(&config_file)),
                "{args:?}: the error on stderr: {run}"
            );
        }
    }
}

#[test]
fn json_run_that_fails_before_its_worker_starts_writes_nothing_on_stdout() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    project.add_machine("elsewhere", "lusid-test-another-machine", "");

    // Each fails in `lusid` itself: an apply that could not show its
    // confirm, a machine with no `remote` that is not this one, and a
    // machine `lusid.toml` does not hold.
    let cases = [
        (
            &["apply", MACHINE, "--json"][..],
            "interactive confirmation requires a TTY",
        ),
        (
            &["apply", "elsewhere", "-y", "--json"][..],
            "machine \"elsewhere\" is not this machine",
        ),
        (
            &["preview", "nowhere", "--dev", "--json"][..],
            "machine id not found: nowhere",
        ),
    ];
    for (args, message) in cases {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        assert_eq!(run.stdout, "", "{args:?}: {run}");
        assert!(run.stderr.contains(message), "{args:?}: {run}");
        assert!(!project.target().exists(), "{args:?} made the target");
    }
}
