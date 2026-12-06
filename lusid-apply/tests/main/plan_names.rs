//! The worker names a plan file by its location within its `--root`,
//! whatever that directory is on its machine.

use std::fs;

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::harness::{run_refused_at, run_worker_at};

/// A plan whose one item has a mistake: no directory has the state
/// "presnt", on line 8 from column 14.
const MISTAKEN_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "directory"
    params:
      state: "presnt"
      path: "/tmp/never-made"
"#;

/// The dev and the remote way stage the plan's directory at its place in a
/// project directory of their machine, and start the worker with that
/// directory as its root and the plan file in it. The local way starts it
/// with the project where it is. Either way the plan file's name is its
/// place in the project.
#[test]
fn a_worker_started_as_each_way_in_starts_it_names_a_plan_error_s_file_by_its_place_in_the_project()
{
    for project in [
        "project",
        "var/lib/lusid/stage/project",
        "home/debian/project",
    ] {
        let dir = TempDir::new().expect("create the temp dir");
        let root = dir.path().join(project);
        let plan_path = root.join("plans/web.lusid");
        fs::create_dir_all(root.join("plans")).expect("create the plan's directory");
        fs::write(&plan_path, MISTAKEN_PLAN).expect("write the plan file");

        let run = run_worker_at(dir.path(), &root, &plan_path, &["--parse-only"]);

        assert_eq!(run.code, Some(1), "{project}: {run}");
        let ended = run.events.last().expect("a final event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Plan", "{project}: {run}");
        assert_eq!(error["file"], "plans/web.lusid", "{project}: {run}");
        assert_eq!(
            error["span"]["start"],
            json!({ "line": 8, "column": 14 }),
            "{project}: {run}"
        );
    }
}

/// The root and the plan may be spelled with a `.` or a `..`: the name
/// holds neither.
#[test]
fn a_root_and_a_plan_spelled_with_a_dot_and_a_dot_dot_give_the_same_name() {
    let dir = TempDir::new().expect("create the temp dir");
    let root = dir.path().join("project");
    fs::create_dir_all(root.join("plans")).expect("create the plan's directory");
    fs::write(root.join("plans/web.lusid"), MISTAKEN_PLAN).expect("write the plan file");

    let run = run_worker_at(
        dir.path(),
        &root.join("plans/.."),
        &root.join("./plans/../plans/web.lusid"),
        &["--parse-only"],
    );

    assert_eq!(run.code, Some(1), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["file"], "plans/web.lusid", "{run}");
}

/// A file's secret mark compares its source with the secrets directory by
/// their text, so the two are spelled by one rule: a project reached
/// through a symlink still has its secrets marked.
#[test]
fn a_file_sourced_from_the_secrets_of_a_project_reached_through_a_symlink_is_marked_secret() {
    let dir = TempDir::new().expect("create the temp dir");
    let real = dir.path().join("real");
    fs::create_dir_all(real.join("secrets")).expect("create the secrets directory");
    fs::write(real.join("secrets/token.txt"), "not a real token").expect("write the secret");
    let plan = format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "token"
    params:
      state: "sourced"
      source: "./secrets/token.txt"
      path: "{}"
"#,
        dir.path().join("never-made").display()
    );
    fs::write(real.join("plan.lusid"), plan).expect("write the plan file");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("create the symlink");

    for root in [&real, &link] {
        let run = run_worker_at(
            dir.path(),
            root,
            &root.join("plan.lusid"),
            &["--parse-only"],
        );

        assert_eq!(run.code, Some(0), "{}: {run}", root.display());
        let marks: Vec<String> = run
            .events
            .iter()
            .flat_map(|event| fields_named(event, "is_secret"))
            .map(Value::to_string)
            .collect();
        assert!(
            !marks.is_empty() && marks.iter().all(|mark| mark == "true"),
            "{}: every mark of the file says secret, {marks:?}: {run}",
            root.display()
        );
    }
}

/// Every value of the field `name` in `value`, with those nested in it.
fn fields_named<'a>(value: &'a Value, name: &str) -> Vec<&'a Value> {
    match value {
        Value::Object(fields) => fields
            .iter()
            .flat_map(|(key, value)| {
                let mut found = fields_named(value, name);
                if key == name {
                    found.push(value);
                }
                found
            })
            .collect(),
        Value::Array(items) => items
            .iter()
            .flat_map(|item| fields_named(item, name))
            .collect(),
        _ => Vec::new(),
    }
}

#[test]
fn a_plan_that_is_no_file_of_the_root_is_a_command_line_the_worker_refuses() {
    let dir = TempDir::new().expect("create the temp dir");
    let root = dir.path().join("project");
    fs::create_dir_all(&root).expect("create the project");
    let outside = dir.path().join("outside.lusid");
    fs::write(&outside, MISTAKEN_PLAN).expect("write the plan file");

    let (code, stdout, stderr) = run_refused_at(dir.path(), &root, &outside, &["--parse-only"]);

    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "", "the worker wrote no stream");
    assert!(
        stderr.contains("is no plan file of the project at")
            && stderr.contains("it is outside the project"),
        "{stderr}"
    );
}
