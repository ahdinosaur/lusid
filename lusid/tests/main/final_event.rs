//! The plain renderer prints one line of its own for the run's final
//! event, which says how the run ended.
//!
//! The worker logs a failed run's error on its stderr too, and the renderer
//! passes that line through. The two are told apart by how they start: the
//! renderer's line starts with `run `, the worker's with its timestamp.

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::path::Path;

use crate::harness::{
    MACHINE, PLAN_NAME, ProbeFails, Run, ScratchProject, a_file_s_probe_fails, directory_plan,
    failing_probe_plan_beside_directory, final_line,
};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::harness::{a_command_s_probe_fails, in_a_plan};

/// A plan whose one command exits non-zero, and needs no root: the probe
/// says "not installed", so the apply runs `install`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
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

/// The worker's own log line for a failed run's error, which carries
/// `message` too. Panics unless `run` passed one through.
fn worker_error_line<'a>(run: &'a Run, message: &str) -> &'a str {
    run.stderr
        .lines()
        .find(|line| line.contains("ERROR") && line.contains(message))
        .unwrap_or_else(|| panic!("the worker's own log line for its error: {run}"))
}

// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn failed_command_fails_the_run_and_the_final_line_names_the_atom() {
    let project = ScratchProject::new();
    project.write_plan(FAILING_COMMAND_PLAN);

    let run = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);

    assert_eq!(run.code, Some(1), "{run}");
    // The step is reported failed: the operation, then its atom.
    assert!(run.stderr.contains("[err] op 0.0: "), "{run}");
    assert!(run.stderr.contains("[failed] command:fails "), "{run}");

    let message = "command failed: sh -c 'exit 1' (exit status: 1)";
    let line = final_line(&run);
    assert!(line.starts_with("run failed (operation): "), "{run}");
    assert!(line.contains(message), "{run}");
    // The atom is named as the `[failed]` line names it: its key, then
    // its label.
    let failed = run
        .stderr
        .lines()
        .find_map(|line| line.strip_prefix("[failed] "))
        .expect("checked above");
    let atom = failed
        .split_once(": ")
        .map(|(atom, _)| atom)
        .expect("a `[failed]` line holds its atom, then the error");
    assert!(atom.starts_with("command:fails "), "the atom's key: {run}");
    assert!(atom.contains("exit 1"), "the atom's label: {run}");
    // No line names an atom by its place in the tree, as `#1`. The one
    // number after a `#` is an epoch's, on its `[epoch]` line.
    for tag in ["[probe] ", "[probed] ", "[change] ", "[ops] ", "[failed] "] {
        let named: Vec<&str> = run
            .stderr
            .lines()
            .filter_map(|line| line.strip_prefix(tag))
            .collect();
        assert!(!named.is_empty(), "a {tag:?} line: {run}");
        for atom in named {
            assert!(atom.starts_with("command:fails"), "{tag:?}: {run}");
        }
    }
    assert!(line.contains(atom), "the final line names {atom:?}: {run}");

    assert!(
        !worker_error_line(&run, message).starts_with("run "),
        "{run}"
    );
}

/// [`FAILING_COMMAND_PLAN`]'s command, then the directory at `target`,
/// which requires it. The directory is in the epoch after the command's.
/// The item is appended to the constant's list, so it is indented as that
/// list's items are.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn failing_command_then_directory_plan(target: &Path) -> String {
    format!(
        r#"{FAILING_COMMAND_PLAN}  - module: "@resource/directory"
    id: "after"
    params:
      state: "present"
      path: {}
    requires: ["fails"]
"#,
        in_a_plan(target)
    )
}

// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn failed_command_fails_the_run_and_the_item_that_requires_it_is_not_applied() {
    let project = ScratchProject::new();
    project.write_plan(&failing_command_then_directory_plan(&project.target()));

    let run = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);

    assert_eq!(run.code, Some(1), "{run}");
    // The command's operation failed, then its atom.
    assert!(run.stderr.contains("[err] op 0.0: "), "{run}");
    assert!(run.stderr.contains("[failed] command:fails "), "{run}");
    assert!(
        final_line(&run).starts_with("run failed (operation): command:fails "),
        "{run}"
    );
    // The directory's operation never started, so it is not on disk.
    assert!(!run.stderr.contains("[op] 1.0 "), "{run}");
    assert!(!project.target().exists(), "{run}");
}

/// An apply of the item of `fails`, beside a directory whose probe
/// succeeds, ends the run at the item's atom.
fn a_failed_probe_fails_the_run(project: &ScratchProject, fails: &ProbeFails) {
    let ProbeFails {
        key, names, says, ..
    } = fails;
    project.write_plan(&failing_probe_plan_beside_directory(project, fails));

    let run = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);

    assert_eq!(run.code, Some(1), "{run}");
    // The atom is reported failed, as one whose operation failed is: one
    // `[failed]` line, which holds its key, its label and the error.
    let failed: Vec<&str> = run
        .stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[failed] "))
        .collect();
    assert_eq!(failed.len(), 1, "one atom failed: {run}");
    let failed = failed[0];
    // It is the atom whose label names the program or the path: the
    // `[probe]` line of that atom holds its key and its label, and no
    // error.
    let probed = run
        .stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[probe] "))
        .find(|atom| atom.starts_with(&format!("{key} ")))
        .unwrap_or_else(|| panic!("a `[probe]` line for the atom: {run}"));
    let label = &probed[key.len()..];
    assert!(label.contains(names), "{run}");
    let error = failed.strip_prefix(&format!("{probed}: "));
    assert!(error.is_some_and(|error| error.contains(says)), "{run}");

    // The final line names the atom as the `[failed]` line does, with the
    // same error after it.
    assert_eq!(
        final_line(&run),
        format!("run failed (probe): {failed}"),
        "{run}"
    );

    // The probe ended the run before any operation.
    assert!(!run.stderr.contains("[op] "), "{run}");
    assert!(!worker_error_line(&run, says).starts_with("run "), "{run}");
}

#[test]
fn failed_probe_fails_the_run_reports_its_atom_failed_and_the_final_line_names_it() {
    let project = ScratchProject::new();
    a_failed_probe_fails_the_run(&project, &a_file_s_probe_fails(&project));
}

/// An apply probes an atom once what it requires is applied, so a program
/// that is not there has failed the atom, and is not still to come as it
/// may be for a preview.
// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn failed_probe_of_a_program_on_no_machine_fails_the_run_and_the_final_line_names_its_atom() {
    a_failed_probe_fails_the_run(&ScratchProject::new(), &a_command_s_probe_fails());
}

#[test]
fn plan_mistake_prints_a_final_line_with_the_file_and_the_place() {
    let project = ScratchProject::new();
    // The mistake: no directory has the state "presnt".
    project.write_plan(&directory_plan(&project.target()).replace("present", "presnt"));

    for args in [
        &["--no-tui", "apply", MACHINE, "-y"][..],
        &["--no-tui", "preview", MACHINE][..],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        let line = final_line(&run);
        // The mistake is on line 8 of `directory_plan`, and its value
        // starts at column 14.
        let place = format!("{PLAN_NAME}:8:14: ");
        assert!(
            line.starts_with(&format!("run failed (plan): {place}")),
            "{args:?}: {run}"
        );
        assert!(line.contains("presnt"), "{args:?}: {run}");

        assert!(
            !worker_error_line(&run, "presnt").starts_with("run "),
            "{args:?}: {run}"
        );
    }
}
