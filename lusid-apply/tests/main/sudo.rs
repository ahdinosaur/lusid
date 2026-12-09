//! The probes that run a program under `sudo: true`, each run whole
//! against a stub `sudo`, and the worker as the helper `sudo` asks for a
//! password. The stub exits as `sudo(8)` says `sudo` does, so these hold
//! what a run makes of an ending under `sudo`, and nothing of `sudo`
//! itself. No test here has root.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::json;

use lusid_apply_stdio::{AppUpdate, Sequenced};

use crate::{
    harness::{Run, Scratch, run_worker_with_programs, within_budget},
    preview::{answer, change_set},
};

/// A `sudo` that refuses: it starts nothing and exits 1, as `sudo` does
/// where it wants a password and is given none, or its policy says no.
const REFUSES: &str = "#!/bin/sh\necho 'sudo: a password is required' >&2\nexit 1\n";

/// A `sudo` that grants and wants no password: it drops its `-A` and runs
/// the command, whose exit is then its own, and runs no helper. A command
/// that is not on `PATH` is `sudo`'s own failure, 1. A first argument that
/// is not `-A` is no call of the worker's.
pub(crate) const GRANTS: &str = "#!/bin/sh
[ \"$1\" = -A ] || { echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }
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
const NOTHING_THERE: &str = "#!/bin/sh
case \"$2\" in
  exists) exit 1 ;;
esac
echo \"Error: no such object: $3\" >&2
exit 125
";

/// What a real `sudo` hands its helper as the prompt, for a user `mikey`.
const PROMPT: &str = "[sudo] password for mikey: ";

/// A `sudo` that grants as [`GRANTS`] does, and first writes the program
/// the helper it was named leads to and the helper's mark, as it finds
/// each in its environment, as the two lines of `named`. The helper is a
/// link to the worker's binary for as long as the worker runs, which it
/// does while its `sudo` does.
fn grants_and_writes_its_helper_to(named: &Path) -> String {
    GRANTS.replacen(
        "shift\n",
        &format!(
            "shift\nprintf '%s\\n%s\\n' \"$(readlink -f \"${{SUDO_ASKPASS-}}\")\" \"${{LUSID_ASKPASS-}}\" > '{}'\n",
            named.display()
        ),
        1,
    )
}

/// A `sudo` that wants a password, as sudo 1.9.16p2 was seen to: it runs
/// the helper `SUDO_ASKPASS` names, once, with the prompt as its one
/// argument, and reads the password from the helper's stdout. Where it
/// reads none it runs nothing, says so in sudo's two lines and exits 1.
/// Where it reads one it grants. It appends what the helper wrote on its
/// stdout, in brackets, and how the helper exited to `asked`, a line for
/// each time it asked.
fn asks_and_writes_what_the_helper_said_to(asked: &Path) -> String {
    format!(
        "#!/bin/sh
[ \"$1\" = -A ] || {{ echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }}
shift
[ -n \"${{SUDO_ASKPASS-}}\" ] || {{ echo 'sudo: no askpass program specified, try setting SUDO_ASKPASS' >&2; exit 1; }}
password=$(\"$SUDO_ASKPASS\" '{PROMPT}' </dev/null)
echo \"[$password] $?\" >> '{}'
[ -n \"$password\" ] || {{ echo 'sudo: no password was provided' >&2; echo 'sudo: a password is required' >&2; exit 1; }}
exec \"$@\"
",
        asked.display()
    )
}

/// A `command` under `sudo: true` that will change: its probe and its
/// install each run under `sudo`.
const COMMAND_INSTALL: &str = r#"  - module: "@resource/command"
    id: "tool"
    params:
      status: "install"
      is_installed: "false"
      install: "true"
      sudo: true
"#;

/// A group that is not on this machine. Its probe reads the group
/// database with no `sudo`, and its one operation is `sudo groupadd`.
const GROUP_PRESENT: &str = r#"  - module: "@resource/group"
    id: "made"
    params:
      state: "present"
      name: "lusid-test-no-such-group"
"#;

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

const COMMAND: &str = "command:tool";
const CONTAINER: &str = "podman:redis";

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

/// The error the run ended with.
fn ending_error(run: &Run) -> &serde_json::Value {
    &run.events.last().expect("a final event")["RunEnded"]["Failed"]["error"]
}

/// What the worker says as `sudo`'s helper: it names the prompt it was
/// handed.
fn helper_said(prompt: &str) -> String {
    format!("sudo's prompt: `{}`", prompt.trim_end())
}

#[test]
fn under_a_sudo_that_wants_no_password_a_sudo_item_is_applied_and_the_helper_the_worker_named_is_never_run()
 {
    let scratch = Scratch::where_a_program_runs();
    let named = scratch.dir.path().join("named");
    let sudo = grants_and_writes_its_helper_to(&named);
    let plan = format!("{PLAN}{COMMAND_INSTALL}");

    let run = run_worker_with_programs(scratch.dir.path(), &plan, &["--yes"], &[("sudo", &sudo)]);

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    // `sudo` was named the worker's own binary, with the mark that tells
    // the worker `sudo` started it.
    let named = fs::read_to_string(&named).expect("the stub wrote what it was named");
    let worker = fs::canonicalize(worker()).expect("the built worker is there");
    assert_eq!(named, format!("{}\n1\n", worker.display()), "{run}");
    // The helper writes a line wherever it runs, and the run holds none.
    let said = helper_said(PROMPT);
    assert!(!run.stdout.contains(&said), "{run}");
    assert!(!run.stderr.contains(&said), "{run}");
}

#[test]
fn under_a_sudo_that_wants_a_password_the_helper_is_run_with_the_prompt_as_its_one_argument_and_answers_nothing()
 {
    let scratch = Scratch::where_a_program_runs();
    let asked = scratch.dir.path().join("asked");
    let sudo = asks_and_writes_what_the_helper_said_to(&asked);
    let plan = format!("{PLAN}{COMMAND_INSTALL}");

    let run = run_worker_with_programs(scratch.dir.path(), &plan, &["--yes"], &[("sudo", &sudo)]);

    // Asked once, at the run's first privileged step: the helper wrote no
    // password and exited 1.
    let asked = fs::read_to_string(&asked).expect("the stub asked the helper");
    assert_eq!(asked, "[] 1\n", "{run}");
    // The helper names the prompt it was handed, in the step's error.
    let message = ending_error(&run)["message"].as_str().expect("a message");
    assert!(message.contains(&helper_said(PROMPT)), "{run}");
}

#[test]
fn where_sudo_wants_a_password_a_preview_fails_in_the_probe_and_an_apply_at_the_operation_each_with_what_sudo_said()
 {
    // The probe of a `command` under `sudo: true` runs under `sudo`.
    let scratch = Scratch::where_a_program_runs();
    let asked = scratch.dir.path().join("asked");
    let sudo = asks_and_writes_what_the_helper_said_to(&asked);
    let run = run_worker_with_programs(
        scratch.dir.path(),
        &format!("{PLAN}{COMMAND_INSTALL}"),
        &["--preview"],
        &[("sudo", &sudo)],
    );
    assert_probe_failed(&run, COMMAND);
    let message = ending_error(&run)["message"].as_str().expect("a message");
    assert!(message.contains("sudo: a password is required"), "{run}");

    // The probe of a group runs no `sudo`, so the apply reaches the
    // operation, which is the first thing of the run `sudo` is asked for.
    let scratch = Scratch::where_a_program_runs();
    let asked = scratch.dir.path().join("asked");
    let sudo = asks_and_writes_what_the_helper_said_to(&asked);
    let run = run_worker_with_programs(
        scratch.dir.path(),
        &format!("{PLAN}{GROUP_PRESENT}"),
        &["--yes"],
        &[("sudo", &sudo)],
    );
    assert_eq!(run.code, Some(1), "{run}");
    let error = ending_error(&run);
    assert_eq!(error["kind"], "Operation", "{run}");
    assert_eq!(
        error["atoms"],
        json!(["group:lusid-test-no-such-group"]),
        "{run}"
    );
    assert_eq!(run.events_named("OperationApplyStart").len(), 1, "{run}");
    let asked = fs::read_to_string(&asked).expect("the stub asked the helper");
    assert_eq!(asked, "[] 1\n", "{run}");
    // An operation's output is streamed as it comes, so its error holds
    // the command and its exit, and the stream what `sudo` wrote.
    let message = error["message"].as_str().expect("a message");
    assert!(message.contains("sudo -A groupadd"), "{run}");
    let said: Vec<u8> = run
        .stdout
        .lines()
        .map(|line| serde_json::from_str::<Sequenced>(line).expect("a line of the stream"))
        .filter_map(|line| match line.event {
            AppUpdate::OperationApplyStderr { stderr, .. } => Some(stderr),
            _ => None,
        })
        .flatten()
        .collect();
    let said = String::from_utf8(said).expect("text");
    assert!(said.contains("sudo: a password is required"), "{run}");
}

/// The worker, started as `sudo` starts its helper: the mark in its
/// environment and `args` as its arguments. Its stdin is a pipe whose
/// other end stays open until it has ended, so a helper that read its
/// stdin would never end.
fn as_sudo_starts_its_helper(args: &[&str]) -> std::process::Output {
    let (stdin, held_open) = std::io::pipe().expect("make a pipe");
    let mut helper = Command::new(worker());
    helper
        .args(args)
        .env_clear()
        .env("LUSID_ASKPASS", "1")
        .stdin(Stdio::from(stdin));
    let output = within_budget("the helper to end", move || {
        helper.output().expect("start the worker as the helper")
    });
    drop(held_open);
    output
}

/// The built worker, as cargo names it to this test's run.
fn worker() -> std::ffi::OsString {
    std::env::var_os("CARGO_BIN_EXE_lusid-apply")
        .expect("CARGO_BIN_EXE_lusid-apply is set: cargo and nextest name the worker to a test")
}

#[test]
fn the_worker_started_as_sudo_s_helper_writes_no_password_exits_1_and_reads_nothing() {
    let output = as_sudo_starts_its_helper(&[PROMPT]);

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains(&helper_said(PROMPT)), "{stderr}");
}

/// `sudo` hands its helper the prompt and nothing else. A worker that
/// finds the mark and any other arguments was not started by `sudo`, and
/// is no run either: it says so, and reads no argument as a flag.
#[test]
fn a_worker_that_finds_the_helper_s_mark_and_not_one_argument_refuses_by_name_and_runs_nothing() {
    for args in [&[][..], &["--list-runs", "--log=debug"], &[PROMPT, "more"]] {
        let output = as_sudo_starts_its_helper(args);

        assert_eq!(output.status.code(), Some(2), "{args:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "", "{args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains("LUSID_ASKPASS"), "{args:?}: {stderr}");
    }
}
