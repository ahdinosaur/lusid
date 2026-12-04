//! Under `--json` the worker's event stream is `lusid`'s stdout, one JSON
//! object per line, and nothing else is written there. `lusid`'s own log
//! lines and the worker's are on stderr.

use std::fs;

use lusid_apply_stdio::{AppUpdate, RunEnding, RunErrorKind, SourcePosition};
use serde_json::Value;

use crate::harness::{Run, ScratchProject, directory_plan};

/// A plan whose one command exits non-zero, and needs no root: the probe
/// says "not installed", so the apply runs `install`.
const FAILING_COMMAND_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    params:
      status: "install"
      is_installed: "false"
      install: "exit 1"
"#;

/// The events `run` wrote on stdout, in order. Panics unless stdout is
/// whole lines, each one JSON object that reads as an event.
fn events(run: &Run) -> Vec<AppUpdate> {
    assert!(
        run.stdout.is_empty() || run.stdout.ends_with('\n'),
        "stdout ends with a whole line: {run}"
    );
    run.stdout
        .lines()
        .map(|line| {
            let value: Value = serde_json::from_str(line)
                .unwrap_or_else(|error| panic!("{line:?} is not JSON ({error}): {run}"));
            assert!(value.is_object(), "{line:?} is not a JSON object: {run}");
            serde_json::from_value(value)
                .unwrap_or_else(|error| panic!("{line:?} is not an event ({error}): {run}"))
        })
        .collect()
}

/// How the stream of `run` says the run ended: its last event, which is the
/// only final event in it.
fn ending(run: &Run) -> RunEnding {
    let mut events = events(run);
    let Some(AppUpdate::RunEnded(ending)) = events.pop() else {
        panic!("the final event is the last line: {run}");
    };
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AppUpdate::RunEnded(_))),
        "one final event: {run}"
    );
    ending
}

#[test]
fn json_stdout_is_one_json_object_per_line_and_the_log_lines_are_on_stderr() {
    for args in [
        &["--log", "debug", "local", "apply", "-y", "--json"][..],
        &["--log", "debug", "local", "parse", "--json"][..],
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
fn json_stream_of_a_failed_command_reports_the_step_failed_and_ends_naming_the_atom() {
    let project = ScratchProject::new();
    project.write_plan(FAILING_COMMAND_PLAN);

    let run = project.lusid(&["local", "apply", "-y", "--json"]);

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
    let failed_atoms: Vec<usize> = events
        .iter()
        .filter_map(|event| match event {
            AppUpdate::ResourceApplyFailed { index, .. } => Some(*index),
            _ => None,
        })
        .collect();
    assert_eq!(failed_atoms.len(), 1, "{run}");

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

#[test]
fn json_stream_of_a_plan_mistake_ends_with_the_error_and_its_place() {
    let project = ScratchProject::new();
    // The mistake: no directory has the state "presnt".
    project.write_plan(&directory_plan(&project.target()).replace("present", "presnt"));

    for args in [
        &["local", "apply", "-y", "--json"][..],
        &["local", "parse", "--json"][..],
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
        assert_eq!(
            file,
            project.plan_file().display().to_string(),
            "{args:?}: {run}"
        );
        // The mistake is on line 7 of `directory_plan`, and its value
        // starts at column 14.
        assert_eq!(
            span.start,
            SourcePosition {
                line: 7,
                column: 14
            },
            "{args:?}: {run}"
        );
        assert!(error.message.contains("presnt"), "{args:?}: {run}");
    }
}

#[test]
fn json_stream_of_a_clean_apply_ends_succeeded_and_a_second_says_nothing_changed() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let first = project.lusid(&["local", "apply", "-y", "--json"]);
    assert_eq!(first.code, Some(0), "{first}");
    assert!(project.target().is_dir(), "{first}");
    assert_eq!(
        ending(&first),
        RunEnding::Succeeded { had_changes: true },
        "{first}"
    );

    let second = project.lusid(&["local", "apply", "-y", "--json"]);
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
            &["local", "apply", "-y", "--json"][..],
            &["--no-tui", "local", "apply", "-y"][..],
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

    // Each fails in `lusid` itself: an apply that could not show its
    // confirm, a machine with no `remote` block to connect to, and a
    // machine `lusid.toml` does not hold.
    let cases = [
        (
            &["local", "apply", "--json"][..],
            "interactive confirmation requires a TTY",
        ),
        (
            &["remote", "apply", "--machine", "scratch", "-y", "--json"][..],
            "is not configured for remote management",
        ),
        (
            &["dev", "parse", "--machine", "nowhere", "--json"][..],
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
