//! A run is told the name of the managed set it keeps on its machine, as
//! `--set`, and takes no other name for it.

use serde_json::Value;

use crate::harness::{SET, Scratch, declared, read_with, run_handed};

/// A plan that probes one directory under `target`.
fn probing_plan(target: &std::path::Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "made"
    params:
      state: "present"
      path: "{}/made"
"#,
        target.display()
    )
}

/// A run's set is told apart from another description's by its name
/// alone, so a worker handed none names `--set` and writes no stream, a
/// run that only parses among them.
#[test]
fn a_run_handed_no_set_is_refused_by_name() {
    let scratch = Scratch::new();
    let plan = probing_plan(&scratch.target());
    let dir = scratch.dir.path();
    let system: Value = serde_json::from_str(&declared()).expect("the facts are JSON");

    for args in [&["--parse-only"][..], &["--preview"][..], &["--yes"][..]] {
        let (code, stdout, stderr) = run_handed(dir, &plan, Some(&system), None, args);

        assert_eq!(code, Some(2), "{args:?}: {stderr}");
        assert_eq!(stdout, "", "{args:?}");
        assert!(
            stderr.contains("--set is not given, and every run takes it"),
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);

    // The same apply, handed a set, runs.
    let (code, _, stderr) = run_handed(dir, &plan, Some(&system), Some(SET), &["--yes"]);
    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(scratch.target_holds(), ["made"]);
}

/// A name that is not one word of an id's alphabet would be no one file's
/// name in the sets' directory: every run is refused it, with the name,
/// and writes no stream.
#[test]
fn a_run_handed_a_set_off_an_id_s_alphabet_is_refused_with_the_name() {
    let scratch = Scratch::new();
    let plan = probing_plan(&scratch.target());
    let dir = scratch.dir.path();
    let system: Value = serde_json::from_str(&declared()).expect("the facts are JSON");

    for name in ["../wormfarm", "Wormfarm", "worm.farm", ""] {
        for args in [&["--parse-only"][..], &["--preview"][..], &["--yes"][..]] {
            let (code, stdout, stderr) = run_handed(dir, &plan, Some(&system), Some(name), args);

            assert_eq!(code, Some(2), "{name:?} {args:?}: {stderr}");
            assert_eq!(stdout, "", "{name:?} {args:?}");
            assert!(
                stderr.contains(&format!("{name:?} is no set's name")),
                "{name:?} {args:?}: {stderr}"
            );
        }
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);
}

/// A read of the records is no run, and keeps no set: it takes no `--set`.
#[test]
fn a_read_of_the_records_takes_no_set() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();

    let (code, stdout, stderr) = read_with(dir, &["--list-runs", "--set", SET]);
    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "");
    assert!(stderr.contains("--set"), "{stderr}");
}
