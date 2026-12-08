//! The probes of a podman container and of a compose project, each run
//! whole against a stub `podman`. The stub exits as podman's manual says
//! `exists` does, so these hold what the probe makes of an exit code, and
//! nothing of podman itself.
//!
//! A compose project's probe asks `podman --version` before anything
//! else, so each stub here opens by answering it, as the podman the
//! marker's commands were run on, 5.4.2, unless its test is of the
//! version ([`podman_of_version`]).

use std::fs;

use serde_json::{Value, json};

use lusid_apply_stdio::{AppUpdate, Sequenced};

use crate::{
    harness::{Run, Scratch, run_worker_with_podman, run_worker_with_programs, within_budget},
    preview::{answer, change_set},
};

/// A `podman` that cannot reach its storage: every command that reads it
/// fails with 125, podman's code for an error of its own.
const COULD_NOT_LOOK: &str = "#!/bin/sh
if [ \"$1\" = --version ]; then echo 'podman version 5.4.2'; exit 0; fi
echo 'Error: the storage cannot be read' >&2
exit 125
";

/// A `podman` on a machine that holds nothing: `exists` answers 1, and
/// every other command fails as podman does for a thing that is not there.
const NOTHING_THERE: &str = "#!/bin/sh
if [ \"$1\" = --version ]; then echo 'podman version 5.4.2'; exit 0; fi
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

const PROJECT_ABSENT: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/podman-compose"
    id: "app"
    params:
      state: "absent"
      project: "app"
"#;

fn preview(plan: &str, podman: &str) -> Run {
    let scratch = Scratch::where_a_program_runs();
    run_worker_with_podman(scratch.dir.path(), plan, &["--preview"], podman)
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

#[test]
fn a_podman_compose_probe_that_could_not_look_fails_and_gives_no_state() {
    let run = preview(PROJECT_ABSENT, COULD_NOT_LOOK);

    assert_probe_failed(&run, "podman-compose@user:app");
}

#[test]
fn a_podman_compose_project_that_is_not_there_is_an_answer() {
    let run = preview(PROJECT_ABSENT, NOTHING_THERE);

    assert_eq!(run.code, Some(0), "{run}");
    let answer = answer(change_set(&run), "podman-compose@user:app");
    assert_eq!(answer["answer"], json!({"NoChange": {}}), "{run}");
}

/// A compose project with an env file, wanted up.
const PROJECT_WITH_AN_ENV_FILE: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/podman-compose"
    id: "app"
    params:
      state: "present"
      project: "app"
      files: ["./compose.yaml"]
      env_file: "./app.env"
"#;

/// The one compose file of [`PROJECT_WITH_AN_ENV_FILE`].
const COMPOSE_FILE: &str = "services: {}\n";

/// An env file that holds a secret short enough to guess.
const ENV_FILE: &str = "PIN=4827\n";

/// Another env file of [`ENV_FILE`]'s length.
const OTHER_ENV_FILE: &str = "PIN=9310\n";

/// The marker of the project with [`ENV_FILE`], worked out apart from
/// lusid: the SHA-256 of `v1`, a zero byte, `app`, three zero bytes (the
/// one in the middle says no `sudo`), the count of compose files as four
/// bytes, [`COMPOSE_FILE`], a zero byte, a byte of 1 and [`ENV_FILE`].
/// Whoever holds the compose file works it out for each guess at the env
/// file.
const MARKER: &str = "cdb4faa6777ad3ca3ae64cdd0c9b7d087802826d80646427a49d4128d672bdf7";

/// The marker of the project with [`OTHER_ENV_FILE`], worked out as
/// [`MARKER`] is.
const OTHER_MARKER: &str = "c40d9136584f9296140cafa80981abc5e3e85f2a438a392a62abb2c398d6f28d";

/// A `podman` on a machine whose project `app` is up, and was brought up
/// from [`ENV_FILE`]: the marker secret is there and holds [`MARKER`].
fn project_is_up() -> String {
    format!(
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'podman version 5.4.2'; exit 0; fi
case "$1 $2" in
  "secret exists") exit 0 ;;
  "secret inspect") echo '{MARKER}'; exit 0 ;;
esac
echo "Error: not a command of this stub: $*" >&2
exit 125
"#
    )
}

/// A scratch directory whose project holds [`COMPOSE_FILE`] and the env
/// file `env_file`.
fn project_with(env_file: &str) -> Scratch {
    let scratch = Scratch::where_a_program_runs();
    let project = scratch.dir.path().join("project");
    fs::create_dir_all(&project).expect("create the scratch project");
    fs::write(project.join("compose.yaml"), COMPOSE_FILE).expect("write the compose file");
    fs::write(project.join("app.env"), env_file).expect("write the env file");
    scratch
}

/// A preview of [`PROJECT_WITH_AN_ENV_FILE`] whose env file is `env_file`,
/// on a machine whose `podman` is `podman`. Panics unless it succeeded.
fn preview_with(env_file: &str, podman: &str) -> Run {
    let scratch = project_with(env_file);
    let run = run_worker_with_podman(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--preview"],
        podman,
    );
    assert_eq!(run.code, Some(0), "{run}");
    run
}

/// The events of `run` that hold the plan, what was probed and what would
/// change: all but the one that names the run and the one that ends it.
fn events_of_the_plan(run: &Run) -> Vec<&Value> {
    run.events
        .iter()
        .filter(|event| event.get("RunStarted").is_none() && event.get("RunEnded").is_none())
        .collect()
}

fn assert_holds_no_marker(run: &Run) {
    for digits in [MARKER, &MARKER[..16]] {
        assert!(!run.stdout.contains(digits), "the stream: {run}");
        assert!(!run.stderr.contains(digits), "the worker's log: {run}");
    }
}

/// Two env files of one length are written alike, event for event, so
/// nothing on the stream is worked out from an env file's bytes: a reader
/// who holds the compose file has nothing to check a guess against.
#[test]
fn the_stream_and_the_change_set_of_a_preview_over_a_compose_project_hold_of_its_env_file_the_length_and_nothing_worked_out_from_its_bytes()
 {
    let run = preview_with(ENV_FILE, NOTHING_THERE);
    let other = preview_with(OTHER_ENV_FILE, NOTHING_THERE);

    let key = "podman-compose@user:app";
    let up = &answer(change_set(&run), key)["answer"]["Change"]["change"]["PodmanCompose"]["Up"];
    assert_eq!(
        up["content"]["env_file_len"],
        json!(ENV_FILE.len()),
        "{run}"
    );
    assert_holds_no_marker(&run);
    assert_eq!(
        events_of_the_plan(&run),
        events_of_the_plan(&other),
        "{other}"
    );
    assert_eq!(change_set(&run)["digest"], change_set(&other)["digest"]);
}

/// The probe reads the marker on the machine, which is worked out from
/// the env file. What it sends is whether the marker is the plan's.
#[test]
fn a_preview_over_a_compose_project_that_is_up_sends_nothing_of_the_marker_the_machine_holds() {
    let unchanged = preview_with(ENV_FILE, &project_is_up());
    let changed = preview_with(OTHER_ENV_FILE, &project_is_up());

    assert_holds_no_marker(&unchanged);
    assert_holds_no_marker(&changed);
}

/// The other env file has the first one's length, so the length says
/// nothing: the probe tells them apart by the marker on the machine.
#[test]
fn a_compose_project_whose_env_file_changed_is_found_as_a_change_and_one_whose_env_file_did_not_as_none()
 {
    let key = "podman-compose@user:app";

    let unchanged = preview_with(ENV_FILE, &project_is_up());
    assert_eq!(
        answer(change_set(&unchanged), key)["answer"],
        json!({"NoChange": {}}),
        "{unchanged}"
    );

    let changed = preview_with(OTHER_ENV_FILE, &project_is_up());
    let change = &answer(change_set(&changed), key)["answer"]["Change"]["change"];
    assert!(change["PodmanCompose"]["Recreate"].is_object(), "{changed}");
}

/// A marker that is a network is one an earlier lusid made, whose label
/// every user of the machine may read. Its label is not read: the project
/// is brought down and up again, which leaves its marker as a secret.
#[test]
fn a_compose_project_whose_marker_is_the_network_of_an_earlier_lusid_is_found_as_a_change() {
    let podman = r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'podman version 5.4.2'; exit 0; fi
case "$1 $2" in
  "secret exists") exit 1 ;;
  "network exists") exit 0 ;;
esac
exit 125
"#;

    let run = preview_with(ENV_FILE, podman);

    let change = &answer(change_set(&run), "podman-compose@user:app")["answer"]["Change"]["change"];
    assert!(change["PodmanCompose"]["Recreate"].is_object(), "{run}");
}

/// A `podman` that brings nothing up and writes what each `secret create`
/// reads on its stdin to the file `created`. `exists` answers 1.
fn podman_that_keeps_its_creates(created: &std::path::Path) -> String {
    format!(
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'podman version 5.4.2'; exit 0; fi
case "$1 $2" in
  "secret exists"|"network exists") exit 1 ;;
  "secret create") cat >> '{}'; exit 0 ;;
esac
echo "Error: not a command of this stub: $*" >&2
exit 125
"#,
        created.display()
    )
}

/// The marker an apply installs is the one a later probe reads, and it
/// reaches `podman` alone: no event of the run holds it.
#[test]
fn an_apply_of_a_compose_project_installs_the_marker_of_its_files_and_sends_nothing_of_it() {
    let scratch = project_with(ENV_FILE);
    let created = scratch.dir.path().join("created");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_its_creates(&created)),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    let created = fs::read_to_string(&created).expect("podman was asked to create the marker");
    assert_eq!(created, MARKER, "{run}");
    assert_holds_no_marker(&run);
}

/// An up whose marker install fails names its command in the run's
/// error. The command holds no marker: the marker reaches `podman` on its
/// stdin.
#[test]
fn an_up_whose_marker_install_fails_sends_nothing_of_the_marker() {
    let scratch = project_with(ENV_FILE);

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", NOTHING_THERE),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(run.stdout.contains("lusid-compose-marker-app"), "{run}");
    assert_holds_no_marker(&run);
}

/// A project that is half up has no marker, so the next run brings it up
/// again.
#[test]
fn an_up_of_a_compose_project_that_fails_installs_no_marker() {
    let scratch = project_with(ENV_FILE);
    let created = scratch.dir.path().join("created");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_its_creates(&created)),
            ("podman-compose", "#!/bin/sh\nexit 7\n"),
        ],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(!created.exists(), "{run}");
}

/// A `podman` that keeps secrets and networks in the directory `{state}`,
/// each a file: a secret's data under `secrets`, a network's labels under
/// `networks`. It writes each command it is asked for, whole, as a line of
/// the file `commands` there.
///
/// It takes of `secret exists`, `secret create`, `secret inspect`, `secret
/// rm`, `network exists` and `network rm` no flag but those their `--help`
/// lists on Debian 13's podman 5.4.2. Any other flag is refused in
/// podman's words, as are a create of a secret that is there with no
/// `--replace`, a create of one with no data, an `rm` of a secret that is
/// not there with no `--ignore`, and an `rm` of a network that is not
/// there unless it is forced, which is how 5.4.2 was seen to answer. A
/// secret's data is read on stdin, and printed by an inspect only under
/// `--showsecret`. It brings no container up: `ps` and `network ls` list
/// nothing.
const PODMAN_THAT_KEEPS_MARKERS: &str = r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'podman version 5.4.2'; exit 0; fi
state='{state}'
mkdir -p "$state/networks" "$state/secrets"
echo "podman $*" >> "$state/commands"
refuse() { echo "Error: unknown flag: $1" >&2; exit 125; }
command="$1 $2"
[ $# -ge 2 ] && shift 2
case "$command" in
  "secret exists"|"network exists")
    [ "$1" = -- ] && shift
    case "$1" in -*) refuse "$1" ;; esac
    [ -e "$state/${command%% *}s/$1" ]; exit ;;
  "secret create")
    replace=
    while [ $# -gt 0 ]; do
      case "$1" in
        --) shift; break ;;
        --replace) replace=1; shift ;;
        --env) shift ;;
        -d|--driver|--driver-opts|-l|--label) shift 2 ;;
        -*) refuse "$1" ;;
        *) break ;;
      esac
    done
    [ "$2" = - ] || { echo "Error: this stub reads a secret on its stdin alone" >&2; exit 125; }
    [ -e "$state/secrets/$1" ] && [ -z "$replace" ] && { echo "Error: $1: secret name in use" >&2; exit 125; }
    cat > "$state/read"
    [ -s "$state/read" ] || { echo "Error: secret data must be larger than 0 and less than 512000 bytes" >&2; exit 125; }
    mv "$state/read" "$state/secrets/$1"
    echo 176c302e970d5c0d99b8fbdc6; exit 0 ;;
  "secret inspect")
    show=
    format=
    while [ $# -gt 0 ]; do
      case "$1" in
        --) shift; break ;;
        --showsecret) show=1; shift ;;
        --pretty) shift ;;
        -f|--format) format="$2"; shift 2 ;;
        -*) refuse "$1" ;;
        *) break ;;
      esac
    done
    [ "$format" = '{{.SecretData}}' ] || { echo "Error: not a format of this stub: $format" >&2; exit 125; }
    [ -e "$state/secrets/$1" ] || { echo "Error: inspecting secret: no secret with name or id \"$1\": no such secret" >&2; exit 125; }
    [ -n "$show" ] && cat "$state/secrets/$1"
    echo; exit 0 ;;
  "secret rm")
    ignore=
    while [ $# -gt 0 ]; do
      case "$1" in
        --) shift; break ;;
        -i|--ignore) ignore=1; shift ;;
        -a|--all) shift ;;
        -*) refuse "$1" ;;
        *) break ;;
      esac
    done
    [ -e "$state/secrets/$1" ] || {
      [ -n "$ignore" ] && exit 0
      echo "Error: no secret with name or id \"$1\": no such secret" >&2; exit 125
    }
    rm "$state/secrets/$1"
    echo 176c302e970d5c0d99b8fbdc6; exit 0 ;;
  "network rm")
    force=
    while [ $# -gt 0 ]; do
      case "$1" in
        --) shift; break ;;
        -f|--force) force=1; shift ;;
        -t|--time) shift 2 ;;
        -*) refuse "$1" ;;
        *) break ;;
      esac
    done
    [ -e "$state/networks/$1" ] || {
      [ -n "$force" ] && exit 0
      echo "Error: unable to find network with name or ID $1: network not found" >&2; exit 1
    }
    rm "$state/networks/$1"
    echo "$1"; exit 0 ;;
  "ps -a"|"network ls") exit 0 ;;
esac
echo "Error: not a command of this stub: $command $*" >&2
exit 125
"#;

/// [`PODMAN_THAT_KEEPS_MARKERS`], keeping what it holds in `state`.
fn podman_that_keeps_markers(state: &std::path::Path) -> String {
    PODMAN_THAT_KEEPS_MARKERS.replace("{state}", &state.display().to_string())
}

/// The name of the marker of the project `app`, the secret's and that of
/// the network an earlier lusid made.
const MARKER_NAME: &str = "lusid-compose-marker-app";

/// The data of the marker secret of the project `app`, as the stub of
/// [`podman_that_keeps_markers`] keeps it.
fn marker_secret(state: &std::path::Path) -> String {
    fs::read_to_string(state.join("secrets").join(MARKER_NAME)).expect("the marker secret is there")
}

/// Has the stub of [`podman_that_keeps_markers`] hold the marker `marker`
/// of the project `app`, under `kind`: `secrets` or `networks`.
fn keep_marker(state: &std::path::Path, kind: &str, marker: &str) {
    fs::create_dir_all(state.join(kind)).expect("create the stub's directory");
    fs::write(state.join(kind).join(MARKER_NAME), marker).expect("write the marker");
}

/// A `podman-compose` that brings nothing up, and writes the command it
/// was asked for as a line of the file `commands` in `state`.
fn podman_compose_that_keeps_its_commands(state: &std::path::Path) -> String {
    format!(
        "#!/bin/sh\necho \"podman-compose $*\" >> '{}'\n",
        state.join("commands").display()
    )
}

/// The marker is in the list of processes for as long as a command that
/// holds it as a word runs, where every user of the machine reads it. So
/// it reaches `podman` on a stdin, and no command holds it: not the ones
/// the worker starts, which `sudo` is asked for here, and not the `podman`
/// and `podman-compose` commands those start. Under `sudo: true` it
/// reaches root's `podman` through `sudo` and the script. The second apply
/// is over another env file, so it runs the marker's removal too.
#[test]
fn no_command_the_worker_starts_for_a_compose_project_holds_the_marker_as_a_word() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");
    let asked = scratch.dir.path().join("sudo.log");
    let podman = podman_that_keeps_markers(&state);
    let programs = [
        ("sudo", sudo_that_grants(&asked)),
        ("podman", podman),
        (
            "podman-compose",
            podman_compose_that_keeps_its_commands(&state),
        ),
    ];
    let programs: Vec<(&str, &str)> = programs
        .iter()
        .map(|(name, script)| (*name, script.as_str()))
        .collect();
    let apply = || {
        run_worker_with_programs(
            scratch.dir.path(),
            PROJECT_UNDER_SUDO,
            &["--yes"],
            &programs,
        )
    };

    let first = apply();
    assert_eq!(first.code, Some(0), "{first}");
    let marker = marker_secret(&state);
    assert_eq!(marker, MARKER_UNDER_SUDO, "{first}");

    fs::write(scratch.dir.path().join("project/app.env"), OTHER_ENV_FILE)
        .expect("write the other env file");
    let second = apply();
    assert_eq!(second.code, Some(0), "{second}");
    let other_marker = marker_secret(&state);
    assert_ne!(other_marker, marker, "{second}");

    let asked = fs::read_to_string(&asked).expect("sudo was asked");
    let started = fs::read_to_string(state.join("commands")).expect("podman was started");
    for marker in [&marker, &other_marker] {
        for digits in [marker.as_str(), &marker[..16]] {
            for run in [&first, &second] {
                assert!(!run.stdout.contains(digits), "the stream: {run}");
                assert!(!run.stderr.contains(digits), "the worker's log: {run}");
            }
            assert!(!asked.contains(digits), "what sudo was asked: {asked}");
            assert!(!started.contains(digits), "what was started: {started}");
        }
    }
    for needle in ["sh -c \"$0\" \"$@\" </dev/null", "podman secret inspect"] {
        assert!(asked.contains(needle), "{needle}: {asked}");
    }
    for needle in [
        "podman secret create --replace -- lusid-compose-marker-app -",
        "podman secret inspect --showsecret",
        "podman secret rm --ignore -- lusid-compose-marker-app",
        "podman-compose -p app",
    ] {
        assert!(started.contains(needle), "{needle}: {started}");
    }
}

/// Each command of the marker is one podman 5.4.2 takes, which the stub
/// holds it to, and a create it refuses leaves the project with no marker,
/// so every run brings the project up again. The later preview reads the
/// marker the apply left.
#[test]
fn the_marker_install_passes_podman_no_flag_that_podman_5_4_2_does_not_list() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");
    let podman = podman_that_keeps_markers(&state);
    let programs = [
        ("podman", podman.as_str()),
        ("podman-compose", "#!/bin/sh\nexit 0\n"),
    ];

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &programs,
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(marker_secret(&state), MARKER, "{run}");
    let again = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--preview"],
        &programs,
    );
    assert_eq!(
        answer(change_set(&again), "podman-compose@user:app")["answer"],
        json!({"NoChange": {}}),
        "{again}"
    );
}

/// A marker secret that came to be after the probe, as one another run
/// made, is in the install's way: `secret create` refuses a name that is
/// taken. The install leaves the marker of the files it brought up.
#[test]
fn a_marker_install_that_meets_a_marker_leaves_the_new_marker() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");
    fs::create_dir_all(state.join("secrets")).expect("create the secrets' directory");
    let podman_compose = format!(
        "#!/bin/sh\nprintf stale > '{}'\n",
        state.join("secrets").join(MARKER_NAME).display()
    );

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_markers(&state)),
            ("podman-compose", &podman_compose),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(marker_secret(&state), MARKER, "{run}");
}

/// A project whose env file changed is brought down and up again: the old
/// marker is removed first, and the new one installed last.
#[test]
fn a_recreate_leaves_the_marker_of_the_changed_env_file() {
    let scratch = project_with(OTHER_ENV_FILE);
    let state = scratch.dir.path().join("podman");
    keep_marker(&state, "secrets", MARKER);

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_markers(&state)),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(run.events_named("OperationApplyStart").len(), 3, "{run}");
    assert_eq!(marker_secret(&state), OTHER_MARKER, "{run}");
}

/// The marker network of an earlier lusid holds the marker where every
/// user of the machine may read it. An apply over one, whose files did not
/// change, leaves the marker as a secret and no marker network.
#[test]
fn an_apply_over_the_marker_network_of_an_earlier_lusid_leaves_a_marker_secret_and_no_network() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");
    keep_marker(
        &state,
        "networks",
        &format!("lusid.compose_project=app\nlusid.compose_config_hash={MARKER}\n"),
    );

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_markers(&state)),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(marker_secret(&state), MARKER, "{run}");
    assert!(!state.join("networks").join(MARKER_NAME).exists(), "{run}");
}

/// A marker network that came to be after the probe is removed by the
/// install too, so no run leaves one beside the secret.
#[test]
fn a_marker_install_that_meets_a_marker_network_removes_it() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");
    fs::create_dir_all(state.join("networks")).expect("create the networks' directory");
    let podman_compose = format!(
        "#!/bin/sh\nprintf 'lusid.compose_config_hash=stale\\n' > '{}'\n",
        state.join("networks").join(MARKER_NAME).display()
    );

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_markers(&state)),
            ("podman-compose", &podman_compose),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(marker_secret(&state), MARKER, "{run}");
    assert!(!state.join("networks").join(MARKER_NAME).exists(), "{run}");
}

/// A project that is wanted gone and whose marker is still the network of
/// an earlier lusid is brought down, and the network goes with it.
#[test]
fn a_project_wanted_gone_whose_marker_is_the_network_of_an_earlier_lusid_is_brought_down() {
    let scratch = Scratch::where_a_program_runs();
    let state = scratch.dir.path().join("podman");
    keep_marker(&state, "networks", "lusid.compose_project=app\n");

    let run = run_worker_with_podman(
        scratch.dir.path(),
        PROJECT_ABSENT,
        &["--yes"],
        &podman_that_keeps_markers(&state),
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(run.events_named("OperationApplyStart").len(), 2, "{run}");
    assert!(!state.join("networks").join(MARKER_NAME).exists(), "{run}");
}

/// [`PROJECT_WITH_AN_ENV_FILE`] under root's podman.
const PROJECT_UNDER_SUDO: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/podman-compose"
    id: "app"
    params:
      state: "present"
      project: "app"
      files: ["./compose.yaml"]
      env_file: "./app.env"
      sudo: true
"#;

/// The marker of [`PROJECT_UNDER_SUDO`] with [`ENV_FILE`], worked out
/// apart from lusid as [`MARKER`] is, with a byte of 1 for `sudo`.
const MARKER_UNDER_SUDO: &str = "e9af3adec4a09b47a33be68b99d3f34ca6de1f4afb448c2c747c3c63f3c060c6";

/// A `sudo` that grants as `sudo -n` does where no password is asked: it
/// takes `-n` and nothing else, writes the command it was asked for as a
/// line of the file `log`, and runs it with its own stdin.
fn sudo_that_grants(log: &std::path::Path) -> String {
    format!(
        r#"#!/bin/sh
[ "$1" = -n ] || {{ echo "sudo: not -n: $*" >&2; exit 1; }}
shift
echo "$*" >> '{}'
exec "$@"
"#,
        log.display()
    )
}

/// A password an env file holds, long enough that no other line of a run
/// holds it by chance.
const PASSWORD: &str = "Wq7-compose-Zx3";

/// A `podman-compose` that prints the env file it was handed, as an older
/// podman-compose prints the `podman` commands it runs, each with `-e
/// KEY=VALUE` for a variable of a service: the env file's lines on stdout,
/// and one in a `podman run` on stderr. Then it exits with `status`.
fn podman_compose_that_prints_its_env_file(status: u8) -> String {
    format!(
        r#"#!/bin/sh
while [ "$#" -gt 1 ]; do
  if [ "$1" = --env-file ]; then
    cat "$2"
    echo "podman run --name=app_db_1 -d -e $(cat "$2") postgres" >&2
  fi
  shift
done
exit {status}
"#
    )
}

/// An apply of [`PROJECT_WITH_AN_ENV_FILE`], whose env file holds
/// [`PASSWORD`], on a machine whose `podman-compose` prints its env file
/// and exits with `status`.
fn apply_printing_the_env_file(status: u8) -> Run {
    let scratch = project_with(&format!("DB_PASSWORD={PASSWORD}\n"));
    let created = scratch.dir.path().join("created");
    run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_its_creates(&created)),
            (
                "podman-compose",
                &podman_compose_that_prints_its_env_file(status),
            ),
        ],
    )
}

/// Every chunk of an operation's output that the stream of `run` holds,
/// as text, one after another. A chunk is base64 on the stream, so a look
/// at the stream's own text finds nothing a chunk holds.
fn printed_on_the_stream(run: &Run) -> String {
    let mut printed = Vec::new();
    for line in run.stdout.lines() {
        let line: Sequenced = serde_json::from_str(line).expect("a line of the stream");
        match line.event {
            AppUpdate::OperationApplyStdout { stdout: chunk, .. }
            | AppUpdate::OperationApplyStderr { stderr: chunk, .. } => printed.extend(chunk),
            _ => {}
        }
    }
    String::from_utf8(printed).expect("text")
}

fn assert_holds_no_password(run: &Run) {
    let printed = printed_on_the_stream(run);
    assert!(!printed.contains(PASSWORD), "printed: {printed}\n{run}");
    assert!(!run.stdout.contains(PASSWORD), "the stream: {run}");
    assert!(!run.stderr.contains(PASSWORD), "the worker's log: {run}");
}

/// The stream holds nothing `podman-compose` printed, so no value of the
/// env file. It says so of the operation, where a reader would look for
/// the output.
#[test]
fn the_stream_of_an_apply_whose_podman_compose_prints_a_value_of_the_env_file_holds_none_of_that_value()
 {
    let run = apply_printing_the_env_file(0);

    assert_eq!(run.code, Some(0), "{run}");
    assert_holds_no_password(&run);
    assert_eq!(printed_on_the_stream(&run), "", "{run}");
    let start = run
        .events
        .iter()
        .position(|event| event.get("OperationApplyStart").is_some())
        .expect("the operation's start");
    assert_eq!(
        run.events[start + 1],
        json!({"OperationApplyOutputWithheld": {"index": [0, 0]}}),
        "the word stands right behind the operation's start: {run}"
    );
    assert_eq!(
        run.events_named("OperationApplyOutputWithheld").len(),
        1,
        "{run}"
    );
}

/// An up that fails says where its reason is: `podman-compose` printed
/// it, and the stream holds nothing of that.
#[test]
fn an_up_that_fails_holds_no_value_of_the_env_file_and_says_that_its_output_is_withheld() {
    let run = apply_printing_the_env_file(7);

    assert_eq!(run.code, Some(1), "{run}");
    assert_holds_no_password(&run);
    let message = failure_message(&run);
    assert!(
        message.contains(
            "what the command printed is withheld from the run's stream, so to read why it \
             failed, run `podman-compose -p app -f compose.yaml --env-file app.env up -d` on \
             the machine, with the project's files: each path of the project is from its root, \
             and the worker ran the command in the directory `.`: where that succeeds, the \
             step after it failed, the install of the marker secret \
             `lusid-compose-marker-app`, which is a `podman network rm` of a marker network \
             that is there and then a `podman secret create`"
        ),
        "{message}"
    );
}

/// A `pull` a plan writes as a handler runs `podman-compose` too, so the
/// stream holds nothing of what it prints either. The stub prints more
/// than a pipe holds, which the worker reads to its end all the same: a
/// run that left the pipe unread would hang, and fail here at the budget.
#[test]
fn the_stream_holds_nothing_of_what_a_handler_s_podman_compose_prints_however_much() {
    let scratch = project_with(&format!("DB_PASSWORD={PASSWORD}\n"));
    let plan = handler_plan(&scratch.dir.path().join("made"), "pull");
    let podman_compose = format!(
        "{}head -c 300000 /dev/zero | tr '\\0' x\nhead -c 300000 /dev/zero | tr '\\0' x >&2\n",
        podman_compose_that_prints_its_env_file(0).replace("exit 0\n", "")
    );

    let dir = scratch.dir.path().to_owned();
    let podman = podman_with_no_failed_pull(&dir.join("podman"));
    let run = within_budget("a run whose podman-compose prints past a pipe", move || {
        run_worker_with_programs(
            &dir,
            &plan,
            &["--yes"],
            &[("podman", &podman), ("podman-compose", &podman_compose)],
        )
    });

    assert_eq!(run.code, Some(0), "{run}");
    assert_holds_no_password(&run);
    assert_eq!(printed_on_the_stream(&run), "", "{run}");
    assert_eq!(
        run.events_named("OperationApplyOutputWithheld").len(),
        1,
        "{run}"
    );
}

/// A plan that makes a directory and, as it changes, runs the handler
/// `podman-compose <action>` over the project of [`project_with`].
fn handler_plan(target: &std::path::Path, action: &str) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "directory"
    params:
      state: "present"
      path: "{}"
    on_change:
      - module: "@operation/podman-compose"
        params:
          action: "{action}"
          project: "app"
          files: ["./compose.yaml"]
          env_file: "./app.env"
"#,
        target.display()
    )
}

/// A `podman` of version `version` that holds nothing but its events:
/// `podman events` prints `failed`, as the pulls that failed, and exits
/// with `status`. It writes each command it is asked for, whole, as a
/// line of the file `commands` in `state`. A handler's pull asks podman
/// for its version before the pull and for those events after it.
fn podman_whose_failed_pulls_are(
    state: &std::path::Path,
    version: &str,
    failed: &str,
    status: u8,
) -> String {
    fs::create_dir_all(state).expect("create the stub's directory");
    format!(
        r#"#!/bin/sh
echo "podman $*" >> '{commands}'
if [ "$1" = --version ]; then echo 'podman version {version}'; exit 0; fi
if [ "$1" = events ]; then printf '%s' '{failed}'; exit {status}; fi
echo "Error: not a command of this stub: $*" >&2
exit 125
"#,
        commands = state.join("commands").display()
    )
}

/// A `podman` 5.4.2 that lists no pull that failed.
fn podman_with_no_failed_pull(state: &std::path::Path) -> String {
    podman_whose_failed_pulls_are(state, "5.4.2", "", 0)
}

/// An apply whose handler is `podman-compose <action>` over a project
/// whose env file holds [`PASSWORD`], on a machine whose `podman-compose`
/// prints its env file and exits with 7.
fn apply_a_handler_that_fails(action: &str) -> Run {
    let scratch = project_with(&format!("DB_PASSWORD={PASSWORD}\n"));
    let plan = handler_plan(&scratch.dir.path().join("made"), action);
    run_worker_with_programs(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[
            (
                "podman",
                &podman_with_no_failed_pull(&scratch.dir.path().join("podman")),
            ),
            (
                "podman-compose",
                &podman_compose_that_prints_its_env_file(7),
            ),
        ],
    )
}

/// The message of the error `run` ended with.
fn failure_message(run: &Run) -> &str {
    run.events.last().expect("a final event")["RunEnded"]["Failed"]["error"]["message"]
        .as_str()
        .expect("the error's message")
}

/// A handler's up that fails says what an up of a resource says, with no
/// marker step: it ran `podman-compose` alone.
#[test]
fn a_handler_s_up_that_fails_says_that_its_output_is_withheld_and_names_the_command_to_run_by_hand()
{
    let run = apply_a_handler_that_fails("up");

    assert_eq!(run.code, Some(1), "{run}");
    assert_holds_no_password(&run);
    assert_eq!(printed_on_the_stream(&run), "", "{run}");
    let message = failure_message(&run);
    assert!(
        message.ends_with(
            "what the command printed is withheld from the run's stream, so to read why it \
             failed, run `podman-compose -p app -f compose.yaml --env-file app.env up -d` on \
             the machine, with the project's files: each path of the project is from its root, \
             and the worker ran the command in the directory `.`"
        ),
        "{message}"
    );
}

/// A handler's pull that fails says the same, with the pull to run.
#[test]
fn a_handler_s_pull_that_fails_says_that_its_output_is_withheld_and_names_the_command_to_run_by_hand()
 {
    let run = apply_a_handler_that_fails("pull");

    assert_eq!(run.code, Some(1), "{run}");
    assert_holds_no_password(&run);
    assert_eq!(printed_on_the_stream(&run), "", "{run}");
    let message = failure_message(&run);
    assert!(
        message.ends_with(
            "what the command printed is withheld from the run's stream, so to read why it \
             failed, run `podman-compose -p app -f compose.yaml --env-file app.env pull` on \
             the machine, with the project's files: each path of the project is from its root, \
             and the worker ran the command in the directory `.`"
        ),
        "{message}"
    );
}

/// An apply whose handler is a pull over the project of
/// [`project_with`], on a machine whose `podman-compose` writes its
/// command as a line of the file `pulls` in `state` and exits 0, and
/// whose `podman` is the stub script `podman`.
fn apply_a_pull(scratch: &Scratch, state: &std::path::Path, podman: &str) -> Run {
    let plan = handler_plan(&scratch.dir.path().join("made"), "pull");
    let podman_compose = format!(
        "#!/bin/sh\necho \"podman-compose $*\" >> '{}'\nexit 0\n",
        state.join("pulls").display()
    );
    run_worker_with_programs(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[("podman", podman), ("podman-compose", &podman_compose)],
    )
}

/// The lines the stub of `name` wrote in `state`, or nothing where it
/// was never started.
fn written(state: &std::path::Path, name: &str) -> String {
    fs::read_to_string(state.join(name)).unwrap_or_default()
}

/// `podman-compose` 1.3.0 exits 0 from a pull whose image could not be
/// fetched, and podman 5.4.2 keeps an event of the pull that failed. So
/// a handler's pull asks podman for such events since the pull started,
/// and one listed fails the pull. What podman printed of it is on no
/// stream: the image's name may hold a value of the env file.
#[test]
fn a_handler_s_pull_whose_podman_compose_exits_0_and_left_an_image_not_fetched_fails() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");
    let failed = "2026-12-08 21:03:25 +0000 UTC image pull-error  registry/Wq7-app:1 denied\n";

    let run = apply_a_pull(
        &scratch,
        &state,
        &podman_whose_failed_pulls_are(&state, "5.4.2", failed, 0),
    );

    assert_eq!(run.code, Some(1), "{run}");
    let message = failure_message(&run);
    assert!(
        message.contains(
            "the pull of the compose project `app` exited 0, and podman holds an event of a \
             pull that failed while it ran: `podman events --stream=false --since "
        ),
        "{message}"
    );
    assert!(
        message.contains(" --filter event=pull-error` lists"),
        "{message}"
    );
    assert!(!run.to_string().contains("Wq7"), "{run}");
    assert_eq!(printed_on_the_stream(&run), "", "{run}");
    assert_eq!(written(&state, "pulls").lines().count(), 1, "{run}");
}

/// A pull after which podman lists no pull that failed succeeds, and
/// podman was asked for the events of the pull's own time and no other:
/// the command the worker ran holds the `--since` that the error of a
/// failed one would name.
#[test]
fn a_handler_s_pull_after_which_podman_lists_no_pull_that_failed_succeeds() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");

    let run = apply_a_pull(&scratch, &state, &podman_with_no_failed_pull(&state));

    assert_eq!(run.code, Some(0), "{run}");
    let commands = written(&state, "commands");
    let asked: Vec<&str> = commands.lines().collect();
    assert_eq!(asked.len(), 2, "{commands}");
    assert_eq!(asked[0], "podman --version", "{commands}");
    let since = asked[1]
        .strip_prefix("podman events --stream=false --since ")
        .and_then(|rest| rest.strip_suffix(" --filter event=pull-error"))
        .unwrap_or_else(|| panic!("the look for a failed pull: {commands}"));
    since
        .parse::<jiff::Timestamp>()
        .unwrap_or_else(|error| panic!("{since} is no timestamp: {error}"));
}

/// A podman older than 5.0.0 keeps no event of a pull that failed, so
/// the look would pass every pull. The pull is refused by name there,
/// before `podman-compose` is started.
#[test]
fn a_handler_s_pull_on_podman_4_9_4_fails_by_name_and_runs_no_pull() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");

    let run = apply_a_pull(
        &scratch,
        &state,
        &podman_whose_failed_pulls_are(&state, "4.9.4", "", 0),
    );

    assert_eq!(run.code, Some(1), "{run}");
    let message = failure_message(&run);
    assert!(
        message.contains(
            "the pull of the compose project `app` was not run: `podman --version` did not \
             say that podman is 5.0.0 or later"
        ),
        "{message}"
    );
    assert_eq!(written(&state, "pulls"), "", "{run}");
    assert_eq!(written(&state, "commands"), "podman --version\n", "{run}");
}

/// A podman that keeps no events fails `podman events`, and nothing then
/// says whether each image was fetched. That is the pull's failure, by a
/// name of its own.
#[test]
fn a_handler_s_pull_after_which_podman_cannot_list_its_events_fails_by_that_name() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");

    let run = apply_a_pull(
        &scratch,
        &state,
        &podman_whose_failed_pulls_are(&state, "5.4.2", "", 125),
    );

    assert_eq!(run.code, Some(1), "{run}");
    let message = failure_message(&run);
    assert!(
        message.contains(
            "the pull of the compose project `app` exited 0, and the look for a pull that \
             failed while it ran then failed: run `podman events --stream=false --since "
        ),
        "{message}"
    );
}

/// A compose project with no env file, wanted up.
const PROJECT_WITH_NO_ENV_FILE: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/podman-compose"
    id: "app"
    params:
      state: "present"
      project: "app"
      files: ["./compose.yaml"]
"#;

/// A project with no env file is withheld all the same: `podman-compose`
/// reads a `.env` in the directory it runs in, which lusid was never told
/// of. The stub prints that file, on its stdout and its stderr.
#[test]
fn the_stream_of_a_project_with_no_env_file_holds_nothing_its_podman_compose_printed() {
    let scratch = Scratch::where_a_program_runs();
    let project = scratch.dir.path().join("project");
    fs::create_dir_all(&project).expect("create the scratch project");
    fs::write(project.join("compose.yaml"), COMPOSE_FILE).expect("write the compose file");
    fs::write(project.join(".env"), format!("DB_PASSWORD={PASSWORD}\n")).expect("write the .env");
    let created = scratch.dir.path().join("created");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_NO_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_its_creates(&created)),
            (
                "podman-compose",
                "#!/bin/sh\ncat .env\ncat .env >&2\nexit 0\n",
            ),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_holds_no_password(&run);
    assert_eq!(printed_on_the_stream(&run), "", "{run}");
    assert_eq!(
        run.events_named("OperationApplyOutputWithheld").len(),
        1,
        "{run}"
    );
}

/// A compose file that names two services an up must leave with a
/// container each.
const COMPOSE_FILE_OF_TWO_SERVICES: &str = "services:
  web:
    image: docker.io/library/busybox:latest
  db:
    image: docker.io/library/busybox:latest
";

/// The marker of the project with [`COMPOSE_FILE_OF_TWO_SERVICES`] and
/// [`ENV_FILE`], worked out apart from lusid as [`MARKER`] is.
const MARKER_OF_TWO_SERVICES: &str =
    "d33af5c52e04df48e62a20ced1708ee52d551a69313d01f85aed82dc9ca4b680";

/// The project of [`project_with`] over [`ENV_FILE`], whose compose file
/// is [`COMPOSE_FILE_OF_TWO_SERVICES`].
fn project_of_two_services() -> Scratch {
    let scratch = project_with(ENV_FILE);
    let compose_file = scratch.dir.path().join("project/compose.yaml");
    fs::write(compose_file, COMPOSE_FILE_OF_TWO_SERVICES).expect("write the compose file");
    scratch
}

/// A `podman` whose project holds one running container of each of
/// `services` ([`podman_whose_containers_are`]).
fn podman_whose_project_holds(state: &std::path::Path, services: &[&str]) -> String {
    let containers: Vec<_> = services.iter().map(|s| (*s, "running")).collect();
    podman_whose_containers_are(state, &containers)
}

/// `podman-compose` 1.3.0 exits 0 from an up whose container podman could
/// not make, as for an image that is not there. Its exit is then no word
/// that the project is up: podman is asked which services have a
/// container. One service with none fails the up, and the marker step
/// after it does not run.
#[test]
fn an_up_whose_podman_compose_exits_0_and_leaves_a_service_with_no_container_fails_and_installs_no_marker()
 {
    let scratch = project_of_two_services();
    let state = scratch.dir.path().join("podman");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_whose_project_holds(&state, &["web"])),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(!state.join("secrets").join(MARKER_NAME).exists(), "{run}");
    let message = failure_message(&run);
    assert!(
        message.contains(
            "the up of the compose project `app` exited 0 and left a service that its compose \
             files name with no container, or with one that did not start, so the project is \
             not up: `podman ps -a --filter label=com.docker.compose.project=app` lists the \
             containers it has and the state of each, and what the up printed is withheld"
        ),
        "{message}"
    );
    assert!(
        message.ends_with(
            "run `podman-compose -p app -f compose.yaml --env-file app.env up -d` on the \
             machine, with the project's files: each path of the project is from its root, and \
             the worker ran the command in the directory `.`"
        ),
        "{message}"
    );
    assert_eq!(printed_on_the_stream(&run), "", "{run}");
}

/// The same up, where each service has its container, installs the marker.
#[test]
fn an_up_that_leaves_each_service_with_a_container_installs_the_marker() {
    let scratch = project_of_two_services();
    let state = scratch.dir.path().join("podman");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            (
                "podman",
                &podman_whose_project_holds(&state, &["db", "web"]),
            ),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(marker_secret(&state), MARKER_OF_TWO_SERVICES, "{run}");
}

/// A marker says that an up succeeded once. A project that holds the
/// plan's marker and lacks a container, as one an earlier lusid marked
/// after such an up or one whose container was removed by hand, is found
/// as a change that brings it up, and no recreate, which would remove
/// each container first. With each container there it is no change.
#[test]
fn a_compose_project_that_holds_its_marker_and_lacks_a_container_is_found_as_a_change_that_brings_it_up()
 {
    let key = "podman-compose@user:app";
    let preview_of = |services: &[&str]| {
        let scratch = project_of_two_services();
        let state = scratch.dir.path().join("podman");
        keep_marker(&state, "secrets", MARKER_OF_TWO_SERVICES);
        let run = run_worker_with_podman(
            scratch.dir.path(),
            PROJECT_WITH_AN_ENV_FILE,
            &["--preview"],
            &podman_whose_project_holds(&state, services),
        );
        assert_eq!(run.code, Some(0), "{run}");
        run
    };

    for services in [&[][..], &["web"]] {
        let run = preview_of(services);
        let change = &answer(change_set(&run), key)["answer"]["Change"]["change"];
        assert!(change["PodmanCompose"]["Up"].is_object(), "{run}");
    }

    let run = preview_of(&["web", "db"]);
    assert_eq!(
        answer(change_set(&run), key)["answer"],
        json!({"NoChange": {}}),
        "{run}"
    );
}

/// An apply over such a project runs the up again, and removes nothing:
/// the stub's log holds no `rm`.
#[test]
fn an_apply_over_a_project_that_holds_its_marker_and_lacks_a_container_runs_the_up_again() {
    let scratch = project_of_two_services();
    let state = scratch.dir.path().join("podman");
    keep_marker(&state, "secrets", MARKER_OF_TWO_SERVICES);

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_whose_project_holds(&state, &[])),
            (
                "podman-compose",
                &podman_compose_that_keeps_its_commands(&state),
            ),
        ],
    );

    assert_eq!(run.code, Some(1), "the up left no container again: {run}");
    let commands = fs::read_to_string(state.join("commands")).expect("the stubs' commands");
    assert!(commands.contains("podman-compose -p app "), "{commands}");
    assert!(!commands.contains(" rm "), "{commands}");
    assert_eq!(marker_secret(&state), MARKER_OF_TWO_SERVICES, "{run}");
}

/// A handler's up is held to what a resource's is: the same program's
/// exit says as little there.
#[test]
fn a_handler_s_up_whose_podman_compose_exits_0_and_leaves_a_service_with_no_container_fails() {
    let scratch = project_of_two_services();
    let state = scratch.dir.path().join("podman");
    let plan = handler_plan(&scratch.dir.path().join("made"), "up");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[
            ("podman", &podman_whose_project_holds(&state, &["db"])),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        failure_message(&run).contains(
            "the up of the compose project `app` exited 0 and left a service that its compose \
             files name with no container"
        ),
        "{run}"
    );
}

/// A `podman` as [`podman_that_keeps_markers`] has it, but that its `ps`
/// answers for a project that holds `containers`, each a service and the
/// state of its one container. Asked for the label
/// `com.docker.compose.service`, it prints what podman 5.4.2 was seen to
/// print for the format it is handed: the service of each container, and
/// an empty line for a container whose state the format leaves out with
/// `(ne .State "<state>")`. So a look that leaves no state out is told of
/// every container.
fn podman_whose_containers_are(state: &std::path::Path, containers: &[(&str, &str)]) -> String {
    let listed: String = containers
        .iter()
        .map(|(service, listed_as)| {
            format!(
                "      case \"$*\" in *'(ne .State \"{listed_as}\")'*) echo ;; *) echo {service} ;; esac\n"
            )
        })
        .collect();
    podman_that_keeps_markers(state).replace(
        r#""ps -a"|"network ls") exit 0 ;;"#,
        &format!(
            r#""ps -a")
    case "$*" in
      *com.docker.compose.service*)
{listed}      ;;
    esac
    exit 0 ;;
  "network ls") exit 0 ;;"#
        ),
    )
}

/// `podman-compose` 1.3.0 exits 0 from an up whose container podman made
/// and could not start, as for a host port another program holds or a
/// command the image lacks. podman lists such a container as `created`,
/// and one that `podman init` made ready as `initialized`. A service whose
/// one container did not start fails the up as one with no container
/// does, a resource's and a handler's alike, and the marker step does not
/// run.
#[test]
fn an_up_whose_podman_compose_exits_0_and_leaves_a_container_that_did_not_start_fails_and_installs_no_marker()
 {
    for not_started in ["created", "initialized"] {
        let scratch = project_of_two_services();
        let state = scratch.dir.path().join("podman");
        let podman =
            podman_whose_containers_are(&state, &[("web", "running"), ("db", not_started)]);
        let programs = [
            ("podman", podman.as_str()),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ];

        let run = run_worker_with_programs(
            scratch.dir.path(),
            PROJECT_WITH_AN_ENV_FILE,
            &["--yes"],
            &programs,
        );

        assert_eq!(run.code, Some(1), "{not_started}: {run}");
        assert!(!state.join("secrets").join(MARKER_NAME).exists(), "{run}");
        let message = failure_message(&run);
        assert!(
            message.contains(
                "the up of the compose project `app` exited 0 and left a service that its \
                 compose files name with no container, or with one that did not start, so the \
                 project is not up"
            ),
            "{not_started}: {message}"
        );

        let plan = handler_plan(&scratch.dir.path().join("made"), "up");
        let run = run_worker_with_programs(scratch.dir.path(), &plan, &["--yes"], &programs);
        assert_eq!(run.code, Some(1), "{not_started}: {run}");
        assert!(
            failure_message(&run).contains("or with one that did not start"),
            "{not_started}: {run}"
        );
    }
}

/// The probe finds a project that holds the plan's marker and a container
/// that did not start as it finds one that lacks the container: a change
/// that brings it up, and no recreate. One whose container started and
/// ended is no change.
#[test]
fn a_compose_project_that_holds_its_marker_and_a_container_that_did_not_start_is_found_as_a_change_that_brings_it_up()
 {
    let key = "podman-compose@user:app";
    let preview_of = |db: &str| {
        let scratch = project_of_two_services();
        let state = scratch.dir.path().join("podman");
        keep_marker(&state, "secrets", MARKER_OF_TWO_SERVICES);
        let run = run_worker_with_podman(
            scratch.dir.path(),
            PROJECT_WITH_AN_ENV_FILE,
            &["--preview"],
            &podman_whose_containers_are(&state, &[("web", "running"), ("db", db)]),
        );
        assert_eq!(run.code, Some(0), "{db}: {run}");
        run
    };

    for not_started in ["created", "initialized"] {
        let run = preview_of(not_started);
        let change = &answer(change_set(&run), key)["answer"]["Change"]["change"];
        assert!(change["PodmanCompose"]["Up"].is_object(), "{run}");
    }

    for started in ["running", "exited", "paused"] {
        let run = preview_of(started);
        assert_eq!(
            answer(change_set(&run), key)["answer"],
            json!({"NoChange": {}}),
            "{started}: {run}"
        );
    }
}

/// A compose file lusid cannot read for its services ends the probe of a
/// project that holds no marker too, so `podman-compose` is not started,
/// and the error holds nothing of the file.
#[test]
fn a_compose_file_that_cannot_be_read_for_its_services_fails_before_podman_compose_is_started() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");
    let compose_file = scratch.dir.path().join("project/compose.yaml");
    fs::write(compose_file, format!("services: {PASSWORD}\n")).expect("write the compose file");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_markers(&state)),
            (
                "podman-compose",
                &podman_compose_that_keeps_its_commands(&state),
            ),
        ],
    );

    assert_probe_failed(&run, "podman-compose@user:app");
    let message = failure_message(&run);
    assert!(
        message.contains("cannot read which services the compose file compose.yaml names"),
        "{message}"
    );
    assert_holds_no_password(&run);
    let commands = fs::read_to_string(state.join("commands")).unwrap_or_default();
    assert!(!commands.contains("podman-compose"), "{commands}");
}

/// A compose file that was edited into one lusid cannot read leaves a
/// marker that is not the plan's. The probe refuses the file there, so no
/// recreate brings the project down for an up that would then not run.
#[test]
fn a_compose_file_that_cannot_be_read_for_its_services_fails_the_probe_of_a_project_that_is_up() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");
    keep_marker(&state, "secrets", MARKER);
    let compose_file = scratch.dir.path().join("project/compose.yaml");
    fs::write(compose_file, format!("services: {PASSWORD}\n")).expect("write the compose file");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_markers(&state)),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_probe_failed(&run, "podman-compose@user:app");
    assert_holds_no_password(&run);
    assert_eq!(marker_secret(&state), MARKER, "{run}");
    let commands = fs::read_to_string(state.join("commands")).unwrap_or_default();
    assert!(!commands.contains(" rm "), "{commands}");
}

/// A `podman` that cannot list the project's containers after an up is
/// neither a failed up nor a service with no container: the error names
/// the look, and no marker is installed.
#[test]
fn an_up_after_which_podman_cannot_list_the_containers_fails_by_that_name_and_installs_no_marker() {
    let scratch = project_of_two_services();
    let state = scratch.dir.path().join("podman");
    let podman = podman_that_keeps_markers(&state).replace(
        r#""ps -a"|"network ls") exit 0 ;;"#,
        r#""ps -a") echo "Error: the storage cannot be read" >&2; exit 125 ;;"#,
    );

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(!state.join("secrets").join(MARKER_NAME).exists(), "{run}");
    let message = failure_message(&run);
    assert!(
        message.ends_with(
            "the up of the compose project `app` exited 0, and the look for each service's \
             container then failed: run `podman ps -a --filter \
             label=com.docker.compose.project=app` on the machine to read why, since what it \
             printed is withheld from the run's stream with the up's"
        ),
        "{message}"
    );
}

/// A handler's up refuses such a file too, before `podman-compose` is
/// started: no probe reads a handler's files.
#[test]
fn a_handler_s_up_over_a_compose_file_that_cannot_be_read_for_its_services_fails_before_it_runs() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");
    let compose_file = scratch.dir.path().join("project/compose.yaml");
    fs::write(compose_file, format!("services: {PASSWORD}\n")).expect("write the compose file");
    let plan = handler_plan(&scratch.dir.path().join("made"), "up");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        &plan,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_markers(&state)),
            (
                "podman-compose",
                &podman_compose_that_keeps_its_commands(&state),
            ),
        ],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        failure_message(&run)
            .contains("cannot read which services the compose file compose.yaml names, at line 1"),
        "{run}"
    );
    assert_holds_no_password(&run);
    assert!(!state.join("commands").exists(), "{run}");
}

/// A `podman` of version `version`, as `podman --version` prints it, on a
/// machine that holds nothing: `exists` answers 1. It writes each command
/// it is asked for, whole, as a line of the file `commands` in `state`.
fn podman_of_version(state: &std::path::Path, version: &str) -> String {
    format!(
        r#"#!/bin/sh
echo "podman $*" >> '{commands}'
if [ "$1" = --version ]; then echo 'podman version {version}'; exit 0; fi
case "$2" in
  exists) exit 1 ;;
esac
echo "Error: not a command of this stub: $*" >&2
exit 125
"#,
        commands = state.join("commands").display()
    )
}

/// What a probe of a compose project says of podman 4.6.2, as the end of
/// its error's message.
const OLDER_THAN_THE_MARKER_NEEDS: &str = "`podman --version` printed `podman version 4.6.2`, and \
     a compose project needs podman 4.7.0 or later: an older podman lacks commands lusid keeps \
     the project's marker with";

/// podman 4.6.2 takes `podman secret exists` and lacks `podman secret
/// create --replace`, so a preview there would promise an up whose marker
/// step then fails on every run. The probe refuses it by name first, and
/// asks podman nothing more. A project wanted gone is refused the same,
/// since its removal runs `podman secret rm --ignore`.
#[test]
fn a_preview_of_a_compose_project_on_podman_4_6_2_fails_by_name_and_asks_for_no_marker() {
    for plan in [PROJECT_WITH_AN_ENV_FILE, PROJECT_ABSENT] {
        let scratch = project_with(ENV_FILE);
        let state = scratch.dir.path();

        let run = run_worker_with_programs(
            state,
            plan,
            &["--preview"],
            &[
                ("podman", &podman_of_version(state, "4.6.2")),
                (
                    "podman-compose",
                    &podman_compose_that_keeps_its_commands(state),
                ),
            ],
        );

        assert_probe_failed(&run, "podman-compose@user:app");
        let message = failure_message(&run);
        assert!(message.ends_with(OLDER_THAN_THE_MARKER_NEEDS), "{message}");
        let commands = fs::read_to_string(state.join("commands")).expect("podman was started");
        assert_eq!(commands, "podman --version\n", "{run}");
    }
}

/// A podman of 4.7.0 or later is asked for the marker, whatever its build
/// adds to the version.
#[test]
fn a_preview_of_a_compose_project_on_podman_4_7_0_or_a_version_with_a_suffix_asks_for_the_marker() {
    for version in ["4.7.0", "4.9.4-rhel", "5.4.2-dev"] {
        let scratch = project_with(ENV_FILE);
        let state = scratch.dir.path();

        let run = run_worker_with_programs(
            state,
            PROJECT_WITH_AN_ENV_FILE,
            &["--preview"],
            &[
                ("podman", &podman_of_version(state, version)),
                (
                    "podman-compose",
                    &podman_compose_that_keeps_its_commands(state),
                ),
            ],
        );

        assert_eq!(run.code, Some(0), "{version}: {run}");
        let change = &answer(change_set(&run), "podman-compose@user:app")["answer"]["Change"];
        assert!(change["change"]["PodmanCompose"]["Up"].is_object(), "{run}");
        let commands = fs::read_to_string(state.join("commands")).expect("podman was started");
        assert!(
            commands.starts_with("podman --version\npodman secret exists "),
            "{version}: {commands}"
        );
    }
}

/// [`PROJECT_WITH_AN_ENV_FILE`] after an item that will change and that
/// it requires, as one that installs a newer podman would be.
const PROJECT_AFTER_A_CHANGE: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "first"
    params:
      status: "install"
      is_installed: "false"
      install: "true"
  - module: "@resource/podman-compose"
    id: "app"
    params:
      state: "present"
      project: "app"
      files: ["./compose.yaml"]
      env_file: "./app.env"
    requires: ["first"]
"#;

/// An earlier item may replace an older podman, as one that is not there
/// yet may be installed, so a preview cannot yet probe the project: it is
/// unknown. The apply probes it once that item is applied, and refuses the
/// podman it then finds, before anything of the project is changed.
#[test]
fn a_compose_project_on_podman_4_6_2_after_a_change_it_requires_is_unknown_in_a_preview_and_refused_in_the_apply()
 {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path();
    let podman = podman_of_version(state, "4.6.2");
    let programs = [
        ("podman", podman.as_str()),
        (
            "podman-compose",
            &podman_compose_that_keeps_its_commands(state),
        ),
    ];

    let run = run_worker_with_programs(state, PROJECT_AFTER_A_CHANGE, &["--preview"], &programs);
    assert_eq!(run.code, Some(0), "{run}");
    let unknown = answer(change_set(&run), "podman-compose@user:app");
    assert_eq!(unknown["answer"], json!({"Unknown": {}}), "{run}");

    let run = run_worker_with_programs(state, PROJECT_AFTER_A_CHANGE, &["--yes"], &programs);
    assert_probe_failed(&run, "podman-compose@user:app");
    let message = failure_message(&run);
    assert!(message.ends_with(OLDER_THAN_THE_MARKER_NEEDS), "{message}");
    let commands = fs::read_to_string(state.join("commands")).expect("podman was started");
    assert!(!commands.contains("secret"), "{commands}");
    assert!(!commands.contains("podman-compose"), "{commands}");
}

/// Under `sudo: true` the marker's commands are root's, so it is root's
/// podman whose version is asked.
#[test]
fn the_probe_of_a_project_under_sudo_asks_root_s_podman_for_its_version() {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path();
    let asked = state.join("sudo.log");

    let run = run_worker_with_programs(
        state,
        PROJECT_UNDER_SUDO,
        &["--preview"],
        &[
            ("sudo", &sudo_that_grants(&asked)),
            ("podman", &podman_of_version(state, "4.6.2")),
        ],
    );

    assert_probe_failed(&run, "podman-compose:app");
    let message = failure_message(&run);
    assert!(
        message.ends_with(
            &OLDER_THAN_THE_MARKER_NEEDS.replace("podman --version", "sudo podman --version")
        ),
        "{message}"
    );
    let asked = fs::read_to_string(&asked).expect("sudo was asked");
    assert!(asked.contains("podman --version"), "{asked}");
}

/// A version the probe cannot read, and a `podman --version` that fails,
/// each fail the probe with what podman printed: nothing falls back to
/// asking for the marker all the same.
#[test]
fn a_podman_whose_version_cannot_be_read_fails_the_probe_with_what_it_printed() {
    let unreadable = "#!/bin/sh\necho 'podman version 4.7'\n";
    let failed = "#!/bin/sh\necho 'Error: unknown flag: --version' >&2\nexit 125\n";
    for (podman, said) in [
        (
            unreadable,
            "printed \"podman version 4.7\\n\", which is no podman version lusid can read",
        ),
        (
            failed,
            "could not ask podman for its version: podman --version (exit status: 125)\nError: unknown flag: --version",
        ),
    ] {
        let scratch = project_with(ENV_FILE);

        let run = run_worker_with_podman(
            scratch.dir.path(),
            PROJECT_WITH_AN_ENV_FILE,
            &["--preview"],
            podman,
        );

        assert_probe_failed(&run, "podman-compose@user:app");
        let message = failure_message(&run);
        assert!(message.contains(said), "{message}");
    }
}

/// Two compose projects wanted up, `okapp` and `cmdapp`, of one epoch.
const TWO_PROJECTS: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/podman-compose"
    id: "okapp"
    params:
      state: "present"
      project: "okapp"
      files: ["./compose.yaml"]
  - module: "@resource/podman-compose"
    id: "cmdapp"
    params:
      state: "present"
      project: "cmdapp"
      files: ["./compose.yaml"]
"#;

/// The ups of two projects are two operations of one family in one
/// operation epoch, and the up of `cmdapp` fails after that of `okapp`
/// succeeded. The failure names `cmdapp` alone: `okapp`'s marker is there,
/// so a reader who took `okapp` as failed would read the machine wrongly.
#[test]
fn an_atom_whose_operation_succeeded_is_not_named_as_failed_by_another_atom_s_failed_operation_of_its_epoch()
 {
    let scratch = project_with(ENV_FILE);
    let state = scratch.dir.path().join("podman");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        TWO_PROJECTS,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_markers(&state)),
            (
                "podman-compose",
                "#!/bin/sh\ncase \"$*\" in *'-p cmdapp '*) exit 7 ;; esac\nexit 0\n",
            ),
        ],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        state.join("secrets/lusid-compose-marker-okapp").exists(),
        "the up of okapp ran and succeeded: {run}"
    );
    let failed: Vec<&Value> = run
        .events_named("ResourceApplyFailed")
        .iter()
        .map(|failed| &failed["atom"])
        .collect();
    assert_eq!(failed, [&json!("podman-compose@user:cmdapp")], "{run}");
    let error = &run.events.last().expect("a final event")["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Operation", "{run}");
    assert_eq!(
        error["atoms"],
        json!(["podman-compose@user:cmdapp"]),
        "{run}"
    );
}
