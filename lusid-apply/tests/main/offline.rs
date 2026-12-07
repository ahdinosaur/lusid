//! A worker that is told its machine is not booted, by `--offline`: what
//! it refuses before any probe, and what the commands it starts find.
//! Each test runs the worker on the test's own machine, told it is
//! offline. No test here enters a root.

use std::fs;

use crate::{
    harness::{Run, Scratch, run_worker_with_programs},
    preview::{answer, change_set},
};

/// A `sudo` that refuses: it starts nothing and exits 1, as `sudo -n` does
/// where a password is required.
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
const SECRET: &str = r#"  - module: "@resource/secret"
    id: "token"
    params:
      name: "api_token"
      path: "{target}/token"
"#;

/// A container, wanted gone.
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

/// With no `--offline` the worker refuses nothing of the plans above, sets
/// neither variable, and wraps a `sudo: true` item in `sudo`.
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
    assert_eq!(error["kind"], "Probe", "{run}");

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
