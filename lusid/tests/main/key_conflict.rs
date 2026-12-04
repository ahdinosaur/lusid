//! Two items that manage one thing: where they want different things for
//! it the run ends as a key conflict that names both, before anything is
//! probed, and where they agree they are one atom, which the tree holds
//! once with both paths and the run probes and changes once.

use std::{fs, path::Path};

use lusid_apply_stdio::{AppUpdate, RunEnding, RunErrorKind};

use crate::atom_names::{stream_names, tool_names};
use crate::harness::{Run, ScratchProject, ending, events, final_line};
use crate::mcp::plan_tree;

/// The file every plan here manages, inside `project`'s target directory.
fn motd(project: &ScratchProject) -> String {
    project.target().join("motd").display().to_string()
}

/// A plan item `id` that holds the file at `path` to what `source`, a file
/// beside the plan, holds.
fn sourced_item(id: &str, source: &str, path: &str) -> String {
    format!(
        r#"  - module: "@resource/file"
    id: "{id}"
    params:
      state: "sourced"
      source: "./{source}"
      path: "{path}"
"#
    )
}

/// A plan named `name` whose `setup` returns `items`.
fn plan(name: &str, items: &[String]) -> String {
    format!(
        "name: \"{name}\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n{}",
        items.concat()
    )
}

/// A project with the two sources a plan here takes, `one.txt` and
/// `other.txt`, which hold different bytes, and a target directory that
/// holds the managed file already, written by nothing of lusid's.
fn project_with_two_sources() -> ScratchProject {
    let project = ScratchProject::new();
    project.write_source("one.txt", "one\n");
    project.write_source("other.txt", "other\n");
    fs::create_dir(project.target()).expect("make the target directory");
    fs::write(motd(&project), "as it was\n").expect("write the managed file");
    project
}

/// Hold that the target directory of `project` is as
/// [`project_with_two_sources`] left it.
fn assert_target_is_as_it_was(project: &ScratchProject, run: &Run) {
    let entries: Vec<_> = fs::read_dir(project.target())
        .expect("read the target directory")
        .map(|entry| entry.expect("read an entry").file_name())
        .collect();
    assert_eq!(entries, ["motd"], "{run}");
    let held = fs::read_to_string(motd(project)).expect("read the managed file");
    assert_eq!(held, "as it was\n", "{run}");
}

/// Run `lusid` over `project` to apply, and to parse, and hold that each
/// run exits 1 with a final event that is a key conflict over the managed
/// file, naming `places`, each a path and the plan file it is declared in,
/// that nothing was probed, and that the target is as it was.
fn assert_key_conflict(project: &ScratchProject, places: &[(&str, &Path)]) {
    for args in [
        &["local", "apply", "-y", "--json"][..],
        &["local", "parse", "--json"][..],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        let RunEnding::Failed { error } = ending(&run) else {
            panic!("{args:?}: the run ended failed: {run}");
        };
        let RunErrorKind::KeyConflict { key, places: named } = &error.kind else {
            panic!("{args:?}: a key conflict: {run}");
        };
        assert_eq!(
            key.to_string(),
            format!("file:{}", motd(project)),
            "{args:?}: {run}"
        );
        let named: Vec<(String, String)> = named
            .iter()
            .map(|place| (place.path.to_string(), place.file.clone()))
            .collect();
        let places: Vec<(String, String)> = places
            .iter()
            .map(|(path, file)| (path.to_string(), file.display().to_string()))
            .collect();
        assert_eq!(named, places, "{args:?}: {run}");
        for (path, file) in &places {
            assert!(
                error.message.contains(&format!("{path} in {file}")),
                "{args:?}: the message names {path}: {run}"
            );
        }
        assert!(
            !events(&run)
                .iter()
                .any(|event| matches!(event, AppUpdate::ResourceStatesNodeStart { .. })),
            "{args:?}: nothing was probed: {run}"
        );
        assert_target_is_as_it_was(project, &run);
    }
}

#[test]
fn two_items_that_want_different_content_for_one_file_are_a_key_conflict_that_names_both_paths() {
    let project = project_with_two_sources();
    let path = motd(&project);
    project.write_plan(&plan(
        "scratch",
        &[
            sourced_item("one", "one.txt", &path),
            sourced_item("other", "other.txt", &path),
        ],
    ));

    let plan_file = project.plan_file();
    assert_key_conflict(&project, &[("one", &plan_file), ("other", &plan_file)]);
}

#[test]
fn two_items_in_two_plan_files_that_want_different_content_for_one_file_are_a_key_conflict_that_names_both_paths()
 {
    let project = project_with_two_sources();
    let path = motd(&project);
    project.write_plan(&plan(
        "scratch",
        &[
            sourced_item("motd", "one.txt", &path),
            "  - module: \"nested.lusid\"\n    id: \"web\"\n".to_string(),
        ],
    ));
    project.write_nested_plan(
        "nested.lusid",
        &plan("nested", &[sourced_item("motd", "other.txt", &path)]),
    );

    let plan_file = project.plan_file();
    let nested_file = plan_file.with_file_name("nested.lusid");
    assert_key_conflict(
        &project,
        &[("motd", &plan_file), ("web/motd", &nested_file)],
    );
}

/// What an item wants of a sourced file is what its source holds, so two
/// sources are two wants, though the two hold the same bytes today.
#[test]
fn two_items_that_source_one_file_from_two_host_files_of_the_same_bytes_are_a_key_conflict() {
    let project = project_with_two_sources();
    project.write_source("other.txt", "one\n");
    let path = motd(&project);
    project.write_plan(&plan(
        "scratch",
        &[
            sourced_item("one", "one.txt", &path),
            sourced_item("other", "other.txt", &path),
        ],
    ));

    let plan_file = project.plan_file();
    assert_key_conflict(&project, &[("one", &plan_file), ("other", &plan_file)]);
}

#[test]
fn two_items_that_agree_on_one_file_still_apply_cleanly() {
    let project = project_with_two_sources();
    let path = motd(&project);
    project.write_plan(&plan(
        "scratch",
        &[
            sourced_item("one", "one.txt", &path),
            sourced_item("again", "one.txt", &path),
        ],
    ));

    let first = project.lusid(&["--no-tui", "local", "apply", "-y"]);
    assert_eq!(first.code, Some(0), "{first}");
    let held = fs::read_to_string(&path).expect("read the managed file");
    assert_eq!(held, "one\n", "{first}");

    let second = project.lusid(&["--no-tui", "local", "apply", "-y"]);
    assert_eq!(second.code, Some(0), "{second}");
    assert_eq!(final_line(&second), "run succeeded: no changes", "{second}");
}

/// A project whose plan has two items, `one` and `again`, that hold the
/// managed file to one source. `again` has `more` too, further lines of
/// the item.
fn project_with_two_items_that_agree(more: &str) -> ScratchProject {
    let project = project_with_two_sources();
    let path = motd(&project);
    project.write_plan(&plan(
        "scratch",
        &[
            sourced_item("one", "one.txt", &path),
            sourced_item("again", "one.txt", &path) + more,
        ],
    ));
    project
}

#[test]
fn two_items_that_agree_on_one_file_are_one_atom_with_two_paths_and_an_apply_writes_the_file_with_one_operation()
 {
    let project = project_with_two_items_that_agree("");
    let path = motd(&project);

    let run = project.lusid(&["local", "apply", "-y", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let both = vec!["one".to_owned(), "again".to_owned()];
    assert_eq!(
        stream_names(&run),
        [(format!("file:{path}"), both)],
        "{run}"
    );
    let events = events(&run);
    let count = |is: fn(&AppUpdate) -> bool| events.iter().filter(|event| is(event)).count();
    assert_eq!(
        count(|event| matches!(event, AppUpdate::ResourceStatesNodeStart { .. })),
        1,
        "one probe: {run}"
    );
    assert_eq!(
        count(|event| matches!(event, AppUpdate::OperationApplyStart { .. })),
        1,
        "one operation: {run}"
    );
    let held = fs::read_to_string(&path).expect("read the managed file");
    assert_eq!(held, "one\n", "{run}");
}

#[test]
fn the_plan_tree_tool_returns_an_atom_that_two_items_agree_on_once_with_both_paths() {
    let project = project_with_two_items_that_agree("");

    let (tree, run) = project.mcp(&["mcp"], async |client| {
        plan_tree(client, "scratch", "local").await
    });

    assert_eq!(run.code, Some(0), "{run}");
    let both = vec!["one".to_owned(), "again".to_owned()];
    assert_eq!(
        tool_names(&tree),
        [(format!("file:{}", motd(&project)), both)],
        "{run}"
    );
    assert_target_is_as_it_was(&project, &run);
}

/// `again` requires `one`, and the two are one atom, which cannot wait on
/// itself.
#[test]
fn two_items_that_agree_on_one_file_where_one_requires_the_other_end_the_run_before_any_probe() {
    let project = project_with_two_items_that_agree("    requires: [\"one\"]\n");

    let run = project.lusid(&["local", "apply", "-y", "--json"]);

    assert_eq!(run.code, Some(1), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run ended failed: {run}");
    };
    assert_eq!(error.kind, RunErrorKind::Dependencies, "{run}");
    assert_eq!(
        error.message,
        format!(
            "items that agree on a key are one atom, and the plan's order then has a cycle, \
             through file:{} (declared by one, again)",
            motd(&project)
        ),
        "{run}"
    );
    assert!(
        !events(&run)
            .iter()
            .any(|event| matches!(event, AppUpdate::ResourceStatesNodeStart { .. })),
        "nothing was probed: {run}"
    );
    assert_target_is_as_it_was(&project, &run);
}

#[test]
fn the_plain_log_s_run_failed_line_names_both_paths_of_a_key_conflict() {
    let project = project_with_two_sources();
    let path = motd(&project);
    project.write_plan(&plan(
        "scratch",
        &[
            sourced_item("one", "one.txt", &path),
            sourced_item("other", "other.txt", &path),
        ],
    ));

    for args in [
        &["--no-tui", "local", "apply", "-y"][..],
        &["--no-tui", "local", "parse"][..],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        let plan_file = project.plan_file().display().to_string();
        assert_eq!(
            final_line(&run),
            format!(
                "run failed (key-conflict): items that declare file:{path} want different \
                 things for it: one in {plan_file}, other in {plan_file}"
            ),
            "{args:?}: {run}"
        );
        assert_target_is_as_it_was(&project, &run);
    }
}
