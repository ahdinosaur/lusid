//! Who owns what a `sourced` item writes where the item names no owner:
//! the user the worker runs as, whoever owns the source. A run in a dev
//! VM, over SSH or into a root reads a copy of the project that another
//! user may have staged, and a worker who is root may give a file away.
//!
//! Each test here runs `lusid` as root, so that its worker could give the
//! file to the source's owner ([`ScratchProject::lusid_as_root`]).

use std::{fs, os::unix::fs::MetadataExt, path::Path};

use crate::harness::{MACHINE, ScratchProject, this_user_and_group};

/// The owner of `path`, as its user's and its group's id.
fn owner_of(path: &Path) -> (u32, u32) {
    let metadata = fs::metadata(path).expect("read the metadata");
    (metadata.uid(), metadata.gid())
}

/// A plan with one `sourced` item of `module`, from `source` in the
/// project to `path`, that names no owner and no mode.
fn sourced_plan(module: &str, source: &str, path: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/{module}"
    id: "sourced"
    params:
      state: "sourced"
      source: "./{source}"
      path: "{}"
"#,
        path.display()
    )
}

#[test]
fn a_worker_who_may_give_files_away_writes_a_sourced_file_with_no_owner_named_as_its_own_user_s_from_a_source_another_user_owns()
 {
    let project = ScratchProject::new();
    project.write_source("motd", "hello\n");
    project.write_plan(&sourced_plan("file", "motd", &project.target()));
    let source = project.project_dir().join("motd");
    let _given = project.give_to_another_user("motd");
    // To the test, the worker's user is the test's own: root in a user
    // namespace is the user who made the namespace.
    let worker = this_user_and_group();
    assert_ne!(owner_of(&source).0, worker.0, "the source is another's");
    assert_ne!(owner_of(&source).1, worker.1, "the source is another's");

    let run = project.lusid_as_root(&["--no-tui", "apply", MACHINE, "-y"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(fs::read_to_string(project.target()).unwrap(), "hello\n");
    assert_eq!(owner_of(&project.target()), worker, "{run}");
}

#[test]
fn a_worker_who_may_give_files_away_writes_a_sourced_directory_with_no_owner_named_as_its_own_user_s_from_a_source_another_user_owns()
 {
    let project = ScratchProject::new();
    project.write_at("tree/nested/inner", "hello\n");
    project.write_plan(&sourced_plan("directory", "tree", &project.target()));
    let source = project.project_dir().join("tree");
    let _given = project.give_to_another_user("tree");
    let worker = this_user_and_group();
    for held in ["", "nested", "nested/inner"] {
        let (user, group) = owner_of(&source.join(held));
        assert_ne!(user, worker.0, "{held:?} is another's");
        assert_ne!(group, worker.1, "{held:?} is another's");
    }

    let run = project.lusid_as_root(&["--no-tui", "apply", MACHINE, "-y"]);

    assert_eq!(run.code, Some(0), "{run}");
    for held in ["", "nested", "nested/inner"] {
        let made = project.target().join(held);
        assert_eq!(owner_of(&made), worker, "{held:?}: {run}");
    }
}
