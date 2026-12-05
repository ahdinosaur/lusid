//! An entry of `requires` may name an atom's key, wherever in the tree the
//! atom is declared, beside the `id` of an item of the same plan file. The
//! item then waits on that atom, and a selection of the item pulls it in.

use std::{collections::BTreeMap, fs};

use lusid_apply_stdio::{AppUpdate, RunEnding, RunErrorKind};

use crate::approved_apply::holds;
use crate::harness::{MACHINE, Run, ScratchProject, ending, events};
use crate::selection::{key, probed};

const NOTHING: [&str; 0] = [];

/// A project whose target is an empty directory, and whose plan holds,
/// all under it:
///
/// - `web`, a call of a nested plan: `web/root`, the directory `web`, and
///   `web/index`, the file `web/index`, which requires `root`, the `id`
///   of the item beside it;
/// - `page`, the file `web/page`, which requires `requires`, with the
///   target's own path for each `{target}` in it. It stands in the root
///   plan, where no item beside it declares the directory.
/// - `apart`, the file `apart`, which nothing requires.
fn project_whose_page_requires(requires: &str) -> ScratchProject {
    let project = ScratchProject::new();
    fs::create_dir(project.target()).expect("make the scratch target");
    let target = project.target().display().to_string();
    let requires = requires.replace("{target}", &target);
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "page"
    params:
      state: "present"
      path: "{target}/web/page"
    requires: ["{requires}"]
  - module: "@resource/file"
    id: "apart"
    params:
      state: "present"
      path: "{target}/apart"
  - module: "./web.lusid"
    id: "web"
"#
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
      path: "{target}/web"
  - module: "@resource/file"
    id: "index"
    params:
      state: "present"
      path: "{target}/web/index"
    requires: ["root"]
"#
        ),
    );
    project
}

/// The project in which `page` requires the key of the directory `web`,
/// which the nested plan declares.
fn project_whose_page_requires_the_directory_s_key() -> ScratchProject {
    project_whose_page_requires("directory:{target}/web")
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

/// `root` is an `id` of the nested plan's file. From the root plan it is
/// no sibling's, so an entry that names it is refused as it was: by its
/// `id`, a key apart.
#[test]
fn an_id_of_another_plan_file_is_still_no_sibling_s() {
    let project = project_whose_page_requires("root");

    let run = project.lusid(&["apply", MACHINE, "--yes", "--json"]);

    assert_eq!(run.code, Some(1), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run ended failed: {run}");
    };
    assert_eq!(error.kind, RunErrorKind::Dependencies, "{run}");
    assert!(error.message.contains("path = root"), "{run}");
    assert_eq!(probed(&run), NOTHING, "{run}");
    assert_eq!(holds(&project.target()), NOTHING, "{run}");
}

#[test]
fn a_key_no_atom_has_ends_the_run_with_an_error_that_names_the_key() {
    let project = project_whose_page_requires("directory:{target}/nowhere");
    let nowhere = key(&project, "directory", "nowhere");

    let run = project.lusid(&["apply", MACHINE, "--yes", "--json"]);

    // The kind and the code of an entry that names an `id` no sibling has.
    assert_eq!(run.code, Some(1), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run ended failed: {run}");
    };
    assert_eq!(error.kind, RunErrorKind::Dependencies, "{run}");
    assert!(error.message.contains(&nowhere), "{run}");
    assert_eq!(probed(&run), NOTHING, "{run}");
    assert_eq!(holds(&project.target()), NOTHING, "{run}");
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
