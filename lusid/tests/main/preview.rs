//! `lusid preview <machine>`, of a machine that is this one, shows what a
//! whole plan would change on it and changes nothing a plan manages. A
//! person reads the changes in the plain log, on stderr, and under
//! `--json` a program reads the change set in the worker's stream.
//!
//! Every system builds the tests of a plan of a file and a directory, at
//! scratch paths written into the plan as the machine spells them
//! ([`in_a_plan`]). A test of an atom that cannot be probed yet has a
//! `command` for it, which no plan for Windows holds, and is marked.

use std::path::Path;

use lusid_apply_stdio::{
    Answer, AppUpdate, AtomAnswer, ChangeKind, ChangeSet, RunEnding, RunErrorKind,
};

use crate::harness::{
    MACHINE, Run, ScratchProject, directory_plan, ending, events, final_line, in_a_plan, key_of,
};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::harness::{TOOL, program_then_command_plan};

/// A plan of two epochs: the directory at `target`, and the file `file`
/// in it, which requires the directory.
fn two_epoch_plan(target: &Path) -> String {
    let (file, dir) = (in_a_plan(&target.join("file")), in_a_plan(target));
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "file"
    params:
      state: "present"
      path: {file}
    requires: ["dir"]
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: {dir}
"#
    )
}

/// The plain log's line for each atom that would change, without its tag,
/// in the log's order.
pub(crate) fn would_change(run: &Run) -> Vec<&str> {
    run.stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[would change] "))
        .collect()
}

/// The plain log's line for the change set, without its tag: the digest,
/// then the counts.
fn change_set_line(run: &Run) -> &str {
    let lines: Vec<&str> = run
        .stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[change set] "))
        .collect();
    assert_eq!(lines.len(), 1, "one line for the change set: {run}");
    lines[0]
}

/// Whether `digest` is written as a change set's digest is: `sha256:` and
/// 64 hex digits.
pub(crate) fn is_a_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    })
}

/// The change set in the stream `run` wrote on stdout: its one `ChangeSet`
/// event, which stands just before the final event.
pub(crate) fn change_set(run: &Run) -> ChangeSet {
    let mut events = events(run);
    events.pop();
    let Some(AppUpdate::ChangeSet(change_set)) = events.pop() else {
        panic!("the change set is the line before the final event: {run}");
    };
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AppUpdate::ChangeSet(_))),
        "one change set: {run}"
    );
    change_set
}

#[test]
fn a_preview_of_two_epochs_prints_the_dependent_atom_s_change_among_the_changes_exits_0_and_leaves_the_target_as_it_was()
 {
    let project = ScratchProject::new();
    let target = project.target();
    project.write_plan(&two_epoch_plan(&target));

    // No `--yes`, and the harness closes stdin: a preview asks nothing.
    let run = project.lusid(&["preview", MACHINE]);

    // 0 is the code `docs/reference/cli.md` gives a preview that
    // succeeded, whether or not it found a change.
    assert_eq!(run.code, Some(0), "{run}");
    let directory = key_of("directory", &target);
    let file = key_of("file", &target.join("file"));
    let changes = would_change(&run);
    assert_eq!(changes.len(), 2, "{run}");
    // Each change is named by its atom's key, then gives its kind and the
    // change itself. The changes stand in the order of the keys.
    assert!(changes[0].starts_with(&format!("{directory} ")), "{run}");
    assert!(changes[0].contains(": added: "), "{run}");
    // The file requires the directory, and was probed with no directory
    // there. Its change is predicted all the same, and marked.
    assert!(changes[1].starts_with(&format!("{file} ")), "{run}");
    assert!(changes[1].contains(": added, follows a change: "), "{run}");

    let (digest, counts) = change_set_line(&run)
        .split_once(": ")
        .unwrap_or_else(|| panic!("the digest, then the counts: {run}"));
    assert!(is_a_digest(digest), "{run}");
    assert_eq!(
        counts, "2 of 2 atom(s) would change, 0 handler(s) would fire",
        "{run}"
    );
    assert_eq!(
        final_line(&run),
        "run succeeded: 2 atom(s) would change",
        "{run}"
    );

    assert_eq!(run.stdout, "", "{run}");
    assert!(!target.exists(), "a preview made the target: {run}");
}

#[test]
fn under_json_every_line_of_a_preview_s_stdout_is_an_event_and_its_change_set_holds_each_change_and_the_digest()
 {
    let project = ScratchProject::new();
    let target = project.target();
    project.write_plan(&two_epoch_plan(&target));

    let run = project.lusid(&["preview", MACHINE, "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    // `events`, under `change_set` and `ending`, panics over a line of
    // stdout that is no event.
    let change_set = change_set(&run);
    assert_eq!(
        ending(&run),
        RunEnding::Succeeded { had_changes: false },
        "{run}"
    );

    assert!(is_a_digest(change_set.digest()), "{run}");
    // Each change with its key, its path, its resource type and its kind.
    let changes: Vec<(String, Vec<String>, &str, ChangeKind)> = change_set
        .answers()
        .iter()
        .map(|answer| {
            let Answer::Change { kind, .. } = &answer.answer else {
                panic!("{} would change: {run}", answer.atom);
            };
            (
                answer.atom.to_string(),
                answer.paths.iter().map(ToString::to_string).collect(),
                answer.resource_type.as_str(),
                *kind,
            )
        })
        .collect();
    assert_eq!(
        changes,
        [
            (
                key_of("directory", &target),
                vec!["dir".to_owned()],
                "directory",
                ChangeKind::Added,
            ),
            (
                key_of("file", &target.join("file")),
                vec!["file".to_owned()],
                "file",
                ChangeKind::Added,
            ),
        ],
        "{run}"
    );

    // The plain log is the other renderer's: no line of it is printed.
    for tag in ["[change set] ", "[would change] ", "run "] {
        assert!(
            !run.stderr.lines().any(|line| line.starts_with(tag)),
            "{tag:?}: {run}"
        );
    }
    assert!(!target.exists(), "a preview made the target: {run}");
}

#[test]
fn a_preview_of_a_plan_already_applied_says_nothing_would_change_and_exits_0() {
    let project = ScratchProject::new();
    project.write_plan(&two_epoch_plan(&project.target()));
    let apply = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);
    assert_eq!(apply.code, Some(0), "{apply}");

    let run = project.lusid(&["preview", MACHINE]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        final_line(&run),
        "run succeeded: nothing would change",
        "{run}"
    );
    assert!(
        change_set_line(&run).ends_with(": 0 of 2 atom(s) would change, 0 handler(s) would fire"),
        "{run}"
    );
    assert_eq!(would_change(&run), [] as [&str; 0], "{run}");
}

#[test]
fn a_preview_of_a_plan_with_a_mistake_exits_non_zero_as_an_apply_of_it_does() {
    let project = ScratchProject::new();
    // The mistake: no directory has the state "presnt".
    project.write_plan(&directory_plan(&project.target()).replace("present", "presnt"));

    let apply = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);
    let preview = project.lusid(&["preview", MACHINE]);

    // 1 is the worker's code for a plan that is wrong.
    assert_eq!(apply.code, Some(1), "{apply}");
    assert_eq!(preview.code, apply.code, "{preview}");
    // The failure is the plan's and no other, and no change set is shown.
    assert_eq!(final_line(&preview), final_line(&apply), "{preview}");
    assert!(final_line(&preview).contains("presnt"), "{preview}");
    assert!(!preview.stderr.contains("[change set] "), "{preview}");
    assert!(!project.target().exists(), "a preview made the target");
}

#[test]
fn a_preview_takes_no_yes() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let run = project.lusid(&["preview", MACHINE, "--yes"]);

    // 2 is the code of a command line lusid cannot read.
    assert_eq!(run.code, Some(2), "{run}");
    assert!(run.stderr.contains("--yes"), "{run}");
    assert!(!project.target().exists(), "{run}");
}

/// A project that holds [`program_then_command_plan`], whose `check` item
/// has `is_installed` as its probe. `{tool}` in it stands for the program
/// the plan writes.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn program_then_command(is_installed: &str) -> ScratchProject {
    let project = ScratchProject::where_a_program_runs();
    project.write_source("tool", TOOL);
    let tool = project.target().join("tool");
    let is_installed = is_installed.replace("{tool}", &tool.display().to_string());
    project.write_plan(&program_then_command_plan(&project.target(), &is_installed));
    project
}

/// The answer of `change_set` for the atom of `key`.
pub(crate) fn answer_for<'set>(change_set: &'set ChangeSet, key: &str) -> &'set AtomAnswer {
    let mut answers = change_set.answers().iter();
    answers
        .find(|answer| answer.atom.to_string() == key)
        .unwrap_or_else(|| panic!("no answer for {key}"))
}

/// The plan writes a program and then probes a command through it. A
/// preview applies nothing, so the program is not there when the command
/// is probed: the probe cannot be started, and what the command requires
/// is still to be applied.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn a_preview_marks_a_command_unknown_whose_probe_runs_a_program_the_plan_is_still_to_write_and_leaves_the_target_as_it_was()
 {
    let project = program_then_command("{tool}");

    let run = project.lusid(&["preview", MACHINE, "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let change_set = change_set(&run);
    // The third answer holds the atom's key, its paths and its resource
    // type, and no kind.
    let check = answer_for(&change_set, "command:check");
    assert!(matches!(check.answer, Answer::Unknown { .. }), "{run}");
    assert_eq!(check.paths.len(), 1, "{run}");
    assert_eq!(check.paths[0].to_string(), "check", "{run}");
    assert_eq!(check.resource_type, "command", "{run}");
    assert!(check.follows_a_change, "{run}");
    // Every other atom was probed, and its change is predicted.
    let others: Vec<&AtomAnswer> = change_set
        .answers()
        .iter()
        .filter(|answer| answer.atom != check.atom)
        .collect();
    assert_eq!(others.len(), 3, "{run}");
    for answer in others {
        assert!(answer.is_change(), "{}: {run}", answer.atom);
    }
    assert!(
        !project.target().exists(),
        "a preview made the target: {run}"
    );

    // A person reads the same in the plain log.
    let run = project.lusid(&["preview", MACHINE]);
    assert_eq!(run.code, Some(0), "{run}");
    let unknown: Vec<&str> = run
        .stderr
        .lines()
        .filter(|line| line.starts_with("[unknown] "))
        .collect();
    assert_eq!(unknown.len(), 1, "{run}");
    assert!(unknown[0].starts_with("[unknown] command:check "), "{run}");
    assert!(
        change_set_line(&run)
            .ends_with(": 3 of 4 atom(s) would change, 1 unknown, 0 handler(s) would fire"),
        "{run}"
    );
    assert_eq!(
        final_line(&run),
        "run succeeded: 3 atom(s) would change, 1 unknown",
        "{run}"
    );
    assert!(
        !project.target().exists(),
        "a preview made the target: {run}"
    );
}

/// An unknown atom does not end the probes of its epoch: another atom
/// that requires the program too is probed with it, and is answered.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn a_preview_answers_for_an_atom_probed_in_one_epoch_with_an_atom_that_is_unknown() {
    let project = program_then_command("{tool}");
    let target = project.target();
    let mut plan = program_then_command_plan(&target, &target.join("tool").display().to_string());
    plan.push_str(&format!(
        r#"  - module: "@resource/file"
    id: "beside"
    params:
      state: "present"
      path: "{}/beside"
    requires: ["tool"]
"#,
        target.display()
    ));
    project.write_plan(&plan);

    let run = project.lusid(&["preview", MACHINE, "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let change_set = change_set(&run);
    let check = answer_for(&change_set, "command:check");
    assert!(check.is_unknown(), "{run}");
    let beside = answer_for(&change_set, &format!("file:{}/beside", target.display()));
    let Answer::Change { kind, .. } = &beside.answer else {
        panic!("the file beside the command would change: {run}");
    };
    assert_eq!(*kind, ChangeKind::Added, "{run}");
    assert!(beside.follows_a_change, "{run}");
    // The two were probed together: one epoch holds both.
    let events = events(&run);
    let atom_epoch = events
        .iter()
        .find_map(|event| match event {
            AppUpdate::PipelineInfo { atom_epoch, .. } => Some(atom_epoch),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the stream holds each atom's epoch: {run}"));
    assert_eq!(atom_epoch[&check.atom], atom_epoch[&beside.atom], "{run}");
    assert!(!target.exists(), "a preview made the target: {run}");
}

/// The same plan, but for the probe: `sh` is on the machine, so the probe
/// starts, and finds no program to run. That is an answer, not installed,
/// and the change it leads to is predicted though it rests on the write of
/// the program.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn a_preview_predicts_the_change_of_an_atom_that_rests_on_an_earlier_change_and_can_be_probed() {
    let project = program_then_command("sh {tool}");

    let run = project.lusid(&["preview", MACHINE, "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let change_set = change_set(&run);
    let check = answer_for(&change_set, "command:check");
    let Answer::Change { kind, .. } = &check.answer else {
        panic!("the command would change: {run}");
    };
    assert_eq!(*kind, ChangeKind::Added, "{run}");
    assert!(check.follows_a_change, "{run}");
    assert!(
        !change_set.answers().iter().any(AtomAnswer::is_unknown),
        "{run}"
    );
    assert!(
        !project.target().exists(),
        "a preview made the target: {run}"
    );
}

/// A probe that cannot be started is unknown only where something its
/// atom requires is still to be applied. Here `check` requires the
/// directory alone, which is there already. Another item would change in
/// the epoch before it, and `check` does not require that one.
// Rests on `command`, a resource type for Linux and macOS alone, whose
// probe names a program that is on no machine.
#[cfg(unix)]
#[test]
fn a_preview_marks_as_failed_an_atom_whose_probe_cannot_run_with_nothing_it_requires_still_to_be_applied_and_names_it()
 {
    let project = ScratchProject::new();
    let target = project.target();
    std::fs::create_dir(&target).expect("make the directory the plan holds present");
    let target = target.display();
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: "{target}"
  - module: "@resource/file"
    id: "other"
    params:
      state: "present"
      path: "{target}/other"
  - module: "@resource/command"
    id: "check"
    params:
      status: "install"
      is_installed: "{target}/tool"
      install: "touch {target}/installed"
    requires: ["dir"]
"#
    ));

    let run = project.lusid(&["preview", MACHINE, "--json"]);

    // 1 is the worker's code for a run that failed.
    assert_eq!(run.code, Some(1), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the preview failed: {run}");
    };
    let RunErrorKind::Probes { atoms } = &error.kind else {
        panic!("the preview went on past a failed probe: {run}");
    };
    assert_eq!(atoms.len(), 1, "{run}");
    assert_eq!(atoms[0].to_string(), "command:check", "{run}");
    // The preview went on, and answers for every other atom.
    let change_set = change_set(&run);
    assert!(
        answer_for(&change_set, "command:check").is_failed(),
        "{run}"
    );
    assert_eq!(
        (change_set.count_changes(), change_set.count_unknown()),
        (1, 0),
        "{run}"
    );
    let holds = std::fs::read_dir(project.target()).expect("read the target");
    assert_eq!(holds.count(), 0, "a preview wrote into the target: {run}");
}

/// An apply is as it was: it probes the command in its epoch, after the
/// program is written, so the probe starts. Then a preview's probe starts
/// too, and its answer is what the program says.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn once_the_program_is_written_the_command_s_probe_answers_and_a_program_that_exits_non_zero_is_a_change()
 {
    let project = program_then_command("{tool}");
    let installed = project.target().join("installed");

    let apply = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    // The probe ran the program, which found nothing installed, and the
    // command was run.
    assert!(installed.exists(), "{apply}");

    let run = project.lusid(&["preview", MACHINE]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        final_line(&run),
        "run succeeded: nothing would change",
        "{run}"
    );

    // With the file gone the program exits non-zero again. Nothing the
    // command requires would change, and its probe says what it found.
    std::fs::remove_file(&installed).expect("remove what the command installed");
    let run = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(0), "{run}");
    let change_set = change_set(&run);
    let check = answer_for(&change_set, "command:check");
    let Answer::Change { kind, .. } = &check.answer else {
        panic!("the command would change: {run}");
    };
    assert_eq!(*kind, ChangeKind::Added, "{run}");
    assert!(!check.follows_a_change, "{run}");
    assert_eq!(
        change_set
            .answers()
            .iter()
            .filter(|a| a.is_change())
            .count(),
        1,
        "{run}"
    );
    assert!(!installed.exists(), "a preview ran the command: {run}");
}

/// An item whose probe fails, and what a test reads of that failure.
struct ProbeFails {
    /// The item's lines in a plan. Its id is `fails`, and it requires
    /// nothing.
    item: String,

    /// The key of its atom.
    key: String,

    /// What the probe's message says of the thing it could not read or
    /// start.
    says: String,
}

/// An item whose probe fails on every system, with what makes it fail put
/// in place in `project`: a file that is to hold what the project's
/// `source` holds, at a path beside the target where a directory stands.
/// Its probe reads the bytes there, which no system gives of a directory.
fn a_file_s_probe_fails(project: &ScratchProject) -> ProbeFails {
    project.write_source("source", "wanted\n");
    let in_the_way = project.target().with_file_name("in-the-way");
    std::fs::create_dir(&in_the_way).expect("make the directory in the way");
    let item = format!(
        r#"  - module: "@resource/file"
    id: "fails"
    params:
      state: "sourced"
      source: "./source"
      path: {}
"#,
        in_a_plan(&in_the_way)
    );
    ProbeFails {
        item,
        key: key_of("file", &in_the_way),
        says: format!("Cannot read file '{}'", in_the_way.display()),
    }
}

/// An item whose probe names a program that is on no machine. A probe may
/// meet such a failure before what its atom requires is applied, and this
/// item requires nothing, so its atom has failed.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn a_command_s_probe_fails() -> ProbeFails {
    ProbeFails {
        item: r#"  - module: "@resource/command"
    id: "fails"
    params:
      status: "install"
      is_installed: "lusid-test-no-such-program"
      install: "true"
"#
        .to_owned(),
        key: "command:fails".to_owned(),
        says: "lusid-test-no-such-program".to_owned(),
    }
}

/// A preview goes on past a probe that fails, and `lusid` exits 1. The
/// plain log shows the change set: a `[failed]` line for the atom, an
/// `[unknown]` line for the atom behind it, which names what it waits
/// on, and the change of the atom that stands apart. Under `--json` the
/// stream holds the same change set, and an apply handed it is refused
/// by the atom's key before any probe, with 3.
///
/// The plan is the item of `fails`, the directory `after`, which requires
/// it, and the directory `beside`, which stands apart.
fn a_preview_goes_on_past(project: &ScratchProject, fails: &ProbeFails) {
    let ProbeFails { item, key, says } = fails;
    let target = project.target();
    std::fs::create_dir(&target).expect("make the scratch target");
    let (after, beside) = (target.join("after"), target.join("beside"));
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
{item}  - module: "@resource/directory"
    id: "after"
    params:
      state: "present"
      path: {}
    requires: ["fails"]
  - module: "@resource/directory"
    id: "beside"
    params:
      state: "present"
      path: {}
"#,
        in_a_plan(&after),
        in_a_plan(&beside),
    ));
    let after = key_of("directory", &after);

    let run = project.lusid(&["preview", MACHINE]);

    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        change_set_line(&run).ends_with(
            ": 1 of 3 atom(s) would change, 1 unknown, 1 with a failed probe, \
             0 handler(s) would fire"
        ),
        "{run}"
    );
    let line = |tag: &str| {
        let mut lines = run.stderr.lines().filter(|line| line.starts_with(tag));
        let line = lines
            .next()
            .unwrap_or_else(|| panic!("no {tag} line: {run}"));
        assert_eq!(lines.next(), None, "one {tag} line: {run}");
        line
    };
    let failed = line("[failed] ");
    assert!(
        failed.starts_with(&format!("[failed] {key} ")) && failed.contains(says),
        "{run}"
    );
    let unknown = line("[unknown] ");
    assert!(
        unknown.starts_with(&format!("[unknown] {after} "))
            && unknown.ends_with(&format!(": waits on {key}")),
        "{run}"
    );
    assert_eq!(would_change(&run).len(), 1, "{run}");
    assert!(
        final_line(&run).starts_with("run failed (probes): the probe of 1 atom(s) failed"),
        "{run}"
    );

    let json = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(json.code, Some(1), "{json}");
    let change_set = change_set(&json);
    assert!(answer_for(&change_set, key).is_failed(), "{json}");
    let Answer::Unknown { waits_on } = &answer_for(&change_set, &after).answer else {
        panic!("{json}");
    };
    assert_eq!(waits_on.len(), 1, "{json}");
    assert_eq!(&waits_on[0].to_string(), key, "{json}");
    assert!(matches!(
        ending(&json),
        RunEnding::Failed { error } if matches!(&error.kind, RunErrorKind::Probes { atoms } if atoms.len() == 1)
    ));

    let kept = project.keep("preview.jsonl", &json.stdout);
    let kept = kept.display().to_string();
    let apply = project.lusid(&["apply", MACHINE, "--change-set", &kept]);
    assert_eq!(apply.code, Some(3), "{apply}");
    let refused = final_line(&apply);
    assert!(
        refused.starts_with("run failed (change-set): ")
            && refused.contains(key)
            && refused.contains("whose probe failed"),
        "{apply}"
    );
    assert!(!apply.stderr.contains("[probe] "), "{apply}");
    let held: Vec<_> = std::fs::read_dir(project.target())
        .expect("read the target")
        .collect();
    assert!(held.is_empty(), "{apply}");
}

#[test]
fn a_preview_goes_on_past_a_probe_that_fails_shows_its_change_set_and_exits_1_and_an_apply_handed_that_change_set_is_refused()
 {
    let project = ScratchProject::new();
    a_preview_goes_on_past(&project, &a_file_s_probe_fails(&project));
}

// Rests on `command`, a resource type for Linux and macOS alone.
#[cfg(unix)]
#[test]
fn a_preview_goes_on_past_a_probe_whose_program_is_on_no_machine_and_an_apply_handed_its_change_set_is_refused()
 {
    a_preview_goes_on_past(&ScratchProject::new(), &a_command_s_probe_fails());
}
