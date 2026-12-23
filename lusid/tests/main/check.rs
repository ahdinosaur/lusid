//! `lusid check`: whether a project's plans are sound, read on the machine
//! `lusid` runs on, with no machine reached. What stands in for a machine
//! is what its entry in `lusid.toml` declares.
//!
//! Every project here but those of [`here`] declares machines that are
//! not the one the test runs on. Each has another hostname, and one of an
//! [`entry`] has another architecture and another OS too, and a `remote`
//! whose host does not resolve.

use std::{fs, path::Path};

use serde_json::{Value, json};

use lusid_system::{Arch, Hostname, Linux, Os, OsKind};

use crate::harness::{
    MACHINE, PLAN_NAME, Run, ScratchProject, directory_plan, this_os, this_os_toml,
};

/// The id of the machine of [`elsewhere`].
const ELSEWHERE: &str = "elsewhere";

/// A hostname that is no machine's the tests run on.
const ANOTHER_HOSTNAME: &str = "lusid-test-another-machine";

/// An SSH host that does not resolve: no name under `.invalid` does.
const NO_SUCH_HOST: &str = "lusid-test-no-such-host.invalid";

/// The login of every entry's `remote`, which is no user a plan reads.
const LOGIN: &str = "lusid-test-login";

/// A path of the machine of an [`entry`], spelled for the Linux the entry
/// declares, on whatever system the test runs. A check writes nothing
/// there, and no test here applies a plan that names it.
const PATH_ELSEWHERE: &str = "/srv/lusid-test";

/// The user of an entry for Linux or for a Mac, whom no test runs as.
const UNIX_USER: &str = r#"user = { name = "lusid-test-user", home = "/home/lusid-test-user", primary_group = "lusid-test-group" }"#;

/// An architecture that is not this machine's.
fn another_arch() -> Arch {
    match Arch::get() {
        Arch::X86_64 => Arch::Aarch64,
        Arch::Aarch64 => Arch::X86_64,
    }
}

/// A Linux that is not this machine's.
struct AnotherOs {
    /// As `lusid.toml` writes an `os`.
    toml: &'static str,
    /// As a plan reads `system.os.linux`.
    linux: &'static str,
    /// As `check --json` writes it.
    json: Value,
}

fn another_os() -> AnotherOs {
    if matches!(this_os(), Os::Linux(Linux::Arch)) {
        AnotherOs {
            toml: r#"{ type = "linux", linux = "debian", debian = 13 }"#,
            linux: "debian",
            json: json!({ "type": "linux", "linux": "debian", "debian": 13 }),
        }
    } else {
        AnotherOs {
            toml: r#"{ type = "linux", linux = "arch" }"#,
            linux: "arch",
            json: json!({ "type": "linux", "linux": "arch" }),
        }
    }
}

/// The entry of the machine `id` whose plan file is `plan`: a machine that
/// is not the test's own, with the lines of `keys` as its further keys.
fn entry(id: &str, plan: &str, keys: &str) -> String {
    format!(
        r#"[machines.{id}]
hostname = "{ANOTHER_HOSTNAME}"
arch = "{arch}"
os = {os}
plan = "./{plan}"
set = "lusid-test"
remote = {{ host = "{NO_SUCH_HOST}", user = "{LOGIN}" }}
{keys}
"#,
        arch = another_arch(),
        os = another_os().toml,
    )
}

/// A project whose one machine, [`ELSEWHERE`], is not the test's own.
fn elsewhere(keys: &str) -> ScratchProject {
    ScratchProject::with_config(&entry(ELSEWHERE, PLAN_NAME, keys))
}

/// What `check --json` writes as the `system` of an [`entry`] that
/// declares no user.
fn declared_system() -> Value {
    json!({
        "hostname": ANOTHER_HOSTNAME,
        "arch": another_arch().to_string(),
        "os": another_os().json,
    })
}

/// A plan file that does not parse: line 4 holds a second `=>`, at columns
/// 28 and 29.
const MISTAKEN_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) => =>
  - 1
"#;

/// Hold that `run` started no worker, here or on a machine. A worker is
/// written into lusid's cache before it is started anywhere, it keeps a
/// record of its run, and a connection to a host that does not resolve
/// fails by the host's name.
fn assert_no_worker_was_started(project: &ScratchProject, run: &Run) {
    let cached: Vec<_> = fs::read_dir(project.cache())
        .expect("read the cache")
        .map(|entry| entry.expect("read an entry of the cache").path())
        .collect();
    assert!(cached.is_empty(), "the cache holds {cached:?}: {run}");
    assert!(!project.has_records_dir(), "a worker kept a record: {run}");
    assert!(!run.stderr.contains(NO_SUCH_HOST), "{run}");
    assert!(!run.stdout.contains(NO_SUCH_HOST), "{run}");
}

#[test]
fn check_of_a_plan_with_a_mistake_exits_non_zero_and_names_the_plan_file_and_the_line_with_no_machine_reached()
 {
    let project = elsewhere("");
    project.write_plan(MISTAKEN_PLAN);

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(1), "{run}");
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(lines.len(), 1, "one line for the one machine: {run}");
    let place = format!("[mistake] {ELSEWHERE} (plan): {PLAN_NAME}:4:28: ");
    assert!(lines[0].starts_with(&place), "{run}");
    // The one machine is not this one, and its host does not resolve.
    assert_no_worker_was_started(&project, &run);
}

#[test]
fn a_sound_plan_exits_0_and_is_read_with_the_hostname_the_arch_and_the_os_its_entry_declares() {
    let project = elsewhere("");
    // The source is named for what the plan reads of `system`, and a
    // `host-path` source has to be there for the plan to be sound.
    project.write_plan(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "facts"
    params:
      state: "sourced"
      source: "./" + system.hostname + "." + system.arch + "." + system.os.linux
      path: "/etc/lusid-test-facts"
"#,
    );
    let declared = format!(
        "{ANOTHER_HOSTNAME}.{}.{}",
        another_arch(),
        another_os().linux
    );
    project.write_source(&declared, "facts\n");

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.stdout,
        format!("[sound] {ELSEWHERE}: {PLAN_NAME}: 1 atom(s) in 1 epoch(s)\n"),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);

    // The file named for the entry's values is what makes the plan sound:
    // without it the same check finds the source missing.
    fs::remove_file(project.project_dir().join(&declared)).expect("remove the source");
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(1), "{run}");
    // Placed at the `source` value, on line 9 from column 15.
    let missing = format!("[mistake] {ELSEWHERE} (host-path): {PLAN_NAME}:9:15: ");
    assert!(run.stdout.starts_with(&missing), "{run}");
    assert!(run.stdout.contains(&declared), "{run}");
}

/// A plan that reads each field of the user: its source is named for all
/// three, and its path is under the home. The read of `system.user` on
/// line 9 starts at column 27.
const READS_THE_USER: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: "./users" + system.user.home + "/" + system.user.name + "." + system.user.primary_group
      path: system.user.home + "/.motd"
"#;

#[test]
fn a_plan_that_reads_the_user_is_given_the_user_its_entry_declares() {
    let project = elsewhere(UNIX_USER);
    project.write_plan(READS_THE_USER);
    let declared = "users/home/lusid-test-user/lusid-test-user.lusid-test-group";
    project.write_at(declared, "motd\n");

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.stdout,
        format!("[sound] {ELSEWHERE}: {PLAN_NAME}: 1 atom(s) in 1 epoch(s)\n"),
        "{run}"
    );

    // Sound by the declared user alone: without the file named for it
    // the source is missing.
    fs::remove_file(project.project_dir().join(declared)).expect("remove the source");
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert!(run.stdout.contains(declared), "{run}");
}

#[test]
fn a_plan_that_reads_the_user_of_an_entry_that_declares_none_is_a_mistake_at_the_read() {
    // The entry's `remote` has a login, and the test runs as a user: a
    // plan is given neither.
    let project = elsewhere("");
    project.write_plan(READS_THE_USER);

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(1), "{run}");
    let place = format!("[mistake] {ELSEWHERE} (plan): {PLAN_NAME}:9:27: ");
    assert!(run.stdout.starts_with(&place), "{run}");
    assert!(
        run.stdout
            .contains("reads `system.user`, and no user is declared for the machine"),
        "{run}"
    );
    assert!(!run.stdout.contains(LOGIN), "{run}");
    assert_no_worker_was_started(&project, &run);
}

#[test]
fn check_of_an_entry_whose_declared_home_is_relative_refuses_lusid_toml_and_reads_no_plan() {
    // The plan reads the home only in a command, which holds it to no rule.
    let project =
        elsewhere(r#"user = { name = "deploy", home = "srv/deploy", primary_group = "deploy" }"#);
    project.write_plan(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    params:
      is_installed: "test -e " + system.user.home + "/.rc"
      install: "touch " + system.user.home + "/.rc"
"#,
    );

    let run = project.lusid(&["check"]);

    assert_ne!(run.code, Some(0), "{run}");
    assert!(run.code.is_some(), "{run}");
    assert!(run.stderr.contains("lusid.toml"), "{run}");
    assert!(run.stderr.contains("`home`"), "{run}");
    assert!(run.stderr.contains("srv/deploy"), "{run}");
    assert!(!run.stdout.contains("[sound]"), "{run}");
    assert!(!run.stdout.contains("[mistake]"), "{run}");
    assert!(!run.stderr.contains("[sound]"), "{run}");
    assert!(!run.stderr.contains("[mistake]"), "{run}");
    assert_no_worker_was_started(&project, &run);
}

/// The one object `run` wrote on stdout under `--json`. Panics unless
/// stdout is that object on one line, and nothing else.
fn report(run: &Run) -> Value {
    let line = run
        .stdout
        .strip_suffix('\n')
        .unwrap_or_else(|| panic!("stdout ends with a newline: {run}"));
    assert!(!line.contains('\n'), "stdout is one line: {run}");
    let report: Value = serde_json::from_str(line)
        .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {run}"));
    assert!(report.is_object(), "stdout is one JSON object: {run}");
    report
}

#[test]
fn under_json_check_writes_one_object_that_holds_a_mistake_s_plan_file_and_its_place() {
    let project = elsewhere("");
    project.write_plan(MISTAKEN_PLAN);

    let run = project.lusid(&["check", "--json"]);

    assert_eq!(run.code, Some(1), "{run}");
    let mut report = report(&run);
    // The message is rimu's own words for the mistake, so it is held to
    // be there and taken out of what is compared.
    let message = report["machines"][0]["error"]
        .as_object_mut()
        .and_then(|error| error.remove("message"))
        .unwrap_or_else(|| panic!("the mistake has a message: {run}"));
    assert!(
        message.as_str().is_some_and(|text| !text.is_empty()),
        "{run}"
    );
    assert_eq!(
        report,
        json!({
            "sound": false,
            "machines": [{
                "id": ELSEWHERE,
                "plan": PLAN_NAME,
                "system": declared_system(),
                "sound": false,
                "error": {
                    "kind": "Plan",
                    "file": PLAN_NAME,
                    "span": {
                        "start": { "line": 4, "column": 28 },
                        "end": { "line": 4, "column": 30 },
                    },
                },
            }],
        }),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);
}

#[test]
fn under_json_a_sound_plan_holds_what_stood_in_for_its_machine_and_what_it_read_to() {
    let project = elsewhere(UNIX_USER);
    project.write_plan(&directory_plan(Path::new(PATH_ELSEWHERE)));

    let run = project.lusid(&["check", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let mut system = declared_system();
    system["user"] = json!({
        "name": "lusid-test-user",
        "home": "/home/lusid-test-user",
        "primary_group": "lusid-test-group",
    });
    assert_eq!(
        report(&run),
        json!({
            "sound": true,
            "machines": [{
                "id": ELSEWHERE,
                "plan": PLAN_NAME,
                "system": system,
                "sound": true,
                "atoms": 1,
                "epochs": 1,
            }],
        }),
        "{run}"
    );
}

/// A plan of one item of the module `module`, which the plan names on
/// line 5 from column 13.
fn plan_of_one_item_of(module: &str) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "{module}"
    id: "app"
    params:
      state: "absent"
      project: "app"
"#
    )
}

/// lusid has no compose resource. A plan that names one is a mistake at
/// the module's name, the mistake a plan that names a module lusid never
/// had is.
#[test]
fn check_finds_a_plan_that_names_the_compose_resource_a_mistake_as_it_finds_any_module_lusid_does_not_know()
 {
    let check = |module: &str| {
        let project = elsewhere("");
        project.write_plan(&plan_of_one_item_of(module));
        let run = project.lusid(&["check", "--json"]);
        assert_eq!(run.code, Some(1), "{run}");
        assert_no_worker_was_started(&project, &run);
        report(&run)
    };

    let mistake = |id: &str, end: usize| {
        json!({
            "sound": false,
            "machines": [{
                "id": ELSEWHERE,
                "plan": PLAN_NAME,
                "system": declared_system(),
                "sound": false,
                "error": {
                    "kind": "Plan",
                    "file": PLAN_NAME,
                    "span": {
                        "start": { "line": 5, "column": 13 },
                        "end": { "line": 5, "column": end },
                    },
                    "message": format!(
                        "Failed to convert plan item to resource: unknown @resource/ module: \"{id}\""
                    ),
                },
            }],
        })
    };
    assert_eq!(
        check("@resource/podman-compose"),
        mistake("podman-compose", 39)
    );
    assert_eq!(
        check("@resource/lusid-test-never-was"),
        mistake("lusid-test-never-was", 45)
    );
}

/// A plan file's key lusid does not know is a mistake that names it, at
/// its value: `forgot:` on line 4, from column 9.
#[test]
fn check_finds_a_plan_file_s_key_lusid_does_not_know_a_mistake_that_names_it() {
    let project = elsewhere("");
    project.write_plan(
        r#"name: "scratch"
version: "0.1.0"

forgot: ["file:/etc/motd"]

setup: (params, system) => []
"#,
    );

    let run = project.lusid(&["check", "--json"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert_no_worker_was_started(&project, &run);
    assert_eq!(
        report(&run),
        json!({
            "sound": false,
            "machines": [{
                "id": ELSEWHERE,
                "plan": PLAN_NAME,
                "system": declared_system(),
                "sound": false,
                "error": {
                    "kind": "Plan",
                    "file": PLAN_NAME,
                    "span": {
                        "start": { "line": 4, "column": 9 },
                        "end": { "line": 4, "column": 27 },
                    },
                    "message": "Failed to load plan source: Failed to convert Rimu value \
                                into Plan: Unknown property \
                                \"forgot\": a plan file has only \"name\", \"version\", \
                                \"params\", \"setup\" and \"forget\"",
                },
            }],
        }),
        "{run}"
    );
}

#[test]
fn check_of_a_sound_plan_never_says_no_changes() {
    let project = elsewhere("");
    project.write_plan(&directory_plan(Path::new(PATH_ELSEWHERE)));

    // With the log at `info`, so that a line of the log would be read too.
    for args in [
        &["--log", "info", "check"][..],
        &["--log", "info", "check", ELSEWHERE],
        &["--log", "info", "check", "--json"],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(0), "{args:?}: {run}");
        assert!(!run.stdout.is_empty(), "{args:?}: {run}");
        for output in [&run.stdout, &run.stderr] {
            assert!(
                !output.to_lowercase().contains("no changes"),
                "{args:?}: {run}"
            );
        }
    }
}

#[test]
fn a_check_needs_nothing_of_this_machine_s_environment() {
    let project = elsewhere("");
    project.write_plan(&directory_plan(Path::new(PATH_ELSEWHERE)));

    // No home and no directory of lusid's own, by any system's variable:
    // a check keeps nothing, so it has no use for either.
    let unset = [
        "HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_STATE_HOME",
        "LOCALAPPDATA",
    ];
    let run = project.lusid_without(&unset, &["check"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.stdout,
        format!("[sound] {ELSEWHERE}: {PLAN_NAME}: 1 atom(s) in 1 epoch(s)\n"),
        "{run}"
    );
}

/// A project whose machine is the test's own, so that a run of it starts
/// a worker here: its entry declares this machine's hostname and OS, and
/// the lines of `keys` beside them.
fn here(keys: &str) -> ScratchProject {
    let hostname = Hostname::get().expect("read this machine's hostname");
    ScratchProject::with_config(&format!(
        r#"[machines.{MACHINE}]
hostname = "{hostname}"
arch = "{arch}"
os = {os}
plan = "./{PLAN_NAME}"
set = "lusid-test"
{keys}
"#,
        arch = Arch::get(),
        os = this_os_toml(),
    ))
}

/// The line of an entry of this machine that declares a user who is not
/// the one the test runs as, and the directory `made` in their home, each
/// spelled as the system this test was built for spells it.
fn declared_user() -> (&'static str, &'static str) {
    match OsKind::BUILT_FOR {
        OsKind::Linux | OsKind::Macos => (UNIX_USER, "/home/lusid-test-user/made"),
        OsKind::Windows => (WINDOWS_USER, r"C:\Users\ada\made"),
    }
}

/// `text` as a string of JSON holds it, which writes a Windows path's `\`
/// as `\\`.
fn in_json(text: &str) -> String {
    let quoted = Value::from(text).to_string();
    quoted[1..quoted.len() - 1].to_owned()
}

/// A run reads the user its entry declares, as a check does, and not the
/// user its worker runs as, whose home the harness sets beside the
/// project. On Windows that home is no account's own directory, so there
/// the path the preview names is the proof.
#[test]
fn a_run_reads_the_user_its_entry_declares_and_not_the_one_its_worker_runs_as() {
    let (user, made) = declared_user();
    let project = here(user);
    project.write_plan(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "made"
    params:
      state: "present"
      path: target_path(system.user.home) + "made"
"#,
    );

    let run = project.lusid(&["preview", MACHINE, "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(run.stdout.contains(&in_json(made)), "{run}");
    let home = project.home().display().to_string();
    assert!(!run.stdout.contains(&in_json(&home)), "{run}");
}

/// A check and a run of one entry read one thing: where the entry
/// declares no user, the run's worker is handed none, reads none off its
/// machine, and ends with the error the check gives.
#[test]
fn a_run_of_an_entry_with_no_user_whose_plan_reads_the_user_ends_with_a_mistake_at_the_read_as_its_check_does()
 {
    let project = here("");
    project.write_plan(READS_THE_USER);

    let checked = project.lusid(&["check", "--json"]);
    assert_eq!(checked.code, Some(1), "{checked}");
    let mistake = report(&checked)["machines"][0]["error"].take();
    assert_eq!(mistake["kind"], "Plan", "{checked}");
    assert_eq!(
        mistake["span"]["start"],
        json!({ "line": 9, "column": 27 }),
        "{checked}"
    );
    let message = mistake["message"]
        .as_str()
        .expect("a mistake has a message");
    assert!(
        message.contains("reads `system.user`, and no user is declared for the machine"),
        "{checked}"
    );

    for args in [
        &["preview", MACHINE, "--json"][..],
        &["apply", MACHINE, "--yes", "--json"][..],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        let last = run.stdout.lines().last().expect("the stream has a line");
        let ended: Value = serde_json::from_str(last).expect("a line of the stream is JSON");
        assert_eq!(
            ended["event"]["RunEnded"]["Failed"]["error"], mistake,
            "{args:?}: {run}"
        );
    }
}

#[test]
fn check_with_no_machine_reads_every_machine_s_plan_and_with_one_reads_that_one() {
    let config = entry("mistaken", "mistaken.lusid", "") + &entry("sound", "sound.lusid", "");
    let project = ScratchProject::with_config(&config);
    project.write_at("mistaken.lusid", MISTAKEN_PLAN);
    project.write_at("sound.lusid", &directory_plan(Path::new(PATH_ELSEWHERE)));
    let sound_line = "[sound] sound: sound.lusid: 1 atom(s) in 1 epoch(s)";

    // Every machine, in the order of their ids, the sound one after the
    // mistake too.
    let all = project.lusid(&["check"]);
    assert_eq!(all.code, Some(1), "{all}");
    let lines: Vec<&str> = all.stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{all}");
    assert!(
        lines[0].starts_with("[mistake] mistaken (plan): mistaken.lusid:4:28: "),
        "{all}"
    );
    assert_eq!(lines[1], sound_line, "{all}");
    assert!(all.stderr.contains("mistaken"), "{all}");

    let one = project.lusid(&["check", "sound"]);
    assert_eq!(one.code, Some(0), "{one}");
    assert_eq!(one.stdout, format!("{sound_line}\n"), "{one}");

    let other = project.lusid(&["check", "mistaken"]);
    assert_eq!(other.code, Some(1), "{other}");
    assert_eq!(other.stdout.lines().count(), 1, "{other}");

    // A machine `lusid.toml` does not hold is refused by its name.
    let unknown = project.lusid(&["check", "nowhere"]);
    assert_eq!(unknown.code, Some(1), "{unknown}");
    assert_eq!(unknown.stdout, "", "{unknown}");
    assert!(
        unknown.stderr.contains("machine id not found: nowhere"),
        "{unknown}"
    );
}

#[test]
fn check_of_a_project_with_no_machine_is_refused_since_it_would_read_no_plan() {
    let project = ScratchProject::with_config("");

    for args in [&["check"][..], &["check", "--json"]] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        assert_eq!(run.stdout, "", "{args:?}: {run}");
        assert!(
            run.stderr.contains("declares no machine"),
            "{args:?}: {run}"
        );
    }
}

/// A run of an entry with a `remote` is staged a copy of the project,
/// which it removes as it ends, so a `linked` item's link would lead to
/// nothing: a check knows that from the entry alone, and calls the item a
/// mistake, as that run's worker would. An entry with none is run where
/// the project stands, or in a dev VM that mounts it, and takes the item.
#[test]
fn check_calls_a_linked_item_a_mistake_for_a_machine_whose_entry_has_a_remote_and_sound_for_one_whose_entry_has_none()
 {
    let with_a_remote = entry("reached", PLAN_NAME, "");
    let with_none = entry("stands", PLAN_NAME, "")
        .lines()
        .filter(|line| !line.starts_with("remote = "))
        .collect::<Vec<_>>()
        .join("\n");
    let project = ScratchProject::with_config(&(with_a_remote + &with_none));
    let link = format!("{PATH_ELSEWHERE}/motd");
    project.write_at("files/motd", "hello\n");
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "linked"
      source: "./files/motd"
      path: "{link}"
"#
    ));

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(1), "{run}");
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{run}");
    // Placed where the plan writes the source.
    let place = format!("[mistake] reached (host-path): {PLAN_NAME}:9:15: ");
    assert!(lines[0].starts_with(&place), "{run}");
    assert!(lines[0].contains(&link), "{run}");
    assert!(lines[0].contains(r#"state: "sourced""#), "{run}");
    assert_eq!(
        lines[1],
        format!("[sound] stands: {PLAN_NAME}: 1 atom(s) in 1 epoch(s)"),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);
}

/// The entry of a Mac that is not the test's own machine, with the lines
/// of `keys` as its further keys.
fn mac_entry(keys: &str) -> String {
    format!(
        r#"[machines.mac]
hostname = "{ANOTHER_HOSTNAME}"
arch = "aarch64"
os = {{ type = "macos", macos = 15 }}
plan = "./{PLAN_NAME}"
set = "lusid-test"
{keys}
"#
    )
}

#[test]
fn a_macos_entry_loads_and_a_check_of_it_exits_0_with_its_plan_read_for_the_declared_os() {
    let project = ScratchProject::with_config(&mac_entry(""));
    // The source is named for what the plan reads of `system.os`.
    project.write_plan(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "facts"
    params:
      state: "sourced"
      source: "./" + system.os.type
      path: "/etc/lusid-test-facts"
"#,
    );
    project.write_source("macos", "facts\n");

    let run = project.lusid(&["check", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let report = report(&run);
    assert_eq!(report["sound"], true, "{run}");
    assert_eq!(
        report["machines"][0]["system"]["os"],
        json!({ "type": "macos", "macos": 15 }),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);

    // The file named `macos` is what makes the plan sound.
    fs::remove_file(project.project_dir().join("macos")).expect("remove the source");
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        run.stdout
            .starts_with(&format!("[mistake] mac (host-path): {PLAN_NAME}:9:15: ")),
        "{run}"
    );

    let listed = project.lusid(&["machines", "list"]);
    assert_eq!(listed.code, Some(0), "{listed}");
    assert!(listed.stdout.contains("macos-15"), "{listed}");
}

/// A resource type says which systems it is for, and a check holds a plan
/// to the system its entry declares: `@resource/apt` on line 5, from
/// column 13.
#[test]
fn check_of_a_macos_entry_whose_plan_names_apt_exits_1_with_a_mistake_at_the_item_that_names_the_resource_and_the_system()
 {
    let project = ScratchProject::with_config(&mac_entry(""));
    project.write_plan(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/apt"
    id: "tools"
    params:
      package: "curl"
"#,
    );

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(
        run.stdout,
        format!(
            "[mistake] mac (plan): {PLAN_NAME}:5:13: Failed to convert plan item to resource: \
             `@resource/apt` is not for macos: it is for linux\n"
        ),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);

    let run = project.lusid(&["check", "--json"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(
        report(&run)["machines"][0]["error"],
        json!({
            "kind": "Plan",
            "file": PLAN_NAME,
            "span": {
                "start": { "line": 5, "column": 13 },
                "end": { "line": 5, "column": 28 },
            },
            "message": "Failed to convert plan item to resource: \
                        `@resource/apt` is not for macos: it is for linux",
        }),
        "{run}"
    );
}

/// A Mac's description is applied on that Mac alone, so each other way to
/// one is refused by a message that names the way, with nothing started.
// Rests on a build for Linux, which alone holds the dev VM, a root and the
// way over SSH, and so refuses each for a Mac by the Mac's words.
#[cfg(target_os = "linux")]
#[test]
fn a_macos_entry_with_a_remote_and_one_under_dev_or_root_is_refused_by_name_before_any_worker_starts()
 {
    let remote = format!(r#"remote = {{ host = "{NO_SUCH_HOST}", user = "{LOGIN}" }}"#);
    let root = tempfile::TempDir::new().expect("create a directory to name as a root");
    let root = root.path().to_str().expect("the path is UTF-8");
    for (keys, flags, way) in [
        (
            remote.as_str(),
            &[][..],
            "its entry has a `remote`, where lusid reaches no Mac over SSH",
        ),
        ("", &["--dev"][..], "lusid has no dev VM for a Mac"),
        (
            remote.as_str(),
            &["--dev"][..],
            "lusid has no dev VM for a Mac",
        ),
        ("", &["--root", root][..], "lusid builds no root of a Mac"),
        (
            remote.as_str(),
            &["--root", root][..],
            "lusid builds no root of a Mac",
        ),
    ] {
        let project = ScratchProject::with_config(&mac_entry(keys));
        project.write_plan(&directory_plan(&project.target()));

        for verb in [&["preview", "mac"][..], &["apply", "mac", "--yes"][..]] {
            let run = project.lusid(&[verb, flags].concat());

            assert_eq!(run.code, Some(1), "{verb:?} {flags:?}: {run}");
            let refusal = format!(
                "machine \"mac\" declares macOS, and {way}: lusid applies a Mac's description \
                 only on that Mac. Run lusid there, under an entry with no `remote`"
            );
            assert!(run.stderr.contains(&refusal), "{verb:?} {flags:?}: {run}");
            assert_no_worker_was_started(&project, &run);
        }
    }
}

/// The entry of a Windows machine that is not the test's own machine,
/// with the lines of `keys` as its further keys.
fn windows_entry(keys: &str) -> String {
    format!(
        r#"[machines.desk]
hostname = "{ANOTHER_HOSTNAME}"
arch = "x86-64"
os = {{ type = "windows", windows = 11 }}
plan = "./{PLAN_NAME}"
set = "lusid-test"
{keys}
"#
    )
}

/// A Windows entry's user, with its home written the Windows way in a
/// literal string of TOML, and no primary group.
const WINDOWS_USER: &str = r"user = { name = 'ada', home = 'C:\Users\ada' }";

/// A check reads a Windows entry on the machine the test runs on. Its
/// plan holds no resource: it calls the plan file named for what it
/// reads of `system.os`, which holds none.
#[test]
fn a_windows_entry_loads_and_a_check_of_its_plan_that_holds_no_resource_exits_0_read_for_the_declared_os_and_user()
 {
    let project = ScratchProject::with_config(&windows_entry(WINDOWS_USER));
    project.write_plan(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "./" + system.os.type + ".lusid"
    id: system.user.name
"#,
    );
    project.write_nested_plan(
        "windows.lusid",
        "name: \"none\"\nversion: \"0.1.0\"\n\nsetup: (params, system) => []\n",
    );

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.stdout,
        format!("[sound] desk: {PLAN_NAME}: 0 atom(s) in 0 epoch(s)\n"),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);

    let run = project.lusid(&["check", "--json"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        report(&run)["machines"][0]["system"],
        json!({
            "hostname": ANOTHER_HOSTNAME,
            "arch": "x86-64",
            "os": { "type": "windows", "windows": 11 },
            "user": { "name": "ada", "home": r"C:\Users\ada" },
        }),
        "{run}"
    );

    // The file named `windows.lusid` is what makes the plan sound.
    fs::remove_file(project.project_dir().join("windows.lusid")).expect("remove the plan");
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        run.stdout
            .starts_with("[mistake] desk (plan): windows.lusid: "),
        "{run}"
    );

    let listed = project.lusid(&["machines", "list"]);
    assert_eq!(listed.code, Some(0), "{listed}");
    assert!(listed.stdout.contains("windows-11"), "{listed}");
}

/// A plan of one item of `module`, whose params are `params`, each a line
/// of the plan: the module on line 5 from column 13, and the first param
/// on line 8.
fn one_item_plan(module: &str, params: &[&str]) -> String {
    let mut plan = format!(
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n  - module: \"{module}\"\n    id: \"item\"\n    params:\n"
    );
    for param in params {
        plan.push_str(&format!("      {param}\n"));
    }
    plan
}

/// A check holds a plan to the system its entry declares, on whatever
/// machine it runs: a `file` and a `directory` are for Windows, at paths
/// written the Windows way, and a type that is not for it is a mistake
/// at the item that names it.
#[test]
fn check_of_a_windows_entry_whose_plan_holds_a_file_and_a_directory_at_windows_paths_exits_0_and_one_that_names_another_type_exits_1_at_the_item()
 {
    let project = ScratchProject::with_config(&windows_entry(WINDOWS_USER));
    project.write_plan(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "notes"
    params:
      state: "present"
      path: target_path(system.user.home) + "notes"
  - module: "@resource/file"
    id: "motd"
    requires: ["notes"]
    params:
      state: "present"
      path: system.user.home + "\\notes\\motd.txt"
"#,
    );

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.stdout,
        format!("[sound] desk: {PLAN_NAME}: 2 atom(s) in 2 epoch(s)\n"),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);

    project.write_plan(&one_item_plan(
        "@resource/git",
        &[r#"repo: "https://example.invalid/x.git""#],
    ));
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(
        run.stdout,
        format!(
            "[mistake] desk (plan): {PLAN_NAME}:5:13: Failed to convert plan item to resource: \
             `@resource/git` is not for windows: it is for linux, macos\n"
        ),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);
}

/// A path is spelled for the system its entry declares, and the check
/// that reads it runs on any system: a Unix path in a Windows entry's
/// plan is a mistake at the path, and so is a Windows path in the plan
/// of an entry that declares another system. Each path is on line 9,
/// from column 13.
#[test]
fn check_of_a_windows_entry_refuses_a_unix_path_at_the_path_and_of_another_system_s_entry_a_windows_path()
 {
    let unix = r#"path: "/etc/motd""#;
    let windows = r#"path: "C:\\Users\\ada\\motd.txt""#;
    let plan = |path: &str| one_item_plan("@resource/file", &[r#"state: "present""#, path]);

    let project = ScratchProject::with_config(&windows_entry(WINDOWS_USER));
    project.write_plan(&plan(windows));
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(0), "{run}");
    project.write_plan(&plan(unix));
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        run.stdout
            .starts_with(&format!("[mistake] desk (plan): {PLAN_NAME}:9:13: ")),
        "{run}"
    );
    assert!(
        run.stdout.trim_end().ends_with(
            r#"Target-path string "/etc/motd" must start at a drive's root for windows, as "C:\Users""#
        ),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);

    let project = ScratchProject::with_config(&entry(ELSEWHERE, PLAN_NAME, ""));
    project.write_plan(&plan(unix));
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(0), "{run}");
    project.write_plan(&plan(windows));
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        run.stdout
            .starts_with(&format!("[mistake] {ELSEWHERE} (plan): {PLAN_NAME}:9:13: ")),
        "{run}"
    );
    assert!(
        run.stdout
            .trim_end()
            .ends_with(r#"Target-path string "C:\Users\ada\motd.txt" must be absolute"#),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);
}

/// What a Windows item may not write is a mistake at the param, by the
/// param's name: a `mode`, a `user`, a `group` and `state: "linked"`, of
/// a file and of a directory. And an `on_change` there is a mistake at
/// the hook, by its operation's name.
#[test]
fn check_of_a_windows_entry_refuses_a_mode_a_user_a_group_a_linked_state_and_an_on_change_each_at_its_place_by_its_name()
 {
    let project = ScratchProject::with_config(&windows_entry(WINDOWS_USER));
    fs::write(project.project_dir().join("motd"), "hello\n").expect("write the source");
    let path = r#"path: "C:\\Users\\ada\\thing""#;
    for module in ["file", "directory"] {
        // The state on line 8, the path on line 9, the param on line 10.
        for (params, at, named) in [
            (
                [r#"state: "present""#, path, "mode: 0o644"],
                "10:13",
                "takes no `mode` for windows",
            ),
            (
                [r#"state: "present""#, path, r#"user: "ada""#],
                "10:13",
                "takes no `user` for windows",
            ),
            (
                [r#"state: "present""#, path, r#"group: "staff""#],
                "10:14",
                "takes no `group` for windows",
            ),
            (
                [r#"state: "linked""#, path, r#"source: "./motd""#],
                "8:14",
                "takes no `state: \"linked\"` for windows",
            ),
        ] {
            project.write_plan(&one_item_plan(&format!("@resource/{module}"), &params));
            let run = project.lusid(&["check"]);
            assert_eq!(run.code, Some(1), "{module} {params:?}: {run}");
            let says = format!(
                "[mistake] desk (plan): {PLAN_NAME}:{at}: Failed to convert plan item to \
                 resource: `@resource/{module}` {named}"
            );
            assert!(run.stdout.starts_with(&says), "{module} {params:?}: {run}");
            assert_no_worker_was_started(&project, &run);
        }
    }

    let mut hooked = one_item_plan("@resource/file", &[r#"state: "present""#, path]);
    hooked.push_str(
        "    on_change:\n      - module: \"@operation/command\"\n        params: { command: \"dir\" }\n",
    );
    project.write_plan(&hooked);
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(
        run.stdout,
        format!(
            "[mistake] desk (plan): {PLAN_NAME}:11:17: Failed to convert plan item to resource: \
             `@operation/command` is not for windows: no operation is for it yet, so a plan for \
             it takes no `on_change`\n"
        ),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);
}

/// A file sourced from the project's secrets directory is a mistake for
/// a Windows entry, at the item's `source`, on line 9 from column 15: a
/// worker for Windows writes no file of what it wrote of a secret.
#[test]
fn check_of_a_windows_entry_refuses_a_file_sourced_from_the_secrets_directory_at_its_source() {
    let project = ScratchProject::with_config(&windows_entry(WINDOWS_USER));
    project.write_at("secrets/token", "a secret\n");
    project.write_at("files/motd", "no secret\n");
    let plan = |source: &str| {
        one_item_plan(
            "@resource/file",
            &[
                r#"state: "sourced""#,
                &format!("source: \"{source}\""),
                r#"path: "C:\\Users\\ada\\token""#,
            ],
        )
    };

    project.write_plan(&plan("./files/motd"));
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(0), "{run}");

    project.write_plan(&plan("./secrets/token"));
    let run = project.lusid(&["check"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        run.stdout
            .starts_with(&format!("[mistake] desk (host-path): {PLAN_NAME}:9:15: ")),
        "{run}"
    );
    assert!(
        run.stdout.trim_end().ends_with(
            "lies in the project's secrets directory, and lusid writes no secret's file for \
             windows yet: a plan for windows takes no source from there"
        ),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);
}

/// A Windows entry's user holds no primary group, so a plan that reads
/// it has a mistake at the read: `system.user.primary_group` on line 9,
/// at column 77.
#[test]
fn a_plan_that_reads_the_primary_group_of_a_windows_entry_s_user_is_a_mistake_at_the_read() {
    let project = ScratchProject::with_config(&windows_entry(WINDOWS_USER));
    project.write_plan(READS_THE_USER);

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        run.stdout
            .starts_with(&format!("[mistake] desk (plan): {PLAN_NAME}:9:77: ")),
        "{run}"
    );
    assert!(
        run.stdout.contains("key error, key: primary_group"),
        "{run}"
    );
    assert_no_worker_was_started(&project, &run);
}

/// What only a Linux machine can meet is refused of a Windows entry as
/// `lusid.toml` loads, so for every verb: a `lock`, which is apt's, and
/// a `vm`, which shapes a dev VM.
#[test]
fn a_windows_entry_with_a_lock_or_a_vm_is_refused_by_name_as_lusid_toml_loads() {
    for (keys, refusal) in [
        (
            r#"lock = "./locks/desk.lock""#,
            "machine \"desk\" declares Windows and names a `lock`: ",
        ),
        (
            "vm = { graphics = false }",
            "machine \"desk\" declares Windows and holds a `vm`: ",
        ),
    ] {
        let project = ScratchProject::with_config(&windows_entry(keys));
        project
            .write_plan("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) => []\n");

        for verb in [
            &["check"][..],
            &["machines", "list"][..],
            &["preview", "desk"][..],
        ] {
            let run = project.lusid(verb);

            assert_eq!(run.code, Some(1), "{verb:?}: {run}");
            assert!(run.stderr.contains(refusal), "{verb:?}: {run}");
            assert!(!run.stdout.contains("[sound]"), "{verb:?}: {run}");
            assert_no_worker_was_started(&project, &run);
        }
    }
}

/// A Windows machine's description is applied on that machine alone, so
/// each other way to one is refused by a message that names the way, with
/// nothing started.
// Rests on a build for Linux, which alone holds the dev VM, a root and the
// way over SSH, and so refuses each for a Windows entry by that entry's
// words.
#[cfg(target_os = "linux")]
#[test]
fn a_windows_entry_with_a_remote_and_one_under_dev_or_root_is_refused_by_name_before_any_worker_starts()
 {
    let remote = format!(r#"remote = {{ host = "{NO_SUCH_HOST}", user = "{LOGIN}" }}"#);
    let root = tempfile::TempDir::new().expect("create a directory to name as a root");
    let root = root.path().to_str().expect("the path is UTF-8");
    let over_ssh = "its entry has a `remote`, where lusid reaches no Windows machine over SSH";
    let no_dev_vm = "lusid has no dev VM for a Windows machine";
    let no_root = "lusid builds no root of a Windows machine";
    for (keys, flags, way) in [
        (remote.as_str(), &[][..], over_ssh),
        ("", &["--dev"][..], no_dev_vm),
        (remote.as_str(), &["--dev"][..], no_dev_vm),
        ("", &["--root", root][..], no_root),
        (remote.as_str(), &["--root", root][..], no_root),
    ] {
        let project = ScratchProject::with_config(&windows_entry(keys));
        project
            .write_plan("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) => []\n");

        for verb in [&["preview", "desk"][..], &["apply", "desk", "--yes"][..]] {
            let run = project.lusid(&[verb, flags].concat());

            assert_eq!(run.code, Some(1), "{verb:?} {flags:?}: {run}");
            let refusal = format!(
                "machine \"desk\" declares Windows, and {way}: lusid applies a Windows \
                 machine's description only on that machine. Run lusid there, under an entry \
                 with no `remote`"
            );
            assert!(run.stderr.contains(&refusal), "{verb:?} {flags:?}: {run}");
            assert_no_worker_was_started(&project, &run);
        }

        // A check reaches no machine, and reads the entry's plan with a
        // `remote` as with none.
        let run = project.lusid(&["check"]);
        assert_eq!(run.code, Some(0), "{keys}: {run}");
    }
}
