//! What a plan reads as `system` is what the worker was handed as
//! `--system`, the facts its machine's entry declares, and nothing the
//! worker reads off the machine it runs on.

use serde_json::{Value, json};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use tempfile::TempDir;

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::harness::Run;
use crate::harness::{SET, Scratch, read_with, run_handed, this_os};

/// A plan whose one directory is named for every fact a plan reads.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const FACTS_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "facts"
    params:
      state: "present"
      path: "/srv/" + system.hostname + "/" + system.arch + "/" + system.os.linux + system.user.home + "/" + system.user.name + "." + system.user.primary_group
"#;

/// A plan that reads no fact, and probes one directory under `target`.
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

/// An architecture that is not this machine's, as a `--system` writes one.
fn another_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "aarch64"
    } else {
        "x86-64"
    }
}

/// An OS that is not this machine's: as a `--system` writes it, as a plan
/// reads its `system.os.linux`, and as a refusal names it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn another_os() -> (Value, &'static str, &'static str) {
    if this_os()["linux"] == "arch" {
        (
            json!({ "type": "linux", "linux": "debian", "debian": 13 }),
            "debian",
            "linux-debian-13",
        )
    } else {
        (
            json!({ "type": "linux", "linux": "arch" }),
            "arch",
            "linux-arch",
        )
    }
}

/// A system whose hostname and user are no machine's the tests run on,
/// with `arch` and `os` as given.
fn system(arch: &str, os: &Value) -> Value {
    json!({
        "hostname": "lusid-test-another-machine",
        "arch": arch,
        "os": os,
        "user": {
            "name": "deploy",
            "home": "/srv/deploy",
            "primary_group": "www-data",
        },
    })
}

/// The run of a worker over `plan`, handed `system`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn run(dir: &TempDir, plan: &str, system: &Value, args: &[&str]) -> Run {
    let (code, stdout, stderr) = run_handed(dir.path(), plan, Some(system), Some(SET), args);
    Run::of(code, stdout, stderr)
}

/// Each of the four differs from the test machine's own: the hostname and
/// the user are no machine's, and the architecture and the OS are picked
/// against this machine's. A run that only parses holds the OS against
/// nothing, so it reads one that is not its machine's. A preview does, so
/// it is handed this machine's OS, and reads the other three as handed.
// Rests on this machine being a Linux, whose OS the plan reads as
// `system.os.linux`.
#[cfg(target_os = "linux")]
#[test]
fn a_plan_reads_the_hostname_the_architecture_the_os_and_the_user_it_was_handed_where_each_differs_from_the_machine_s_own()
 {
    let dir = TempDir::new().expect("create the temp dir");
    let (os, linux, _) = another_os();
    let arch = another_arch();

    let parsed = run(&dir, FACTS_PLAN, &system(arch, &os), &["--parse-only"]);

    assert_eq!(parsed.code, Some(0), "{parsed}");
    let path = format!("/srv/lusid-test-another-machine/{arch}/{linux}/srv/deploy/deploy.www-data");
    assert!(parsed.stdout.contains(&path), "{path}: {parsed}");

    let this_linux = this_os()["linux"].as_str().expect("a Linux").to_owned();
    let previewed = run(&dir, FACTS_PLAN, &system(arch, &this_os()), &["--preview"]);

    assert_eq!(previewed.code, Some(0), "{previewed}");
    let path =
        format!("/srv/lusid-test-another-machine/{arch}/{this_linux}/srv/deploy/deploy.www-data");
    let changes = previewed.events_named("ChangeSet");
    assert_eq!(changes.len(), 1, "{previewed}");
    assert!(
        changes[0].to_string().contains(&path),
        "{path}: {previewed}"
    );
}

/// A system that declares no user gives the plan no `system.user`: the
/// read of it is a plan error placed at the read, and nothing stands in.
// Rests on this machine being a Linux: the plan reads `system.os.linux`,
// which a Mac's OS does not hold, before `system.user`.
#[cfg(target_os = "linux")]
#[test]
fn a_plan_that_reads_the_user_of_a_system_handed_with_none_is_a_mistake_at_the_read() {
    let dir = TempDir::new().expect("create the temp dir");
    let mut handed = system(another_arch(), &this_os());
    handed.as_object_mut().expect("an object").remove("user");

    let previewed = run(&dir, FACTS_PLAN, &handed, &["--preview"]);

    assert_eq!(previewed.code, Some(1), "{previewed}");
    let ended = previewed.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Plan", "{previewed}");
    assert_eq!(error["span"]["start"]["line"], 9, "{previewed}");
    let message = error["message"].as_str().expect("an error has a message");
    assert!(
        message.contains("reads `system.user`, and no user is declared for the machine"),
        "{previewed}"
    );
}

/// The declared OS is held against the machine's before anything is
/// probed, and the hostname against nothing: an entry may stand for many
/// machines made from one image.
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one.
#[cfg(unix)]
#[test]
fn a_worker_handed_another_os_than_its_machine_s_refuses_by_name_before_any_probe_and_one_handed_another_hostname_runs()
 {
    let scratch = Scratch::new();
    let plan = probing_plan(&scratch.target());
    let dir = &scratch.dir;
    let (os, _, named) = another_os();
    let arch = another_arch();

    for args in [&["--preview"][..], &["--yes"][..]] {
        let refused = run(dir, &plan, &system(arch, &os), args);

        assert_eq!(refused.code, Some(2), "{args:?}: {refused}");
        let ended = refused.events.last().expect("a final event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Environment", "{args:?}: {refused}");
        let message = error["message"].as_str().expect("an error has a message");
        assert!(
            message.contains(&format!("its entry declares {named}")),
            "{args:?}: {refused}"
        );
        // Nothing of the plan was read, so no atom was probed.
        for event in ["ResourceStatesNodeStart", "ChangeSet", "EpochReady"] {
            assert_eq!(refused.events_named(event).len(), 0, "{args:?}: {refused}");
        }
        assert_eq!(scratch.target_holds(), [] as [&str; 0], "{args:?}");
    }

    // The same worker, handed its machine's OS and a hostname that is not
    // its machine's, runs.
    let ran = run(dir, &plan, &system(arch, &this_os()), &["--yes"]);

    assert_eq!(ran.code, Some(0), "{ran}");
    assert_eq!(scratch.target_holds(), ["made"]);
}

/// A worker on Linux handed a Mac's system refuses as it does another
/// Linux, by the message that names both systems.
// Rests on this machine being a Linux, which the refusal names.
#[cfg(target_os = "linux")]
#[test]
fn a_worker_on_linux_handed_macos_refuses_by_the_names_of_both_systems_before_any_probe() {
    let scratch = Scratch::new();
    let plan = probing_plan(&scratch.target());
    let macos = json!({ "type": "macos", "macos": 15 });
    let this_os: lusid_system::Os =
        serde_json::from_value(this_os()).expect("this machine's OS is one lusid knows");

    for args in [&["--preview"][..], &["--yes"][..]] {
        let refused = run(&scratch.dir, &plan, &system(another_arch(), &macos), args);

        assert_eq!(refused.code, Some(2), "{args:?}: {refused}");
        let ended = refused.events.last().expect("a final event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Environment", "{args:?}: {refused}");
        let message = error["message"].as_str().expect("an error has a message");
        assert!(
            message.contains(&format!(
                "this machine's OS is {this_os}, and its entry declares macos-15"
            )),
            "{args:?}: {refused}"
        );
        for event in ["ResourceStatesNodeStart", "ChangeSet", "EpochReady"] {
            assert_eq!(refused.events_named(event).len(), 0, "{args:?}: {refused}");
        }
        assert_eq!(scratch.target_holds(), [] as [&str; 0], "{args:?}");
    }

    // A run that only parses holds the OS against nothing, and reads the
    // declared one as `system.os`.
    let reads_the_os = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "facts"
    params:
      state: "present"
      path: "/srv/" + system.os.type
"#;
    let parsed = run(
        &scratch.dir,
        reads_the_os,
        &system(another_arch(), &macos),
        &["--parse-only"],
    );

    assert_eq!(parsed.code, Some(0), "{parsed}");
    assert!(parsed.stdout.contains("/srv/macos"), "{parsed}");
}

/// A resource type says which systems it is for, and the worker reads a
/// plan as a check does: a plan that names a type its declared system is
/// not for ends the read with the mistake, at the item. A worker that
/// probes is refused a system that is not its machine's before it reads
/// the plan, so the read that holds a Mac's plan here is the one that
/// only parses.
// Rests on a scratch directory's path written into a plan's string: a
// Windows path holds `\`, which a plan's string reads as an escape.
#[cfg(unix)]
#[test]
fn a_worker_that_reads_a_plan_naming_apt_for_a_declared_mac_ends_with_the_mistake_at_the_item() {
    let scratch = Scratch::new();
    // The directory comes first, so a read that went on would send it.
    let plan = format!(
        r#"{}
  - module: "@resource/apt"
    id: "tools"
    params:
      package: "curl"
"#,
        probing_plan(&scratch.target()).trim_end()
    );
    let macos = json!({ "type": "macos", "macos": 15 });

    let ended = run(
        &scratch.dir,
        &plan,
        &system(another_arch(), &macos),
        &["--parse-only"],
    );

    assert_eq!(ended.code, Some(1), "{ended}");
    let last = ended.events.last().expect("a final event");
    let error = &last["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Plan", "{ended}");
    assert_eq!(error["span"]["start"]["line"], 10, "{ended}");
    assert_eq!(error["span"]["start"]["column"], 13, "{ended}");
    let message = error["message"].as_str().expect("an error has a message");
    assert!(
        message.contains("`@resource/apt` is not for macos: it is for linux"),
        "{ended}"
    );
    for event in ["ResourcesNode", "ResourceStatesNodeStart", "ChangeSet"] {
        assert_eq!(ended.events_named(event).len(), 0, "{ended}");
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);
}

/// `brew` is for macOS alone, so a worker on Linux is handed a type its
/// system is not for: a preview and an apply of a plan that names it,
/// handed this machine's own OS, each end with the mistake at the item,
/// before any probe. The directory comes first, so a run that went on
/// would probe it, and an apply would make it.
// Rests on this machine being a Linux, which `brew` is not for.
#[cfg(target_os = "linux")]
#[test]
fn a_preview_and_an_apply_of_a_plan_that_names_brew_handed_this_machine_s_linux_each_end_with_the_mistake_at_the_item_before_any_probe()
 {
    let scratch = Scratch::new();
    let plan = format!(
        r#"{}
  - module: "@resource/brew"
    id: "tools"
    params:
      package: "wget"
"#,
        probing_plan(&scratch.target()).trim_end()
    );
    let handed = system(another_arch(), &this_os());

    for args in [&["--preview"][..], &["--yes"][..]] {
        let ended = run(&scratch.dir, &plan, &handed, args);

        assert_eq!(ended.code, Some(1), "{args:?}: {ended}");
        let last = ended.events.last().expect("a final event");
        let error = &last["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Plan", "{args:?}: {ended}");
        assert_eq!(error["span"]["start"]["line"], 10, "{args:?}: {ended}");
        assert_eq!(error["span"]["start"]["column"], 13, "{args:?}: {ended}");
        let message = error["message"].as_str().expect("an error has a message");
        assert!(
            message.contains("`@resource/brew` is not for linux: it is for macos"),
            "{args:?}: {ended}"
        );
        for event in [
            "ResourcesNode",
            "ResourceStatesNodeStart",
            "ChangeSet",
            "EpochReady",
        ] {
            assert_eq!(ended.events_named(event).len(), 0, "{args:?}: {ended}");
        }
        assert_eq!(scratch.target_holds(), [] as [&str; 0], "{args:?}");
    }
}

/// A worker started to read a plan reads no fact off its machine where it
/// was handed none: it names `--system` and writes no stream. One handed
/// a key it does not know is refused the same way. A read of the records
/// reads no plan, and takes none.
#[test]
fn a_worker_handed_no_declared_facts_refuses_by_name() {
    let scratch = Scratch::new();
    let plan = probing_plan(&scratch.target());
    let dir = scratch.dir.path();

    for args in [&["--parse-only"][..], &["--preview"][..], &["--yes"][..]] {
        let (code, stdout, stderr) = run_handed(dir, &plan, None, Some(SET), args);

        assert_eq!(code, Some(2), "{args:?}: {stderr}");
        assert_eq!(stdout, "", "{args:?}");
        assert!(
            stderr.contains("--system is not given, and every run takes it"),
            "{args:?}: {stderr}"
        );
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);

    // Facts that do not read are no facts: a key that is none of the
    // four, as a misspelled `user`, is refused, and gives no run with no
    // user.
    let mut misspelled = system(another_arch(), &this_os());
    let user = misspelled
        .as_object_mut()
        .and_then(|facts| facts.remove("user"));
    misspelled["usr"] = user.expect("the system holds a user");
    let (code, stdout, stderr) =
        run_handed(dir, &plan, Some(&misspelled), Some(SET), &["--preview"]);
    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "", "{stderr}");
    assert!(stderr.contains("unknown field `usr`"), "{stderr}");

    let (code, _, stderr) = read_with(dir, &["--list-runs"]);
    assert_eq!(code, Some(0), "{stderr}");
}
