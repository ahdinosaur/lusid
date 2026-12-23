//! `--select <name>` has an apply or a preview cover a part of the plan:
//! the atoms its names name and every atom those require. What is left
//! out is neither probed nor changed, what depends on a selected atom
//! among it.

use std::{fs, path::PathBuf};

use lusid_apply_stdio::{AppUpdate, RunEnding, RunErrorKind};

use crate::approved_apply::holds;
use crate::harness::{MACHINE, Run, ScratchProject, ending, events, final_line, in_a_plan, key_of};
use crate::preview::{answer_for, change_set, would_change};

const NOTHING: [&str; 0] = [];

/// A project whose target is an empty directory, and whose plan holds,
/// all under it:
///
/// - `base`, the directory `base`;
/// - `conf`, the file `base/conf`, which requires `base`;
/// - `dependent`, the file `dependent`, which requires `conf`;
/// - `apart`, the file `apart`, which nothing requires;
/// - `web`, a call of a nested plan: `web/root`, the directory `web`, and
///   `web/index`, the file `web/index`, which requires `web/root`.
pub(crate) fn parts_project() -> ScratchProject {
    let project = ScratchProject::new();
    fs::create_dir(project.target()).expect("make the scratch target");
    let path = |name: &str| in_a_plan(&under_target(&project, name));
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "base"
    params:
      state: "present"
      path: {base}
  - module: "@resource/file"
    id: "conf"
    params:
      state: "present"
      path: {conf}
    requires: ["base"]
  - module: "@resource/file"
    id: "dependent"
    params:
      state: "present"
      path: {dependent}
    requires: ["conf"]
  - module: "@resource/file"
    id: "apart"
    params:
      state: "present"
      path: {apart}
  - module: "./web.lusid"
    id: "web"
"#,
        base = path("base"),
        conf = path("base/conf"),
        dependent = path("dependent"),
        apart = path("apart"),
    ));
    project.write_nested_plan(
        "web.lusid",
        &format!(
            r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "root"
    params:
      state: "present"
      path: {root}
  - module: "@resource/file"
    id: "index"
    params:
      state: "present"
      path: {index}
    requires: ["root"]
"#,
            root = path("web"),
            index = path("web/index"),
        ),
    );
    project
}

/// The path of `name` under the target of `project`, as this machine
/// spells it. `name` has a `/` between its parts on every system.
pub(crate) fn under_target(project: &ScratchProject, name: &str) -> PathBuf {
    name.split('/')
        .fold(project.target(), |path, part| path.join(part))
}

/// The key of the file or the directory `name` under the target of
/// `project`, a name as [`under_target`] takes it.
pub(crate) fn key(project: &ScratchProject, resource_type: &str, name: &str) -> String {
    key_of(resource_type, &under_target(project, name))
}

/// The key of each atom that `run` started a probe of, in the stream's
/// order.
pub(crate) fn probed(run: &Run) -> Vec<String> {
    events(run)
        .into_iter()
        .filter_map(|event| match event {
            AppUpdate::ResourceStatesNodeStart { atom } => Some(atom.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn applying_one_path_applies_it_and_what_it_requires_and_nothing_else() {
    let project = parts_project();
    let target = project.target();

    let run = project.lusid(&["apply", MACHINE, "--yes", "--select", "conf", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    // `conf`, and `base`, which it requires. `dependent` requires `conf`
    // and is left out, as `apart` and the plan call `web` are: none was
    // probed, and the target holds none of them.
    assert_eq!(
        probed(&run),
        [
            key(&project, "directory", "base"),
            key(&project, "file", "base/conf")
        ],
        "{run}"
    );
    assert_eq!(holds(&target), ["base"], "{run}");
    assert_eq!(holds(&target.join("base")), ["conf"], "{run}");
    assert!(
        matches!(ending(&run), RunEnding::Succeeded { had_changes: true }),
        "{run}"
    );
}

#[test]
fn a_preview_of_a_selection_marks_what_was_pulled_in_and_an_apply_of_its_change_set_does_exactly_it()
 {
    let project = parts_project();
    let target = project.target();
    let base = key(&project, "directory", "base");
    let conf = key(&project, "file", "base/conf");

    let preview = project.lusid(&["preview", MACHINE, "--select", "conf", "--json"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(holds(&target), NOTHING, "a preview wrote into the target");
    let set = change_set(&preview);
    let selection: Vec<String> = set.selection().iter().map(ToString::to_string).collect();
    assert_eq!(selection, ["conf"], "{preview}");
    // The change set answers for the selected atom and for what was
    // pulled in, marked, and for no atom that was left out.
    let answers: Vec<(String, bool)> = set
        .answers()
        .iter()
        .map(|answer| (answer.atom.to_string(), answer.pulled_in))
        .collect();
    assert_eq!(
        answers,
        [(base.clone(), true), (conf.clone(), false)],
        "{preview}"
    );
    assert!(answer_for(&set, &conf).is_change(), "{preview}");

    // The apply is handed the change set and no selection, and covers
    // what the preview did.
    let kept = project.keep("preview.jsonl", &preview.stdout);
    let kept = kept.display().to_string();
    let apply = project.lusid(&["apply", MACHINE, "--change-set", &kept, "--json"]);

    assert_eq!(apply.code, Some(0), "{apply}");
    assert_eq!(probed(&apply), [base, conf], "{apply}");
    assert_eq!(holds(&target), ["base"], "{apply}");
    assert_eq!(holds(&target.join("base")), ["conf"], "{apply}");
}

/// What a person reads: the plain log of a preview says what was
/// selected, and marks the change of each atom that was pulled in.
#[test]
fn the_plain_log_of_a_preview_of_a_selection_names_the_selection_and_marks_what_was_pulled_in() {
    let project = parts_project();

    let run = project.lusid(&["preview", MACHINE, "--select", "conf"]);

    assert_eq!(run.code, Some(0), "{run}");
    let selection: Vec<&str> = run
        .stderr
        .lines()
        .filter_map(|line| line.strip_prefix("[selection] "))
        .collect();
    assert_eq!(
        selection,
        ["conf: 1 atom(s) selected and 1 pulled in, of the plan's 6"],
        "{run}"
    );
    let changes = would_change(&run);
    assert_eq!(changes.len(), 2, "{run}");
    assert!(
        changes[0].starts_with(&key(&project, "directory", "base")),
        "{run}"
    );
    assert!(changes[0].contains(": added, pulled in: "), "{run}");
    assert!(
        changes[1].starts_with(&key(&project, "file", "base/conf")),
        "{run}"
    );
    assert!(changes[1].contains(": added, follows a change: "), "{run}");
    assert_eq!(
        final_line(&run),
        "run succeeded: 2 atom(s) would change",
        "{run}"
    );
}

/// The `[selection]` lines of the plain log of `run`, each without its
/// tag, and how many lines of the log come before the first of them and
/// before the first probe. Panics where the log lacks either line.
fn selection_lines(run: &Run) -> (Vec<&str>, usize, usize) {
    let lines = || run.stderr.lines();
    let selection = lines().filter_map(|line| line.strip_prefix("[selection] "));
    let place = |tag: &str| {
        let line = lines().position(|line| line.starts_with(tag));
        line.unwrap_or_else(|| panic!("the log has a {tag}line: {run}"))
    };
    (
        selection.collect(),
        place("[selection] "),
        place("[probe] "),
    )
}

/// What a person reads of an apply: its plain log names the selection
/// before its first probe, with how many atoms it covers of the plan's,
/// and has no line for an atom that is left out. An apply that is handed
/// the change set of a selection says the same, with no `--select` of its
/// own.
#[test]
fn the_plain_log_of_an_apply_of_a_selection_names_the_selection_before_its_first_probe() {
    let selected = ["conf: 1 atom(s) selected and 1 pulled in, of the plan's 6"];
    let left_out = |project: &ScratchProject| {
        ["dependent", "apart", "web", "web/index"]
            .map(|name| format!("{} ", under_target(project, name).display()))
    };

    let project = parts_project();
    let run = project.lusid(&["apply", MACHINE, "--yes", "--select", "conf"]);

    assert_eq!(run.code, Some(0), "{run}");
    let (selection, at, first_probe) = selection_lines(&run);
    assert_eq!(selection, selected, "{run}");
    assert!(at < first_probe, "the selection, then the probes: {run}");
    for name in left_out(&project) {
        assert!(!run.stderr.contains(&name), "{name} is left out: {run}");
    }
    assert_eq!(final_line(&run), "run succeeded: 2 change(s)", "{run}");

    let project = parts_project();
    let preview = project.lusid(&["preview", MACHINE, "--select", "conf", "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let kept = project.keep("preview.jsonl", &preview.stdout);
    let kept = kept.display().to_string();
    let held = project.lusid(&["apply", MACHINE, "--change-set", &kept]);

    assert_eq!(held.code, Some(0), "{held}");
    let (selection, at, first_probe) = selection_lines(&held);
    assert_eq!(selection, selected, "{held}");
    assert!(at < first_probe, "the selection, then the probes: {held}");
    for name in left_out(&project) {
        assert!(!held.stderr.contains(&name), "{name} is left out: {held}");
    }
    assert_eq!(final_line(&held), "run succeeded: 2 change(s)", "{held}");
}

/// The worker says what a run of a part covers on its stream, once, after
/// the tree and before its first probe: each atom by its key, in the
/// order of the keys, and the one that was pulled in marked. A run of the
/// whole plan says nothing of it.
#[test]
fn a_run_of_a_selection_says_what_it_covers_on_its_stream_and_a_run_of_the_whole_plan_does_not() {
    let project = parts_project();
    let base = key(&project, "directory", "base");
    let conf = key(&project, "file", "base/conf");

    let run = project.lusid(&["apply", MACHINE, "--yes", "--select", "conf", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let sent = events(&run);
    let covers: Vec<Vec<(String, bool)>> = sent
        .iter()
        .filter_map(|event| match event {
            AppUpdate::RunCovers { covered } => Some(
                covered
                    .iter()
                    .map(|covered| (covered.atom.to_string(), covered.pulled_in))
                    .collect(),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(covers, [[(base, true), (conf, false)]], "{run}");
    let place = |is: fn(&AppUpdate) -> bool| {
        let place = sent.iter().position(is);
        place.unwrap_or_else(|| panic!("the stream holds the event: {run}"))
    };
    let tree = place(|event| matches!(event, AppUpdate::PipelineInfo { .. }));
    let said = place(|event| matches!(event, AppUpdate::RunCovers { .. }));
    let first_probe = place(|event| matches!(event, AppUpdate::ResourceStatesNodeStart { .. }));
    assert!(tree < said && said < first_probe, "{run}");

    let whole = project.lusid(&["apply", MACHINE, "--yes", "--json"]);
    assert_eq!(whole.code, Some(0), "{whole}");
    let says = |event: &AppUpdate| matches!(event, AppUpdate::RunCovers { .. });
    assert!(!events(&whole).iter().any(says), "{whole}");
}

#[test]
fn a_path_that_names_a_plan_call_selects_every_atom_under_it() {
    let project = parts_project();
    let target = project.target();

    let run = project.lusid(&["apply", MACHINE, "--yes", "--select", "web", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        probed(&run),
        [
            key(&project, "directory", "web"),
            key(&project, "file", "web/index")
        ],
        "{run}"
    );
    assert_eq!(holds(&target), ["web"], "{run}");
    assert_eq!(holds(&target.join("web")), ["index"], "{run}");
}

#[test]
fn a_key_selects_its_atom() {
    let project = parts_project();
    let target = project.target();
    let apart = key(&project, "file", "apart");

    let run = project.lusid(&["apply", MACHINE, "--yes", "--select", &apart, "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(probed(&run), [apart], "{run}");
    assert_eq!(holds(&target), ["apart"], "{run}");
}

/// `conf` requires `base`, and `dependent` requires `conf`. A selection
/// of `base` covers neither: a selection goes to what an atom requires,
/// never to what requires it.
#[test]
fn what_depends_on_a_selected_atom_is_left_out() {
    let project = parts_project();
    let target = project.target();

    let run = project.lusid(&["apply", MACHINE, "--yes", "--select", "base", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(probed(&run), [key(&project, "directory", "base")], "{run}");
    assert_eq!(holds(&target), ["base"], "{run}");
    assert_eq!(holds(&target.join("base")), NOTHING, "{run}");
}

#[test]
fn a_name_that_names_nothing_is_refused_by_name_and_the_target_is_as_it_was() {
    let project = parts_project();
    let target = project.target();

    // One name of two names an atom. The run is refused all the same,
    // for an apply and for a preview.
    for verb in [&["apply", MACHINE, "--yes"][..], &["preview", MACHINE][..]] {
        let args = [verb, &["--select", "conf", "--select", "wbe", "--json"]].concat();
        let run = project.lusid(&args);

        // 2 is the code of a run that was told what lusid cannot do.
        assert_eq!(run.code, Some(2), "{run}");
        let RunEnding::Failed { error } = ending(&run) else {
            panic!("the run ended failed: {run}");
        };
        let RunErrorKind::Selection { names } = &error.kind else {
            panic!("the final event's kind is a selection: {run}");
        };
        let names: Vec<String> = names.iter().map(ToString::to_string).collect();
        assert_eq!(names, ["wbe"], "{run}");
        assert!(error.message.contains("wbe names no atom"), "{run}");
        assert_eq!(probed(&run), NOTHING, "{run}");
        assert_eq!(holds(&target), NOTHING, "{run}");
    }

    // The plain log names it too.
    let plain = project.lusid(&["apply", MACHINE, "--yes", "--select", "wbe"]);
    assert_eq!(plain.code, Some(2), "{plain}");
    assert!(final_line(&plain).contains("wbe names no atom"), "{plain}");
    assert_eq!(holds(&target), NOTHING, "{plain}");
}

/// A change set holds the selection of its own preview, so an apply that
/// is handed one takes no other.
#[test]
fn select_beside_a_change_set_is_refused_as_a_command_line_lusid_cannot_read() {
    let project = parts_project();
    let preview = project.lusid(&["preview", MACHINE, "--select", "conf", "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let kept = project.keep("preview.jsonl", &preview.stdout);
    let kept = kept.display().to_string();

    let run = project.lusid(&["apply", MACHINE, "--change-set", &kept, "--select", "apart"]);

    assert_eq!(run.code, Some(2), "{run}");
    assert!(run.stderr.contains("--select"), "{run}");
    assert_eq!(holds(&project.target()), NOTHING, "{run}");
}

/// The items `one` and `other` declare the same file, so the plan holds
/// it as one atom with both paths. A selection that names `one` alone
/// covers it, and its change fires the handler of each item.
// Rests on an `on_change`, which no plan for Windows takes.
#[cfg(unix)]
#[test]
fn selecting_one_path_of_an_atom_that_two_items_declare_fires_a_handler_of_each_item() {
    let project = ScratchProject::new();
    let target = project.target();
    fs::create_dir(&target).expect("make the scratch target");
    let item = |id: &str, file: &str| {
        format!(
            r#"  - module: "@resource/file"
    id: "{id}"
    params:
      state: "present"
      path: "{target}/{file}"
    on_change:
      - module: "@operation/command"
        params:
          command: "touch {target}/fired-by-{id}"
"#,
            target = target.display()
        )
    };
    project.write_plan(&format!(
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n{}{}{}",
        item("one", "shared"),
        item("other", "shared"),
        item("apart", "apart"),
    ));

    let run = project.lusid(&["apply", MACHINE, "--yes", "--select", "one", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(probed(&run), [key(&project, "file", "shared")], "{run}");
    // The file, and what each item's handler made. `apart` is left out,
    // its file and its handler.
    assert_eq!(
        holds(&target),
        ["fired-by-one", "fired-by-other", "shared"],
        "{run}"
    );
}
