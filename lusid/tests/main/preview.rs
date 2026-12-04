//! `lusid local preview` shows what a whole plan would change on this
//! machine and changes nothing a plan manages. A person reads the changes in the plain
//! log, on stderr, and under `--json` a program reads the change set in
//! the worker's stream.

use std::path::Path;

use lusid_apply_stdio::{Answer, AppUpdate, ChangeKind, ChangeSet, RunEnding};

use crate::harness::{Run, ScratchProject, directory_plan, ending, events, final_line};

/// A plan of two epochs: the directory at `target`, and a file in it,
/// which requires the directory.
fn two_epoch_plan(target: &Path) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "file"
    params:
      state: "present"
      path: "{target}/file"
    requires: ["dir"]
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: "{target}"
"#
    )
}

/// The plain log's line for each atom that would change, without its tag,
/// in the log's order.
fn would_change(run: &Run) -> Vec<&str> {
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
fn is_a_digest(digest: &str) -> bool {
    digest.strip_prefix("sha256:").is_some_and(|hex| {
        hex.len() == 64 && hex.chars().all(|c| matches!(c, '0'..='9' | 'a'..='f'))
    })
}

/// The change set in the stream `run` wrote on stdout: its one `ChangeSet`
/// event, which stands just before the final event.
fn change_set(run: &Run) -> ChangeSet {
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
    let run = project.lusid(&["local", "preview"]);

    // 0 is the code `docs/reference/cli.md` gives a preview that
    // succeeded, whether or not it found a change.
    assert_eq!(run.code, Some(0), "{run}");
    let directory = format!("directory:{}", target.display());
    let file = format!("file:{}/file", target.display());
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

    let run = project.lusid(&["local", "preview", "--json"]);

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
                format!("directory:{}", target.display()),
                vec!["dir".to_owned()],
                "directory",
                ChangeKind::Added,
            ),
            (
                format!("file:{}/file", target.display()),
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
    let apply = project.lusid(&["--no-tui", "local", "apply", "-y"]);
    assert_eq!(apply.code, Some(0), "{apply}");

    let run = project.lusid(&["local", "preview"]);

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

    let apply = project.lusid(&["--no-tui", "local", "apply", "-y"]);
    let preview = project.lusid(&["local", "preview"]);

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

    let run = project.lusid(&["local", "preview", "--yes"]);

    // 2 is the code of a command line lusid cannot read.
    assert_eq!(run.code, Some(2), "{run}");
    assert!(run.stderr.contains("--yes"), "{run}");
    assert!(!project.target().exists(), "{run}");
}
