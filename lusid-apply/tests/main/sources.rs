//! What a run writes of a source names it by its place in the project, so
//! a change set holds between two starts: each start of a run in a dev VM
//! or over SSH stages its own copy of the project, in a directory of its
//! own.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::harness::{Machine, Run, Scratch};
use crate::preview::change_set;

/// A plan whose every item reads a source of the project and manages a
/// thing under `target`: a `sourced` file whose change fires a handler,
/// which makes the file `fired`, a `sourced` directory, and a `linked`
/// file and directory.
fn sources_plan(target: &Path) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: "./files/motd"
      path: "{target}/motd"
    on_change:
      - module: "@operation/command"
        params:
          command: "touch {target}/fired"
  - module: "@resource/directory"
    id: "site"
    params:
      state: "sourced"
      source: "./files/site"
      path: "{target}/site"
  - module: "@resource/file"
    id: "motd-link"
    params:
      state: "linked"
      source: "./files/motd"
      path: "{target}/motd-link"
  - module: "@resource/directory"
    id: "site-link"
    params:
      state: "linked"
      source: "./files/site"
      path: "{target}/site-link"
"#
    )
}

/// A plan of one `sourced` file under `target`.
fn sourced_file_plan(target: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: "./files/motd"
      path: "{}/motd"
"#,
        target.display()
    )
}

/// A plan of one `sourced` file under `target`, whose change fires a
/// handler that reads a compose file of the project. A preview shows the
/// handler and runs nothing of it.
fn compose_handler_plan(target: &Path) -> String {
    format!(
        r#"{}    on_change:
      - module: "@operation/podman-compose"
        params:
          action: "pull"
          project: "site"
          files: ["./files/compose.yaml"]
"#,
        sourced_file_plan(target)
    )
}

impl Machine {
    /// Stage a run under the name `start` as [`stage`](Self::stage) does,
    /// with the sources the plans here read at their places in the
    /// project. So two starts hold two copies of one project.
    fn stage_with_sources(&self, start: &str, plan: &str) -> PathBuf {
        let staged = self.stage(start, plan);
        let files = staged.join("project").join("files");
        fs::create_dir_all(files.join("site")).expect("stage the source directory");
        fs::write(files.join("motd"), "hello\n").expect("stage the source file");
        fs::write(files.join("compose.yaml"), "services: {}\n").expect("stage the compose file");
        fs::write(files.join("site").join("index.html"), "<p>hi</p>\n")
            .expect("stage a file of the source directory");
        staged
    }

    /// Preview `plan` from a copy of the project staged for the run
    /// `start`. Panics unless it succeeded.
    fn preview_from(&self, start: &str, plan: &str) -> Run {
        self.stage_with_sources(start, plan);
        let run = self.run(start, &["--preview"]);
        assert_eq!(run.code, Some(0), "{run}");
        run
    }

    /// Apply `plan` from a copy of the project staged for the run `start`,
    /// held to `approved`, which is staged for it as a way in stages a
    /// change set.
    fn apply_from(&self, start: &str, plan: &str, approved: &Value) -> Run {
        let staged = self.stage_with_sources(start, plan);
        let change_set = staged.join("change-set.json");
        fs::write(&change_set, approved.to_string()).expect("stage the change set");
        self.run(start, &["--change-set", &change_set.to_string_lossy()])
    }
}

#[test]
fn an_apply_from_a_second_copy_of_a_project_applies_the_change_set_a_preview_of_the_first_gave_for_a_sourced_file()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = sourced_file_plan(&scratch.target());

    let preview = machine.preview_from("first", &plan);
    let run = machine.apply_from("second", &plan, change_set(&preview));

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        fs::read_to_string(scratch.target().join("motd")).expect("read the file written"),
        "hello\n",
        "{run}"
    );
}

#[test]
fn an_apply_from_a_second_copy_applies_the_approved_change_set_for_a_sourced_directory_for_linked_items_and_for_an_item_whose_on_change_fires()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let target = scratch.target();
    let plan = sources_plan(&target);

    let preview = machine.preview_from("first", &plan);
    let approved = change_set(&preview);
    let handlers = approved["handlers"].as_array().expect("a list of handlers");
    assert_eq!(handlers.len(), 1, "the file's change fires one: {preview}");
    let run = machine.apply_from("second", &plan, approved);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        scratch.target_holds(),
        ["fired", "motd", "motd-link", "site", "site-link"],
        "{run}"
    );
    assert_eq!(
        fs::read_to_string(target.join("site").join("index.html"))
            .expect("read a file of the directory written"),
        "<p>hi</p>\n",
        "{run}"
    );
}

#[test]
fn two_previews_of_one_project_from_two_directories_give_one_digest() {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = sources_plan(&scratch.target());

    let first = machine.preview_from("first", &plan);
    let second = machine.preview_from("second", &plan);

    let first = change_set(&first);
    assert!(first["digest"].is_string(), "{first}");
    assert_eq!(first["digest"], change_set(&second)["digest"]);
    assert_eq!(first, change_set(&second));
}

#[test]
fn no_value_of_a_preview_s_change_set_and_no_event_of_its_stream_holds_the_directory_its_project_stood_in()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = sources_plan(&scratch.target());

    let preview = machine.preview_from("first", &plan);

    // Every source of the plan is in the change set, by its name.
    let written = change_set(&preview).to_string();
    assert!(written.contains("files/motd"), "{written}");
    assert!(written.contains("files/site"), "{written}");
    // The project stood under the stage, in the directory of its one
    // start, and nothing else of this test did.
    let stage = scratch.dir.path().join("stage");
    let stage = stage.to_string_lossy();
    assert!(!written.contains(&*stage), "{written}");
    assert!(!preview.stdout.contains(&*stage), "{preview}");
}

#[test]
fn no_event_of_an_apply_s_stream_holds_the_directory_its_project_stood_in() {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = sources_plan(&scratch.target());

    machine.stage_with_sources("first", &plan);
    let run = machine.run("first", &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    // The ask of the epoch shows each change in a line, and the apply's
    // events hold each operation it ran, the copies and the links.
    assert_eq!(run.events_named("EpochReady").len(), 1, "{run}");
    assert!(run.stdout.contains("files/motd"), "{run}");
    let stage = scratch.dir.path().join("stage");
    assert!(!run.stdout.contains(&*stage.to_string_lossy()), "{run}");
}

#[test]
fn a_handler_s_operation_names_what_it_reads_by_its_place_in_the_project_in_two_previews_from_two_directories()
 {
    let scratch = Scratch::where_a_program_runs();
    let machine = Machine::in_dir(scratch.dir.path());
    let plan = compose_handler_plan(&scratch.target());

    let first = machine.preview_from("first", &plan);
    let second = machine.preview_from("second", &plan);

    let handlers = &change_set(&first)["handlers"];
    assert_eq!(
        handlers[0]["operations"],
        json!([{ "PodmanCompose": { "Pull": {
            "project": "site",
            "files": [{ "InProject": "files/compose.yaml" }],
            "working_dir": { "InProject": "files" },
        } } }]),
        "{first}"
    );
    assert_eq!(handlers, &change_set(&second)["handlers"]);
    assert_eq!(change_set(&first)["digest"], change_set(&second)["digest"]);
}
