//! The probes that run a program under `sudo: true`, each run whole
//! against a stub `sudo`. The stub exits as `sudo(8)` says `sudo` does, so
//! these hold what a probe makes of an ending under `sudo`, and nothing of
//! `sudo` itself. No test here has root.

use serde_json::json;

use crate::{
    harness::{Run, Scratch, run_worker_with_programs},
    preview::{answer, change_set},
};

/// A `sudo` that refuses: it starts nothing and exits 1, as `sudo -n` does
/// where a password is required or its policy says no.
const REFUSES: &str = "#!/bin/sh\necho 'sudo: a password is required' >&2\nexit 1\n";

/// A `sudo` that grants: it drops its `-n` and runs the command, whose
/// exit is then its own. A command that is not on `PATH` is `sudo`'s own
/// failure, 1.
pub(crate) const GRANTS: &str = "#!/bin/sh
shift
command -v -- \"$1\" >/dev/null 2>&1 || { echo \"sudo: $1: command not found\" >&2; exit 1; }
exec \"$@\"
";

/// A `sudo` that grants on a machine where root's `PATH` holds `sh` and
/// nothing else, so no `podman`, whatever this machine holds.
const GRANTS_WHERE_ROOT_HAS_ONLY_SH: &str = "#!/bin/sh
shift
sh=$(command -v sh)
PATH=/lusid-test-no-such-dir
export PATH
[ \"$1\" = sh ] || { echo \"sudo: $1: command not found\" >&2; exit 1; }
shift
exec \"$sh\" \"$@\"
";

/// A `podman` on a machine that holds nothing: `exists` answers 1, and
/// every other command fails as podman does for a thing that is not there.
/// It is podman 5.4.2, which a compose project's probe asks first.
const NOTHING_THERE: &str = "#!/bin/sh
if [ \"$1\" = --version ]; then echo 'podman version 5.4.2'; exit 0; fi
case \"$2\" in
  exists) exit 1 ;;
esac
echo \"Error: no such object: $3\" >&2
exit 125
";

/// An item that will change, so that an atom which requires it has
/// something still to be applied in a preview.
const FIRST: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "first"
    params:
      status: "install"
      is_installed: "false"
      install: "true"
"#;

const PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
"#;

/// A `command` under `sudo: true` that wants its thing gone, so a probe
/// that read a failure as "not installed" would report no change.
fn command_uninstall(is_installed: &str) -> String {
    format!(
        r#"  - module: "@resource/command"
    id: "tool"
    params:
      status: "uninstall"
      is_installed: "{is_installed}"
      uninstall: "true"
      sudo: true
"#
    )
}

/// Root's container, wanted gone.
const CONTAINER_ABSENT: &str = r#"  - module: "@resource/podman"
    id: "redis"
    params:
      state: "absent"
      name: "redis"
      sudo: true
"#;

/// Root's compose project, wanted gone.
const PROJECT_ABSENT: &str = r#"  - module: "@resource/podman-compose"
    id: "app"
    params:
      state: "absent"
      project: "app"
      sudo: true
"#;

const COMMAND: &str = "command:tool";
const CONTAINER: &str = "podman:redis";
const PROJECT: &str = "podman-compose:app";

/// Preview a plan of the one `item`, on a machine that holds `programs`.
fn preview(item: &str, programs: &[(&str, &str)]) -> Run {
    let scratch = Scratch::where_a_program_runs();
    let plan = format!("{PLAN}{item}");
    run_worker_with_programs(scratch.dir.path(), &plan, &["--preview"], programs)
}

/// Preview a plan of [`FIRST`] and then `item`, which requires it.
fn preview_after_a_change(item: &str, programs: &[(&str, &str)]) -> Run {
    let scratch = Scratch::where_a_program_runs();
    let plan = format!("{FIRST}{item}    requires: [\"first\"]\n");
    run_worker_with_programs(scratch.dir.path(), &plan, &["--preview"], programs)
}

/// The run failed in the probe of the atom `key`, and sent no change set:
/// the probe gave no state to read a change from.
fn assert_probe_failed(run: &Run, key: &str) {
    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.events_named("ChangeSet").len(), 0, "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Probe", "{run}");
    assert_eq!(error["atom"], key, "{run}");
}

/// The atom `key` cannot be probed yet: it is unknown where something it
/// requires is still to be applied, and its probe has failed where nothing
/// is. Either way the probe gave no state.
fn assert_cannot_be_probed_yet(item: &str, key: &str, programs: &[(&str, &str)]) {
    let run = preview_after_a_change(item, programs);
    assert_eq!(run.code, Some(0), "{run}");
    let unknown = answer(change_set(&run), key);
    assert_eq!(unknown["answer"], json!({"Unknown": {}}), "{run}");

    assert_probe_failed(&preview(item, programs), key);
}

/// The probe failed, and its error holds what `sudo` said.
fn assert_sudo_refused(item: &str, key: &str, programs: &[(&str, &str)]) {
    for run in [
        preview(item, programs),
        preview_after_a_change(item, programs),
    ] {
        assert_probe_failed(&run, key);
        let message =
            run.events.last().expect("a final event")["RunEnded"]["Failed"]["error"]["message"]
                .as_str()
                .expect("the error's message");
        assert!(
            message.contains("a password is required"),
            "the error holds what sudo said: {run}"
        );
    }
}

#[test]
fn a_command_probe_under_sudo_that_sudo_refuses_fails_and_gives_no_state() {
    assert_sudo_refused(&command_uninstall("true"), COMMAND, &[("sudo", REFUSES)]);
}

#[test]
fn a_podman_probe_under_sudo_that_sudo_refuses_fails_and_gives_no_state() {
    let programs = [("sudo", REFUSES), ("podman", NOTHING_THERE)];
    assert_sudo_refused(CONTAINER_ABSENT, CONTAINER, &programs);
}

#[test]
fn a_podman_compose_probe_under_sudo_that_sudo_refuses_fails_and_gives_no_state() {
    let programs = [("sudo", REFUSES), ("podman", NOTHING_THERE)];
    assert_sudo_refused(PROJECT_ABSENT, PROJECT, &programs);
}

#[test]
fn a_command_whose_program_is_not_there_under_sudo_cannot_be_probed_yet_and_gives_no_state() {
    let item = command_uninstall("lusid-test-no-such-program");
    assert_cannot_be_probed_yet(&item, COMMAND, &[("sudo", GRANTS)]);
}

#[test]
fn a_podman_container_whose_podman_is_not_there_under_sudo_cannot_be_probed_yet_and_gives_no_state()
{
    let programs = [("sudo", GRANTS_WHERE_ROOT_HAS_ONLY_SH)];
    assert_cannot_be_probed_yet(CONTAINER_ABSENT, CONTAINER, &programs);
}

#[test]
fn a_podman_compose_project_whose_podman_is_not_there_under_sudo_cannot_be_probed_yet_and_gives_no_state()
 {
    let programs = [("sudo", GRANTS_WHERE_ROOT_HAS_ONLY_SH)];
    assert_cannot_be_probed_yet(PROJECT_ABSENT, PROJECT, &programs);
}

/// `false` exits 1, which is `sudo`'s own code too: it ran, so its 1 is
/// the answer. The item wants the thing gone, and it is. `true` ran too,
/// and the same item would then change.
#[test]
fn an_is_installed_that_ran_under_sudo_and_exited_non_zero_is_an_answer() {
    let run = preview(&command_uninstall("false"), &[("sudo", GRANTS)]);
    assert_eq!(run.code, Some(0), "{run}");
    let not_installed = answer(change_set(&run), COMMAND);
    assert_eq!(not_installed["answer"], json!({"NoChange": {}}), "{run}");

    let run = preview(&command_uninstall("true"), &[("sudo", GRANTS)]);
    assert_eq!(run.code, Some(0), "{run}");
    let installed = answer(change_set(&run), COMMAND);
    assert_eq!(installed["answer"]["Change"]["kind"], "Removed", "{run}");
}

#[test]
fn a_podman_container_that_podman_said_under_sudo_is_not_there_is_an_answer() {
    let programs = [("sudo", GRANTS), ("podman", NOTHING_THERE)];
    let run = preview(CONTAINER_ABSENT, &programs);

    assert_eq!(run.code, Some(0), "{run}");
    let answer = answer(change_set(&run), CONTAINER);
    assert_eq!(answer["answer"], json!({"NoChange": {}}), "{run}");
}

#[test]
fn a_podman_compose_project_that_podman_said_under_sudo_is_not_there_is_an_answer() {
    let programs = [("sudo", GRANTS), ("podman", NOTHING_THERE)];
    let run = preview(PROJECT_ABSENT, &programs);

    assert_eq!(run.code, Some(0), "{run}");
    let answer = answer(change_set(&run), PROJECT);
    assert_eq!(answer["answer"], json!({"NoChange": {}}), "{run}");
}
