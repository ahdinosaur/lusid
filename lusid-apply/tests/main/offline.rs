//! A worker that is told its machine is not booted, by `--offline`: what
//! it refuses before any probe, and what the commands it starts find.
//! Each test runs the worker on the test's own machine, told it is
//! offline. No test here enters a root.

use std::fs;

use crate::harness::{Run, Scratch, records, run_worker_with_programs};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::preview::{answer, change_set};

/// A `sudo` that refuses: it starts nothing and exits 1, as `sudo` does
/// where it wants a password and is given none.
const REFUSES: &str = "#!/bin/sh\necho 'sudo: a password is required' >&2\nexit 1\n";

/// A `podman` on a machine that holds nothing: `exists` answers 1.
const NOTHING_THERE: &str = "#!/bin/sh
case \"$2\" in
  exists) exit 1 ;;
esac
echo \"Error: no such object: $3\" >&2
exit 125
";

/// An item `made`, a file under the scratch target, then `rest`.
fn plan(scratch: &Scratch, rest: &str) -> String {
    let target = scratch.target();
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "made"
    params:
      state: "present"
      path: "{target}/made"
{}"#,
        rest.replace("{target}", &target.to_string())
    )
}

/// A secret, which no key of a root can decrypt.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const SECRET: &str = r#"  - module: "@resource/secret"
    id: "token"
    params:
      name: "api_token"
      path: "{target}/token"
"#;

/// A container, wanted gone.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const CONTAINER: &str = r#"  - module: "@resource/podman"
    id: "redis"
    params:
      state: "absent"
      name: "redis"
"#;

/// A handler on the file's own item, which starts a container.
const STARTS_A_CONTAINER: &str = r#"    on_change:
      - module: "@operation/podman"
        params:
          action: "start"
          name: "redis"
"#;

fn run(scratch: &Scratch, plan: &str, args: &[&str]) -> Run {
    let programs = [("sudo", REFUSES), ("podman", NOTHING_THERE)];
    run_worker_with_programs(scratch.dir.path(), plan, args, &programs)
}

/// The run ended as a plan error whose message holds `named`, with no
/// probe started and nothing written under the target.
fn assert_refused_before_any_probe(scratch: &Scratch, run: &Run, named: &str) {
    assert_eq!(run.code, Some(1), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Plan", "{run}");
    assert_eq!(error["file"], "plan.lusid", "{run}");
    let message = error["message"].as_str().expect("the error's message");
    assert!(message.contains(named), "the error names the item: {run}");
    assert_eq!(
        run.events_named("ResourceStatesNodeStart").len(),
        0,
        "no probe was started: {run}"
    );
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{run}");
}

// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn an_offline_run_whose_plan_holds_a_secret_or_a_podman_item_ends_as_a_plan_error_that_names_the_item_with_no_probe_started_and_nothing_written()
 {
    let scratch = Scratch::where_a_program_runs();
    let token = format!(
        "token in plan.lusid (file:{}/token)",
        scratch.target().display()
    );
    for (item, named) in [
        (SECRET, token.as_str()),
        (CONTAINER, "redis in plan.lusid (podman@user:redis)"),
    ] {
        let plan = plan(&scratch, item);
        for mode in [&["--yes"][..], &["--preview"][..]] {
            let args = [&["--offline"][..], mode].concat();
            let run = run(&scratch, &plan, &args);
            assert_refused_before_any_probe(&scratch, &run, named);
        }
    }
}

// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn the_same_offline_plan_with_a_selection_that_leaves_the_item_out_runs() {
    for item in [SECRET, CONTAINER] {
        let scratch = Scratch::where_a_program_runs();
        let plan = plan(&scratch, item);
        let run = run(&scratch, &plan, &["--offline", "--yes", "--select", "made"]);
        assert_eq!(run.code, Some(0), "{run}");
        assert_eq!(scratch.target_holds(), ["made"], "{run}");
    }
}

#[test]
fn an_item_whose_on_change_is_a_podman_operation_is_a_plan_error_offline() {
    let scratch = Scratch::where_a_program_runs();
    let plan = plan(&scratch, STARTS_A_CONTAINER);
    let run = run(&scratch, &plan, &["--offline", "--yes"]);
    assert_refused_before_any_probe(
        &scratch,
        &run,
        "made in plan.lusid (its on_change operation Podman::Start",
    );
}

/// A command and a file, each under `sudo: true`. The command writes the
/// two systemd variables as it finds them into `said`.
const UNDER_SUDO: &str = r#"  - module: "@resource/command"
    id: "said"
    params:
      status: "install"
      is_installed: "test -e {target}/said"
      install: "echo $SYSTEMD_OFFLINE-$SYSTEMD_IN_CHROOT > {target}/said"
      sudo: true
  - module: "@resource/file"
    id: "raised"
    params:
      state: "present"
      path: "{target}/raised"
      sudo: true
"#;

/// A `sudo` that grants, and writes each command it was asked for as a
/// line of `log`.
fn sudo_that_logs(log: &std::path::Path) -> String {
    format!(
        "#!/bin/sh\nshift\necho \"$@\" >> {}\nexec \"$@\"\n",
        log.display()
    )
}

#[test]
fn a_child_of_an_offline_worker_has_both_systemd_variables_set_and_an_item_marked_sudo_runs_with_no_sudo()
 {
    let scratch = Scratch::where_a_program_runs();
    let log = scratch.dir.path().join("sudo.log");
    let plan = plan(&scratch, UNDER_SUDO);
    let sudo = sudo_that_logs(&log);

    let run = run_worker_with_programs(
        scratch.dir.path(),
        &plan,
        &["--offline", "--yes"],
        &[("sudo", sudo.as_str())],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(scratch.target_holds(), ["made", "raised", "said"], "{run}");
    let said = fs::read_to_string(scratch.target().join("said")).expect("read what was said");
    assert_eq!(said, "1-1\n", "{run}");
    assert!(!log.exists(), "sudo was started: {run}");
}

/// A command that writes the two variables the worker reads its own
/// directories from, as it finds them, into `said`.
const SAYS_ITS_DIRECTORIES: &str = r#"  - module: "@resource/command"
    id: "said"
    params:
      status: "install"
      is_installed: "test -e {target}/said"
      install: "echo state=$XDG_STATE_HOME cache=$XDG_CACHE_HOME > {target}/said"
"#;

#[test]
fn a_child_of_an_offline_worker_is_given_neither_directory_variable_and_the_worker_keeps_its_record_where_one_said()
 {
    // Told it is offline, the worker reads both and hands on neither.
    let offline = Scratch::where_a_program_runs();
    let built = run(
        &offline,
        &plan(&offline, SAYS_ITS_DIRECTORIES),
        &["--offline", "--yes"],
    );
    assert_eq!(built.code, Some(0), "{built}");
    let said = fs::read_to_string(offline.target().join("said")).expect("read what was said");
    assert_eq!(said, "state= cache=\n", "{built}");
    // The record is under the state directory the worker was started
    // with, which the harness points inside the scratch directory.
    assert_eq!(records(offline.dir.path()).len(), 1, "{built}");

    // On a live machine a command is started with what the worker was.
    let live = Scratch::where_a_program_runs();
    let applied = run(&live, &plan(&live, SAYS_ITS_DIRECTORIES), &["--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let said = fs::read_to_string(live.target().join("said")).expect("read what was said");
    let dir = live.dir.path().display();
    assert_eq!(
        said,
        format!("state={dir}/state cache={dir}/cache\n"),
        "{applied}"
    );
}

/// A handler on the file's own item, which restarts nginx, and a unit
/// wanted enabled and running.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const RESTARTS_AND_A_UNIT: &str = r#"    on_change:
      - module: "@operation/systemd"
        params:
          action: "restart"
          name: "nginx.service"
  - module: "@resource/systemd"
    id: "unit"
    params:
      name: "nginx.service"
"#;

/// A `systemctl` that writes each command it was asked for as a line of
/// `log`, and answers for a unit that is there, disabled and stopped:
/// `is-enabled` as systemd 257 does, with the word and exit 1, and `show`
/// with the three properties the live probe reads.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
fn systemctl_that_logs(log: &std::path::Path) -> String {
    format!(
        "#!/bin/sh
echo \"$@\" >> {}
case \"$1\" in
  is-enabled) echo disabled; exit 1 ;;
  show) printf 'LoadState=loaded\\nActiveState=inactive\\nUnitFileState=disabled\\n' ;;
esac
exit 0
",
        log.display()
    )
}

/// A `sudo` that grants: it drops its `-A` and runs the command.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const GRANTS: &str = "#!/bin/sh\nshift\nexec \"$@\"\n";

/// Run the worker over [`RESTARTS_AND_A_UNIT`] with `args`, and give the
/// run with each command `systemctl` was asked for, in order.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub(crate) fn run_with_a_unit(scratch: &Scratch, args: &[&str]) -> (Run, Vec<String>) {
    let log = scratch.dir.path().join("systemctl.log");
    let _ = fs::remove_file(&log);
    let systemctl = systemctl_that_logs(&log);
    let plan = plan(scratch, RESTARTS_AND_A_UNIT);
    let programs = [("sudo", GRANTS), ("systemctl", systemctl.as_str())];
    let run = run_worker_with_programs(scratch.dir.path(), &plan, args, &programs);
    let asked = fs::read_to_string(&log).unwrap_or_default();
    (run, asked.lines().map(str::to_owned).collect())
}

// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const NOT_BOOTED_UNIT: &str = "systemd:nginx.service";

/// Offline the unit is asked `is-enabled` and enabled, and nothing is
/// started: not the unit, which the run says it left, and not the
/// handler's restart, which the run says is nothing to do.
// Rests on systemd, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn an_offline_worker_reads_a_unit_s_enabling_and_sets_it_and_starts_and_restarts_nothing() {
    let scratch = Scratch::where_a_program_runs();
    let (run, asked) = run_with_a_unit(&scratch, &["--offline", "--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        asked,
        [
            "is-enabled -- nginx.service",
            "--no-ask-password enable -- nginx.service",
        ],
        "{run}"
    );
    let probed = run.events_named("ResourceStatesNodeComplete");
    let unit = probed
        .iter()
        .find(|event| event["atom"] == NOT_BOOTED_UNIT)
        .expect("the unit was probed");
    assert_eq!(
        unit["state"]["Systemd"],
        serde_json::json!({ "enabled": false, "active": null }),
        "{run}"
    );
    assert_eq!(
        run.events_named("ResourceLeftOffline"),
        [&serde_json::json!({ "atom": NOT_BOOTED_UNIT, "left": "Start" })],
        "{run}"
    );
    let restart =
        serde_json::json!({ "Systemd": { "Restart": { "name": "nginx.service", "user": false } } });
    assert_eq!(
        run.events_named("OperationsLeftOffline"),
        [&serde_json::json!({ "resource_epoch": 0, "operations": [restart] })],
        "{run}"
    );
}

// Rests on systemd, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn an_offline_preview_s_change_set_says_what_is_left_and_an_offline_apply_held_to_it_is_as_approved()
 {
    let scratch = Scratch::where_a_program_runs();
    let (run, asked) = run_with_a_unit(&scratch, &["--offline", "--preview"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(asked, ["is-enabled -- nginx.service"], "{run}");
    let change_set = change_set(&run);
    let unit = answer(change_set, NOT_BOOTED_UNIT);
    assert_eq!(unit["left_offline"], "Start", "{run}");
    assert_eq!(
        unit["answer"]["Change"]["change"]["Systemd"],
        serde_json::json!({ "name": "nginx.service", "enable": true, "active": null, "user": false }),
        "{run}"
    );
    // The operations are as the plan declares them, and the one that is
    // nothing to do is marked.
    let handler = &change_set["handlers"][0];
    assert_eq!(
        handler["left_offline"][0]["Systemd"]["Restart"]["name"], "nginx.service",
        "{run}"
    );
    assert_eq!(handler["operations"], handler["left_offline"], "{run}");

    // An apply held to that change set is as approved: it enables the
    // unit, and starts and restarts nothing.
    let kept = scratch.dir.path().join("change-set.json");
    fs::write(&kept, change_set.to_string()).expect("write the change set");
    let kept = kept.display().to_string();
    let (held, asked) = run_with_a_unit(&scratch, &["--offline", "--change-set", &kept]);
    assert_eq!(held.code, Some(0), "{held}");
    assert_eq!(
        asked,
        [
            "is-enabled -- nginx.service",
            "--no-ask-password enable -- nginx.service",
        ],
        "{held}"
    );
    assert!(held.events_named("EpochReady").is_empty(), "{held}");
}

// Rests on systemd, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn a_unit_with_user_true_is_a_plan_error_offline_that_names_the_item() {
    let scratch = Scratch::where_a_program_runs();
    let of_a_user = r#"  - module: "@resource/systemd"
    id: "sync"
    params:
      name: "syncthing.service"
      user: true
"#;
    let plan = plan(&scratch, of_a_user);
    for mode in ["--yes", "--preview"] {
        let run = run(&scratch, &plan, &["--offline", mode]);
        assert_refused_before_any_probe(
            &scratch,
            &run,
            "sync in plan.lusid (systemd@user:syncthing.service)",
        );
    }
}

/// With no `--offline` the unit is probed with `show`, enabled and
/// started, and the handler restarts it: no event says that anything was
/// left.
// Rests on systemd, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_not_told_it_is_offline_probes_a_unit_with_show_and_starts_and_restarts_it() {
    let scratch = Scratch::where_a_program_runs();
    let (run, mut asked) = run_with_a_unit(&scratch, &["--yes"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        asked.first().map(String::as_str),
        Some("show --property=LoadState,ActiveState,UnitFileState -- nginx.service"),
        "{run}"
    );
    asked.remove(0);
    asked.sort();
    assert_eq!(
        asked,
        [
            "--no-ask-password enable -- nginx.service",
            "--no-ask-password restart -- nginx.service",
            "--no-ask-password start -- nginx.service",
        ],
        "{run}"
    );
    assert!(run.events_named("ResourceLeftOffline").is_empty(), "{run}");
    assert!(
        run.events_named("OperationsLeftOffline").is_empty(),
        "{run}"
    );
}

/// With no `--offline` the worker refuses nothing of the plans above, sets
/// neither variable, and wraps a `sudo: true` item in `sudo`.
// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_not_told_it_is_offline_behaves_as_before_for_the_same_plans() {
    // The container is probed, found gone, and is no change.
    let scratch = Scratch::where_a_program_runs();
    let with_a_container = plan(&scratch, CONTAINER);
    let previewed = run(&scratch, &with_a_container, &["--preview"]);
    assert_eq!(previewed.code, Some(0), "{previewed}");
    let container = answer(change_set(&previewed), "podman@user:redis");
    assert_eq!(
        container["answer"]["NoChange"],
        serde_json::json!({}),
        "{previewed}"
    );
    let applied = run(&scratch, &with_a_container, &["--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(scratch.target_holds(), ["made"], "{applied}");

    // The secret fails at its probe: the worker was handed no key.
    let scratch = Scratch::where_a_program_runs();
    let with_a_secret = plan(&scratch, SECRET);
    let run = run(&scratch, &with_a_secret, &["--preview"]);
    assert_eq!(run.code, Some(1), "{run}");
    let error = &run.events.last().expect("a final event")["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Probes", "{run}");

    // Each command of a `sudo: true` item goes through `sudo`, and finds
    // neither variable.
    let scratch = Scratch::where_a_program_runs();
    let log = scratch.dir.path().join("sudo.log");
    let under_sudo = plan(&scratch, UNDER_SUDO);
    let sudo = sudo_that_logs(&log);
    let run = run_worker_with_programs(
        scratch.dir.path(),
        &under_sudo,
        &["--yes"],
        &[("sudo", sudo.as_str())],
    );
    assert_eq!(run.code, Some(0), "{run}");
    let said = fs::read_to_string(scratch.target().join("said")).expect("read what was said");
    assert_eq!(said, "-\n", "{run}");
    let asked = fs::read_to_string(&log).expect("sudo was started");
    assert!(
        asked.contains("raised"),
        "the file was made under sudo: {asked}"
    );
}
