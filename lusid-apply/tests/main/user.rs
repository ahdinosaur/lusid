//! The user a plan reads as `system.user` is the one the worker runs as.

use std::{fs, process::Command};

use tempfile::TempDir;

use crate::harness::run_worker_without_user;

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
