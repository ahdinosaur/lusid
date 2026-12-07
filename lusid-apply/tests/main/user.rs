//! The user a plan reads as `system.user` is the one the worker runs as.

use std::{fs, process::Command};

use serde_json::json;
use tempfile::TempDir;

use crate::harness::{run_worker_with_home, run_worker_without_user};

/// A `HOME` that is empty, or no absolute path, ends a parse as a run with
/// no home ends, by a final event that names `HOME` and its value, though
/// no directory of lusid's is read from it. Every run reads the user's
/// home, whether its plan reads it or not: this plan does, as one that
/// writes under it does.
#[test]
fn a_home_that_is_empty_or_relative_ends_a_parse_by_naming_home() {
    let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "config"
    params:
      state: "present"
      path: system.user.home + "/.config"
"#;
    for home in ["", "rel/home"] {
        let dir = TempDir::new().expect("create the temp dir");

        let run = run_worker_with_home(dir.path(), plan, &["--parse-only"], home);

        assert_eq!(run.code, Some(2), "{home:?}: {run}");
        let ended = run.events.last().expect("a run ends with an event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], json!("Environment"), "{home:?}: {run}");
        let message = error["message"].as_str().expect("an error has a message");
        assert!(
            message.contains(&format!("HOME is {home:?}")),
            "{home:?}: {run}"
        );
    }
}

/// The worker started with no `USER`, as a system unit starts a process
/// with no login session, names its user by the real uid. The plan makes
/// a directory named for `system.user.name`, which says what it read.
#[test]
fn with_no_user_in_the_environment_the_user_s_name_is_the_real_uid_s() {
    let dir = TempDir::new().expect("create the temp dir");
    let target = dir.path().join("target");
    fs::create_dir(&target).expect("create the target");
    let plan = format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "directory"
    params:
      state: "present"
      path: "{}/" + system.user.name
"#,
        target.display()
    );

    let run = run_worker_without_user(dir.path(), &plan, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    let id = Command::new("id")
        .arg("-un")
        .output()
        .expect("run `id -un`");
    assert!(id.status.success(), "`id -un` failed: {id:?}");
    let name = String::from_utf8(id.stdout).expect("a user's name is UTF-8");
    let made: Vec<_> = fs::read_dir(&target)
        .unwrap_or_else(|error| panic!("the plan made no directory in the target: {error}\n{run}"))
        .map(|entry| entry.expect("read the target").file_name())
        .collect();
    assert_eq!(made, [name.trim_end()], "{run}");
}
