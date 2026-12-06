//! A machine with no CA certificates runs a plan that fetches nothing.

use std::fs;

use tempfile::TempDir;

use crate::harness::run_worker_with_no_ca_certificates;

/// The worker builds no HTTP client until an item fetches, and reqwest
/// fails to build one where there are no certificates to trust.
#[test]
fn a_plan_that_fetches_nothing_runs_on_a_machine_with_no_ca_certificates() {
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
      path: "{}/made"
"#,
        target.display()
    );

    let run = run_worker_with_no_ca_certificates(dir.path(), &plan, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(target.join("made").is_dir(), "{run}");
}
