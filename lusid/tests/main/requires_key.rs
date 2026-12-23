//! An entry of `requires` may name an atom's key, wherever in the tree the
//! atom is declared, beside the `id` of an item of the same plan file. The
//! item then waits on that atom, and a selection of the item pulls it in.

use std::{collections::BTreeMap, fs};

use lusid_apply_stdio::{AppUpdate, RunEnding, RunErrorKind};

use crate::approved_apply::holds;
use crate::harness::{MACHINE, Run, ScratchProject, ending, events, in_a_plan, text_in_a_plan};
use crate::selection::{key, probed, under_target};

const NOTHING: [&str; 0] = [];

/// A project whose target is an empty directory, and whose plan holds,
/// all under it:
///
/// - `web`, a call of a nested plan: `web/root`, the directory `web`, and
///   `web/index`, the file `web/index`, which requires `root`, the `id`
///   of the item beside it;
/// - `page`, the file `web/page`, whose `field` holds the one entry that
///   `entry` gives for the project. It stands in the root plan, where no
///   item beside it declares the directory.
/// - `apart`, the file `apart`, which nothing requires.
fn project_whose_page_has(
    field: &str,
    entry: impl FnOnce(&ScratchProject) -> String,
) -> ScratchProject {
    let project = ScratchProject::new();
    fs::create_dir(project.target()).expect("make the scratch target");
    let path = |name: &str| in_a_plan(&under_target(&project, name));
    let entry = text_in_a_plan(&entry(&project));
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "page"
    params:
      state: "present"
      path: {page}
    {field}: [{entry}]
  - module: "@resource/file"
    id: "apart"
    params:
      state: "present"
      path: {apart}
  - module: "./web.lusid"
    id: "web"
"#,
        page = path("web/page"),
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

/// The project in which `page` requires `requires`.
fn project_whose_page_requires(requires: &str) -> ScratchProject {
    project_whose_page_has("requires", |_| requires.to_owned())
}

/// The project in which `page` requires the key of the directory `name`
/// under the target.
fn project_whose_page_requires_the_key_of(name: &str) -> ScratchProject {
    project_whose_page_has("requires", |project| key(project, "directory", name))
}

/// The project in which `page` requires the key of the directory `web`,
/// which the nested plan declares.
fn project_whose_page_requires_the_directory_s_key() -> ScratchProject {
    project_whose_page_requires_the_key_of("web")
}

/// The epoch of each atom of `run`, counted from 0, by the atom's key.
fn epochs(run: &Run) -> BTreeMap<String, usize> {
    let atom_epoch = events(run)
        .into_iter()
        .find_map(|event| match event {
            AppUpdate::PipelineInfo { atom_epoch, .. } => Some(atom_epoch),
            _ => None,
        })
        .unwrap_or_else(|| panic!("the run sent its epochs: {run}"));
    atom_epoch
        .into_iter()
        .map(|(atom, epoch)| (atom.to_string(), epoch))
        .collect()
}

#[test]
fn an_item_that_requires_a_key_another_plan_file_declares_is_applied_in_a_later_epoch_than_that_key_s_atom()
 {
    let project = project_whose_page_requires_the_directory_s_key();
    let target = project.target();

    let run = project.lusid(&["apply", MACHINE, "--yes", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let epochs = epochs(&run);
    let directory = epochs[&key(&project, "directory", "web")];
    let page = epochs[&key(&project, "file", "web/page")];
    assert!(
        page > directory,
        "the page, in epoch {page}, waits on the directory, in epoch {directory}: {run}"
    );
    // The page was written into the directory, which was there by then.
    assert_eq!(holds(&target.join("web")), ["index", "page"], "{run}");
}

/// No entry here is a key: `page` names `apart`, the item beside it, and
/// `index` names `root`, the item beside it in the nested plan.
#[test]
fn an_entry_that_names_a_sibling_s_id_orders_as_before() {
    let project = project_whose_page_requires("apart");

    let run = project.lusid(&["apply", MACHINE, "--yes", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        epochs(&run),
        BTreeMap::from([
            (key(&project, "directory", "web"), 0),
            (key(&project, "file", "apart"), 0),
            (key(&project, "file", "web/index"), 1),
            (key(&project, "file", "web/page"), 1),
        ]),
        "{run}"
    );
}

/// The message of a run of `project` that an entry of `page` that names
/// nothing ended: a dependency error, with code 1, before any probe.
fn message_of_a_run_refused_for_an_entry(project: &ScratchProject) -> String {
    let run = project.lusid(&["apply", MACHINE, "--yes", "--json"]);

    assert_eq!(run.code, Some(1), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run ended failed: {run}");
    };
    assert_eq!(error.kind, RunErrorKind::Dependencies, "{run}");
    assert_eq!(probed(&run), NOTHING, "{run}");
    assert_eq!(holds(&project.target()), NOTHING, "{run}");
    error.message
}

/// `root` is an `id` of the nested plan's file. From the root plan it is
/// no sibling's, so an entry that names it is refused by its `id`, a key
/// apart. The message names it as written, and the item that holds it.
#[test]
fn an_id_no_item_beside_this_one_has_ends_the_run_with_the_entry_as_written_and_its_item() {
    let project = project_whose_page_requires("root");

    let message = message_of_a_run_refused_for_an_entry(&project);

    assert_eq!(
        message,
        "the entry root of the 'requires' of page in plan.lusid names nothing: \
         no item beside page has that id"
    );
}

#[test]
fn a_key_no_atom_has_ends_the_run_with_the_entry_as_written_and_its_item() {
    let project = project_whose_page_requires_the_key_of("nowhere");
    let nowhere = key(&project, "directory", "nowhere");

    let message = message_of_a_run_refused_for_an_entry(&project);

    // The plan holds directories, so no list of types.
    assert_eq!(
        message,
        format!(
            "the entry {nowhere} of the 'requires' of page in plan.lusid names nothing: \
             no atom has that key"
        )
    );
    assert!(!message.contains("Key("), "{message}");
}

#[test]
fn a_required_by_entry_that_names_nothing_ends_the_run_with_the_entry_as_written_and_its_item() {
    let project = project_whose_page_has("required_by", |_| "ghost".to_owned());

    let message = message_of_a_run_refused_for_an_entry(&project);

    assert_eq!(
        message,
        "the entry ghost of the 'required_by' of page in plan.lusid names nothing: \
         no item beside page has that id"
    );
}

#[test]
fn a_key_of_a_type_no_atom_has_ends_the_run_with_the_types_the_plan_holds() {
    let project = project_whose_page_requires("apt:ngnix");

    let message = message_of_a_run_refused_for_an_entry(&project);

    assert_eq!(
        message,
        "the entry apt:ngnix of the 'requires' of page in plan.lusid names nothing: \
         no atom has that key, and the plan holds none of the type apt, only of directory, file"
    );
}

#[test]
fn a_selection_of_an_item_that_requires_a_key_pulls_that_key_s_atom_in() {
    let project = project_whose_page_requires_the_directory_s_key();
    let target = project.target();

    let run = project.lusid(&["apply", MACHINE, "--yes", "--select", "page", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    // `page`, and the directory its `requires` names by key. `index`
    // stands beside the directory and is left out, as `apart` is.
    assert_eq!(
        probed(&run),
        [
            key(&project, "directory", "web"),
            key(&project, "file", "web/page")
        ],
        "{run}"
    );
    assert_eq!(holds(&target), ["web"], "{run}");
    assert_eq!(holds(&target.join("web")), ["page"], "{run}");
}
