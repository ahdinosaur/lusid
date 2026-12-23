//! `lusid apply <machine> --change-set <file>` applies exactly the change
//! set a preview gave. The change set is the approval, so the apply needs no
//! terminal and no `--yes`. An apply with no change set is approved as it
//! was: by the terminal UI's prompt, or by `--yes`.

// Used by a test that rests on Unix alone.
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{fs, path::Path};

// Used by a test that rests on Unix alone.
#[cfg(unix)]
use lusid_apply_stdio::EpochAsk;
use lusid_apply_stdio::{AppUpdate, Difference, RunEnding, RunErrorKind, Unapproved};

use crate::harness::{
    MACHINE, ScratchProject, directory_plan, ending, events, final_line, in_a_plan, key_of,
};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::preview::program_then_command;

/// The handler of [`chain_plan`]'s `second`, as the item's lines in the
/// plan: a change to the item makes the file `fired` under `target`. The
/// plan of two epochs in `mcp` hangs it too.
#[cfg(unix)]
pub(crate) fn on_change(target: &Path) -> String {
    format!(
        r#"    on_change:
      - module: "@operation/command"
        params:
          command: "touch {}/fired"
"#,
        target.display()
    )
}

/// None: a plan for Windows takes no `on_change`. No test here is about
/// the handler.
#[cfg(windows)]
pub(crate) fn on_change(_target: &Path) -> String {
    String::new()
}

/// What the target holds once [`chain_plan`] is applied: what each item
/// makes, and on Unix what the handler makes.
#[cfg(unix)]
const CHAIN_APPLIED: &[&str] = &["fired", "first", "second", "third"];
#[cfg(windows)]
const CHAIN_APPLIED: &[&str] = &["first", "second", "third"];

/// A plan of two epochs under `target`, which the test has made: the
/// directory `first`, then the files `second` and `third`, which both
/// require it. On Unix a change to `second` fires a handler
/// ([`on_change`]).
fn chain_plan(target: &Path) -> String {
    let [first, second, third] =
        ["first", "second", "third"].map(|name| in_a_plan(&target.join(name)));
    let on_change = on_change(target);
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "first"
    params:
      state: "present"
      path: {first}
  - module: "@resource/file"
    id: "second"
    params:
      state: "present"
      path: {second}
    requires: ["first"]
{on_change}  - module: "@resource/file"
    id: "third"
    params:
      state: "present"
      path: {third}
    requires: ["first"]
"#
    )
}

/// A project whose target is an empty directory, with [`chain_plan`] over
/// it as its plan.
pub(crate) fn chain_project() -> ScratchProject {
    let project = ScratchProject::new();
    fs::create_dir(project.target()).expect("make the scratch target");
    project.write_plan(&chain_plan(&project.target()));
    project
}

/// Preview the project's plan, and keep what the preview wrote on stdout
/// under `--json` in a file, as a shell's `>` does. Returns the file's
/// path, which is what an apply is handed.
pub(crate) fn previewed(project: &ScratchProject) -> String {
    let preview = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let kept = project.keep("preview.jsonl", &preview.stdout);
    kept.display().to_string()
}

/// The names of what the directory at `path` holds, in order.
pub(crate) fn holds(path: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(path)
        .expect("read the directory")
        .map(|entry| entry.expect("read an entry").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The name of every file under the directory at `path`, at any depth.
fn files_under(path: &Path) -> Vec<String> {
    let mut names = Vec::new();
    for entry in fs::read_dir(path).expect("read the directory") {
        let entry = entry.expect("read an entry");
        if entry.file_type().expect("read an entry's type").is_dir() {
            names.extend(files_under(&entry.path()));
        } else {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names
}

const NOTHING: [&str; 0] = [];

#[test]
fn an_apply_handed_a_preview_s_change_set_applies_exactly_it_with_no_yes_and_no_terminal() {
    let project = chain_project();
    let target = project.target();
    let change_set = previewed(&project);
    assert_eq!(holds(&target), NOTHING, "a preview wrote into the target");

    // No `--yes`, and no terminal: the harness reads stdout through a
    // pipe and closes stdin, so an answer the run waited on would end it.
    let run = project.lusid(&["apply", MACHINE, "--change-set", &change_set]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(final_line(&run), "run succeeded: 3 change(s)", "{run}");
    // No epoch asked to be applied.
    assert!(!run.stderr.contains("[epoch 1 ready]"), "{run}");
    assert_eq!(holds(&target), CHAIN_APPLIED, "{run}");
    assert!(target.join("first").is_dir(), "{run}");
    // The target is what the plan wants: a fresh preview finds nothing
    // left to change.
    let again = project.lusid(&["preview", MACHINE]);
    assert_eq!(again.code, Some(0), "{again}");
    assert_eq!(
        final_line(&again),
        "run succeeded: nothing would change",
        "{again}"
    );
    // What lusid staged of the change set for its worker is gone.
    let staged = files_under(&project.cache());
    assert!(
        !staged.iter().any(|name| name.contains("change-set")),
        "{staged:?}"
    );
}

/// The directory of the first epoch is made behind the plan's back. Its
/// answer was no prediction, since the run had changed nothing when it
/// probed it, so the run stops there.
#[test]
fn an_apply_stops_names_the_kind_not_as_approved_and_exits_3_where_the_target_changed_after_the_preview()
 {
    let project = chain_project();
    let target = project.target();
    let change_set = previewed(&project);
    fs::create_dir(target.join("first")).expect("change the scratch target");

    let run = project.lusid(&["apply", MACHINE, "--change-set", &change_set]);

    // 3 is the code `docs/reference/cli.md` gives a change set that was
    // not applied in full.
    assert_eq!(run.code, Some(3), "{run}");
    let line = final_line(&run);
    assert!(
        line.starts_with(
            "run failed (not-as-approved): resource epoch 1 of 2 is not as its change set approved: "
        ),
        "{run}"
    );
    let first = key_of("directory", &target.join("first"));
    assert!(
        line.contains(&format!(
            "{first} would not change, where a change was approved."
        )),
        "{run}"
    );
    assert!(
        line.contains("the machine or the plan has changed since the preview"),
        "{run}"
    );
    assert!(!line.contains("lusid cannot tell which"), "{run}");
    assert!(!line.contains("moved"), "{run}");
    // No operation of the epoch was run, nor of the one after it: the
    // target holds the directory made above, and nothing in it.
    assert_eq!(holds(&target), ["first"], "{run}");
    assert_eq!(holds(&target.join("first")), NOTHING, "{run}");
    // A run that stopped clears what lusid staged for its worker too.
    let staged = files_under(&project.cache());
    assert!(
        !staged.iter().any(|name| name.contains("change-set")),
        "{staged:?}"
    );

    // A program reads the same from the stream.
    let run = project.lusid(&["apply", MACHINE, "--change-set", &change_set, "--json"]);
    assert_eq!(run.code, Some(3), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run failed: {run}");
    };
    let RunErrorKind::NotAsApproved {
        resource_epoch,
        differences,
    } = &error.kind
    else {
        panic!("the run stopped as not as approved: {run}");
    };
    assert_eq!(*resource_epoch, 0, "{run}");
    assert_eq!(
        differences,
        &[Unapproved {
            atom: first.parse().expect("a key"),
            difference: Difference::NoChange {},
        }],
        "{run}"
    );
    assert!(
        error
            .message
            .contains("the machine or the plan has changed since the preview"),
        "{run}"
    );
    assert_eq!(holds(&target), ["first"], "{run}");
}

/// The plan writes a program and then probes a command through it, so the
/// preview answers unknown for the command. The apply finds that the
/// command would change, which nothing approved, and asks. The harness
/// reads the run through pipes, as the plain log, which answers no ask, so
/// nobody is there, and the run ends as one that needs approval: no
/// failure and no abort.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn an_apply_with_none_attached_that_answers_ends_as_needing_approval_where_an_unknown_turns_out_to_be_a_change()
 {
    let project = program_then_command("{tool}");
    let target = project.target();
    let change_set = previewed(&project);
    assert!(!target.exists(), "a preview made the target");

    let run = project.lusid(&["apply", MACHINE, "--change-set", &change_set]);

    // 4 is the code `docs/reference/cli.md` gives a run that needs
    // approval.
    assert_eq!(run.code, Some(4), "{run}");
    assert_eq!(
        final_line(&run),
        "run needs approval at epoch 4: \
         command:check would change, which the preview could not know",
        "{run}"
    );
    // The one ask is the command's epoch's, and no other epoch asked.
    assert_eq!(run.stderr.matches("ready]").count(), 1, "{run}");
    assert!(run.stderr.contains("[epoch 4 ready]"), "{run}");
    // Every epoch before the command's is applied: the directory, the
    // program in it, and the program's mode. No operation of the
    // command's epoch has run: its `install` would make `installed`.
    assert_eq!(holds(&target), ["tool"], "{run}");
    let mode = fs::metadata(target.join("tool")).expect("the program is there");
    assert_eq!(mode.permissions().mode() & 0o777, 0o755, "{run}");

    // A fresh preview probes the command, with the program there, and an
    // apply of its change set carries on from there.
    let change_set = previewed(&project);
    let run = project.lusid(&["apply", MACHINE, "--change-set", &change_set]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(final_line(&run), "run succeeded: 1 change(s)", "{run}");
    assert_eq!(holds(&target), ["installed", "tool"], "{run}");
}

/// A program reads the same from the stream: the final event says the
/// run needs approval, of what and at which epoch, the stream holds the
/// one ask that nobody answered, and it holds the operations of each epoch
/// before that one and of no other. The program's write leaves it at its
/// mode, so the mode's epoch, 2, has none.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn under_json_the_final_event_of_a_run_that_needs_approval_says_so_and_no_operation_of_that_epoch_ran()
 {
    let project = program_then_command("{tool}");
    let change_set = previewed(&project);

    let run = project.lusid(&["apply", MACHINE, "--change-set", &change_set, "--json"]);

    assert_eq!(run.code, Some(4), "{run}");
    assert_eq!(
        ending(&run),
        RunEnding::NeedsApproval {
            resource_epoch: 3,
            ask: EpochAsk::Unknown,
            differences: vec![Unapproved {
                atom: "command:check".parse().expect("a key"),
                difference: Difference::WasUnknown {},
            }],
        },
        "{run}"
    );
    let events = events(&run);
    let asked: Vec<usize> = events
        .iter()
        .filter_map(|event| match event {
            AppUpdate::EpochReady { resource_epoch, .. } => Some(*resource_epoch),
            _ => None,
        })
        .collect();
    assert_eq!(asked, [3], "{run}");
    let applied: Vec<usize> = events
        .iter()
        .filter_map(|event| match event {
            AppUpdate::OperationsApplyEpochAdded { resource_epoch, .. } => Some(*resource_epoch),
            _ => None,
        })
        .collect();
    assert_eq!(applied, [0, 1], "{run}");
    assert_eq!(holds(&project.target()), ["tool"], "{run}");
}

#[test]
fn under_json_an_apply_of_a_change_set_needs_no_yes_and_its_stream_asks_nothing() {
    let project = chain_project();
    let change_set = previewed(&project);

    let run = project.lusid(&["apply", MACHINE, "--change-set", &change_set, "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        ending(&run),
        RunEnding::Succeeded { had_changes: true },
        "{run}"
    );
    assert!(
        !events(&run)
            .iter()
            .any(|event| matches!(event, AppUpdate::EpochReady { .. })),
        "{run}"
    );
    assert_eq!(holds(&project.target()), CHAIN_APPLIED, "{run}");
}

#[test]
fn yes_beside_a_change_set_is_refused_as_a_command_line_lusid_cannot_read_and_nothing_is_applied() {
    let project = chain_project();
    let change_set = previewed(&project);

    for args in [
        &["apply", MACHINE, "--yes", "--change-set", &change_set][..],
        &["apply", MACHINE, "--change-set", &change_set, "-y"][..],
    ] {
        let run = project.lusid(args);

        // 2 is the code of a command line lusid cannot read.
        assert_eq!(run.code, Some(2), "{args:?}: {run}");
        assert!(run.stderr.contains("--yes"), "{args:?}: {run}");
        assert!(run.stderr.contains("--change-set"), "{args:?}: {run}");
        assert_eq!(holds(&project.target()), NOTHING, "{args:?}: {run}");
    }
}

#[test]
fn an_apply_with_no_change_set_and_no_yes_is_refused_where_there_is_no_terminal_and_one_under_yes_applies()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    // The harness's stdout is a pipe, so no terminal UI can ask.
    let refused = project.lusid(&["apply", MACHINE]);

    assert_eq!(refused.code, Some(1), "{refused}");
    // The refusal names both ways to approve with no terminal.
    assert!(refused.stderr.contains("--yes"), "{refused}");
    assert!(refused.stderr.contains("--change-set"), "{refused}");
    // No worker was started.
    assert!(
        !refused.stderr.lines().any(|line| line.starts_with("run ")),
        "{refused}"
    );
    assert!(!project.target().exists(), "{refused}");

    let applied = project.lusid(&["apply", MACHINE, "--yes"]);

    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(
        final_line(&applied),
        "run succeeded: 1 change(s)",
        "{applied}"
    );
    assert!(project.target().is_dir(), "{applied}");
}

#[test]
fn a_change_set_of_another_plan_is_refused_by_the_worker_before_any_probe_and_lusid_exits_3() {
    let project = chain_project();
    let target = project.target();
    let change_set = previewed(&project);
    // The plan now manages another thing than the one that was previewed.
    project.write_plan(&directory_plan(&target.join("other")));

    let run = project.lusid(&["apply", MACHINE, "--change-set", &change_set]);

    assert_eq!(run.code, Some(3), "{run}");
    assert!(
        final_line(&run).starts_with("run failed (change-set): "),
        "{run}"
    );
    assert!(!run.stderr.contains("[probe] "), "{run}");
    assert_eq!(holds(&target), NOTHING, "{run}");
}

#[test]
fn a_file_lusid_can_take_no_change_set_from_is_refused_before_any_worker_starts() {
    let project = chain_project();
    // A stream that is whole and holds no change set: that of a preview
    // whose selection names nothing, which ends before any probe. 2 is the
    // worker's code for it.
    let unselected = project.lusid(&["preview", MACHINE, "--select", "no-such-item", "--json"]);
    assert_eq!(unselected.code, Some(2), "{unselected}");
    let unselected = project.keep("unselected.jsonl", &unselected.stdout);
    // The change set alone, as the worker's own `--change-set` reads it:
    // no stream.
    let preview = project.lusid(&["preview", MACHINE, "--json"]);
    let change_set = events(&preview)
        .into_iter()
        .find_map(|event| match event {
            AppUpdate::ChangeSet(change_set) => Some(change_set),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the preview's stream holds a change set: {preview}"));
    let bare = serde_json::to_string(&change_set).expect("a change set is JSON");
    let bare = project.keep("change-set.json", &bare);
    let missing = project.target().join("no-such-file");

    // The file, the code lusid exits with, and what the refusal says. 3 is
    // the code of a change set that was not applied, which a fresh preview
    // mends. No preview mends a path that names nothing: 1.
    let cases = [
        (unselected.as_path(), 3, "holds no change set"),
        (bare.as_path(), 3, "does not open with a version"),
        (missing.as_path(), 1, "cannot be read"),
    ];
    for (file, code, reason) in cases {
        let file = file.display().to_string();

        let run = project.lusid(&["apply", MACHINE, "--change-set", &file]);

        assert_eq!(run.code, Some(code), "{file}: {run}");
        assert!(run.stderr.contains(&file), "{file}: {run}");
        assert!(run.stderr.contains(reason), "{file}: {run}");
        // No worker was started, so no run was reported.
        assert!(
            !run.stderr.lines().any(|line| line.starts_with("run ")),
            "{file}: {run}"
        );
        assert_eq!(holds(&project.target()), NOTHING, "{file}: {run}");
    }
}

/// A plan of one file for each of `names`, under `target`, each an item
/// of that name.
fn named_files(target: &Path, names: &[&str]) -> String {
    let mut plan =
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n".to_owned();
    for name in names {
        plan.push_str(&format!(
            "  - module: \"@resource/file\"\n    id: \"{name}\"\n    params:\n      state: \"present\"\n      path: {}\n",
            in_a_plan(&target.join(name))
        ));
    }
    plan
}

/// The plan stopped naming a file lusid made. A preview's plain log shows
/// the `removed` change, on a `[would remove]` line, and counts it on its
/// `[change set]` line and its last, with the file in place. An apply
/// handed that preview's change set deletes the file, with no `--yes`
/// and no terminal, before it probes anything of the plan.
#[test]
fn a_preview_s_plain_log_shows_the_removed_change_of_a_dropped_file_lusid_made_and_an_apply_handed_its_change_set_deletes_the_file()
 {
    let project = ScratchProject::new();
    let target = project.target();
    fs::create_dir(&target).expect("make the scratch target");
    project.write_plan(&named_files(&target, &["kept", "old"]));
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    project.write_plan(&named_files(&target, &["kept"]));
    let old = target.join("old");

    let preview = project.lusid(&["--no-tui", "preview", MACHINE]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let log = &preview.stderr;
    let would_remove = format!(
        "[would remove] {} (old): removed: File::Remove(path = {})",
        key_of("file", &old),
        old.display()
    );
    assert!(log.contains(&would_remove), "{preview}");
    let counted = "0 of 1 atom(s) would change, 0 handler(s) would fire, \
                   1 thing(s) lusid made would be removed";
    assert!(log.contains(counted), "{preview}");
    assert_eq!(
        final_line(&preview),
        "run succeeded: no atom would change, 1 thing(s) would be removed",
        "{preview}"
    );
    assert_eq!(holds(&target), ["kept", "old"], "a preview removes nothing");

    let change_set = previewed(&project);
    let run = project.lusid(&["apply", MACHINE, "--change-set", &change_set]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(holds(&target), ["kept"], "{run}");
    let log = &run.stderr;
    let at = |said: &str| log.find(said).unwrap_or_else(|| panic!("{said}: {run}"));
    let removed = format!("removed {} (old)", key_of("file", &old));
    assert!(at(&removed) < at("[probe]"), "{run}");
    assert!(!log.contains("ready]"), "nothing is asked: {run}");

    // Removed once: the next preview holds no removal.
    let again = project.lusid(&["--no-tui", "preview", MACHINE]);
    assert_eq!(final_line(&again), "run succeeded: nothing would change");
}
