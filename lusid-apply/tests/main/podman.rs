//! The probes of a podman container and of a compose project, each run
//! whole against a stub `podman`. The stub exits as podman's manual says
//! `exists` does, so these hold what the probe makes of an exit code, and
//! nothing of podman itself.

use std::fs;

use serde_json::{Value, json};

use lusid_apply_stdio::{AppUpdate, Sequenced};

use crate::{
    harness::{Run, Scratch, run_worker_with_podman, run_worker_with_programs, within_budget},
    preview::{answer, change_set},
};

/// A `podman` that cannot reach its storage: every command fails with 125,
/// podman's code for an error of its own.
const COULD_NOT_LOOK: &str = "#!/bin/sh\necho 'Error: the storage cannot be read' >&2\nexit 125\n";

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
/// from [`ENV_FILE`]: the marker network is there and holds [`MARKER`].
fn project_is_up() -> String {
    format!(
        r#"#!/bin/sh
case "$1 $2" in
  "network exists") exit 0 ;;
  "network inspect")
    echo '[{{"name":"lusid-compose-marker-app","labels":{{"lusid.compose_project":"app","lusid.compose_config_hash":"{MARKER}"}}}}]'
    exit 0 ;;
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

/// A marker network that holds no hash, as one a person made by hand, is
/// not the plan's: the project is brought down and up again.
#[test]
fn a_compose_project_whose_marker_network_holds_no_hash_is_found_as_a_change() {
    let podman = r#"#!/bin/sh
case "$1 $2" in
  "network exists") exit 0 ;;
  "network inspect") echo '[{"name":"lusid-compose-marker-app","labels":{}}]'; exit 0 ;;
esac
exit 125
"#;

    let run = preview_with(ENV_FILE, podman);

    let change = &answer(change_set(&run), "podman-compose@user:app")["answer"]["Change"]["change"];
    assert!(change["PodmanCompose"]["Recreate"].is_object(), "{run}");
}

/// A `podman` that brings nothing up and writes each `network create` it
/// is asked for, whole, to the file `created`. `exists` answers 1.
fn podman_that_keeps_its_creates(created: &std::path::Path) -> String {
    format!(
        r#"#!/bin/sh
case "$1 $2" in
  "network exists") exit 1 ;;
  "network create") echo "$*" >> '{}'; exit 0 ;;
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
    assert!(
        created.contains(&format!("lusid.compose_config_hash={MARKER} ")),
        "{created}"
    );
    assert_holds_no_marker(&run);
}

/// An up whose marker install fails names its command in the run's
/// error. The command holds no marker: the marker reaches it on its stdin.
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

/// A `podman` that keeps networks as podman 5.4.2 does, each a file of
/// its labels in the directory `networks`, and takes of `network create`,
/// `network rm` and `network exists` no flag but those their `--help`
/// lists on Debian 13's podman 5.4.2. Any other flag is refused in
/// podman's words, as is a create of a network that is there, and an `rm`
/// of one that is not unless it is forced, which is how 5.4.2 was seen to
/// answer. It brings no container up: `ps` and `network ls` list nothing.
fn podman_that_keeps_networks(networks: &std::path::Path) -> String {
    format!(
        r#"#!/bin/sh
networks='{}'
mkdir -p "$networks"
refuse() {{ echo "Error: unknown flag: $1" >&2; exit 125; }}
command="$1 $2"
[ $# -ge 2 ] && shift 2
case "$command" in
  "network exists")
    [ "$1" = -- ] && shift
    case "$1" in -*) refuse "$1" ;; esac
    [ -e "$networks/$1" ]; exit ;;
  "network inspect")
    [ -e "$networks/$1" ] || {{ echo "Error: network $1: network not found" >&2; exit 125; }}
    printf '[{{"name":"%s","labels":{{%s}}}}]\n' "$1" "$(sed 's/\([^=]*\)=\(.*\)/"\1":"\2"/' "$networks/$1" | paste -sd, -)"
    exit 0 ;;
  "network create")
    labels=
    while [ $# -gt 0 ]; do
      case "$1" in
        --) shift; break ;;
        --disable-dns|--ignore|--internal|--ipv6) shift ;;
        --dns|-d|--driver|--gateway|--interface-name|--ip-range|--ipam-driver|-o|--opt|--route|--subnet) shift 2 ;;
        --label) labels="$labels$2
"; shift 2 ;;
        -*) refuse "$1" ;;
        *) break ;;
      esac
    done
    [ -e "$networks/$1" ] && {{ echo "Error: network name $1 already used: network already exists" >&2; exit 125; }}
    printf '%s' "$labels" > "$networks/$1"
    echo "$1"; exit 0 ;;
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
    [ -e "$networks/$1" ] || {{
      [ -n "$force" ] && exit 0
      echo "Error: unable to find network with name or ID $1: network not found" >&2; exit 1
    }}
    rm "$networks/$1"
    echo "$1"; exit 0 ;;
  "ps -a"|"network ls") exit 0 ;;
esac
echo "Error: not a command of this stub: $command $*" >&2
exit 125
"#,
        networks.display()
    )
}

/// The labels of the marker network of the project `app`, as the stub of
/// [`podman_that_keeps_networks`] keeps them: a line each.
fn marker_network(networks: &std::path::Path) -> String {
    fs::read_to_string(networks.join("lusid-compose-marker-app"))
        .expect("the marker network is there")
}

/// podman 5.4.2 takes no `--replace` on `network create`, and a create
/// it refuses leaves the project with no marker, so every run brings the
/// project up again. The later preview reads the marker the apply left.
#[test]
fn the_marker_install_passes_podman_network_create_no_flag_that_podman_5_4_2_does_not_list() {
    let scratch = project_with(ENV_FILE);
    let networks = scratch.dir.path().join("networks");
    let podman = podman_that_keeps_networks(&networks);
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
    assert_eq!(
        marker_network(&networks),
        format!("lusid.compose_project=app\nlusid.compose_config_hash={MARKER}\n"),
        "{run}"
    );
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

/// A marker network that came to be after the probe, as one another run
/// made, is in the install's way: `network create` refuses a name that is
/// taken. The install leaves the marker of the files it brought up.
#[test]
fn a_marker_install_that_meets_a_marker_network_leaves_the_new_marker() {
    let scratch = project_with(ENV_FILE);
    let networks = scratch.dir.path().join("networks");
    fs::create_dir(&networks).expect("create the networks' directory");
    let podman_compose = format!(
        "#!/bin/sh\nprintf 'lusid.compose_config_hash=stale\\n' > '{}'\n",
        networks.join("lusid-compose-marker-app").display()
    );

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_networks(&networks)),
            ("podman-compose", &podman_compose),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        marker_network(&networks),
        format!("lusid.compose_project=app\nlusid.compose_config_hash={MARKER}\n"),
        "{run}"
    );
}

/// podman 5.4.2 takes no `--ignore` on `network rm`. A project whose env
/// file changed is brought down and up again: the old marker is removed
/// first, and the new one installed last.
#[test]
fn a_recreate_passes_podman_network_rm_no_flag_that_podman_5_4_2_does_not_list() {
    let scratch = project_with(OTHER_ENV_FILE);
    let networks = scratch.dir.path().join("networks");
    fs::create_dir(&networks).expect("create the networks' directory");
    fs::write(
        networks.join("lusid-compose-marker-app"),
        format!("lusid.compose_project=app\nlusid.compose_config_hash={MARKER}\n"),
    )
    .expect("write the marker network of the first env file");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_WITH_AN_ENV_FILE,
        &["--yes"],
        &[
            ("podman", &podman_that_keeps_networks(&networks)),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        marker_network(&networks),
        format!("lusid.compose_project=app\nlusid.compose_config_hash={OTHER_MARKER}\n"),
        "{run}"
    );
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

/// The marker is a word of no command the worker starts, so under
/// `sudo: true` it reaches the script through `sudo`, on its stdin.
#[test]
fn an_up_and_mark_under_sudo_hands_the_script_the_marker_on_its_stdin() {
    let scratch = project_with(ENV_FILE);
    let networks = scratch.dir.path().join("networks");
    let asked = scratch.dir.path().join("sudo.log");

    let run = run_worker_with_programs(
        scratch.dir.path(),
        PROJECT_UNDER_SUDO,
        &["--yes"],
        &[
            ("sudo", &sudo_that_grants(&asked)),
            ("podman", &podman_that_keeps_networks(&networks)),
            ("podman-compose", "#!/bin/sh\nexit 0\n"),
        ],
    );

    assert_eq!(run.code, Some(0), "{run}");
    let asked = fs::read_to_string(&asked).expect("sudo was asked");
    assert!(asked.contains("sh -c IFS= read -r marker"), "{asked}");
    assert_eq!(
        marker_network(&networks),
        format!("lusid.compose_project=app\nlusid.compose_config_hash={MARKER_UNDER_SUDO}\n"),
        "{run}"
    );
    for digits in [MARKER_UNDER_SUDO, &MARKER_UNDER_SUDO[..16]] {
        assert!(!run.stdout.contains(digits), "the stream: {run}");
        assert!(!run.stderr.contains(digits), "the worker's log: {run}");
    }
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
             step after it failed, the install of the marker network \
             `lusid-compose-marker-app`, which is a `podman network rm` of one that is there \
             and then a `podman network create`"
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
    let run = within_budget("a run whose podman-compose prints past a pipe", move || {
        run_worker_with_programs(
            &dir,
            &plan,
            &["--yes"],
            &[("podman-compose", &podman_compose)],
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
        &[(
            "podman-compose",
            &podman_compose_that_prints_its_env_file(7),
        )],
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
