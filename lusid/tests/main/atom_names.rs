//! Every atom of a plan's tree has a key and a path, and both hold from
//! run to run. The MCP tool `plan_tree` returns them, and the tree a run
//! sends on its stream carries them.

use std::fs;

use rmcp::model::CallToolResult;
use serde_json::Value;

use crate::harness::{Run, ScratchProject};
use crate::mcp::{plan_tree, value};

/// A nested plan of one command, an atom that nothing on the machine
/// names, so its key is its path.
const WEB_PLAN: &str = r#"name: "web"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "migrate"
    params:
      status: "install"
      install: "true"
"#;

/// Write the project's plan, and hand it `extra` in `lusid.toml`, the param
/// its condition reads: a directory that the condition drops where `extra` is false, a
/// file with a mode, which is one item of two atoms, and a call of
/// [`WEB_PLAN`]. Everything it manages is under the scratch target.
pub(crate) fn write_project(project: &ScratchProject, extra: bool) {
    let plan = format!(
        r#"name: "scratch"
version: "0.1.0"

params:
  extra:
    type: "boolean"

setup: (params, system) =>
  - if params.extra
    then
      module: "@resource/directory"
      id: "extra"
      params:
        state: "present"
        path: "{target}/extra"
    else null

  - module: "@resource/file"
    id: "conf"
    params:
      state: "present"
      path: "{target}/conf"
      mode: 0o644

  - module: "./web.lusid"
    id: "web"
"#,
        target = project.target().display()
    );
    project.write_plan(&plan);
    project.write_nested_plan("web.lusid", WEB_PLAN);

    // The machine's table is the last of `lusid.toml`, so a line after it
    // is the machine's.
    let config = fs::read_to_string(project.config_file()).expect("read lusid.toml");
    let mut config: String = config
        .lines()
        .filter(|line| !line.starts_with("params = "))
        .map(|line| format!("{line}\n"))
        .collect();
    config.push_str(&format!("params = {{ extra = {extra} }}\n"));
    fs::write(project.config_file(), config).expect("write lusid.toml");
}

/// An atom's key, and its paths.
pub(crate) type Name = (String, Vec<String>);

/// The name of `atom`, an atom as the stream's tree holds it. Panics
/// unless it has a key, written as a key is, and at least one path.
fn name(atom: &Value) -> Name {
    let key = atom["key"]
        .as_str()
        .unwrap_or_else(|| panic!("the atom has a key: {atom}"));
    assert!(key.contains(':'), "{key:?} is written as a key is");
    let paths: Vec<String> = atom["paths"]
        .as_array()
        .unwrap_or_else(|| panic!("the atom has its paths: {atom}"))
        .iter()
        .map(|path| path.as_str().expect("a path is a string").to_owned())
        .collect();
    assert!(!paths.is_empty(), "the atom has a path: {atom}");
    (key.to_owned(), paths)
}

/// The name of each atom of a plan tree tool's `result`, in the tree's
/// order.
pub(crate) fn tool_names(result: &CallToolResult) -> Vec<Name> {
    let value = value(result);
    assert_eq!(value["cut"], Value::Null, "the tree is whole");
    value["nodes"]
        .as_array()
        .expect("nodes is an array")
        .iter()
        .filter(|node| !node["atom"].is_null())
        .map(|node| name(&node["atom"]))
        .collect()
}

/// The name of each atom of the tree `run` sent on its stream, in the
/// tree's order, read from the bytes on the wire.
pub(crate) fn stream_names(run: &Run) -> Vec<Name> {
    fn leaves(tree: &Value, names: &mut Vec<Name>) {
        if let Some(leaf) = tree.get("Leaf") {
            names.push(name(&leaf["node"]));
        }
        let children = tree["Branch"]["children"].as_array();
        for child in children.into_iter().flatten() {
            leaves(child, names);
        }
    }

    let trees: Vec<Value> = run
        .stdout
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a line is JSON"))
        .filter_map(|line| line["event"]["ResourcesNode"].get("tree").cloned())
        .collect();
    assert_eq!(trees.len(), 1, "one tree of atoms: {run}");
    let mut names = Vec::new();
    leaves(&trees[0], &mut names);
    names
}

/// The names of the plan's atoms where the condition drops its item.
fn names_without_extra(project: &ScratchProject) -> Vec<Name> {
    let target = project.target().display().to_string();
    let named = |key: String, path: &str| (key, vec![path.to_owned()]);
    vec![
        named(format!("file:{target}/conf"), "conf"),
        named(format!("file.mode:{target}/conf"), "conf"),
        named("command:web/migrate".to_owned(), "web/migrate"),
    ]
}

#[test]
fn the_plan_tree_tool_gives_every_atom_a_key_and_a_path_and_a_second_call_gives_the_same_ones() {
    let project = ScratchProject::new();
    write_project(&project, false);

    let ((first, second), run) = project.mcp(&["mcp"], async |client| {
        let first = plan_tree(client, "scratch", "local").await;
        (first, plan_tree(client, "scratch", "local").await)
    });

    assert_eq!(run.code, Some(0), "{run}");
    let first = tool_names(&first);
    assert_eq!(first, names_without_extra(&project), "{run}");
    assert_eq!(first, tool_names(&second), "{run}");
}

#[test]
fn dropping_an_item_by_a_condition_leaves_every_other_atom_its_key_and_its_path() {
    let project = ScratchProject::new();

    // The tool reads `lusid.toml` at each call, so one session sees both.
    let ((with, without), run) = project.mcp(&["mcp"], async |client| {
        write_project(&project, true);
        let with = plan_tree(client, "scratch", "local").await;
        write_project(&project, false);
        (with, plan_tree(client, "scratch", "local").await)
    });

    assert_eq!(run.code, Some(0), "{run}");
    // The dropped item stands first, so every other atom moves up the
    // tree, and none of them is where it was.
    let mut kept = tool_names(&with);
    let dropped = kept.remove(0);
    let extra = format!("directory:{}/extra", project.target().display());
    assert_eq!(dropped, (extra, vec!["extra".to_owned()]), "{run}");
    assert_eq!(kept, names_without_extra(&project), "{run}");
    assert_eq!(kept, tool_names(&without), "{run}");
}

#[test]
fn the_tree_a_parse_sends_gives_every_atom_the_key_and_the_path_the_plan_tree_tool_gives_it() {
    let project = ScratchProject::new();
    write_project(&project, true);

    let parse = project.lusid(&["local", "parse", "--json"]);
    let (tree, run) = project.mcp(&["mcp"], async |client| {
        plan_tree(client, "scratch", "local").await
    });

    assert_eq!(parse.code, Some(0), "{parse}");
    assert_eq!(run.code, Some(0), "{run}");
    let sent = stream_names(&parse);
    assert_eq!(sent.len(), 4, "the plan's four atoms: {parse}");
    assert_eq!(sent, tool_names(&tree), "{parse}\n{run}");
}
