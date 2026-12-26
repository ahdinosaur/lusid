//! The probes that run a program under `sudo: true`, each run whole
//! against a stub `sudo`, the worker as the helper `sudo` asks for a
//! password, and a run that asks its front end for that password, once
//! more after each wrong one. The stub exits as `sudo(8)` says `sudo` does, so these hold what a run
//! makes of an ending under `sudo`, and nothing of `sudo` itself. No test
//! here has root, and none starts this machine's own `sudo`.

use std::fs;
use std::io::{Read as _, Write as _};
use std::path::Path;
use std::process::{Command, Stdio};

use serde_json::{Value, json};

use lusid_apply_stdio::{AppUpdate, Sequenced};

use crate::{
    harness::{
        Gate, Held, Run, Say, Scratch, Worker, built_worker, password, password_line,
        path_with_programs, read_as_far_as, read_with, records, run_worker_with_programs,
        run_worker_with_programs_answering, start_read, start_worker, wait_for, within_budget,
    },
    preview::{answer, change_set},
};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::harness::{RUNS_AS_ROOT, ScratchVarLib, Who, start_worker_leading_a_session};

/// A `sudo` that grants the command a run authenticates with, `true`, and
/// refuses every other: it starts nothing and exits 1, as `sudo` does
/// where its policy says no to a command.
const REFUSES: &str = "#!/bin/sh
[ \"$2\" = true ] && exit 0
echo 'sudo: a password is required' >&2
exit 1
";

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
/// `true` and nothing else, so no `podman`, whatever this machine holds.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const GRANTS_WHERE_ROOT_HAS_ONLY_SH: &str = "#!/bin/sh
shift
[ \"$1\" = true ] && exit 0
sh=$(command -v sh)
PATH=/lusid-test-no-such-dir
export PATH
[ \"$1\" = sh ] || { echo \"sudo: $1: command not found\" >&2; exit 1; }
shift
exec \"$sh\" \"$@\"
";

/// A `podman` on a machine that holds nothing: `exists` answers 1, and
/// every other command fails as podman does for a thing that is not there.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const NOTHING_THERE: &str = "#!/bin/sh
case \"$2\" in
  exists) exit 1 ;;
esac
echo \"Error: no such object: $3\" >&2
exit 125
";

/// What a real `sudo` hands its helper as the prompt, for a user `mikey`.
const PROMPT: &str = "[sudo] password for mikey: ";

/// A `sudo` that grants as [`GRANTS`] does, and first appends the program
/// the helper it was named leads to and the helper's mark, as it finds
/// each in its environment, as two lines of `named`, for each time it is
/// started. The helper is a link to the worker's binary for as long as the
/// worker runs, which it does while its `sudo` does.
fn grants_and_writes_its_helper_to(named: &Path) -> String {
    GRANTS.replacen(
        "shift\n",
        &format!(
            "shift\nprintf '%s\\n%s\\n' \"$(readlink -f \"${{SUDO_ASKPASS-}}\")\" \"${{LUSID_ASKPASS-}}\" >> '{}'\n",
            named.display()
        ),
        1,
    )
}

/// The password the stub `sudo` of [`wants_a_password`] grants on.
const PASSWORD: &str = "rehearsal-hunter2";

/// A `sudo` that wants a password, as sudo 1.9.16p2 was seen to:
///
/// - It runs the helper `SUDO_ASKPASS` names with the prompt as its one
///   argument, and with its own stdin and stderr, and reads the password
///   from the helper's stdout.
/// - Where it reads none it runs nothing, says so and exits 1.
/// - Where it reads a wrong one it says `Sorry, try again.` and asks again,
///   `tries` times at most, as its `passwd_tries` says: three on a machine
///   whose sudoers names no other number.
/// - Where it reads [`PASSWORD`] it grants, and keeps that for the process
///   that started it: a later start by the same parent asks nothing.
///
/// It appends to `asked`, a line for each time it asked: what the helper
/// wrote on its stdout, in brackets, how the helper exited, and the
/// helper's mark. Its grants are files beside `asked`.
fn wants_a_password_within(tries: u32, asked: &Path) -> String {
    format!(
        "#!/bin/sh
[ \"$1\" = -A ] || {{ echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }}
shift
granted='{asked}'.granted.$PPID
if [ ! -e \"$granted\" ]; then
  [ -n \"${{SUDO_ASKPASS-}}\" ] || {{ echo 'sudo: no askpass program specified, try setting SUDO_ASKPASS' >&2; exit 1; }}
  wrong=0
  while :; do
    password=$(\"$SUDO_ASKPASS\" '{PROMPT}')
    echo \"[$password] $? ${{LUSID_ASKPASS-}}\" >> '{asked}'
    if [ -z \"$password\" ]; then
      echo 'sudo: no password was provided' >&2
      if [ $wrong -eq 0 ]; then echo 'sudo: a password is required' >&2; else echo \"sudo: $wrong incorrect password attempt\" >&2; fi
      exit 1
    fi
    [ \"$password\" = '{PASSWORD}' ] && break
    wrong=$((wrong + 1))
    [ $wrong -lt {tries} ] || {{ echo \"sudo: $wrong incorrect password attempts\" >&2; exit 1; }}
    echo 'Sorry, try again.' >&2
  done
  : > \"$granted\"
fi
exec \"$@\"
",
        asked = asked.display()
    )
}

/// A `sudo` that wants a password and asks for it three times at most, as
/// [`wants_a_password_within`] has it.
fn wants_a_password(asked: &Path) -> String {
    wants_a_password_within(3, asked)
}

/// A `sudo` that asks nothing as the run starts and asks later: it grants
/// the command a run authenticates with, `true`, with no password, and at
/// every other call asks as [`wants_a_password`] does, of a helper whose
/// stdin is no pipe of the run's. So the run it serves holds no password.
fn asks_after_the_start_and_writes_what_the_helper_said_to(asked: &Path) -> String {
    format!(
        "#!/bin/sh
[ \"$1\" = -A ] || {{ echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }}
shift
[ \"$1\" = true ] && exit 0
[ -n \"${{SUDO_ASKPASS-}}\" ] || {{ echo 'sudo: no askpass program specified, try setting SUDO_ASKPASS' >&2; exit 1; }}
password=$(\"$SUDO_ASKPASS\" '{PROMPT}' </dev/null)
echo \"[$password] $? ${{LUSID_ASKPASS-}}\" >> '{}'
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
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const GROUP_PRESENT: &str = r#"  - module: "@resource/group"
    id: "made"
    params:
      state: "present"
      name: "lusid-test-no-such-group"
"#;

/// The key of the one atom of [`FIRST`].
const FIRST_KEY: &str = "command:first";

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
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const CONTAINER_ABSENT: &str = r#"  - module: "@resource/podman"
    id: "redis"
    params:
      state: "absent"
      name: "redis"
      sudo: true
"#;

const COMMAND: &str = "command:tool";
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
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

/// The atom `key` cannot be probed yet: it is unknown where something it
/// requires is still to be applied, and its probe has failed where nothing
/// is. Either way the probe gave no state.
fn assert_cannot_be_probed_yet(item: &str, key: &str, programs: &[(&str, &str)]) {
    let run = preview_after_a_change(item, programs);
    assert_eq!(run.code, Some(0), "{run}");
    let unknown = answer(change_set(&run), key);
    assert_eq!(
        unknown["answer"],
        json!({ "Unknown": { "waits_on": [FIRST_KEY] } }),
        "{run}"
    );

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

// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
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

// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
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

// Rests on podman, a resource type for Linux alone.
#[cfg(target_os = "linux")]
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
fn under_a_sudo_that_wants_no_password_the_run_writes_no_ask_and_the_helper_the_worker_named_is_never_run()
 {
    let scratch = Scratch::where_a_program_runs();
    let named = scratch.dir.path().join("named");
    let sudo = grants_and_writes_its_helper_to(&named);
    let plan = format!("{PLAN}{COMMAND_INSTALL}");

    let run = run_worker_with_programs(scratch.dir.path(), &plan, &["--yes"], &[("sudo", &sudo)]);

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    assert_eq!(run.events_named(ASKS).len(), 0, "{run}");
    // `sudo` was named the worker's own binary at each start, with the
    // mark that tells the worker `sudo` started it: first the one that has
    // the helper read its stdin, for the start the run authenticates with,
    // and then the one that has it answer nothing.
    let named = fs::read_to_string(&named).expect("the stub wrote what it was named");
    let worker = fs::canonicalize(built_worker()).expect("the built worker is there");
    let named: Vec<&str> = named.lines().collect();
    let (helpers, marks): (Vec<&str>, Vec<&str>) =
        named.chunks(2).map(|start| (start[0], start[1])).unzip();
    assert!(
        helpers.iter().all(|helper| Path::new(helper) == worker),
        "{named:?}"
    );
    assert_eq!(marks[0], "stdin", "{named:?}");
    assert!(marks.len() > 1, "{named:?}");
    assert!(marks[1..].iter().all(|mark| *mark == "1"), "{named:?}");
    // The helper writes a line wherever it runs, and the run holds none.
    for said in [helper_said(PROMPT), "sudo asks:".to_owned()] {
        assert!(!run.stdout.contains(&said), "{run}");
        assert!(!run.stderr.contains(&said), "{run}");
    }
}

/// A run that `sudo` asked nothing as it started holds no password, and
/// asks nobody after its start: where `sudo` then asks at a later step,
/// the helper answers nothing and the step fails by `sudo`'s own words.
#[test]
fn where_sudo_asked_nothing_at_the_run_s_start_and_asks_later_the_helper_answers_nothing_and_the_run_asks_nobody()
 {
    let scratch = Scratch::where_a_program_runs();
    let asked = scratch.dir.path().join("asked");
    let sudo = asks_after_the_start_and_writes_what_the_helper_said_to(&asked);
    let plan = format!("{PLAN}{COMMAND_INSTALL}");

    let run = run_worker_with_programs_answering(
        scratch.dir.path(),
        &plan,
        &["--yes", "--answers"],
        &[("sudo", &sudo)],
        &[password(PASSWORD)],
    );

    // Asked once, at the run's first privileged step after its start: the
    // helper wrote no password and exited 1, under the mark that has it
    // answer nothing.
    let asked = fs::read_to_string(&asked).expect("the stub asked the helper");
    assert_eq!(asked, "[] 1 1\n", "{run}");
    assert_eq!(run.events_named(ASKS).len(), 0, "{run}");
    // The helper names the prompt it was handed, in the step's error.
    let message = ending_error(&run)["message"].as_str().expect("a message");
    assert!(message.contains(&helper_said(PROMPT)), "{run}");
}

// Rests on group, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn where_sudo_asked_nothing_at_the_run_s_start_and_asks_later_a_preview_fails_in_the_probe_and_an_apply_at_the_operation_each_with_what_sudo_said()
 {
    // The probe of a `command` under `sudo: true` runs under `sudo`.
    let scratch = Scratch::where_a_program_runs();
    let asked = scratch.dir.path().join("asked");
    let sudo = asks_after_the_start_and_writes_what_the_helper_said_to(&asked);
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
    // operation, which is the first thing after its start that `sudo` is
    // asked for.
    let scratch = Scratch::where_a_program_runs();
    let asked = scratch.dir.path().join("asked");
    let sudo = asks_after_the_start_and_writes_what_the_helper_said_to(&asked);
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
    assert_eq!(asked, "[] 1 1\n", "{run}");
    // An operation's output is streamed as it comes, so its error holds
    // the command and its exit, and the stream what `sudo` wrote.
    let message = error["message"].as_str().expect("a message");
    assert!(message.contains("sudo -A groupadd"), "{run}");
    assert!(
        printed(&run).contains("sudo: a password is required"),
        "{run}"
    );
}

/// Everything the operations of `run` printed, on both outputs, as the
/// stream holds it.
fn printed(run: &Run) -> String {
    let said: Vec<u8> = run
        .stdout
        .lines()
        .map(|line| serde_json::from_str::<Sequenced>(line).expect("a line of the stream"))
        .filter_map(|line| match line.event {
            AppUpdate::OperationApplyStdout { stdout, .. } => Some(stdout),
            AppUpdate::OperationApplyStderr { stderr, .. } => Some(stderr),
            _ => None,
        })
        .flatten()
        .collect();
    String::from_utf8(said).expect("text")
}

/// The event a run asks for the password with.
const ASKS: &str = "SudoAsks";

/// The event that says a probe has started, and the one that says an
/// operation has.
const PROBE_STARTS: &str = "ResourceStatesNodeStart";
const OPERATION_STARTS: &str = "OperationApplyStart";

/// Where the first event named `name` stands among those of `run`.
fn first(run: &Run, name: &str) -> Option<usize> {
    run.events
        .iter()
        .position(|event| event.get(name).is_some())
}

/// Run the worker over a plan of the one `item`, with `args`, on a machine
/// whose `sudo` wants [`PASSWORD`], answered with `answers`: the run, and
/// what the stub wrote of each time it asked its helper.
fn where_sudo_asks(item: &str, args: &[&str], answers: &[Say]) -> (Run, String) {
    let scratch = Scratch::where_a_program_runs();
    where_sudo_asks_within(3, &scratch, item, args, answers)
}

/// As [`where_sudo_asks`], in `scratch`, on a machine whose `sudo` asks
/// `tries` times at most.
fn where_sudo_asks_within(
    tries: u32,
    scratch: &Scratch,
    item: &str,
    args: &[&str],
    answers: &[Say],
) -> (Run, String) {
    let asked = scratch.dir.path().join("asked");
    let sudo = wants_a_password_within(tries, &asked);
    let run = run_worker_with_programs_answering(
        scratch.dir.path(),
        &format!("{PLAN}{item}"),
        args,
        &[("sudo", &sudo)],
        answers,
    );
    let asked = fs::read_to_string(&asked).unwrap_or_default();
    (run, asked)
}

/// What the stub writes for a helper that handed it `password`, with the
/// mark that has the helper read its stdin.
fn handed(password: &str) -> String {
    format!("[{password}] 0 stdin\n")
}

/// What the stub writes for a helper that was given nothing to hand over.
const HANDED_NOTHING: &str = "[] 1 stdin\n";

const SUCCEEDED_WITH_CHANGES: &str = r#"{"RunEnded":{"Succeeded":{"had_changes":true}}}"#;

#[test]
fn an_apply_with_a_sudo_item_writes_the_password_s_ask_before_any_operation_takes_the_password_from_its_stdin_hands_it_to_sudo_and_succeeds()
 {
    let (run, asked) = where_sudo_asks(
        COMMAND_INSTALL,
        &["--yes", "--answers"],
        &[password(PASSWORD)],
    );

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded: Value = serde_json::from_str(SUCCEEDED_WITH_CHANGES).unwrap();
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    // One ask, with sudo's prompt, ahead of every probe and operation.
    let asks = run.events_named(ASKS);
    assert_eq!(asks.len(), 1, "{run}");
    assert_eq!(asks[0]["prompt"], PROMPT.trim_end(), "{run}");
    let ask = first(&run, ASKS).expect("the ask");
    assert!(
        first(&run, PROBE_STARTS).is_some_and(|probe| ask < probe),
        "{run}"
    );
    assert!(
        first(&run, OPERATION_STARTS).is_some_and(|operation| ask < operation),
        "{run}"
    );
    // `sudo` was handed that password, once: the probe and the install
    // under `sudo` after it found what the first start was granted.
    assert_eq!(asked, handed(PASSWORD), "{run}");
}

/// Attach to the one run of `scratch` as a front end that answers, through
/// a worker in its reading mode, and read as far as the password's ask.
fn attached_at_the_password_s_ask(scratch: &Scratch) -> (Worker, Value) {
    let kept = records(scratch.dir.path());
    assert_eq!(kept.len(), 1, "one record: {kept:?}");
    let front_end = start_read(
        scratch.dir.path(),
        &["--show-run", &kept[0].0, "--follow", "--answers"],
    );
    let (_, _, ask) = read_as_far_as(&front_end, ASKS);
    (front_end, ask)
}

/// Write `line` on the stdin of `worker`.
fn say(worker: &mut Worker, line: &str) {
    let stdin = worker.stdin.as_mut().expect("the stdin is a pipe");
    stdin.write_all(line.as_bytes()).expect("write the line");
    stdin.flush().expect("flush the line");
}

/// A worker started over a plan of the one `item` with `args`, on a
/// machine whose `sudo` wants [`PASSWORD`], which has written the
/// password's ask: the worker, the rest of its stream, the token of the
/// ask, and where the stub writes what it asked.
fn started_where_sudo_asks(
    scratch: &Scratch,
    item: &str,
    args: &[&str],
) -> (
    Worker,
    std::io::BufReader<crate::harness::Reading>,
    String,
    std::path::PathBuf,
) {
    let asked = scratch.dir.path().join("asked");
    let sudo = wants_a_password(&asked);
    let path = path_with_programs(scratch.dir.path(), &[("sudo", &sudo)]);
    let path = path.into_string().expect("a PATH of text");
    let worker = start_worker(
        scratch.dir.path(),
        &format!("{PLAN}{item}"),
        args,
        &[("PATH", path)],
    );
    let (stream, _, ask) = read_as_far_as(&worker, ASKS);
    let token = ask["token"].as_str().expect("a token").to_owned();
    (worker, stream, token, asked)
}

/// The rest of `stream`, to its end.
fn the_rest(mut stream: std::io::BufReader<crate::harness::Reading>) -> String {
    within_budget("the stream to end", move || {
        let mut rest = String::new();
        stream.read_to_string(&mut rest).expect("read the stream");
        rest
    })
}

/// The last event of the lines `stream` holds.
fn last_event(stream: &str) -> Value {
    let line = stream.lines().last().expect("a last line");
    let mut line: Value = serde_json::from_str(line).expect("a line is one JSON value");
    line["event"].take()
}

/// The starter holds its stdin open and says nothing, so someone is there,
/// and the password comes by the run's road: a worker in its reading mode
/// that follows the run passes the line on.
#[test]
fn an_apply_takes_the_password_by_its_road_from_a_reading_worker_started_with_answers_and_succeeds()
{
    let scratch = Scratch::where_a_program_runs();
    let (starter, stream, token, asked) =
        started_where_sudo_asks(&scratch, COMMAND_INSTALL, &["--yes", "--answers"]);
    let (mut front_end, read) = attached_at_the_password_s_ask(&scratch);
    assert_eq!(read["token"], token, "both read the one ask");

    say(&mut front_end, &password_line(&token, PASSWORD));

    let rest = the_rest(stream);
    let succeeded: Value = serde_json::from_str(SUCCEEDED_WITH_CHANGES).unwrap();
    assert_eq!(last_event(&rest), succeeded, "{rest}");
    let (code, _, stderr) = wait_for(starter);
    assert_eq!(code, Some(0), "{stderr}");
    let asked = fs::read_to_string(&asked).expect("the stub asked the helper");
    assert_eq!(asked, handed(PASSWORD), "{stderr}");
    let (_, _, logged) = wait_for(front_end);
    assert!(!logged.contains(PASSWORD), "{logged}");
}

/// Every record `dir` keeps, one after another.
fn every_record(dir: &Path) -> String {
    let kept = records(dir);
    assert!(!kept.is_empty(), "a record is kept");
    kept.into_iter().map(|(_, record)| record).collect()
}

/// The password is handed to `sudo` and to nothing else. A line that is a
/// good answer, one that is no answer and holds it, and one that comes
/// while no ask stands, each leave it out of the stream, the run's record
/// and the worker's log at its most talkative.
#[test]
fn a_password_is_in_no_event_no_record_and_no_log_at_debug_for_a_good_answer_a_malformed_line_and_one_that_came_while_no_ask_stood()
 {
    let good = password(PASSWORD);
    // Whole, and with a key more than a password's line holds.
    let malformed = Say::Holding(format!(
        "{}\n",
        json!({ "token": crate::harness::TOKEN, "action": "password", "password": PASSWORD, "more": 1 })
    ));
    // No JSON at all.
    let bare = Say::Line(format!("{PASSWORD}\n"));
    // The second is read once the first has answered the ask, and the
    // third names an ask the run never made.
    let stray = Say::Holding(format!(
        "{}{}{}",
        password_line(crate::harness::TOKEN, PASSWORD),
        password_line(crate::harness::TOKEN, PASSWORD),
        password_line("00000000000000000000000000000000", PASSWORD),
    ));
    let cases = [
        ("good", good, Some(0)),
        ("malformed", malformed, Some(130)),
        ("bare", bare, Some(130)),
        ("stray", stray, Some(0)),
    ];
    for (case, said, code) in cases {
        let scratch = Scratch::where_a_program_runs();
        let asked = scratch.dir.path().join("asked");
        let sudo = wants_a_password(&asked);
        let run = run_worker_with_programs_answering(
            scratch.dir.path(),
            &format!("{PLAN}{COMMAND_INSTALL}"),
            &["--yes", "--answers", "--log", "trace"],
            &[("sudo", &sudo)],
            &[said],
        );

        assert_eq!(run.code, code, "{case}: {run}");
        assert_eq!(run.events_named(ASKS).len(), 1, "{case}: {run}");
        assert!(!run.stdout.contains(PASSWORD), "{case}: the stream: {run}");
        assert!(!run.stderr.contains(PASSWORD), "{case}: the log: {run}");
        let record = every_record(scratch.dir.path());
        assert!(!record.contains(PASSWORD), "{case}: the record: {record}");
        // The log did run at its most talkative, and says of each line no
        // more than that it came.
        assert!(run.stderr.contains("DEBUG"), "{case}: {run}");
        if case == "stray" {
            assert!(
                run.stderr.contains("dropped a password's line"),
                "{case}: {run}"
            );
        }
    }
}

/// The set's write is a privileged step of every apply by a worker that
/// is not root, under the one authentication a run makes at its start:
/// an apply of a plan with no step under `sudo` asks for the password
/// once, before any probe, and the start that keeps its set as root is
/// asked for none. A preview there keeps no set, and starts no `sudo`.
// Rests on a ScratchVarLib: a user namespace and a mount namespace,
// which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn an_apply_by_a_worker_that_is_not_root_asks_for_the_password_once_though_its_plan_has_no_step_under_sudo_and_keeps_its_set_as_root()
 {
    let machine = ScratchVarLib::new();
    let dir = machine.dir_of("worker");
    let asked = dir.join("asked");
    // As a machine's `sudo` does once it has the password: the command
    // runs as root.
    let sudo = wants_a_password(&asked).replace("exec \"$@\"", RUNS_AS_ROOT);
    assert!(sudo.contains(RUNS_AS_ROOT), "the stub grants root");
    let plan = crate::set::probing_plan(&dir.join("target"));

    let previewed = machine.run("worker", Who::NotRoot, &plan, &["--preview"], &sudo, &[]);
    assert_eq!(previewed.code, Some(0), "{previewed}");
    assert_eq!(previewed.events_named(ASKS).len(), 0, "{previewed}");
    assert!(!asked.exists(), "a preview started sudo: {previewed}");

    let args = &["--yes", "--answers"];
    let run = machine.run(
        "worker",
        Who::NotRoot,
        &plan,
        args,
        &sudo,
        &[password(PASSWORD)],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(run.events_named(ASKS).len(), 1, "{run}");
    let ask = first(&run, ASKS).expect("the ask");
    assert!(
        first(&run, PROBE_STARTS).is_some_and(|probe| ask < probe),
        "{run}"
    );
    // `sudo` was handed the password once, by the start the run
    // authenticates with: the start that keeps the set found the grant.
    let asked = fs::read_to_string(&asked).expect("the stub asked the helper");
    assert_eq!(asked, handed(PASSWORD), "{run}");
    assert_eq!(machine.var_lib_holds(), crate::set::the_set_as_root_s());
}

// Rests on group, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn a_run_with_no_privileged_step_starts_no_sudo() {
    // A `sudo` that says it was started, and grants nothing.
    let said = |started: &Path| {
        format!(
            "#!/bin/sh\necho \"$*\" >> '{}'\nexit 1\n",
            started.display()
        )
    };
    // An apply of a `command` with no `sudo: true`, and a preview of a
    // group, whose probe reads the group database as the worker's user.
    let cases = [
        (FIRST.to_owned(), "--yes"),
        (format!("{PLAN}{GROUP_PRESENT}"), "--preview"),
    ];
    for (plan, flag) in cases {
        let scratch = Scratch::where_a_program_runs();
        let started = scratch.dir.path().join("started");
        let sudo = said(&started);

        let run = run_worker_with_programs(scratch.dir.path(), &plan, &[flag], &[("sudo", &sudo)]);

        assert_eq!(run.code, Some(0), "{flag}: {run}");
        assert_eq!(run.events_named(ASKS).len(), 0, "{flag}: {run}");
        assert!(!started.exists(), "{flag}: sudo was started: {run}");
    }
}

#[test]
fn a_preview_asks_for_the_password_before_its_first_privileged_probe_and_an_apply_before_its_first_change_and_before_any_ask_about_a_change()
 {
    let (preview, asked) = where_sudo_asks(
        COMMAND_INSTALL,
        &["--preview", "--answers"],
        &[password(PASSWORD)],
    );
    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(preview.events_named("ChangeSet").len(), 1, "{preview}");
    let ask = first(&preview, ASKS).expect("the preview asks");
    assert!(
        first(&preview, PROBE_STARTS).is_some_and(|probe| ask < probe),
        "{preview}"
    );
    assert_eq!(asked, handed(PASSWORD), "{preview}");

    // An apply that asks about each epoch: the password first, then the
    // epoch, then the change.
    let (apply, asked) = where_sudo_asks(
        COMMAND_INSTALL,
        &["--answers"],
        &[password(PASSWORD), Say::Yes],
    );
    assert_eq!(apply.code, Some(0), "{apply}");
    let order = [ASKS, PROBE_STARTS, "EpochReady", OPERATION_STARTS]
        .map(|name| first(&apply, name).unwrap_or_else(|| panic!("no {name}: {apply}")));
    assert!(order.is_sorted(), "{order:?}: {apply}");
    assert_eq!(apply.events_named(ASKS).len(), 1, "{apply}");
    assert_eq!(asked, handed(PASSWORD), "{apply}");
}

/// Beside `--preview` and beside `--yes`, `--answers` means one thing:
/// whoever started the worker answers the password's ask.
#[test]
fn a_preview_started_with_answers_and_an_apply_under_yes_and_answers_take_the_password_on_their_stdin()
 {
    for flags in [&["--preview", "--answers"][..], &["--yes", "--answers"]] {
        let (run, asked) = where_sudo_asks(COMMAND_INSTALL, flags, &[password(PASSWORD)]);
        assert_eq!(run.code, Some(0), "{flags:?}: {run}");
        assert_eq!(asked, handed(PASSWORD), "{flags:?}: {run}");
    }
}

/// The run made no probe and ran no operation.
fn assert_started_nothing(run: &Run) {
    for name in [PROBE_STARTS, OPERATION_STARTS, "EpochReady"] {
        assert_eq!(run.events_named(name).len(), 0, "{name}: {run}");
    }
}

/// Nothing of `stream`, a run's lines so far, is a probe, an operation or
/// an ask about a change.
fn assert_no_line_starts_anything(stream: &str) {
    for name in [PROBE_STARTS, OPERATION_STARTS, "EpochReady"] {
        assert!(!stream.contains(&format!("\"{name}\"")), "{name}: {stream}");
    }
}

/// A worker started as [`started_where_sudo_asks`] starts one, whose
/// starter has left by the time it asks: its stdin is closed, so nobody
/// is there at the password's ask.
fn started_with_nobody_there(
    scratch: &Scratch,
    args: &[&str],
) -> (
    Worker,
    std::io::BufReader<crate::harness::Reading>,
    String,
    std::path::PathBuf,
) {
    let asked = scratch.dir.path().join("asked");
    let sudo = wants_a_password(&asked);
    let path = path_with_programs(scratch.dir.path(), &[("sudo", &sudo)]);
    let path = path.into_string().expect("a PATH of text");
    let mut worker = start_worker(
        scratch.dir.path(),
        &format!("{PLAN}{COMMAND_INSTALL}"),
        args,
        &[("PATH", path)],
    );
    drop(worker.stdin.take());
    let (stream, read, ask) = read_as_far_as(&worker, ASKS);
    assert_no_line_starts_anything(&read);
    let token = ask["token"].as_str().expect("a token").to_owned();
    (worker, stream, token, asked)
}

/// A run that nobody can type into has nobody there as it asks for the
/// password: no `--answers`, or a starter that has left. It waits at the
/// ask, having probed and run nothing, for a person to attach. A worker
/// in its reading mode that follows the run with `--answers` is how one
/// does: the password's line it passes on by the road lets the run go on
/// to its end. `--yes` is no password, and a preview waits as an apply
/// does.
///
/// That the wait ends by the time, with the run as one that needs
/// approval, is held over a clock a test steps: in `answers.rs`, by
/// `a_run_with_nobody_there_waits_at_the_password_s_ask_and_once_the_stepped_clock_passes_the_time_the_ask_has_nobody_to_answer_it`,
/// and in `lib.rs` by the test of `ended_with_no_password`.
#[test]
fn a_run_with_nobody_there_waits_at_the_password_s_ask_with_nothing_probed_and_goes_on_to_its_end_once_a_reading_worker_that_attaches_by_the_road_writes_the_password_s_line()
 {
    for flags in [&["--yes"][..], &["--preview"], &["--yes", "--answers"]] {
        let scratch = Scratch::where_a_program_runs();
        let (starter, stream, token, asked) = started_with_nobody_there(&scratch, flags);
        let (mut front_end, read) = attached_at_the_password_s_ask(&scratch);
        assert_eq!(read["token"], token, "{flags:?}: both read the one ask");

        say(&mut front_end, &password_line(&token, PASSWORD));

        let rest = the_rest(stream);
        let ended = last_event(&rest);
        assert!(
            ended["RunEnded"].get("Succeeded").is_some(),
            "{flags:?}: {rest}"
        );
        let (code, _, stderr) = wait_for(starter);
        assert_eq!(code, Some(0), "{flags:?}: {stderr}");
        let asked = fs::read_to_string(&asked).expect("the stub asked the helper");
        assert_eq!(asked, handed(PASSWORD), "{flags:?}: {stderr}");
        let (_, _, logged) = wait_for(front_end);
        assert!(!logged.contains(PASSWORD), "{flags:?}: {logged}");
    }
}

/// A cancel ends the wait of a run with nobody there, as it ends any ask:
/// the run ends as aborted, and its `sudo` was handed nothing.
#[test]
fn a_cancel_ends_the_wait_of_a_run_with_nobody_there_at_the_password_s_ask_and_the_run_ends_as_aborted()
 {
    for flags in [&["--yes"][..], &["--preview"]] {
        let scratch = Scratch::where_a_program_runs();
        let (starter, stream, _token, asked) = started_with_nobody_there(&scratch, flags);
        let kept = records(scratch.dir.path());

        let (code, _, stderr) = read_with(scratch.dir.path(), &["--cancel-run", &kept[0].0]);
        assert_eq!(code, Some(0), "{flags:?}: {stderr}");

        let rest = the_rest(stream);
        let aborted = json!({ "RunEnded": { "Aborted": {
            "resource_epoch": 0,
            "at": "SudoAsk",
            "by": "Cancel",
        } } });
        assert_eq!(last_event(&rest), aborted, "{flags:?}: {rest}");
        assert_no_line_starts_anything(&rest);
        let (code, _, stderr) = wait_for(starter);
        assert_eq!(code, Some(130), "{flags:?}: {stderr}");
        let asked = fs::read_to_string(&asked).expect("the stub asked the helper");
        assert_eq!(asked, HANDED_NOTHING, "{flags:?}: {stderr}");
    }
}

/// Three passwords `sudo` does not take, none of them a part of another
/// or of [`PASSWORD`].
const WRONG: [&str; 3] = ["mistyped-hunter3", "rehearsal-hunter4", "caps-lock-HUNTER2"];

/// Whether each ask of `run`, in order, says that it follows a wrong
/// password.
fn each_follows_a_wrong_password(run: &Run) -> Vec<bool> {
    run.events_named(ASKS)
        .iter()
        .map(|ask| {
            ask["after_wrong_password"]
                .as_bool()
                .expect("an ask says whether it follows a wrong password")
        })
        .collect()
}

#[test]
fn a_wrong_password_and_then_the_right_one_give_two_asks_the_second_of_which_says_it_follows_a_wrong_password_and_the_run_succeeds()
 {
    let (run, asked) = where_sudo_asks(
        COMMAND_INSTALL,
        &["--yes", "--answers"],
        &[password(WRONG[0]), password(PASSWORD)],
    );

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded: Value = serde_json::from_str(SUCCEEDED_WITH_CHANGES).unwrap();
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    assert_eq!(each_follows_a_wrong_password(&run), [false, true], "{run}");
    // Each ask is one of its own, and both stand ahead of every probe.
    let asks = run.events_named(ASKS);
    assert_ne!(asks[0]["token"], asks[1]["token"], "{run}");
    assert_eq!(asks[1]["prompt"], PROMPT.trim_end(), "{run}");
    let last_ask = run
        .events
        .iter()
        .rposition(|event| event.get(ASKS).is_some())
        .expect("an ask");
    assert!(
        first(&run, PROBE_STARTS).is_some_and(|probe| last_ask < probe),
        "{run}"
    );
    // The one `sudo` was handed each password, by a helper of its own.
    assert_eq!(
        asked,
        format!("{}{}", handed(WRONG[0]), handed(PASSWORD)),
        "{run}"
    );
}

/// The run ended as failed by its environment, exit 2, having made no
/// probe and run no operation: the message of its error.
fn message_of_a_run_sudo_did_not_grant(run: &Run) -> &str {
    assert_eq!(run.code, Some(2), "{run}");
    let error = ending_error(run);
    assert_eq!(error["kind"], "Environment", "{run}");
    assert_started_nothing(run);
    error["message"].as_str().expect("a message")
}

#[test]
fn under_a_sudo_of_three_tries_three_wrong_passwords_end_the_run_as_failed_with_no_operation_run_three_asks_in_its_stream_and_an_error_that_says_three()
 {
    let (run, asked) = where_sudo_asks(
        COMMAND_INSTALL,
        &["--yes", "--answers"],
        &WRONG.map(password),
    );

    let message = message_of_a_run_sudo_did_not_grant(&run);
    assert!(
        message.contains("sudo asked for the password 3 times and granted nothing"),
        "{run}"
    );
    assert!(message.contains("the password was wrong"), "{run}");
    // What `sudo` said is there, and what the helper said is not.
    assert!(message.contains("Sorry, try again."), "{run}");
    assert!(!message.contains("sudo asks:"), "{run}");
    assert_eq!(
        each_follows_a_wrong_password(&run),
        [false, true, true],
        "{run}"
    );
    assert_eq!(asked, WRONG.map(handed).concat(), "{run}");
}

/// The number is how many passwords this run handed over, and no number
/// the run holds for what `sudo` allows.
#[test]
fn under_a_sudo_of_two_tries_two_wrong_passwords_end_the_run_as_failed_with_two_asks_and_an_error_that_says_two()
 {
    let scratch = Scratch::where_a_program_runs();
    let (run, asked) = where_sudo_asks_within(
        2,
        &scratch,
        COMMAND_INSTALL,
        &["--yes", "--answers"],
        &[password(WRONG[0]), password(WRONG[1])],
    );

    let message = message_of_a_run_sudo_did_not_grant(&run);
    assert!(
        message.contains("sudo asked for the password 2 times and granted nothing"),
        "{run}"
    );
    assert_eq!(each_follows_a_wrong_password(&run), [false, true], "{run}");
    assert_eq!(
        asked,
        format!("{}{}", handed(WRONG[0]), handed(WRONG[1])),
        "{run}"
    );
}

/// A front end that gives a wrong password and then leaves has answered
/// the first ask and not the second, which then has nobody there: the run
/// waits at it as at the first, and the next front end to attach answers
/// it.
#[test]
fn a_front_end_that_leaves_after_a_wrong_password_leaves_the_run_waiting_at_the_second_ask_which_the_next_front_end_answers()
 {
    let scratch = Scratch::where_a_program_runs();
    let (mut starter, stream, token, asked) =
        started_where_sudo_asks(&scratch, COMMAND_INSTALL, &["--yes", "--answers"]);
    say(&mut starter, &password_line(&token, WRONG[0]));
    drop(starter.stdin.take());

    // The reading worker reads the record from its start, so the first
    // ask it reads is the one that was answered.
    let kept = records(scratch.dir.path());
    let mut front_end = start_read(
        scratch.dir.path(),
        &["--show-run", &kept[0].0, "--follow", "--answers"],
    );
    let (followed, _, _) = read_as_far_as(&front_end, ASKS);
    let second = {
        use std::io::BufRead as _;
        let mut followed = followed;
        within_budget("the run to ask again", move || {
            loop {
                let mut line = String::new();
                let got = followed.read_line(&mut line).expect("read the record");
                assert_ne!(got, 0, "the run ended before it asked again");
                let line: Value = serde_json::from_str(&line).expect("a line is one JSON value");
                if let Some(ask) = line["event"].get(ASKS) {
                    return ask.clone();
                }
            }
        })
    };
    assert_eq!(second["after_wrong_password"], true, "{second}");
    let second = second["token"].as_str().expect("a token");
    say(&mut front_end, &password_line(second, PASSWORD));

    let rest = the_rest(stream);
    let succeeded: Value = serde_json::from_str(SUCCEEDED_WITH_CHANGES).unwrap();
    assert_eq!(last_event(&rest), succeeded, "{rest}");
    let (code, _, stderr) = wait_for(starter);
    assert_eq!(code, Some(0), "{stderr}");
    let asked = fs::read_to_string(&asked).expect("the stub asked the helper");
    assert_eq!(
        asked,
        format!("{}{}", handed(WRONG[0]), handed(PASSWORD)),
        "{stderr}"
    );
    wait_for(front_end);
}

/// Each helper reads one line, so a password of two lines would answer
/// two helpers, the second with an ask nobody answered. And `sudo` takes
/// a password as far as its first carriage return, so it would grant on
/// a text the redactor does not hold. Each is no answer, and nothing of
/// it reaches `sudo`, though what stands before the cut is the password.
#[test]
fn a_password_that_holds_a_line_end_or_a_carriage_return_is_no_answer_and_ends_the_run_as_aborted_with_nothing_handed_to_sudo()
 {
    for cut in ['\n', '\r'] {
        let cut_by_sudo = format!("{PASSWORD}{cut}second-line");
        let (run, asked) = where_sudo_asks(
            COMMAND_INSTALL,
            &["--yes", "--answers", "--log", "debug"],
            &[password(&cut_by_sudo)],
        );

        assert_eq!(run.code, Some(130), "{cut:?}: {run}");
        let aborted = json!({ "RunEnded": { "Aborted": {
            "resource_epoch": 0,
            "at": "SudoAsk",
            "by": "NotAnAnswer",
        } } });
        assert_eq!(run.events.last(), Some(&aborted), "{cut:?}: {run}");
        assert_eq!(run.events_named(ASKS).len(), 1, "{cut:?}: {run}");
        assert_started_nothing(&run);
        assert_eq!(asked, HANDED_NOTHING, "{cut:?}: {run}");
        assert!(run.stderr.contains("holds a line end"), "{cut:?}: {run}");
        assert!(!run.stderr.contains(PASSWORD), "{cut:?}: {run}");
        assert!(!run.stdout.contains(PASSWORD), "{cut:?}: {run}");
    }
}

/// A wrong password is often a letter from the right one, and is kept as
/// the right one is: out of the stream, the record and the log, for a run
/// that is then given the right one and for one that never is.
#[test]
fn no_wrong_password_is_in_the_run_s_stream_its_record_or_the_worker_s_log_at_debug() {
    let then_right = [password(WRONG[0]), password(WRONG[1]), password(PASSWORD)];
    let each_wrong = WRONG.map(password);
    let cases = [
        ("then the right one", &then_right[..], Some(0)),
        ("each wrong", &each_wrong[..], Some(2)),
    ];
    for (case, answers, code) in cases {
        let scratch = Scratch::where_a_program_runs();
        let (run, _) = where_sudo_asks_within(
            3,
            &scratch,
            COMMAND_INSTALL,
            &["--yes", "--answers", "--log", "debug"],
            answers,
        );

        assert_eq!(run.code, code, "{case}: {run}");
        assert_eq!(run.events_named(ASKS).len(), 3, "{case}: {run}");
        let record = every_record(scratch.dir.path());
        for given in WRONG.into_iter().chain([PASSWORD]) {
            assert!(!run.stdout.contains(given), "{case}: the stream: {run}");
            assert!(!run.stderr.contains(given), "{case}: the log: {run}");
            assert!(!record.contains(given), "{case}: the record: {record}");
        }
        // The log did run at debug, and says that `sudo` asked again.
        assert!(run.stderr.contains("DEBUG"), "{case}: {run}");
        assert!(run.stderr.contains("sudo asks again"), "{case}: {run}");
    }
}

/// A no to the password's ask, and a yes, which is no password.
#[test]
fn a_refusal_to_give_the_password_ends_the_run_as_aborted_at_that_ask_and_so_does_a_yes() {
    for (said, by) in [(Say::No, "No"), (Say::Yes, "NotAnAnswer")] {
        let (run, asked) = where_sudo_asks(COMMAND_INSTALL, &["--yes", "--answers"], &[said]);

        assert_eq!(run.code, Some(130), "{by}: {run}");
        let aborted = json!({ "RunEnded": { "Aborted": {
            "resource_epoch": 0,
            "at": "SudoAsk",
            "by": by,
        } } });
        assert_eq!(run.events.last(), Some(&aborted), "{by}: {run}");
        assert_started_nothing(&run);
        assert_eq!(asked, HANDED_NOTHING, "{by}: {run}");
    }
}

/// A cancel is heard while the run waits on a password, as at any ask, and
/// the `sudo` that waits ends: its helper is given nothing.
#[test]
fn a_cancel_ends_a_run_that_waits_on_a_password_as_aborted_and_ends_the_sudo_that_waits() {
    let scratch = Scratch::where_a_program_runs();
    let (starter, stream, _token, asked) =
        started_where_sudo_asks(&scratch, COMMAND_INSTALL, &["--yes", "--answers"]);
    let kept = records(scratch.dir.path());

    let (code, _, stderr) = read_with(scratch.dir.path(), &["--cancel-run", &kept[0].0]);
    assert_eq!(code, Some(0), "{stderr}");

    let rest = the_rest(stream);
    let aborted = json!({ "RunEnded": { "Aborted": {
        "resource_epoch": 0,
        "at": "SudoAsk",
        "by": "Cancel",
    } } });
    assert_eq!(last_event(&rest), aborted, "{rest}");
    // The starter's stdin was open all along.
    let (code, _, stderr) = wait_for(starter);
    assert_eq!(code, Some(130), "{stderr}");
    let asked = fs::read_to_string(&asked).expect("the stub asked the helper");
    assert_eq!(asked, HANDED_NOTHING, "{stderr}");
}

/// A `command` under `sudo: true` whose install prints `password`, and
/// whose text does not hold it: what a plan names itself is the plan's.
fn command_that_prints(password: &str) -> String {
    let (first, second) = password.split_once('-').expect("the password has a `-`");
    COMMAND_INSTALL.replace(
        r#"install: "true""#,
        &format!(r#"install: "printf 'the password is %s-%s, as given' {first} {second}""#),
    )
}

#[test]
fn a_command_that_prints_the_password_has_redacted_in_its_place_on_the_stream() {
    let (run, _) = where_sudo_asks(
        &command_that_prints(PASSWORD),
        &["--yes", "--answers"],
        &[password(PASSWORD)],
    );

    assert_eq!(run.code, Some(0), "{run}");
    let printed = printed(&run);
    assert!(
        printed.contains("the password is <redacted>, as given"),
        "{printed}: {run}"
    );
    assert!(!printed.contains(PASSWORD), "{printed}");
    assert!(!run.stdout.contains(PASSWORD), "{run}");
}

/// The redactor holds a wrong password for the rest of the run, as it
/// holds the right one.
#[test]
fn a_command_that_prints_a_wrong_password_the_run_was_given_has_redacted_in_its_place_on_the_stream()
 {
    let (run, _) = where_sudo_asks(
        &command_that_prints(WRONG[0]),
        &["--yes", "--answers"],
        &[password(WRONG[0]), password(PASSWORD)],
    );

    assert_eq!(run.code, Some(0), "{run}");
    let printed = printed(&run);
    assert!(
        printed.contains("the password is <redacted>, as given"),
        "{printed}: {run}"
    );
    assert!(!run.stdout.contains(WRONG[0]), "{run}");
}

/// The worker, started as `sudo` starts the helper of the one start a run
/// authenticates with: the mark says the password is on its stdin, which
/// holds `given` and then ends.
fn as_sudo_starts_the_helper_that_reads_its_stdin(given: &str) -> std::process::Output {
    let mut helper = Command::new(built_worker());
    helper
        .arg(PROMPT)
        .env_clear()
        .env("LUSID_ASKPASS", "stdin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let given = given.to_owned();
    within_budget("the helper to end", move || {
        let mut helper = helper.spawn().expect("start the worker as the helper");
        let mut stdin = helper.stdin.take().expect("the stdin is a pipe");
        stdin.write_all(given.as_bytes()).expect("write the stdin");
        drop(stdin);
        helper.wait_with_output().expect("wait on the helper")
    })
}

#[test]
fn the_helper_of_the_start_a_run_authenticates_with_says_that_sudo_asks_and_prints_the_one_line_its_stdin_gives_or_nothing()
 {
    let asks = format!("lusid-apply: sudo asks: {}\n", PROMPT.trim_end());

    // One line, and nothing past it.
    let output =
        as_sudo_starts_the_helper_that_reads_its_stdin("hunter2 and more\nthe next line\n");
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "hunter2 and more\n"
    );
    assert_eq!(String::from_utf8_lossy(&output.stderr), asks);

    // A stdin that ends with no whole line gives nothing: an empty line
    // would read as a wrong password.
    for nothing in ["", "no line end"] {
        let output = as_sudo_starts_the_helper_that_reads_its_stdin(nothing);
        assert_eq!(output.status.code(), Some(1), "{nothing:?}");
        assert_eq!(String::from_utf8_lossy(&output.stdout), "", "{nothing:?}");
        assert_eq!(String::from_utf8_lossy(&output.stderr), asks, "{nothing:?}");
    }
}

/// The worker, started as `sudo` starts its helper: the mark in its
/// environment and `args` as its arguments. Its stdin is a pipe whose
/// other end stays open until it has ended, so a helper that read its
/// stdin would never end.
fn as_sudo_starts_its_helper(args: &[&str]) -> std::process::Output {
    let (stdin, held_open) = std::io::pipe().expect("make a pipe");
    let mut helper = Command::new(built_worker());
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

/// A `sudo` that wants a password as [`wants_a_password`] does, and tells
/// a call the run authenticates with from a later one by the helper's
/// mark, whose word before any `:` it writes to `asked` in the mark's
/// place.
///
/// - Where `keeps` is false its grant lasts for no later call, as under
///   `timestamp_timeout=0`: it asks at every call. Where it is true it
///   keeps what it granted for the process that started it.
/// - At a later call it takes `later`, and at the run's start
///   [`PASSWORD`]. It writes the mark of a later call, whole, to `asked`
///   with `.mark` after it.
/// - `-v` runs nothing once it has granted.
///
/// The helper is its own child, as a real `sudo`'s is, and not a child of
/// a shell between them: the run tells one `sudo` from the next by the
/// helper's parent.
fn asks_as_the_mark_says(asked: &Path, keeps: bool, later: &str) -> String {
    format!(
        "#!/bin/sh
[ \"$1\" = -A ] || {{ echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }}
shift
granted='{asked}'.granted.$PPID
if [ {keeps} = false ] || [ ! -e \"$granted\" ]; then
  [ -n \"${{SUDO_ASKPASS-}}\" ] || {{ echo 'sudo: no askpass program specified, try setting SUDO_ASKPASS' >&2; exit 1; }}
  kind=${{LUSID_ASKPASS%%:*}}
  want='{PASSWORD}'
  [ \"$kind\" = run ] && want='{later}'
  [ \"$kind\" = run ] && echo \"$LUSID_ASKPASS\" > '{asked}'.mark
  wrong=0
  while :; do
    \"$SUDO_ASKPASS\" '{PROMPT}' > '{asked}'.said.$$
    code=$?
    read -r password < '{asked}'.said.$$ || password=
    echo \"[$password] $code $kind\" >> '{asked}'
    if [ -z \"$password\" ]; then
      echo 'sudo: no password was provided' >&2
      if [ $wrong -eq 0 ]; then echo 'sudo: a password is required' >&2; else echo \"sudo: $wrong incorrect password attempt\" >&2; fi
      exit 1
    fi
    [ \"$password\" = \"$want\" ] && break
    wrong=$((wrong + 1))
    [ $wrong -lt 3 ] || {{ echo \"sudo: $wrong incorrect password attempts\" >&2; exit 1; }}
    echo 'Sorry, try again.' >&2
  done
  : > \"$granted\"
fi
[ \"$1\" = -v ] && exit 0
exec \"$@\"
",
        asked = asked.display()
    )
}

/// What the stub of [`asks_as_the_mark_says`] writes for a later call
/// whose helper the run gave `password`.
fn the_run_gave(password: &str) -> String {
    format!("[{password}] 0 run\n")
}

/// What that stub writes for a later call whose helper the run gave
/// nothing.
const THE_RUN_GAVE_NOTHING: &str = "[] 1 run\n";

/// Run the worker over a plan of the one `item` under `--yes --answers`,
/// at debug, on a machine whose `sudo` is `sudo` and that holds
/// `programs` beside it, answered with `answers`: the run, what the stub
/// `sudo` wrote to the file it is handed, and every record.
fn where_sudo_asks_later(
    sudo: impl Fn(&Path) -> String,
    item: &str,
    programs: &[(&str, &str)],
    answers: &[Say],
) -> (Run, String, String) {
    let scratch = Scratch::where_a_program_runs();
    let asked = scratch.dir.path().join("asked");
    let sudo = sudo(&asked);
    let mut all = vec![("sudo", sudo.as_str())];
    all.extend_from_slice(programs);
    let run = run_worker_with_programs_answering(
        scratch.dir.path(),
        &format!("{PLAN}{item}"),
        &["--yes", "--answers", "--log", "debug"],
        &all,
        answers,
    );
    let asked = fs::read_to_string(&asked).unwrap_or_default();
    let record = every_record(scratch.dir.path());
    (run, asked, record)
}

/// The grant of a real `sudo` runs out, after `timestamp_timeout`, and
/// the step after a long one then finds `sudo` asking again. Here it asks
/// at every call.
#[test]
fn a_run_whose_sudo_wants_a_password_again_at_each_later_step_goes_to_its_end_on_the_one_answer_with_one_ask_in_its_stream()
 {
    let (run, asked, record) = where_sudo_asks_later(
        |asked| asks_as_the_mark_says(asked, false, PASSWORD),
        COMMAND_INSTALL,
        &[],
        &[password(PASSWORD)],
    );

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded: Value = serde_json::from_str(SUCCEEDED_WITH_CHANGES).unwrap();
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    assert_eq!(run.events_named(ASKS).len(), 1, "{run}");
    // The start took the password from the run's stdin, and each `sudo`
    // after it, the probe's and the install's, from what the run holds.
    let later = asked
        .strip_prefix(&handed(PASSWORD))
        .unwrap_or_else(|| panic!("the start was handed the password: {asked}: {run}"));
    assert!(
        later.matches(&the_run_gave(PASSWORD)).count() >= 2,
        "{asked}: {run}"
    );
    assert_eq!(
        later.replace(&the_run_gave(PASSWORD), ""),
        "",
        "{asked}: {run}"
    );
    // The password is in no line of the stream, the record or the log.
    assert!(run.stderr.contains("DEBUG"), "{run}");
    assert!(!run.stdout.contains(PASSWORD), "the stream: {run}");
    assert!(!run.stderr.contains(PASSWORD), "the log: {run}");
    assert!(!record.contains(PASSWORD), "the record: {record}");
}

/// A package the AUR has, wanted on the machine.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const AUR_PACKAGE: &str = r#"  - module: "@resource/aur"
    id: "package"
    params:
      package: "lusid-test-package"
"#;

/// A `pacman` on a machine where a package is installed once `installed`
/// is there: `-Q` answers as pacman does, and any other call installs.
/// `-Q` alone lists every package, which is the one of [`AUR_PACKAGE`]
/// once it is installed. Before that it prints nothing and exits 1, as
/// pacman 7.0.0 did over a database that holds no package.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
fn pacman_over(installed: &Path) -> String {
    format!(
        "#!/bin/sh
if [ \"$*\" = -Q ]; then
  if [ -e '{installed}' ]; then echo 'lusid-test-package 1.0-1'; else exit 1; fi
elif [ \"$1\" = -Q ]; then
  if [ -e '{installed}' ]; then echo \"$2 1.0-1\"; else echo \"error: package '$2' was not found\" >&2; exit 1; fi
else
  : > '{installed}'
fi
",
        installed = installed.display()
    )
}

/// A `paru` that starts `sudo` itself, as its own child, with the flags
/// it was handed for `sudo`: once before it builds, where it was told to
/// loop, and once to install what it built. The loop's `sudo` is handed
/// what `--sudoloop=` gives, and `-v` where the flag gives nothing, as
/// paru 2.2.1 has it (`src/command_line.rs`).
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const PARU: &str = "#!/bin/sh
flags=
loop=
while [ $# -gt 0 ]; do
  case $1 in
    --sudoflags) flags=$2; shift ;;
    --sudoloop) loop=-v ;;
    --sudoloop=*) loop=${1#--sudoloop=} ;;
  esac
  shift
done
[ -z \"$loop\" ] || sudo $flags $loop || exit 1
sudo $flags pacman -U built.pkg.tar.zst
";

/// A `sudo` that grants every command with nothing asked and asks at
/// `-v`, as `sudo` does for a user with a `NOPASSWD` rule beside one that
/// asks (sudoers(5), `verifypw`). So the run's start asks nothing, the run
/// holds no password, and `-v` is given none. It appends a line to
/// `started` for each call: the program that started it, and its
/// arguments after `-A`.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
fn grants_and_asks_at_v(started: &Path) -> String {
    format!(
        "#!/bin/sh
[ \"$1\" = -A ] || {{ echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }}
shift
echo \"$(cat /proc/$PPID/comm): $*\" >> '{}'
if [ \"$1\" = -v ]; then
  echo 'sudo: no password was provided' >&2
  echo 'sudo: a password is required' >&2
  exit 1
fi
exec \"$@\"
",
        started.display()
    )
}

// Rests on aur, a resource type for Linux alone, and on `/proc`.
#[cfg(target_os = "linux")]
#[test]
fn a_paru_installs_where_sudo_grants_a_command_with_nothing_asked_and_asks_at_v() {
    let scratch = Scratch::where_a_program_runs();
    let installed = scratch.dir.path().join("installed");
    let pacman = pacman_over(&installed);
    let (run, started, _) = where_sudo_asks_later(
        grants_and_asks_at_v,
        AUR_PACKAGE,
        &[("pacman", &pacman), ("paru", PARU)],
        &[],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert!(installed.exists(), "{run}");
    assert!(run.events_named(ASKS).is_empty(), "{run}");
    // paru's own `sudo` before the build is the loop's, and runs what the
    // run's start does.
    let paru_calls: Vec<&str> = started
        .lines()
        .filter(|line| line.starts_with("paru: "))
        .collect();
    assert_eq!(
        paru_calls,
        ["paru: true", "paru: pacman -U built.pkg.tar.zst"],
        "{started}: {run}"
    );
}

// Rests on aur, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn a_paru_whose_own_sudo_wants_a_password_is_given_the_one_the_run_holds_and_installs_with_one_ask_in_the_run_s_stream()
 {
    let scratch = Scratch::where_a_program_runs();
    let installed = scratch.dir.path().join("installed");
    let pacman = pacman_over(&installed);
    // The stub keeps what it granted for the process that started it, as
    // `sudo` does with no terminal: the worker for its own, and `paru`
    // for the two it starts.
    let (run, asked, _) = where_sudo_asks_later(
        |asked| asks_as_the_mark_says(asked, true, PASSWORD),
        AUR_PACKAGE,
        &[("pacman", &pacman), ("paru", PARU)],
        &[password(PASSWORD)],
    );

    assert_eq!(run.code, Some(0), "{run}");
    assert!(installed.exists(), "{run}");
    assert_eq!(run.events_named(ASKS).len(), 1, "{run}");
    // The run's own `sudo` at its start, then `paru`'s first, which has
    // another parent and so no grant: its second found what its first was
    // granted.
    assert_eq!(
        asked,
        format!("{}{}", handed(PASSWORD), the_run_gave(PASSWORD)),
        "{run}"
    );
}

#[test]
fn a_wrong_password_at_the_start_is_asked_again_and_the_password_sudo_refused_is_handed_to_no_later_sudo()
 {
    // Wrong, then right, at the start: every later `sudo` is given the
    // one `sudo` took, and none the one it refused.
    let (run, asked, _) = where_sudo_asks_later(
        |asked| asks_as_the_mark_says(asked, false, PASSWORD),
        COMMAND_INSTALL,
        &[],
        &[password(WRONG[0]), password(PASSWORD)],
    );
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(each_follows_a_wrong_password(&run), [false, true], "{run}");
    let later = asked
        .strip_prefix(&format!("{}{}", handed(WRONG[0]), handed(PASSWORD)))
        .unwrap_or_else(|| panic!("the start was handed each password: {asked}: {run}"));
    assert!(later.contains(&the_run_gave(PASSWORD)), "{asked}: {run}");
    assert_eq!(
        later.replace(&the_run_gave(PASSWORD), ""),
        "",
        "{asked}: {run}"
    );

    // A later `sudo` that does not take the password the run holds asks
    // its helper again, and is given nothing: the run hands one `sudo`
    // no password twice, and asks nobody.
    let (run, asked, _) = where_sudo_asks_later(
        |asked| asks_as_the_mark_says(asked, false, "another-password"),
        COMMAND_INSTALL,
        &[],
        &[password(PASSWORD)],
    );
    // An apply ends at the probe, and names its atom.
    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(ending_error(&run)["kind"], "Probe", "{run}");
    assert_eq!(ending_error(&run)["atom"], COMMAND, "{run}");
    assert_eq!(run.events_named(ASKS).len(), 1, "{run}");
    assert_eq!(
        asked,
        format!(
            "{}{}{THE_RUN_GAVE_NOTHING}",
            handed(PASSWORD),
            the_run_gave(PASSWORD)
        ),
        "{run}"
    );
    let message = ending_error(&run)["message"].as_str().expect("a message");
    assert!(
        message.contains("sudo: 1 incorrect password attempt"),
        "{run}"
    );
    assert!(message.contains("gave none"), "{run}");
}

/// A `command` under `sudo: true` whose install waits at `gate`: a step
/// of a run that goes on for as long as a test holds it.
fn command_that_waits_at(gate: &Gate) -> String {
    format!(
        r#"  - module: "@resource/command"
    id: "tool"
    params:
      status: "install"
      is_installed: "false"
      install: "{}"
      sudo: true
"#,
        gate.wait_command()
    )
}

/// How the worker of [`a_run_that_holds_a_password`] is started.
#[derive(Clone, Copy)]
enum Started {
    /// As a person starts one by hand, with `--answers`: it makes no
    /// session, and takes the password on its stdin.
    ByHand,

    /// As [`Started::ByHand`], by a program that made a session and then
    /// became the worker: the worker leads a session it did not make.
    // Rests on `setsid` of util-linux, which a Mac does not have.
    #[cfg(target_os = "linux")]
    LeadingASessionItDidNotMake,

    /// As `lusid` starts one on its own machine, with `--carry-on`: it
    /// makes a session of its own, and takes the password by its road,
    /// from a worker in its reading mode that follows the run.
    ToCarryOn,
}

/// A run that holds [`PASSWORD`] and stands in its one step, at a gate.
struct HoldsAPassword {
    worker: Worker,

    /// The front end that gave the password by the run's road, which
    /// follows the run to its end.
    front_end: Option<Worker>,

    /// The run's hold at its gate.
    held: Held,

    /// The mark the `sudo` of the step was started with.
    mark: String,

    /// Where the stub `sudo` writes what it asked.
    asked: std::path::PathBuf,
}

impl HoldsAPassword {
    /// Let the run go, which then goes to its end well: the worker's log.
    fn goes_to_its_end(self) -> String {
        drop(self.held);
        let (code, stdout, stderr) = wait_for(self.worker);
        assert_eq!(code, Some(0), "{stdout}\n{stderr}");
        if let Some(front_end) = self.front_end {
            let (code, _, logged) = wait_for(front_end);
            assert_eq!(code, Some(0), "{logged}");
        }
        stderr
    }
}

/// A run that holds [`PASSWORD`] and stands in its one step, whose `sudo`
/// it has answered from what it holds, as it answered its probe's.
fn a_run_that_holds_a_password(started: Started, scratch: &Scratch, gate: &Gate) -> HoldsAPassword {
    let asked = scratch.dir.path().join("asked");
    let sudo = asks_as_the_mark_says(&asked, false, PASSWORD);
    let path = path_with_programs(scratch.dir.path(), &[("sudo", &sudo)]);
    let path = path.into_string().expect("a PATH of text");
    let plan = format!("{PLAN}{}", command_that_waits_at(gate));
    let env = [("PATH", path)];
    let by_hand = |mut worker: Worker| {
        let (_, _, ask) = read_as_far_as(&worker, ASKS);
        let token = ask["token"].as_str().expect("a token");
        say(&mut worker, &password_line(token, PASSWORD));
        worker
    };
    let (worker, front_end) = match started {
        Started::ByHand => {
            let args = ["--yes", "--answers"];
            let worker = start_worker(scratch.dir.path(), &plan, &args, &env);
            (by_hand(worker), None)
        }
        #[cfg(target_os = "linux")]
        Started::LeadingASessionItDidNotMake => {
            let args = ["--yes", "--answers"];
            let worker = start_worker_leading_a_session(scratch.dir.path(), &plan, &args, &env);
            (by_hand(worker), None)
        }
        Started::ToCarryOn => {
            let args = ["--yes", "--carry-on"];
            let worker = start_worker(scratch.dir.path(), &plan, &args, &env);
            // The run's record is there once the run has named itself.
            read_as_far_as(&worker, "RunStarted");
            let (mut front_end, ask) = attached_at_the_password_s_ask(scratch);
            let token = ask["token"].as_str().expect("a token");
            say(&mut front_end, &password_line(token, PASSWORD));
            (worker, Some(front_end))
        }
    };
    let held = gate.held(&worker);
    assert_eq!(
        fs::read_to_string(&asked).expect("what the stub asked"),
        format!(
            "{}{}{}",
            handed(PASSWORD),
            the_run_gave(PASSWORD),
            the_run_gave(PASSWORD)
        )
    );
    let mark = fs::read_to_string(asked.with_extension("mark")).expect("the stub wrote the mark");
    HoldsAPassword {
        worker,
        front_end,
        held,
        mark: mark.trim_end().to_owned(),
        asked,
    }
}

/// Start the worker as the helper of a `sudo` whose mark is `mark`, as
/// any program of the user can.
fn asks_as_a_helper_does(mark: &str) -> Command {
    let mut helper = Command::new(built_worker());
    helper
        .arg(PROMPT)
        .env_clear()
        .env("LUSID_ASKPASS", mark)
        .stdin(Stdio::null());
    helper
}

/// What asks here is this test's own process and a `sudo` it starts:
/// programs of the worker's user that the run did not start. The run's
/// own `sudo`s were answered before it ([`a_run_that_holds_a_password`]).
/// The worker's log says `why` of each that was given nothing, which
/// tells the way the worker told its own.
fn a_program_the_run_did_not_start_is_given_nothing(started: Started, why: &str) {
    let scratch = Scratch::where_a_program_runs();
    let gate = Gate::new(scratch.dir.path());
    let run = a_run_that_holds_a_password(started, &scratch, &gate);
    let given_to_the_run_s_own = fs::read_to_string(&run.asked).expect("what the stub asked");

    let mut helper = asks_as_a_helper_does(&run.mark);
    let output = within_budget("the helper to end", move || {
        helper.output().expect("start the worker as the helper")
    });
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("it wrote no password"), "{stderr}");

    // A `sudo` of someone else's, started with the run's helper and its
    // mark: its helper asks the run, and `sudo` is given nothing.
    let mut sudo = Command::new(scratch.dir.path().join("bin/sudo"));
    sudo.args(["-A", "true"])
        .env("SUDO_ASKPASS", built_worker())
        .env("LUSID_ASKPASS", &run.mark)
        .stdin(Stdio::null());
    let output = within_budget("the sudo to end", move || {
        sudo.output().expect("start the stub sudo")
    });
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("it wrote no password"), "{stderr}");
    assert_eq!(
        fs::read_to_string(&run.asked).expect("what the stub asked"),
        format!("{given_to_the_run_s_own}{THE_RUN_GAVE_NOTHING}")
    );

    let log = run.goes_to_its_end();
    assert_eq!(log.matches(why).count(), 2, "{log}");
}

/// The worker made no session, as one started by hand: it tells its own
/// by their parents.
#[test]
fn a_program_of_the_worker_s_own_user_that_the_run_did_not_start_is_given_nothing_by_a_run_that_holds_a_password_and_nor_is_a_sudo_it_starts_with_the_run_s_helper_named()
 {
    a_program_the_run_did_not_start_is_given_nothing(
        Started::ByHand,
        "it does not descend from the worker",
    );
}

/// The worker made a session of its own, as one `lusid` starts on its
/// own machine does: it tells its own by that session, which this test
/// is not in.
#[test]
fn a_program_of_another_session_than_the_one_the_worker_made_is_given_nothing_by_a_run_that_holds_a_password_and_nor_is_a_sudo_it_starts_with_the_run_s_helper_named()
 {
    a_program_the_run_did_not_start_is_given_nothing(
        Started::ToCarryOn,
        "is not in the worker's session",
    );
}

/// The worker leads a session that was there before it, which may hold
/// what its maker started: it tells its own by their parents, and not by
/// that session. What asks here is in neither. A program that the
/// session's maker started before it became the worker is in both, and
/// no test holds it: the worker's README says that gap.
// Rests on `setsid` of util-linux, which a Mac does not have.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_that_leads_a_session_it_did_not_make_tells_its_own_by_their_parents_and_gives_nothing_to_a_program_the_run_did_not_start()
 {
    a_program_the_run_did_not_start_is_given_nothing(
        Started::LeadingASessionItDidNotMake,
        "it does not descend from the worker",
    );
}

/// The inodes of the sockets the process `pid` holds open, as the system
/// links each of its descriptors: `socket:[<inode>]` (`proc_pid_fd(5)`).
// Rests on `/proc`, which Linux alone has.
#[cfg(target_os = "linux")]
fn sockets_of(pid: u32) -> Vec<String> {
    fs::read_dir(format!("/proc/{pid}/fd"))
        .expect("list the worker's descriptors")
        .filter_map(|entry| fs::read_link(entry.expect("a descriptor").path()).ok())
        .filter_map(|link| {
            let link = link.to_str()?;
            let inode = link.strip_prefix("socket:[")?.strip_suffix(']')?;
            Some(inode.to_owned())
        })
        .collect()
}

/// What this machine lists of each socket of `inodes` that has a name:
/// its path, or for one with a name and no file an `@` and that name
/// (`unix(7)`, "abstract"). A line of `/proc/net/unix` holds the inode
/// seventh and the name after it, where the socket has one.
// Rests on `/proc/net/unix`, which Linux alone has.
#[cfg(target_os = "linux")]
fn names_of(inodes: &[String]) -> Vec<String> {
    let listed = fs::read_to_string("/proc/net/unix").expect("read the machine's sockets");
    listed
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace().skip(6);
            let inode = fields.next()?;
            let name = fields.next()?;
            inodes
                .iter()
                .any(|own| own == inode)
                .then(|| name.to_owned())
        })
        .collect()
}

// Rests on `/proc/net/unix`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_run_that_holds_a_password_answers_at_a_socket_that_is_a_file_in_its_runtime_directory_and_holds_no_socket_with_a_name_and_no_file_and_the_file_is_gone_once_the_run_has_ended()
 {
    use std::os::unix::fs::FileTypeExt;

    let scratch = Scratch::where_a_program_runs();
    let gate = Gate::new(scratch.dir.path());
    let run = a_run_that_holds_a_password(Started::ToCarryOn, &scratch, &gate);

    let mark = run.mark.clone();
    let socket = Path::new(mark.strip_prefix("run:").expect("the mark of a run"));
    let dir = socket.parent().expect("the socket is in a directory");
    assert_eq!(
        dir.parent(),
        Some(scratch.dir.path().join("runtime/lusid").as_path()),
        "{mark}"
    );
    let made = fs::symlink_metadata(socket).expect("the socket is there");
    assert!(made.file_type().is_socket(), "{mark}");
    // Every socket of the worker's that has a name has that file's: the
    // one it listens at, and one it took from a helper and still holds.
    let names = names_of(&sockets_of(run.worker.id()));
    assert!(!names.is_empty(), "{mark}");
    for name in names {
        assert_eq!(name, socket.display().to_string());
    }

    run.goes_to_its_end();
    assert!(!socket.exists(), "{mark}");
    assert!(!dir.exists(), "{mark}");
}

/// The peer is started as a sandbox starts an app handed the whole home
/// and the host's network: in a mount namespace in which an empty
/// directory stands over the runtime directory, and the home is as it
/// was.
// Rests on a user namespace and a mount namespace (`unshare`), which
// Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_peer_that_sees_the_user_s_whole_home_and_not_the_runtime_directory_cannot_reach_the_socket_of_a_run_that_holds_a_password()
 {
    let scratch = Scratch::where_a_program_runs();
    let gate = Gate::new(scratch.dir.path());
    let run = a_run_that_holds_a_password(Started::ToCarryOn, &scratch, &gate);
    let home = scratch.dir.path().join("home");
    fs::write(home.join("seen"), "").expect("write a file of the home");

    let mut peer = Command::new("unshare");
    peer.args(["--user", "--map-root-user", "--mount", "--", "sh", "-c"])
        .arg(r#"mount -t tmpfs tmpfs "$1" && [ -e "$2" ] && exec "$3" "$4""#)
        .arg("sh")
        .arg(scratch.dir.path().join("runtime"))
        .arg(home.join("seen"))
        .arg(built_worker())
        .arg(PROMPT)
        .env("LUSID_ASKPASS", &run.mark)
        .stdin(Stdio::null());
    let output = within_budget("the peer to end", move || {
        peer.output().expect("start unshare")
    });
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(1), "{stderr}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert!(stderr.contains("it could not be reached"), "{stderr}");

    run.goes_to_its_end();
}

/// A helper that is told to ask a run, where no run answers: one that
/// has ended, or that never held a password.
#[test]
fn the_helper_of_a_sudo_whose_run_no_longer_answers_writes_no_password_and_exits_1() {
    let mut helper = Command::new(built_worker());
    helper
        .arg(PROMPT)
        .env_clear()
        .env("LUSID_ASKPASS", "run:lusid-apply-test-no-such-run")
        .stdin(Stdio::null());
    let output = within_budget("the helper to end", move || {
        helper.output().expect("start the worker as the helper")
    });

    assert_eq!(output.status.code(), Some(1));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("gave none"), "{stderr}");
    assert!(stderr.contains(PROMPT.trim_end()), "{stderr}");
}
