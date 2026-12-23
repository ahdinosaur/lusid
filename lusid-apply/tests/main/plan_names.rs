//! The worker names a plan file by its location within its `--root`,
//! whatever that directory is on its machine. A name holds `/` between its
//! parts on every system, so a test of one is every system's. A test of a
//! link stays for Unix, and so does one of a file sourced from the
//! project's secrets directory.
//!
//! A plan with a mistake holds that one alone, on every system: the path
//! it manages is in the user's home, which `system` gives as the system
//! spells it.

use std::{fs, path::Path};

use serde_json::{Value, json};
use tempfile::TempDir;

use crate::harness::{declared, in_a_plan, run_refused_at, run_worker_at};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::harness::{Run, within_budget};

/// A plan whose one item has a mistake: no directory has the state
/// "presnt", on line 8 from column 14.
const MISTAKEN_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "directory"
    params:
      state: "presnt"
      path: target_path(system.user.home) + "never-made"
"#;

/// The dev and the remote way stage the plan's directory at its place in a
/// project directory of their machine, and start the worker with that
/// directory as its root and the plan file in it. The local way starts it
/// with the project where it is. Either way the plan file's name is its
/// place in the project.
#[test]
fn a_worker_started_as_each_way_in_starts_it_names_a_plan_error_s_file_by_its_place_in_the_project()
{
    for project in [
        "project",
        "var/lib/lusid/stage/project",
        "home/debian/project",
    ] {
        let dir = TempDir::new().expect("create the temp dir");
        let root = dir.path().join(project);
        let plan_path = root.join("plans/web.lusid");
        fs::create_dir_all(root.join("plans")).expect("create the plan's directory");
        fs::write(&plan_path, MISTAKEN_PLAN).expect("write the plan file");

        let run = run_worker_at(dir.path(), &root, &plan_path, &["--parse-only"]);

        assert_eq!(run.code, Some(1), "{project}: {run}");
        let ended = run.events.last().expect("a final event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Plan", "{project}: {run}");
        assert_eq!(error["file"], "plans/web.lusid", "{project}: {run}");
        assert_eq!(
            error["span"]["start"],
            json!({ "line": 8, "column": 14 }),
            "{project}: {run}"
        );
    }
}

/// A plan at `plans/web.lusid` of one item, a file sourced from `source`,
/// a rimu expression that starts on line 9 at column 15.
fn sourcing(source: &str) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: {source}
      path: target_path(system.user.home) + "never-made"
"#
    )
}

/// The directories each way in holds the project in on its machine: the
/// local way where it is, and the remote and the dev way in the directory
/// of one start of a run.
const PROJECTS: [&str; 3] = [
    "project",
    "var/lib/lusid/stage/deploy/runs/t/project",
    "home/debian/stage/debian/runs/t/project",
];

/// The plan error of a parse of `plan`, written as `plans/web.lusid` of
/// a project at `project` in a new temp dir, by a worker started with
/// `args`: where the error starts in that file, and its message. The
/// project holds `files/motd`, and the temp dir a `motd` outside it.
/// Panics unless the message holds no location in the temp dir, where
/// `names_no_location` says so.
fn plan_error_at(
    project: &str,
    plan: &dyn Fn(&Path) -> String,
    args: &[&str],
    names_no_location: bool,
) -> (Value, String) {
    let dir = TempDir::new().expect("create the temp dir");
    let root = dir.path().join(project);
    let plan_path = root.join("plans/web.lusid");
    for directory in ["plans", "files"] {
        fs::create_dir_all(root.join(directory)).expect("create the directory");
    }
    fs::write(root.join("files/motd"), "hello\n").expect("write the source");
    fs::write(dir.path().join("motd"), "hello\n").expect("write the file outside");
    fs::write(&plan_path, plan(&root)).expect("write the plan file");

    let mut all = vec!["--parse-only"];
    all.extend(args);
    let run = run_worker_at(dir.path(), &root, &plan_path, &all);

    assert_eq!(run.code, Some(1), "{project}: {run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Plan", "{project}: {run}");
    assert_eq!(error["file"], "plans/web.lusid", "{project}: {run}");
    let message = error["message"].as_str().expect("a message").to_owned();
    if names_no_location {
        // The message may write a path as it is, or quote it with each `\`
        // of a Windows path escaped.
        let temp = dir.path().to_str().expect("the temp dir is UTF-8");
        for temp in [temp, &temp.replace('\\', r"\\")] {
            assert!(!message.contains(temp), "{project}: {message}");
        }
        assert!(!message.contains("\"/"), "{project}: {message}");
    }
    (error["span"]["start"].clone(), message)
}

/// Every way in refuses a host path that leads outside the project, as a
/// string and as a value of `host_path()`, and a `host_path()` of an
/// absolute path that lies in the project. The staged ways hold the
/// project in another directory than the local way, with other
/// directories above it, and say the same.
#[test]
fn a_worker_started_as_the_dev_and_the_remote_way_start_it_refuses_a_host_path_outside_the_project_and_an_absolute_host_path_as_the_local_way_does()
 {
    // From `plans/web.lusid` the project's directory is one `..` up.
    let outside: [(&str, u32, &str); 3] = [
        (r#""../../motd""#, 15, "../../motd"),
        (r#"host_path("../../motd")"#, 15, "../../motd"),
        // A typed path is joined on, and is named from the plan file's
        // directory.
        (
            r#"host_path("../files") + "/../../motd""#,
            15,
            "../files/../../motd",
        ),
    ];
    for (source, column, written) in outside {
        let said: Vec<String> = PROJECTS
            .iter()
            .map(|project| {
                let (start, message) = plan_error_at(project, &|_| sourcing(source), &[], true);
                assert_eq!(start, json!({ "line": 9, "column": column }), "{source}");
                message
            })
            .collect();
        let refusal = format!(r#"Host-path "{written}" leads outside the project"#);
        assert!(said[0].contains(&refusal), "{source}: {}", said[0]);
        assert_eq!(said[1], said[0], "{source}: the remote way");
        assert_eq!(said[2], said[0], "{source}: the dev way");
    }

    // The argument of `host_path(` stands at column 25. The path is as
    // the plan wrote it, so the message holds it.
    for project in PROJECTS {
        let absolute = |root: &Path| {
            let inside = root.join("files/motd");
            sourcing(&format!("host_path({})", in_a_plan(&inside)))
        };
        let (start, message) = plan_error_at(project, &absolute, &[], false);
        assert_eq!(start, json!({ "line": 9, "column": 25 }), "{project}");
        assert!(
            message.contains("a path relative to the plan file that calls host_path()"),
            "{project}: {message}"
        );
    }
}

/// A plan that takes a `host-path` param, `source`, and sources a file
/// from it. The param's type is declared on line 6 from column 11.
const SOURCING_FROM_A_PARAM: &str = r#"name: "scratch"
version: "0.1.0"

params:
  source:
    type: "host-path"

setup: (params, system) =>
  - module: "@resource/file"
    id: "motd"
    params:
      state: "sourced"
      source: params.source
      path: target_path(system.user.home) + "never-made"
"#;

/// A relative `host-path` among a machine's `params` is resolved against
/// the project's directory, by every way in: `lusid` hands the worker the
/// entry's `params` as `--params`, and a check reads them the same.
#[test]
fn a_relative_host_path_among_a_machine_s_params_that_leads_outside_the_project_is_refused_alike_by_a_check_and_by_a_staged_run()
 {
    let params = r#"{"source":"./files/../../motd"}"#;
    let refusal = r#"Host-path "./files/../../motd" leads outside the project"#;

    let said: Vec<(Value, String)> = PROJECTS
        .iter()
        .map(|project| {
            let plan = |_: &Path| SOURCING_FROM_A_PARAM.to_owned();
            plan_error_at(project, &plan, &["--params", params], true)
        })
        .collect();
    assert!(said[0].1.contains(refusal), "{}", said[0].1);
    assert_eq!(said[1], said[0], "the remote way");
    assert_eq!(said[2], said[0], "the dev way");

    // A check, as `lusid check` runs one: in its own process, with the
    // project where it is.
    let dir = TempDir::new().expect("create the temp dir");
    let root = dir.path().join("project");
    fs::create_dir_all(root.join("plans")).expect("create the plan's directory");
    fs::write(root.join("plans/web.lusid"), SOURCING_FROM_A_PARAM).expect("write the plan file");
    let options = lusid_apply::CheckOptions {
        root_path: root,
        project: lusid_apply::Project::Stays,
        plan_id: lusid_plan::PlanId::Path("plans/web.lusid".into()),
        params_json: Some(params.to_owned()),
        secrets_dir: None,
        system: serde_json::from_str(&declared()).expect("the declared system is one"),
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .expect("build a runtime");
    let mistake = runtime
        .block_on(lusid_apply::check(options))
        .expect_err("the plan has a mistake");
    assert_eq!(mistake.message, said[0].1);
    let mistake = serde_json::to_value(&mistake).expect("a mistake is written as JSON");
    assert_eq!(mistake["span"]["start"], said[0].0);
}

/// A plan of one item, a call of the plan file `module` names, a string
/// that starts on line 5 at column 13.
fn calling(module: &str) -> String {
    format!(
        r#"name: "caller"
version: "0.1.0"

setup: (params, system) =>
  - module: "{module}"
    id: "tools"
"#
    )
}

/// A `module` that leaves the project and comes back is judged as it is
/// written, so it is outside the project by every way in, whatever the
/// root is named: by the project's own directory name, `desk`, where a
/// check and a local run read it, and by a staged copy's, `project`, where
/// the remote and the dev way read it. Each says one plan error at the
/// module's string.
#[test]
fn a_module_that_leaves_the_project_and_comes_back_is_refused_by_a_check_a_local_run_and_a_staged_run_alike()
 {
    for module in ["../desk/tools.lusid", "../project/tools.lusid"] {
        // The project as `at` holds it in a new temp dir: a plan that calls
        // `module`, and the sound plan it would name.
        let project_at = |at: &str| {
            let dir = TempDir::new().expect("create the temp dir");
            let root = dir.path().join(at);
            fs::create_dir_all(&root).expect("create the project");
            fs::write(root.join("plan.lusid"), calling(module)).expect("write the plan file");
            fs::write(
                root.join("tools.lusid"),
                MISTAKEN_PLAN.replace("presnt", "present"),
            )
            .expect("write the nested plan file");
            (dir, root)
        };
        let refusal = format!(
            r#"module "{module}" names no plan file of the project: it is outside the project"#
        );

        // A check, as `lusid check` runs one: in its own process, with the
        // project where it is.
        let (_dir, root) = project_at("desk");
        let options = lusid_apply::CheckOptions {
            root_path: root,
            project: lusid_apply::Project::Stays,
            plan_id: lusid_plan::PlanId::Path("plan.lusid".into()),
            params_json: None,
            secrets_dir: None,
            system: serde_json::from_str(&declared()).expect("the declared system is one"),
        };
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("build a runtime");
        let mistake = runtime
            .block_on(lusid_apply::check(options))
            .expect_err("the check refuses the module");
        assert!(mistake.message.contains(&refusal), "{}", mistake.message);
        let checked = serde_json::to_value(&mistake).expect("a mistake is written as JSON");
        assert_eq!(checked["span"]["start"], json!({ "line": 5, "column": 13 }));

        // The local way starts the worker with the project where it is, and
        // the remote and the dev way over a copy, in the directory of one
        // start of a run.
        for at in std::iter::once("desk").chain(PROJECTS[1..].iter().copied()) {
            let (dir, root) = project_at(at);
            let run = run_worker_at(
                dir.path(),
                &root,
                &root.join("plan.lusid"),
                &["--parse-only"],
            );
            assert_eq!(run.code, Some(1), "{module} at {at}: {run}");
            let ended = run.events.last().expect("a final event");
            let error = &ended["RunEnded"]["Failed"]["error"];
            assert_eq!(error["kind"], "Plan", "{module} at {at}: {run}");
            assert_eq!(error["file"], "plan.lusid", "{module} at {at}: {run}");
            assert_eq!(
                error["span"]["start"], checked["span"]["start"],
                "{module} at {at}: {run}"
            );
            assert_eq!(error["message"], mistake.message, "{module} at {at}: {run}");
        }
    }
}

/// A `..` that climbs out of a project reached through a symlink follows
/// that symlink. It leads outside the project all the same, and is
/// refused as that, as it is in a project reached by its real location.
// Rests on a link, which the worker's tests make on Unix alone.
#[cfg(unix)]
#[test]
fn a_host_path_that_leaves_a_project_reached_through_a_symlink_is_refused_as_outside_the_project() {
    let dir = TempDir::new().expect("create the temp dir");
    let real = dir.path().join("real");
    fs::create_dir_all(&real).expect("create the project");
    fs::write(dir.path().join("motd"), "hello\n").expect("write the file outside");
    fs::write(real.join("plan.lusid"), sourcing(r#""../motd""#)).expect("write the plan file");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("create the symlink");

    for root in [&real, &link] {
        let run = run_worker_at(
            dir.path(),
            root,
            &root.join("plan.lusid"),
            &["--parse-only"],
        );

        assert_eq!(run.code, Some(1), "{}: {run}", root.display());
        let ended = run.events.last().expect("a final event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Plan", "{}: {run}", root.display());
        let message = error["message"].as_str().expect("a message");
        assert!(
            message.contains(r#"Host-path "../motd" leads outside the project"#),
            "{}: {run}",
            root.display()
        );
    }
}

/// The root and the plan may be spelled with a `.` or a `..`: the name
/// holds neither.
#[test]
fn a_root_and_a_plan_spelled_with_a_dot_and_a_dot_dot_give_the_same_name() {
    let dir = TempDir::new().expect("create the temp dir");
    let root = dir.path().join("project");
    fs::create_dir_all(root.join("plans")).expect("create the plan's directory");
    fs::write(root.join("plans/web.lusid"), MISTAKEN_PLAN).expect("write the plan file");

    let run = run_worker_at(
        dir.path(),
        &root.join("plans/.."),
        &root.join("./plans/../plans/web.lusid"),
        &["--parse-only"],
    );

    assert_eq!(run.code, Some(1), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["file"], "plans/web.lusid", "{run}");
}

/// A file's secret mark compares its source with the secrets directory by
/// their text, so the two are spelled by one rule: a project reached
/// through a symlink still has its secrets marked.
// Rests on a link, which the worker's tests make on Unix alone, and on a
// file sourced from the project's secrets directory, which is refused for
// Windows as the plan is read.
#[cfg(unix)]
#[test]
fn a_file_sourced_from_the_secrets_of_a_project_reached_through_a_symlink_is_marked_secret() {
    let dir = TempDir::new().expect("create the temp dir");
    let real = dir.path().join("real");
    fs::create_dir_all(real.join("secrets")).expect("create the secrets directory");
    fs::write(real.join("secrets/token.txt"), "not a real token").expect("write the secret");
    let plan = format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "token"
    params:
      state: "sourced"
      source: "./secrets/token.txt"
      path: "{}"
"#,
        dir.path().join("never-made").display()
    );
    fs::write(real.join("plan.lusid"), plan).expect("write the plan file");
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).expect("create the symlink");

    for root in [&real, &link] {
        let run = run_worker_at(
            dir.path(),
            root,
            &root.join("plan.lusid"),
            &["--parse-only"],
        );

        assert_eq!(run.code, Some(0), "{}: {run}", root.display());
        let marks: Vec<String> = run
            .events
            .iter()
            .flat_map(|event| fields_named(event, "is_secret"))
            .map(Value::to_string)
            .collect();
        assert!(
            !marks.is_empty() && marks.iter().all(|mark| mark == "true"),
            "{}: every mark of the file says secret, {marks:?}: {run}",
            root.display()
        );
    }
}

/// What the file under the staged project's secrets directory holds.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const STAGED_PLAINTEXT: &str = "plaintext-of-the-staged-file";

/// [`STAGED_PLAINTEXT`] in base64, which is how the stream holds the
/// content of a file that is not marked.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const STAGED_PLAINTEXT_BASE64: &str = "cGxhaW50ZXh0LW9mLXRoZS1zdGFnZWQtZmlsZQ==";

/// Preview a plan whose one file is sourced from `secrets/token.txt` of a
/// project staged under `stage` in `dir`, with a worker started as the dev
/// and the remote way start one with staged secrets: the secrets it reads
/// are in a directory beside the staged project, and it is told where the
/// project's own secrets directory is.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn preview_of_a_file_sourced_from_the_staged_project_s_secrets(dir: &Path, stage: &str) -> Run {
    let staged = dir.join(stage);
    let root = staged.join("project");
    fs::create_dir_all(root.join("secrets")).expect("stage the project's secrets directory");
    fs::write(root.join("secrets/token.txt"), STAGED_PLAINTEXT).expect("stage the file");
    let plan = format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "token"
    params:
      state: "sourced"
      source: "./secrets/token.txt"
      path: "{}"
"#,
        dir.join("never-made").display()
    );
    fs::write(root.join("plan.lusid"), plan).expect("stage the plan file");

    // The staged secrets hold no bundle: the mark is what is under test.
    let secrets = staged.join("secrets");
    fs::create_dir_all(&secrets).expect("stage the secrets");
    let identity = staged.join("identity");
    let mut keygen = std::process::Command::new("ssh-keygen");
    keygen
        .args(["-q", "-t", "ed25519", "-N", "", "-C", "lusid-test", "-f"])
        .arg(&identity)
        .stdin(std::process::Stdio::null());
    let made = within_budget("ssh-keygen to make the identity", move || {
        keygen
            .status()
            .expect("start ssh-keygen, which makes the identity the staged secrets are read with")
    });
    assert!(made.success(), "ssh-keygen made the identity");

    let run = run_worker_at(
        dir,
        &root,
        &root.join("plan.lusid"),
        &[
            "--guest-mode",
            "--identity",
            identity.to_str().expect("the scratch path is UTF-8"),
            "--secrets-dir",
            secrets.to_str().expect("the scratch path is UTF-8"),
            "--project-secrets-dir",
            root.join("secrets")
                .to_str()
                .expect("the scratch path is UTF-8"),
            "--preview",
        ],
    );
    assert_eq!(run.code, Some(0), "{stage}: {run}");
    run
}

/// The directories the remote and the dev way stage a run in.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const STAGES: [&str; 2] = [
    "var/lib/lusid/stage/deploy/runs/t",
    "home/debian/stage/debian/runs/t",
];

/// The secrets a worker in a dev VM or over SSH decrypts are staged beside
/// the staged project, so its `--secrets-dir` is no directory of the
/// project. The mark is compared with `--project-secrets-dir`.
// Rests on a file sourced from the project's secrets directory, which is
// refused for Windows as the plan is read.
#[cfg(unix)]
#[test]
fn a_worker_started_as_the_dev_and_the_remote_way_start_one_with_staged_secrets_marks_a_file_sourced_from_the_staged_project_s_secrets_directory()
 {
    for stage in STAGES {
        let dir = TempDir::new().expect("create the temp dir");
        let run = preview_of_a_file_sourced_from_the_staged_project_s_secrets(dir.path(), stage);

        let marks: Vec<String> = run
            .events
            .iter()
            .flat_map(|event| fields_named(event, "is_secret"))
            .map(Value::to_string)
            .collect();
        assert!(
            !marks.is_empty() && marks.iter().all(|mark| mark == "true"),
            "{stage}: every mark of the file says secret, {marks:?}: {run}"
        );
    }
}

// Rests on a file sourced from the project's secrets directory, which is
// refused for Windows as the plan is read.
#[cfg(unix)]
#[test]
fn no_event_of_a_staged_run_holds_the_content_of_a_file_sourced_from_the_staged_project_s_secrets_directory()
 {
    for stage in STAGES {
        let dir = TempDir::new().expect("create the temp dir");
        let run = preview_of_a_file_sourced_from_the_staged_project_s_secrets(dir.path(), stage);

        // The preview probed the file and predicted its write, which is
        // where a file's content goes on the stream. The content is there
        // as its length.
        let lengths: Vec<String> = run
            .events
            .iter()
            .flat_map(|event| fields_named(event, "Redacted"))
            .map(|redacted| redacted["len"].to_string())
            .collect();
        assert!(
            !lengths.is_empty()
                && lengths
                    .iter()
                    .all(|length| *length == STAGED_PLAINTEXT.len().to_string()),
            "{stage}: the stream holds the content by its length, {lengths:?}: {run}"
        );
        for content in [STAGED_PLAINTEXT, STAGED_PLAINTEXT_BASE64] {
            assert!(
                !run.stdout.contains(content),
                "{stage}: the stream holds the file's content as {content:?}: {run}"
            );
        }
    }
}

/// Every value of the field `name` in `value`, with those nested in it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn fields_named<'a>(value: &'a Value, name: &str) -> Vec<&'a Value> {
    match value {
        Value::Object(fields) => fields
            .iter()
            .flat_map(|(key, value)| {
                let mut found = fields_named(value, name);
                if key == name {
                    found.push(value);
                }
                found
            })
            .collect(),
        Value::Array(items) => items
            .iter()
            .flat_map(|item| fields_named(item, name))
            .collect(),
        _ => Vec::new(),
    }
}

#[test]
fn a_plan_that_is_no_file_of_the_root_is_a_command_line_the_worker_refuses() {
    let dir = TempDir::new().expect("create the temp dir");
    let root = dir.path().join("project");
    fs::create_dir_all(&root).expect("create the project");
    let outside = dir.path().join("outside.lusid");
    fs::write(&outside, MISTAKEN_PLAN).expect("write the plan file");

    let (code, stdout, stderr) = run_refused_at(dir.path(), &root, &outside, &["--parse-only"]);

    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "", "the worker wrote no stream");
    assert!(
        stderr.contains("is no plan file of the project at")
            && stderr.contains("it is outside the project"),
        "{stderr}"
    );
}
