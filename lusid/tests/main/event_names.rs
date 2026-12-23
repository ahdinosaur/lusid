//! Every event of a run's stream that names an atom names it by its key,
//! and so does every line of the plain log and every result of the MCP
//! tools. A key holds from run to run, and an item added or dropped
//! changes no other atom's. An atom's place in the tree does neither, so
//! nothing a run writes holds one.

use std::collections::BTreeSet;
use std::fs;

use serde_json::Value;

use lusid_apply_stdio::{STREAM_VERSION, StreamReader};

use crate::atom_names::{ATOMS_WITH_EXTRA, Name, stream_names, tool_names, write_project};
use crate::harness::{
    MACHINE, Run, ScratchProject, a_file_s_probe_fails, failing_probe_plan_beside_directory,
    in_a_plan, key_of, opening, version_opening,
};
use crate::mcp::{plan_preview, plan_tree, value};
use crate::mcp_runs::{every_result, runs_list};

/// A plan whose one operation fails on every system: a file wanted in a
/// directory that is not there and that no item makes. Its probe finds
/// nothing at its path, so the apply writes the file, and finds no
/// directory to write it in.
fn failing_operation_plan(project: &ScratchProject) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "fails"
    params:
      state: "present"
      path: {}
"#,
        in_a_plan(&project.target().join("no-dir").join("file"))
    )
}

/// An event's name, and the key of an atom it names.
type Named = (String, String);

/// The key of each atom that `value`, a part of an event, names. An event
/// names an atom under the field `atom`, a list of them under `atoms`, an
/// epoch for each under `atom_epoch`, and the atom of an operation's id
/// under `Operations`. Panics where one of them holds anything but a key.
fn named_in(value: &Value, keys: &mut Vec<String>) {
    let key = |value: &Value| {
        let key = value
            .as_str()
            .unwrap_or_else(|| panic!("an atom is named by its key, not by {value}"));
        assert!(key.contains(':'), "{key:?} is written as a key is");
        key.to_owned()
    };
    match value {
        Value::Object(fields) => {
            for (field, value) in fields {
                match field.as_str() {
                    "atom" | "Operations" => keys.push(key(value)),
                    "atoms" => {
                        let atoms = value.as_array().expect("`atoms` is a list");
                        keys.extend(atoms.iter().map(key));
                    }
                    "atom_epoch" => {
                        let epochs = value.as_object().expect("`atom_epoch` is a map");
                        keys.extend(epochs.keys().map(|atom| key(&Value::from(atom.as_str()))));
                    }
                    _ => named_in(value, keys),
                }
            }
        }
        Value::Array(items) => items.iter().for_each(|item| named_in(item, keys)),
        _ => {}
    }
}

/// Each field of `value` that could hold a node's place in the tree, with
/// what it holds.
fn places_in<'value>(value: &'value Value, places: &mut Vec<(&'value str, &'value Value)>) {
    match value {
        Value::Object(fields) => {
            for (field, value) in fields {
                if ["index", "arena_index", "nth", "parent"].contains(&field.as_str()) {
                    places.push((field, value));
                }
                places_in(value, places);
            }
        }
        Value::Array(items) => items.iter().for_each(|item| places_in(item, places)),
        _ => {}
    }
}

/// Every atom the events of `run` name, each with its event's name, in a
/// fixed order: probes of one epoch run at once, so the stream's own order
/// is not the same from run to run. The tree's own event is left out,
/// being what gives the names. Panics where an event, the tree's among
/// them, holds a place in the tree.
fn named(run: &Run) -> Vec<Named> {
    let mut named = Vec::new();
    for line in run.stdout.lines() {
        let line: Value = serde_json::from_str(line).expect("a line is JSON");
        let event = line["event"].as_object().expect("an event is an object");
        assert_eq!(event.len(), 1, "an event has one name: {line}");
        let (name, fields) = event.iter().next().expect("checked above");

        let mut places = Vec::new();
        places_in(fields, &mut places);
        for (field, place) in places {
            // An operation is not an atom: it keeps its pair, the epoch's
            // index and its own in the epoch.
            let pair = place.as_array().is_some_and(|pair| pair.len() == 2);
            assert!(
                name.starts_with("OperationApply") && field == "index" && pair,
                "{name} holds `{field}`, a place in the tree: {line}"
            );
        }

        if name == "ResourcesNode" {
            continue;
        }
        let mut keys = Vec::new();
        named_in(fields, &mut keys);
        named.extend(keys.into_iter().map(|key| (name.clone(), key)));
    }
    named.sort();
    named
}

/// The names of the events among `named`.
fn events_of(named: &[Named]) -> BTreeSet<&str> {
    named.iter().map(|(event, _)| event.as_str()).collect()
}

/// The keys of the atoms of the tree `run` sent.
fn tree_keys(run: &Run) -> BTreeSet<String> {
    stream_names(run).into_iter().map(|(key, _)| key).collect()
}

/// Put the machine back as it was before a run changed it: an empty
/// directory at the scratch target, which the plan of [`write_project`]
/// writes under.
fn empty_target(project: &ScratchProject) {
    if project.target().exists() {
        fs::remove_dir_all(project.target()).expect("remove the target");
    }
    fs::create_dir_all(project.target()).expect("make the target");
}

/// Apply the plan of [`write_project`] over an empty target, and give the
/// names of its tree with the atoms its events name.
fn apply(project: &ScratchProject, extra: bool) -> (Vec<Name>, Vec<Named>) {
    write_project(project, extra);
    empty_target(project);
    let run = project.lusid(&["apply", MACHINE, "-y", "--json"]);
    assert_eq!(run.code, Some(0), "{run}");
    (stream_names(&run), named(&run))
}

#[test]
fn every_event_of_an_apply_names_an_atom_by_a_key_the_tree_holds_and_none_holds_an_index() {
    // An apply that changes every atom, one whose operation fails, one
    // whose probe fails, and one of a part of the plan, which says what
    // it covers: between them, every event that names an atom.
    let changing = ScratchProject::new();
    write_project(&changing, true);
    empty_target(&changing);
    let failing = ScratchProject::new();
    failing.write_plan(&failing_operation_plan(&failing));
    let failing_probe = ScratchProject::new();
    let fails = a_file_s_probe_fails(&failing_probe);
    failing_probe.write_plan(&failing_probe_plan_beside_directory(&failing_probe, &fails));

    let mut events = BTreeSet::new();
    let whole: &[&str] = &[];
    let runs = [
        (&changing, whole, 0),
        (&failing, whole, 1),
        (&failing_probe, whole, 1),
        (&changing, &["--select", "conf"][..], 0),
    ];
    for (project, selection, code) in runs {
        let args = [&["apply", MACHINE, "-y", "--json"][..], selection].concat();
        let run = project.lusid(&args);
        assert_eq!(run.code, Some(code), "{run}");

        let tree = tree_keys(&run);
        let named = named(&run);
        for (event, key) in &named {
            assert!(
                tree.contains(key),
                "{event} names {key}, which the tree does not hold: {run}"
            );
        }
        events.extend(events_of(&named).into_iter().map(str::to_owned));
    }

    let events: Vec<&str> = events.iter().map(String::as_str).collect();
    assert_eq!(
        events,
        [
            // Its summary names each atom the epoch would change.
            "EpochReady",
            "OperationsNode",
            "PipelineInfo",
            "ResourceApplyFailed",
            "ResourceChangesNode",
            "ResourceStatesNodeComplete",
            "ResourceStatesNodeStart",
            // A run of a part of the plan names each atom it covers.
            "RunCovers",
            // A failed run's error names the atom it failed on.
            "RunEnded",
        ],
        "each event that names an atom was written"
    );
}

#[test]
fn two_runs_of_an_unchanged_plan_give_every_atom_the_same_key_and_path_in_the_tree_and_in_every_event()
 {
    let project = ScratchProject::new();

    let (first_tree, first_named) = apply(&project, true);
    let (second_tree, second_named) = apply(&project, true);

    assert_eq!(first_tree.len(), ATOMS_WITH_EXTRA, "the plan's atoms");
    assert_eq!(first_tree, second_tree);
    assert!(events_of(&first_named).contains("EpochReady"));
    assert_eq!(first_named, second_named);
}

#[test]
fn dropping_an_item_by_a_condition_changes_no_other_atom_s_key_or_path_in_any_event() {
    let project = ScratchProject::new();

    let (mut kept_tree, with_named) = apply(&project, true);
    let (without_tree, without_named) = apply(&project, false);

    // The dropped item stands first, so every other atom moves up the
    // tree, and none of them is where it was.
    let (dropped, paths) = kept_tree.remove(0);
    let extra = key_of("directory", &project.target().join("extra"));
    assert_eq!(
        (dropped.as_str(), paths),
        (extra.as_str(), vec!["extra".to_owned()])
    );
    assert_eq!(kept_tree, without_tree);

    let (of_dropped, of_kept): (Vec<Named>, Vec<Named>) =
        with_named.into_iter().partition(|(_, key)| *key == dropped);
    assert!(
        events_of(&of_dropped).contains("OperationsNode"),
        "the dropped atom was applied: {of_dropped:?}"
    );
    assert_eq!(of_kept, without_named);
}

#[test]
fn the_stream_opens_with_its_version_and_a_reader_refuses_the_version_before_by_name() {
    let project = ScratchProject::new();
    write_project(&project, false);

    let run = project.lusid(&["preview", MACHINE, "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(opening(&run), version_opening(STREAM_VERSION), "{run}");
    let first = run.stdout.lines().next().expect("the stream has a line");
    StreamReader::new()
        .read(first.as_bytes())
        .expect("a reader takes the version the binary writes");

    // A stream of the version before has no time on a line and does not
    // say what its run is, so a reader refuses it whole, and says which
    // version it is.
    let before = STREAM_VERSION - 1;
    let error = StreamReader::new()
        .read(version_opening(before).to_string().as_bytes())
        .expect_err("a reader refuses the version before");
    assert_eq!(
        error.to_string(),
        format!(
            "the worker's stream is version {before}, and this lusid reads version {STREAM_VERSION}"
        )
    );
}

#[test]
fn no_tool_of_the_mcp_server_names_an_atom_by_an_index() {
    let project = ScratchProject::new();
    write_project(&project, true);
    empty_target(&project);

    let ((tree, preview), run) = project.mcp(&["mcp"], async |client| {
        (
            plan_tree(client, "scratch").await,
            plan_preview(client, "scratch").await,
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    for (tool, result) in [("plan_tree", &tree), ("plan_preview", &preview)] {
        let mut places = Vec::new();
        places_in(value(result), &mut places);
        assert_eq!(places, [], "{tool} holds a place in the tree: {run}");
    }

    // The two tools that read a run's record: over an apply of the plan,
    // every atom an event's entry names is one of the tree's, by its key.
    let applied = project.lusid(&["--no-tui", "apply", MACHINE, "--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let records = project.records();
    let (apply, _) = records.last().expect("the apply's record");
    assert!(apply.ends_with("-apply"), "{apply}");
    let results = every_result(&project, apply);
    let (listing, server) = project.mcp(&["mcp"], async |client| {
        value(&runs_list(client, MACHINE).await).clone()
    });
    assert_eq!(server.code, Some(0), "{server}");
    let keys: BTreeSet<String> = tool_names(&tree).into_iter().map(|(key, _)| key).collect();
    let mut named = BTreeSet::new();
    for result in results.iter().chain([&listing]) {
        let mut places = Vec::new();
        places_in(result, &mut places);
        assert_eq!(places, [], "a result holds a place in the tree: {result}");
        let mut atoms = Vec::new();
        named_in(&result["events"], &mut atoms);
        named.extend(atoms);
    }
    assert_eq!(
        named, keys,
        "the events name each atom of the tree, by its key"
    );

    // The preview answers for each atom of the tree, and names it as the
    // tree does: by its key and its paths, whole.
    let mut atoms = tool_names(&tree);
    let entries = value(&preview)["entries"]
        .as_array()
        .expect("entries is an array");
    let mut answered: Vec<Name> = entries
        .iter()
        .filter(|entry| entry["entry"] == "atom")
        .map(|entry| {
            let key = entry["key"].as_str().expect("an entry has its atom's key");
            let paths = entry["paths"].as_array().expect("and its atom's paths");
            let paths = paths
                .iter()
                .map(|path| path.as_str().expect("a path is a string").to_owned());
            (key.to_owned(), paths.collect())
        })
        .collect();
    assert!(
        entries.iter().any(|entry| entry["answer"] == "Change"),
        "the plan would change the machine: {run}"
    );
    // The tree lists its atoms in its own order, and the preview those
    // that would change ahead of the others.
    atoms.sort();
    answered.sort();
    assert_eq!(answered, atoms, "{run}");
}
