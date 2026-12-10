//! The probe of a podman container, run whole against a stub `podman`.
//! The stub exits as podman's manual says `exists` does, so these hold
//! what the probe makes of an exit code, and nothing of podman itself.

use serde_json::json;

use crate::{
    harness::{Run, Scratch, run_worker_with_podman},
    preview::{answer, change_set},
};

/// A `podman` that cannot reach its storage: every command that reads it
/// fails with 125, podman's code for an error of its own.
const COULD_NOT_LOOK: &str = "#!/bin/sh
echo 'Error: the storage cannot be read' >&2
exit 125
";

/// A `podman` on a machine that holds nothing: `exists` answers 1, and
/// every other command fails as podman does for a thing that is not there.
const NOTHING_THERE: &str = "#!/bin/sh
case \"$2\" in
  exists) exit 1 ;;
esac
echo \"Error: no such object: $3\" >&2
exit 125
";

const CONTAINER_ABSENT: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/podman"
    id: "redis"
    params:
      state: "absent"
      name: "redis"
"#;

fn preview(plan: &str, podman: &str) -> Run {
    let scratch = Scratch::where_a_program_runs();
    run_worker_with_podman(scratch.dir.path(), plan, &["--preview"], podman)
}

/// The probe of the atom `key` failed, and gave no state to read a
/// change from: the preview's change set answers failed for it, and the
/// run ended as failed, naming it.
fn assert_probe_failed(run: &Run, key: &str) {
    assert_eq!(run.code, Some(1), "{run}");
    let failed = &answer(change_set(run), key)["answer"]["Failed"];
    assert!(failed["error"].is_string(), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Probes", "{run}");
    assert_eq!(error["atoms"], json!([key]), "{run}");
}

/// The item wants the container gone. A probe that read podman's failure
/// as "not there" would report no change.
#[test]
fn a_podman_probe_that_could_not_look_fails_and_gives_no_state() {
    let run = preview(CONTAINER_ABSENT, COULD_NOT_LOOK);

    assert_probe_failed(&run, "podman@user:redis");
    let message = failure_message(&run);
    assert!(
        message.contains("the storage cannot be read"),
        "the error holds what podman said: {run}"
    );
}

#[test]
fn a_podman_container_that_is_not_there_is_an_answer() {
    let run = preview(CONTAINER_ABSENT, NOTHING_THERE);

    assert_eq!(run.code, Some(0), "{run}");
    let answer = answer(change_set(&run), "podman@user:redis");
    assert_eq!(answer["answer"], json!({"NoChange": {}}), "{run}");
}

/// The message of the error `run` ended with.
fn failure_message(run: &Run) -> &str {
    run.events.last().expect("a final event")["RunEnded"]["Failed"]["error"]["message"]
        .as_str()
        .expect("the error's message")
}
