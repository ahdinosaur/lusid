//! An apply held to a change set does what the change set holds and reads
//! no answer, or stops. An apply with none asks before each epoch, and
//! `--yes` answers for it.
//!
//! What an apply held to a change set does is held on every system, over
//! plans of a `file` and a `directory` at paths the machine spells
//! ([`in_a_plan`]). An unknown that turns out to be a change stays for
//! Unix, since only a `command` leaves one here. So does what a write does
//! with a file's mode, and an apply of a plan that gained a handler.

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::harness::{Run, Say, Scratch, in_a_plan, key_of, run_refused};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::harness::{guessed_yes, run_worker_with_programs, start_worker, wait_for};
use crate::preview::{answer, change_set};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::sudo::GRANTS;

/// The handler of [`chain_plan`]'s `second`, as the item's lines in the
/// plan: a change to the item makes the file `fired` under `target`.
#[cfg(unix)]
fn on_change(target: &Path) -> String {
    format!(
        r#"    on_change:
      - module: "@operation/command"
        params:
          command: "touch {}/fired"
"#,
        target.display()
    )
}

/// None: a plan for Windows takes no `on_change`. No test it builds here
/// is about the handler.
#[cfg(windows)]
fn on_change(_target: &Path) -> String {
    String::new()
}

/// How many handlers the change set of [`chain_plan`] holds.
const CHAIN_HANDLERS: usize = if cfg!(unix) { 1 } else { 0 };

/// What the target holds once [`chain_plan`] is applied: what each item
/// makes, and on Unix what the handler makes.
#[cfg(unix)]
const CHAIN_APPLIED: &[&str] = &["fired", "first", "second"];
#[cfg(windows)]
const CHAIN_APPLIED: &[&str] = &["first", "second"];

/// A plan of two epochs under `target`: the directory `first`, and the
/// file `second`, which requires it and stands beside it. On Unix a
/// change to the file fires a handler ([`on_change`]).
fn chain_plan(target: &Path) -> String {
    let [first, second] = ["first", "second"].map(|name| in_a_plan(&target.join(name)));
    let on_change = on_change(target);
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "first"
    params:
      state: "present"
      path: {first}
  - module: "@resource/file"
    id: "second"
    params:
      state: "present"
      path: {second}
    requires: ["first"]
{on_change}"#
    )
}

/// A line that says yes to the epoch `resource_epoch` and holds no token:
/// an epoch names no ask, so it is no answer.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn yes_that_names_an_epoch(resource_epoch: usize) -> String {
    format!("{{\"resource_epoch\":{resource_epoch},\"action\":\"apply\"}}\n")
}

impl Scratch {
    /// Write `change_set` to a file, as the worker takes one, and return
    /// the file's path.
    fn keep(&self, change_set: &Value) -> String {
        let path = self.dir.path().join("change-set.json");
        fs::write(&path, change_set.to_string()).expect("write the change set");
        path.display().to_string()
    }

    /// Apply `plan`, held to the change set in the file at `path`.
    fn apply_held_to(&self, plan: &str, path: &str) -> Run {
        self.run(plan, &["--change-set", path])
    }
}

/// The operations at the leaves of a tree of them, as an event holds it.
fn leaves(tree: &Value) -> Vec<Value> {
    if let Some(leaf) = tree.get("Leaf") {
        return vec![leaf["node"].clone()];
    }
    let children = tree["Branch"]["children"].as_array();
    let children = children.expect("a branch of operations");
    children.iter().flat_map(leaves).collect()
}

/// The operations a run sent to be applied, in order.
fn applied(run: &Run) -> Vec<Value> {
    let epochs = run.events_named("OperationsApplyEpochAdded");
    let operations = epochs
        .iter()
        .flat_map(|epoch| epoch["operations"].as_array());
    operations.flatten().cloned().collect()
}

/// The error of a run's final event, for a run that failed.
fn failure(run: &Run) -> &Value {
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert!(error.is_object(), "the run failed: {run}");
    error
}

#[test]
fn an_apply_of_its_approved_change_set_applies_exactly_it_and_reads_no_answer() {
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());
    let preview = scratch.preview(&plan);
    let approved = change_set(&preview);

    // The worker's stdin is closed, so an answer it read would be an
    // abort.
    let run = scratch.apply_held_to(&plan, &scratch.keep(approved));

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(run.events_named("EpochReady").len(), 0, "{run}");
    // The operations are those of the approved changes, as the preview
    // sent them, and then those of the approved handler, where the plan
    // hangs one.
    let nodes = preview.events_named("OperationsNode");
    let mut approved_operations: Vec<Value> = nodes
        .iter()
        .flat_map(|node| leaves(&node["operations"]))
        .collect();
    let handlers = approved["handlers"].as_array().expect("a list of handlers");
    assert_eq!(handlers.len(), CHAIN_HANDLERS, "{preview}");
    for handler in handlers {
        let operations = handler["operations"].as_array();
        approved_operations.extend(operations.expect("a handler's operations").iter().cloned());
    }
    assert_eq!(approved_operations.len(), 2 + CHAIN_HANDLERS, "{preview}");
    assert_eq!(applied(&run), approved_operations, "{run}");

    assert_eq!(scratch.target_holds(), CHAIN_APPLIED, "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
}

/// The directory of the first epoch is made behind the plan's back. Its
/// answer was no prediction, since the run had changed nothing when it
/// probed it, so it would not change where its change was approved, and
/// the run stops there.
#[test]
fn an_apply_stops_as_not_as_approved_and_holds_each_difference_where_the_target_changed_after_the_preview()
 {
    let scratch = Scratch::new();
    let target = scratch.target();
    let plan = chain_plan(&target);
    let approved = scratch.keep(change_set(&scratch.preview(&plan)));
    fs::create_dir(target.join("first")).expect("change the scratch target");

    let run = scratch.apply_held_to(&plan, &approved);

    assert_eq!(run.code, Some(3), "{run}");
    let error = failure(&run);
    assert_eq!(error["kind"], "NotAsApproved", "{run}");
    assert_eq!(error["resource_epoch"], 0, "{run}");
    let first = key_of("directory", &target.join("first"));
    assert_eq!(
        error["differences"],
        json!([{ "atom": first, "difference": { "NoChange": {} } }]),
        "{run}"
    );
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.starts_with("resource epoch 1 of 2 is not as its change set approved: "),
        "{run}"
    );
    assert!(message.contains(&first), "{run}");
    assert!(
        message.contains("the machine or the plan has changed since the preview"),
        "{run}"
    );
    assert!(!message.contains("moved"), "{run}");
    // No operation was run: neither a change's nor the handler's.
    assert_eq!(
        run.events_named("OperationsApplyEpochAdded").len(),
        0,
        "{run}"
    );
    assert_eq!(run.events_named("OperationApplyStart").len(), 0, "{run}");
    assert_eq!(scratch.target_holds(), ["first"], "{run}");
}

/// A plan of one new thing under `target`: the item `module`, with
/// `params`, its `path` among them, and its `mode` given as `mode`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn one_new_thing_plan(module: &str, params: &str, mode: &str) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/{module}"
    id: "thing"
    params:
{params}      mode: {mode}
"#
    )
}

/// Preview `plan`, whose new thing is at `path` and holds the atom
/// `{resource_type}.mode:{path}`, then apply the preview's change set
/// under the umask `022`. The preview predicts a change of mode, ahead of
/// the write that makes the thing, and the write leaves the mode the plan
/// wants, so the apply finds that change not needed. Returns the apply,
/// once it is held to have succeeded and to have run nothing for the mode.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn applied_with_a_predicted_mode_not_needed(
    scratch: &Scratch,
    plan: &str,
    resource_type: &str,
    path: &Path,
) -> Run {
    let preview = scratch.preview(plan);
    let approved = change_set(&preview);
    let mode = format!("{resource_type}.mode:{}", path.display());
    let predicted = answer(approved, &mode);
    assert_eq!(predicted["follows_a_change"], true, "{preview}");
    assert!(predicted["answer"].get("Change").is_some(), "{preview}");

    let run = scratch.run_under_umask(plan, &["--change-set", &scratch.keep(approved)], "022");

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    // The mode atom was found to need no change, and no operation was
    // sent for it.
    let changes = run.events_named("ResourceChangesNode");
    let of_mode: Vec<&&Value> = changes
        .iter()
        .filter(|event| event["atom"] == mode.as_str())
        .collect();
    assert_eq!(of_mode.len(), 1, "{run}");
    assert_eq!(of_mode[0]["change"], Value::Null, "{run}");
    let operations = run.events_named("OperationsNode");
    assert!(
        operations
            .iter()
            .all(|event| event["atom"] != mode.as_str()),
        "{run}"
    );
    run
}

/// The worker writes a sourced file with its source's mode, `0644` here,
/// which is the mode the plan wants. The preview predicted a change of
/// mode, since no file was there, and the apply does not stop at it.
// Rests on a mode and a umask, which Unix alone has.
#[cfg(unix)]
#[test]
fn an_apply_of_a_new_file_whose_write_leaves_the_mode_the_plan_wants_succeeds_in_one_run() {
    let scratch = Scratch::new();
    let project = scratch.dir.path().join("project");
    fs::create_dir(&project).expect("create the project");
    let source = project.join("conf");
    fs::write(&source, "mine\n").expect("write the plan's source");
    fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).expect("set the mode");
    let path = scratch.target().join("conf");
    let params = format!(
        "      state: \"sourced\"\n      source: \"./conf\"\n      path: \"{}\"\n",
        path.display()
    );
    let plan = one_new_thing_plan("file", &params, "0o644");

    let run = applied_with_a_predicted_mode_not_needed(&scratch, &plan, "file", &path);

    let metadata = fs::metadata(&path).expect("the file is there");
    assert_eq!(metadata.permissions().mode() & 0o7777, 0o644, "{run}");
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine\n", "{run}");
}

/// The worker makes a directory with the mode the umask leaves, `0755`
/// under `022`, which is the mode the plan wants.
// Rests on a mode and a umask, which Unix alone has.
#[cfg(unix)]
#[test]
fn an_apply_of_a_new_directory_whose_write_leaves_the_mode_the_plan_wants_succeeds_in_one_run() {
    let scratch = Scratch::new();
    let path = scratch.target().join("dir");
    let params = format!(
        "      state: \"present\"\n      path: \"{}\"\n",
        path.display()
    );
    let plan = one_new_thing_plan("directory", &params, "0o755");

    let run = applied_with_a_predicted_mode_not_needed(&scratch, &plan, "directory", &path);

    let metadata = fs::metadata(&path).expect("the directory is there");
    assert!(metadata.is_dir(), "{run}");
    assert_eq!(metadata.permissions().mode() & 0o7777, 0o755, "{run}");
}

/// A scratch whose project holds the source `conf`, at the mode `0644`,
/// and the plan of one file sourced from it at `path`, with the mode
/// `0600` and `rest` after its params, as `sudo: true`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn file_declared_at_another_mode_than_its_source(rest: &str) -> (Scratch, PathBuf, String) {
    let scratch = Scratch::where_a_program_runs();
    write_source(&scratch, "first\n");
    let path = scratch.target().join("conf");
    let params = format!(
        "      state: \"sourced\"\n      source: \"./conf\"\n      path: \"{}\"\n{rest}",
        path.display()
    );
    let plan = one_new_thing_plan("file", &params, "0o600");
    (scratch, path, plan)
}

/// Write `bytes` to the source `conf` of `scratch`'s project, at the mode
/// `0644`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn write_source(scratch: &Scratch, bytes: &str) {
    let project = scratch.dir.path().join("project");
    fs::create_dir_all(&project).expect("create the project");
    let source = project.join("conf");
    fs::write(&source, bytes).expect("write the plan's source");
    fs::set_permissions(&source, fs::Permissions::from_mode(0o644)).expect("set the mode");
}

/// The bytes and the mode of the file at `path`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn bytes_and_mode(path: &Path) -> (String, u32) {
    let mode = fs::metadata(path).expect("the file is there").permissions();
    let bytes = fs::read_to_string(path).expect("read the file");
    (bytes, mode.mode() & 0o7777)
}

/// The run covers the file's own atom and not its mode atom, so the write
/// is all that ran: the mode the file is at is the one the write left.
// Rests on a mode and a umask, which Unix alone has.
#[cfg(unix)]
#[test]
fn a_write_leaves_a_file_at_its_declared_mode_new_or_edited_before_any_mode_atom() {
    let (scratch, path, plan) = file_declared_at_another_mode_than_its_source("");
    let file = format!("file:{}", path.display());
    let only_the_write = ["--yes", "--select", file.as_str()];

    let made = scratch.run_under_umask(&plan, &only_the_write, "022");

    assert_eq!(made.code, Some(0), "{made}");
    assert_eq!(bytes_and_mode(&path), ("first\n".into(), 0o600), "{made}");

    write_source(&scratch, "second\n");
    let edited = scratch.run_under_umask(&plan, &only_the_write, "022");

    assert_eq!(edited.code, Some(0), "{edited}");
    assert_eq!(
        bytes_and_mode(&path),
        ("second\n".into(), 0o600),
        "{edited}"
    );
    let mode = format!("file.mode:{}", path.display());
    for run in [&made, &edited] {
        let probed = run.events_named("ResourceChangesNode");
        assert!(probed.iter().all(|event| event["atom"] != mode.as_str()));
    }
}

/// The preview probes the mode before the write, finds it as declared and
/// predicts no change. The write leaves it so, and the apply does not stop.
// Rests on a mode and a umask, which Unix alone has.
#[cfg(unix)]
#[test]
fn an_apply_of_the_approved_change_set_of_an_edit_to_a_file_of_a_declared_mode_succeeds_in_one_run()
{
    let (scratch, path, plan) = file_declared_at_another_mode_than_its_source("");
    scratch.apply(&plan);
    assert_eq!(bytes_and_mode(&path), ("first\n".into(), 0o600));
    write_source(&scratch, "second\n");

    let preview = scratch.preview(&plan);
    let approved = change_set(&preview);
    let mode = answer(approved, &format!("file.mode:{}", path.display()));
    assert_eq!(mode["answer"], json!({"NoChange": {}}), "{preview}");
    assert_eq!(mode["follows_a_change"], true, "{preview}");
    let run = scratch.run_under_umask(&plan, &["--change-set", &scratch.keep(approved)], "022");

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    assert_eq!(bytes_and_mode(&path), ("second\n".into(), 0o600), "{run}");
}

/// Under `sudo: true` the write is an `install`, which a `sudo` that
/// grants runs here as the test's own user.
// Rests on a file's mode, which Unix alone has, and on `sudo`, with a
// stand-in that is a shell script.
#[cfg(unix)]
#[test]
fn an_apply_of_the_approved_change_set_of_an_edit_to_a_file_of_a_declared_mode_under_sudo_succeeds_in_one_run()
 {
    let (scratch, path, plan) = file_declared_at_another_mode_than_its_source("      sudo: true\n");
    let under_sudo = |args: &[&str]| {
        run_worker_with_programs(scratch.dir.path(), &plan, args, &[("sudo", GRANTS)])
    };
    let made = under_sudo(&["--yes"]);
    assert_eq!(made.code, Some(0), "{made}");
    assert_eq!(bytes_and_mode(&path), ("first\n".into(), 0o600), "{made}");
    write_source(&scratch, "second\n");

    let preview = under_sudo(&["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let run = under_sudo(&["--change-set", &scratch.keep(change_set(&preview))]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(bytes_and_mode(&path), ("second\n".into(), 0o600), "{run}");
}

/// An `install` that writes each argument it is given on a line of its own
/// to `record`, then a blank line, and runs the `install` that the rest of
/// `PATH` holds, past the stubs' directory, which is its first entry.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn install_that_records_its_arguments_to(record: &Path) -> String {
    format!(
        "#!/bin/sh\n{{ for arg in \"$@\"; do printf '%s\\n' \"$arg\"; done; echo; }} >> '{}'\nPATH=${{PATH#*:}}\nexec install \"$@\"\n",
        record.display()
    )
}

/// The name of the test's own user and of its own group, which a process
/// that is not root may give a file it owns.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn own_user_and_group() -> (String, String) {
    let id = |flag: &str| {
        let out = std::process::Command::new("id")
            .arg(flag)
            .output()
            .expect("run id");
        assert!(out.status.success(), "id {flag}");
        String::from_utf8(out.stdout)
            .expect("a name is UTF-8")
            .trim()
            .to_string()
    };
    (id("-un"), id("-gn"))
}

/// The arguments of each `install` that [`install_that_records_its_arguments_to`]
/// recorded to `record`, one list per run of it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn installs_recorded(record: &Path) -> Vec<Vec<String>> {
    let recorded = fs::read_to_string(record).unwrap_or_default();
    recorded
        .split_terminator("\n\n")
        .map(|run| run.lines().map(str::to_string).collect())
        .collect()
}

/// Under `sudo: true` the write is an `install`, which a `sudo` that
/// grants runs here as the test's own user. The item names the test's own
/// user and group, which `install` may give the file with no root, and
/// `install` is handed both, so the file is never the writer's first.
// Rests on a file's mode, which Unix alone has, and on `sudo`, with a
// stand-in that is a shell script.
#[cfg(unix)]
#[test]
fn a_write_under_sudo_of_a_file_whose_item_names_a_user_and_a_group_hands_both_to_install() {
    let (user, group) = own_user_and_group();
    let rest = format!("      user: \"{user}\"\n      group: \"{group}\"\n      sudo: true\n");
    let (scratch, path, plan) = file_declared_at_another_mode_than_its_source(&rest);
    let record = scratch.dir.path().join("install-args");
    let install = install_that_records_its_arguments_to(&record);
    let under_sudo = |args: &[&str]| {
        let programs = [("sudo", GRANTS), ("install", install.as_str())];
        run_worker_with_programs(scratch.dir.path(), &plan, args, &programs)
    };

    let made = under_sudo(&["--yes"]);
    assert_eq!(made.code, Some(0), "{made}");
    assert_eq!(bytes_and_mode(&path), ("first\n".into(), 0o600), "{made}");
    write_source(&scratch, "second\n");
    let preview = under_sudo(&["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let approved = change_set(&preview);
    for aspect in ["user", "group"] {
        let atom = answer(approved, &format!("file.{aspect}:{}", path.display()));
        assert_eq!(atom["answer"], json!({"NoChange": {}}), "{preview}");
    }
    let edited = under_sudo(&["--change-set", &scratch.keep(approved)]);

    assert_eq!(edited.code, Some(0), "{edited}");
    assert_eq!(
        bytes_and_mode(&path),
        ("second\n".into(), 0o600),
        "{edited}"
    );
    let installs = installs_recorded(&record);
    assert_eq!(installs.len(), 2, "{installs:?}");
    for args in &installs {
        let owner = ["-o", user.as_str(), "-g", group.as_str()];
        assert!(args.windows(4).any(|window| window == owner), "{args:?}");
    }
}

/// A user that names nobody on the machine is not handed to `install`,
/// which would refuse it and write nothing. The write lands the bytes, and
/// the atom of the file's user fails after it and says why.
// Rests on a file's mode, which Unix alone has, and on `sudo`, with a
// stand-in that is a shell script.
#[cfg(unix)]
#[test]
fn a_write_under_sudo_whose_user_names_nobody_lands_its_bytes_and_leaves_the_user_atom_to_fail() {
    let (_, group) = own_user_and_group();
    let rest = format!(
        "      user: \"lusid-test-no-such-user\"\n      group: \"{group}\"\n      sudo: true\n"
    );
    let (scratch, path, plan) = file_declared_at_another_mode_than_its_source(&rest);
    let record = scratch.dir.path().join("install-args");
    let install = install_that_records_its_arguments_to(&record);
    let programs = [("sudo", GRANTS), ("install", install.as_str())];

    let run = run_worker_with_programs(scratch.dir.path(), &plan, &["--yes"], &programs);

    assert_ne!(run.code, Some(0), "{run}");
    assert_eq!(bytes_and_mode(&path), ("first\n".into(), 0o600), "{run}");
    let installs = installs_recorded(&record);
    assert_eq!(installs.len(), 1, "{installs:?}");
    assert!(!installs[0].iter().any(|arg| arg == "-o"), "{installs:?}");
    assert!(
        installs[0]
            .windows(2)
            .any(|window| window == ["-g", group.as_str()]),
        "{installs:?}"
    );
    assert!(run.to_string().contains("lusid-test-no-such-user"), "{run}");
}

/// The plan gained an `on_change` after its preview, on an item whose atom
/// changes as approved. The change set holds no handler for it, and the
/// message says the plan was edited.
// Rests on an `on_change`, which a plan for Windows takes none of.
#[cfg(unix)]
#[test]
fn an_apply_of_a_plan_that_gained_an_on_change_says_the_plan_was_edited() {
    let scratch = Scratch::new();
    let target = scratch.target();
    let plan = chain_plan(&target);
    let without_handler = plan[..plan.find("    on_change:").expect("a handler")].to_string();
    let approved = scratch.keep(change_set(&scratch.preview(&without_handler)));

    let run = scratch.apply_held_to(&plan, &approved);

    assert_eq!(run.code, Some(3), "{run}");
    let error = failure(&run);
    assert_eq!(error["kind"], "NotAsApproved", "{run}");
    let second = key_of("file", &target.join("second"));
    assert_eq!(
        error["differences"],
        json!([{ "atom": second, "difference": { "Handlers": { "item": "second" } } }]),
        "{run}"
    );
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.contains("so the plan was edited since the preview"),
        "{run}"
    );
    assert!(!message.contains("did other than"), "{run}");
    assert_eq!(scratch.target_holds(), ["first"], "{run}");
}

/// A plan in which a command writes the file that a later item manages,
/// as a package ships the config a later item writes, with no package: the
/// command `package` writes `conf` under `target`, and the file `conf`,
/// which requires it, is to hold the bytes of the project's `conf`, at the
/// mode `mode`. A preview finds no file, and predicts that it is added.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn package_then_config_plan(target: &Path, mode: &str) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "package"
    params:
      status: "install"
      is_installed: "test -f {target}/conf"
      install: "echo package > {target}/conf"
  - module: "@resource/file"
    id: "conf"
    params:
      state: "sourced"
      source: "./conf"
      path: "{target}/conf"
      mode: {mode}
    requires: ["package"]
"#
    )
}

/// A scratch project whose `conf` holds `mine`, the source of the file
/// `conf` under the target, and the key of that file's atom.
fn project_with_a_conf() -> (Scratch, PathBuf, String) {
    let scratch = Scratch::new();
    let project = scratch.dir.path().join("project");
    fs::create_dir(&project).expect("create the project");
    fs::write(project.join("conf"), "mine\n").expect("write the plan's source");
    let conf = key_of("file", &scratch.target().join("conf"));
    (scratch, project, conf)
}

/// Nothing but the run touched the machine. The run's own command wrote
/// the file, so the apply finds it would be modified where the preview
/// predicted it added. The write leaves the file as approved, with the
/// bytes, the mode and the owner the preview showed, so the run writes it
/// and goes on.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// file's mode, which Unix alone has.
#[cfg(unix)]
#[test]
fn an_apply_writes_a_file_predicted_as_added_that_an_earlier_epoch_made_and_goes_on() {
    let (scratch, _project, conf) = project_with_a_conf();
    let target = scratch.target();
    let plan = package_then_config_plan(&target, "0o640");

    let preview = scratch.preview(&plan);
    let approved = change_set(&preview);
    let predicted = answer(approved, &conf);
    assert_eq!(predicted["follows_a_change"], true, "{preview}");
    assert_eq!(predicted["answer"]["Change"]["kind"], "Added", "{preview}");

    let run = scratch.apply_held_to(&plan, &scratch.keep(approved));

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    let written = fs::read_to_string(target.join("conf")).expect("read the file");
    assert_eq!(written, "mine\n", "{run}");
    let mode = fs::metadata(target.join("conf")).expect("stat the file");
    assert_eq!(mode.permissions().mode() & 0o7777, 0o640, "{run}");
}

/// The run's own command wrote the file, and the plan's source changed
/// after the preview, so the write would leave other bytes than were
/// approved. The run stops there. The final event holds that difference
/// and its mark, and the message claims no machine that moved.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// file's mode, which Unix alone has.
#[cfg(unix)]
#[test]
fn an_apply_stops_at_a_predicted_file_that_would_end_with_other_bytes_than_approved() {
    let (scratch, project, conf) = project_with_a_conf();
    let target = scratch.target();
    let plan = package_then_config_plan(&target, "0o640");
    let approved = scratch.keep(change_set(&scratch.preview(&plan)));
    fs::write(project.join("conf"), "theirs\n").expect("change the plan's source");

    let run = scratch.apply_held_to(&plan, &approved);

    assert_eq!(run.code, Some(3), "{run}");
    let error = failure(&run);
    assert_eq!(error["kind"], "NotAsApproved", "{run}");
    assert_eq!(error["resource_epoch"], 1, "{run}");
    assert_eq!(
        error["differences"],
        json!([{ "atom": conf, "difference": { "OtherChange": { "predicted": true } } }]),
        "{run}"
    );
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.contains(
            "An earlier change of this run did other than the preview predicted, \
             or the machine or the plan has changed since the preview; lusid cannot tell which."
        ),
        "{run}"
    );
    assert!(!message.contains("moved"), "{run}");
    // The command ran, and the file holds what it wrote: no operation of
    // the file's epoch was run.
    let written = fs::read_to_string(target.join("conf")).expect("read the file");
    assert_eq!(written, "package\n", "{run}");
}

/// The run's own command wrote the file, and the plan's `mode` for it
/// changed after the preview, so the write would leave the approved bytes
/// at another mode than was approved. The run stops there.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// file's mode, which Unix alone has.
#[cfg(unix)]
#[test]
fn an_apply_stops_at_a_predicted_file_that_would_end_at_another_mode_than_approved() {
    let (scratch, _project, conf) = project_with_a_conf();
    let target = scratch.target();
    let previewed = package_then_config_plan(&target, "0o640");
    let approved = scratch.keep(change_set(&scratch.preview(&previewed)));
    let plan = package_then_config_plan(&target, "0o600");

    let run = scratch.apply_held_to(&plan, &approved);

    assert_eq!(run.code, Some(3), "{run}");
    let error = failure(&run);
    assert_eq!(error["kind"], "NotAsApproved", "{run}");
    assert_eq!(error["resource_epoch"], 1, "{run}");
    let differences = error["differences"].as_array().expect("differences");
    let of_the_file =
        json!({ "atom": conf, "difference": { "OtherChange": { "predicted": true } } });
    assert!(differences.contains(&of_the_file), "{run}");
    let written = fs::read_to_string(target.join("conf")).expect("read the file");
    assert_eq!(written, "package\n", "{run}");
}

/// A plan of one file under `target`, which is to hold the bytes of the
/// project's `conf`. Its epoch is the run's first, so a preview's answer
/// for it is no prediction.
fn one_sourced_file_plan(target: &Path) -> String {
    let conf = in_a_plan(&target.join("conf"));
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "conf"
    params:
      state: "sourced"
      source: "./conf"
      path: {conf}
"#
    )
}

/// The file was edited after the preview, and the run had changed nothing
/// when it probed it. The write would leave the bytes that were approved,
/// and would replace others than the preview showed. The answer was no
/// prediction, so it is held to both, and the run stops and leaves the
/// edit.
#[test]
fn an_apply_stops_at_a_file_that_was_no_prediction_where_it_would_replace_other_bytes_than_approved()
 {
    let (scratch, _project, conf) = project_with_a_conf();
    let target = scratch.target();
    let plan = one_sourced_file_plan(&target);
    fs::write(target.join("conf"), "old\n").expect("write the file the preview reads");
    let preview = scratch.preview(&plan);
    let approved = change_set(&preview);
    assert_eq!(
        answer(approved, &conf)["follows_a_change"],
        false,
        "{preview}"
    );
    fs::write(target.join("conf"), "edited\n").expect("edit the file after the preview");

    let run = scratch.apply_held_to(&plan, &scratch.keep(approved));

    assert_eq!(run.code, Some(3), "{run}");
    let error = failure(&run);
    assert_eq!(error["kind"], "NotAsApproved", "{run}");
    assert_eq!(error["resource_epoch"], 0, "{run}");
    assert_eq!(
        error["differences"],
        json!([{ "atom": conf, "difference": { "OtherChange": { "predicted": false } } }]),
        "{run}"
    );
    let written = fs::read_to_string(target.join("conf")).expect("read the file");
    assert_eq!(written, "edited\n", "{run}");
}

/// `plan` with one more item, the file `kept` under `target`, which holds
/// the bytes of the project's `conf`. Lusid makes it in the first apply,
/// and each later plan names it: a plan that names nothing lusid made is
/// refused.
fn and_kept(plan: &str, target: &Path) -> String {
    let path = in_a_plan(&target.join("kept"));
    format!(
        r#"{plan}  - module: "@resource/file"
    id: "kept"
    params:
      state: "sourced"
      source: "./conf"
      path: {path}
"#
    )
}

/// A plan of the file `dropped` under `target`, which holds the bytes of
/// the project's `conf`, with `and_a_directory` of the directory
/// `dropped-dir` beside it, and of [`and_kept`]'s file. Lusid makes each,
/// so a run of a plan that names `kept` alone of them removes the others:
/// the file, and the directory while it is empty.
fn to_be_dropped_plan(target: &Path, and_a_directory: bool) -> String {
    let kept = |plan: &str| and_kept(plan, target);
    let [dropped, dropped_dir] =
        ["dropped", "dropped-dir"].map(|name| in_a_plan(&target.join(name)));
    let file = format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "dropped"
    params:
      state: "sourced"
      source: "./conf"
      path: {dropped}
"#
    );
    if !and_a_directory {
        return kept(&file);
    }
    kept(&format!(
        r#"{file}  - module: "@resource/directory"
    id: "dropped-dir"
    params:
      state: "present"
      path: {dropped_dir}
"#
    ))
}

/// The types of the removals `change_set` holds, in its order.
fn removed_types(change_set: &Value) -> Vec<&str> {
    let removals = change_set["removals"].as_array().expect("removals");
    let types = removals
        .iter()
        .map(|removal| removal["resource_type"].as_str());
    types.map(|name| name.expect("a type")).collect()
}

/// The run drops a file and an empty directory, which marks every answer
/// a prediction, and does nothing else before its first epoch. Neither
/// removal can write a file, so the file of that epoch is held whole: it
/// was edited after the preview, and the run stops and leaves the edit.
/// The difference holds no mark of a prediction, and the message says the
/// machine or the plan changed.
#[test]
fn an_apply_whose_only_removals_are_of_a_file_and_an_empty_directory_stops_at_a_first_epoch_file_that_would_replace_other_bytes_than_approved()
 {
    let (scratch, _project, conf) = project_with_a_conf();
    let target = scratch.target();
    scratch.apply(&to_be_dropped_plan(&target, true));
    let plan = and_kept(&one_sourced_file_plan(&target), &target);
    fs::write(target.join("conf"), "old\n").expect("write the file the preview reads");
    let preview = scratch.preview(&plan);
    let approved = change_set(&preview);
    assert_eq!(removed_types(approved), ["directory", "file"], "{preview}");
    let predicted = answer(approved, &conf);
    assert_eq!(predicted["follows_a_change"], true, "{preview}");
    fs::write(target.join("conf"), "edited\n").expect("edit the file after the preview");

    let run = scratch.apply_held_to(&plan, &scratch.keep(approved));

    assert_eq!(run.code, Some(3), "{run}");
    let error = failure(&run);
    assert_eq!(error["kind"], "NotAsApproved", "{run}");
    assert_eq!(error["resource_epoch"], 0, "{run}");
    assert_eq!(
        error["differences"],
        json!([{ "atom": conf, "difference": { "OtherChange": { "predicted": false } } }]),
        "{run}"
    );
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.contains("so the machine or the plan has changed since the preview."),
        "{run}"
    );
    assert!(!message.contains("cannot tell which"), "{run}");
    let written = fs::read_to_string(target.join("conf")).expect("read the file");
    assert_eq!(written, "edited\n", "{run}");
    // The removals were made first, as approved.
    assert_eq!(scratch.target_holds(), ["conf", "kept"], "{run}");
}

/// The run drops a file, and its first epoch's command then writes the
/// file its second epoch is to write. That write follows a change of an
/// earlier epoch, so it is held to what it leaves, as it is with no
/// removal: the run writes it and goes on.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// file's mode, which Unix alone has.
#[cfg(unix)]
#[test]
fn a_write_after_a_change_of_an_earlier_epoch_is_still_held_to_what_it_leaves_beside_removals_of_files_alone()
 {
    let (scratch, _project, conf) = project_with_a_conf();
    let target = scratch.target();
    scratch.apply(&to_be_dropped_plan(&target, false));
    let plan = and_kept(&package_then_config_plan(&target, "0o640"), &target);
    let preview = scratch.preview(&plan);
    let approved = change_set(&preview);
    assert_eq!(removed_types(approved), ["file"], "{preview}");
    let predicted = answer(approved, &conf);
    assert_eq!(predicted["answer"]["Change"]["kind"], "Added", "{preview}");

    let run = scratch.apply_held_to(&plan, &scratch.keep(approved));

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    let written = fs::read_to_string(target.join("conf")).expect("read the file");
    assert_eq!(written, "mine\n", "{run}");
    assert_eq!(scratch.target_holds(), ["conf", "kept"], "{run}");
}

/// The run drops a file, so the change of the first epoch's file is a
/// prediction. The file was brought to the plan's bytes by hand after the
/// preview, so the apply finds that change not needed. That stops
/// nothing, as it stops nothing after any other change: the mark is read
/// as it was.
#[test]
fn a_predicted_change_found_not_needed_still_stops_nothing_in_a_run_whose_only_removals_are_of_files()
 {
    let (scratch, _project, conf) = project_with_a_conf();
    let target = scratch.target();
    scratch.apply(&to_be_dropped_plan(&target, false));
    let plan = and_kept(&one_sourced_file_plan(&target), &target);
    fs::write(target.join("conf"), "old\n").expect("write the file the preview reads");
    let preview = scratch.preview(&plan);
    let approved = change_set(&preview);
    assert_eq!(removed_types(approved), ["file"], "{preview}");
    let predicted = answer(approved, &conf);
    assert_eq!(predicted["follows_a_change"], true, "{preview}");
    assert!(predicted["answer"].get("Change").is_some(), "{preview}");
    fs::write(target.join("conf"), "mine\n").expect("bring the file to the plan's bytes");

    let run = scratch.apply_held_to(&plan, &scratch.keep(approved));

    assert_eq!(run.code, Some(0), "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
    let changes = run.events_named("ResourceChangesNode");
    assert_eq!(changes.len(), 2, "{run}");
    for found in changes {
        assert_eq!(found["change"], Value::Null, "{run}");
    }
    assert_eq!(scratch.target_holds(), ["conf", "kept"], "{run}");
}

/// The plan of the `lusid` binary's fixture `program_then_command_plan`,
/// given as text: the worker's tests share no code with those. It puts a
/// program in place under `target` and then probes a `command` through it,
/// so the command cannot be probed until the program is applied, and once
/// it is, the probe says that the command is not installed.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn program_then_command_plan(target: &Path) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: "{target}"
  - module: "@resource/file"
    id: "tool"
    params:
      state: "sourced"
      source: "./tool"
      path: "{target}/tool"
      mode: 0o755
    requires: ["dir"]
  - module: "@resource/command"
    id: "check"
    params:
      status: "install"
      is_installed: "{target}/tool"
      install: "touch {target}/installed"
    requires: ["tool"]
"#
    )
}

/// The program of [`program_then_command_plan`]: it exits 0 once the file
/// `installed` stands beside it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const TOOL: &str = "#!/bin/sh\ntest -e \"$(dirname \"$0\")/installed\"\n";

/// A scratch project that holds [`TOOL`], and [`program_then_command_plan`]
/// over its target, with `on_change` after the command's item where it is
/// given: the rest of the plan's text. The preview has run, and its change
/// set is kept in a file. In it the command is unknown, and no handler is
/// held.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) struct ProgramThenCommand {
    pub(crate) scratch: Scratch,
    pub(crate) target: PathBuf,
    pub(crate) plan: String,
    pub(crate) approved: String,
}

// Used by tests that rest on Unix alone.
#[cfg(unix)]
impl ProgramThenCommand {
    /// The epoch of the command, the plan's fourth and last, which is the
    /// one an apply held to the change set asks about.
    pub(crate) const ASKED: usize = 3;

    pub(crate) fn previewed(on_change: &str) -> Self {
        let scratch = Scratch::where_a_program_runs();
        let project = scratch.dir.path().join("project");
        fs::create_dir(&project).expect("create the project");
        fs::write(project.join("tool"), TOOL).expect("write the plan's source");
        let target = scratch.target().join("machine");
        let on_change = on_change.replace("{target}", &target.display().to_string());
        let plan = format!("{}{on_change}", program_then_command_plan(&target));

        let preview = scratch.preview(&plan);
        let change_set = change_set(&preview);
        let check = answer(change_set, "command:check");
        // The command waits on the program's file, by both its atoms.
        let tool = target.join("tool").display().to_string();
        assert_eq!(
            check["answer"],
            json!({ "Unknown": { "waits_on": [
                format!("file:{tool}"),
                format!("file.mode:{tool}"),
            ] } }),
            "{preview}"
        );
        assert_eq!(change_set["handlers"], json!([]), "{preview}");
        let approved = scratch.keep(change_set);
        Self {
            scratch,
            target,
            plan,
            approved,
        }
    }

    /// Apply the plan held to the change set, with `args` after it and
    /// `answers` on the worker's stdin, one at each ask.
    fn apply(&self, args: &[&str], answers: &[Say]) -> Run {
        let args = [&["--change-set", &self.approved], args].concat();
        self.scratch.run_answering(&self.plan, &args, answers)
    }
}

/// A handler on the command's item, which makes the file `fired`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) const FIRES: &str = r#"    on_change:
      - module: "@operation/command"
        params:
          command: "touch {target}/fired"
"#;

/// The epochs of the operations a run sent to be applied. In
/// [`program_then_command_plan`] the program's write leaves it at its mode,
/// so the mode's epoch, 2, sends none.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn applied_epochs(run: &Run) -> Vec<u64> {
    let epochs = run.events_named("OperationsApplyEpochAdded");
    let epochs = epochs.iter().map(|epoch| epoch["resource_epoch"].as_u64());
    epochs.map(|epoch| epoch.expect("an epoch")).collect()
}

/// The command is in the plan's fourth and last epoch. The run asks about
/// the change the preview could not know, and nobody is there to answer:
/// the worker was not told that whoever started it answers, and no front
/// end has attached. The run ends as one that needs approval, which is no
/// failure and no abort, with a code of its own.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn an_unknown_that_turns_out_to_be_a_change_ends_a_run_with_none_attached_as_needing_approval_and_exits_4()
 {
    let fixture = ProgramThenCommand::previewed("");

    // A yes to the ask is written on the worker's stdin, which a worker
    // that was not started with `--answers` never reads.
    let run = fixture.apply(&[], &[Say::Yes]);

    assert_eq!(run.code, Some(4), "{run}");
    let ended = json!({ "RunEnded": { "NeedsApproval": {
        "resource_epoch": 3,
        "ask": "Unknown",
        "differences": [{ "atom": "command:check", "difference": { "WasUnknown": {} } }],
    } } });
    assert_eq!(run.events.last(), Some(&ended), "{run}");
    // The ask is written all the same, so the record shows what was asked.
    let asks = run.events_named("EpochReady");
    assert_eq!(asks.len(), 1, "{run}");
    assert_eq!(asks[0]["resource_epoch"], 3, "{run}");
    // The worker's log says so too, and names no failure.
    assert!(
        run.stderr
            .contains("resource epoch 4 of 4 needs approval: "),
        "{run}"
    );
    assert!(!run.stderr.contains("not as its change set"), "{run}");
    // Every epoch before the command's was applied, and no operation of
    // the command's was run.
    assert!(fixture.target.join("tool").is_file(), "{run}");
    assert!(!fixture.target.join("installed").exists(), "{run}");
    assert_eq!(applied_epochs(&run), [0, 1], "{run}");
}

/// A worker told that its machine is not booted asks nobody about that
/// change: a build into a root is a rehearsal, which runs to its end. It
/// applies the change and the handler it fires, says in its stream that
/// it did so with no approval, and succeeds. The same run with no
/// `--offline`, and nobody attached, needs approval as before.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn an_offline_worker_applies_an_unknown_that_turns_out_to_be_a_change_with_its_handler_and_says_so_where_a_live_one_needs_approval()
 {
    let fixture = ProgramThenCommand::previewed(FIRES);
    let run = fixture.apply(&["--offline"], &[]);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(run.events_named("EpochReady").is_empty(), "{run}");
    let said = run.events_named("UnknownsAppliedOffline");
    assert_eq!(said.len(), 1, "{run}");
    assert_eq!(said[0]["resource_epoch"], 3, "{run}");
    let summary = &said[0]["summary"];
    assert_eq!(summary["ask"], "Unknown", "{run}");
    assert_eq!(summary["atoms_changed"], 1, "{run}");
    assert_eq!(
        summary["change_labels"][0]["atom"], "command:check",
        "{run}"
    );
    assert_eq!(summary["handlers"][0]["item"], "check", "{run}");
    assert_eq!(
        summary["handlers"][0]["atoms"],
        json!(["command:check"]),
        "{run}"
    );
    // It stands just before the operations of the epoch it is of: only
    // the word of which handlers those changes leave owed is between.
    let said_at = run
        .events
        .iter()
        .position(|event| event.get("UnknownsAppliedOffline").is_some())
        .expect("the run says so");
    let applied_at = run
        .events
        .iter()
        .position(|event| event["OperationsApplyEpochAdded"]["resource_epoch"] == 3)
        .expect("the epoch's operations");
    assert_eq!(
        run.events[said_at + 1..applied_at],
        [json!({ "HandlersOwed": { "items": ["check"] } })],
        "{run}"
    );
    assert!(fixture.target.join("installed").is_file(), "{run}");
    assert!(fixture.target.join("fired").is_file(), "{run}");
    assert_eq!(applied_epochs(&run), [0, 1, 3, 3], "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");

    let fixture = ProgramThenCommand::previewed(FIRES);
    let live = fixture.apply(&[], &[]);
    assert_eq!(live.code, Some(4), "{live}");
    assert!(
        live.events_named("UnknownsAppliedOffline").is_empty(),
        "{live}"
    );
    assert!(!fixture.target.join("installed").exists(), "{live}");
}

/// The rest of the change set holds an offline worker as it holds any.
/// The plan's directory is made behind the run's back, so its approved
/// change is not needed, on an answer that was no prediction: the run
/// stops there as not as approved, and applies nothing.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn an_offline_worker_held_to_a_change_set_still_stops_as_not_as_approved_where_a_change_that_is_no_unknown_differs()
 {
    let fixture = ProgramThenCommand::previewed(FIRES);
    fs::create_dir_all(&fixture.target).expect("make the directory behind the run's back");

    let run = fixture.apply(&["--offline"], &[]);

    assert_eq!(run.code, Some(3), "{run}");
    let error = &run.events.last().expect("a final event")["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "NotAsApproved", "{run}");
    assert_eq!(error["resource_epoch"], 0, "{run}");
    assert!(
        run.events_named("UnknownsAppliedOffline").is_empty(),
        "{run}"
    );
    assert!(!fixture.target.join("tool").exists(), "{run}");
}

/// The command of the fixture, with a handler on its item. The preview
/// could not know that the command would change, so it could not know
/// that the handler would fire either: the change set does not hold it.
/// The run needs approval of both.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn a_run_that_needs_approval_names_the_handler_the_unknown_s_change_fires() {
    let fixture = ProgramThenCommand::previewed(FIRES);

    let run = fixture.apply(&[], &[]);

    assert_eq!(run.code, Some(4), "{run}");
    let ended = &run.events.last().expect("a final event")["RunEnded"]["NeedsApproval"];
    assert_eq!(
        ended["differences"],
        json!([
            { "atom": "command:check", "difference": { "WasUnknown": {} } },
            { "atom": "command:check", "difference": { "Handlers": { "item": "check" } } },
        ]),
        "{run}"
    );
    assert!(!fixture.target.join("installed").exists(), "{run}");
    assert!(!fixture.target.join("fired").exists(), "{run}");
}

/// Whoever started the worker answers: the run asks about the change the
/// preview could not know, and shows it with the handler it fires and
/// nothing else of the epoch. A yes on its stdin that holds the token of
/// that ask approves both: the change is applied, the handler fires, and
/// the run succeeds.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn an_apply_whose_starter_answers_yes_applies_the_change_the_preview_could_not_know_and_succeeds() {
    let fixture = ProgramThenCommand::previewed(FIRES);

    let run = fixture.apply(&["--answers"], &[Say::Yes]);

    assert_eq!(run.code, Some(0), "{run}");
    let asks = run.events_named("EpochReady");
    assert_eq!(asks.len(), 1, "{run}");
    assert_eq!(asks[0]["resource_epoch"], 3, "{run}");
    let summary = &asks[0]["summary"];
    assert_eq!(summary["atoms_changed"], 1, "{run}");
    assert_eq!(summary["ask"], "Unknown", "{run}");
    let handlers = summary["handlers"].as_array().expect("handlers");
    assert_eq!(handlers.len(), 1, "{run}");
    assert_eq!(handlers[0]["item"], "check", "{run}");
    assert_eq!(handlers[0]["atoms"], json!(["command:check"]), "{run}");
    let labels = summary["change_labels"].as_array().expect("labels");
    let shown: Vec<&Value> = labels.iter().map(|label| &label["atom"]).collect();
    assert_eq!(shown, ["command:check"], "{run}");

    assert!(fixture.target.join("installed").is_file(), "{run}");
    assert!(fixture.target.join("fired").is_file(), "{run}");
    assert_eq!(applied_epochs(&run), [0, 1, 3, 3], "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
}

/// A no that holds the token of that ask ends the run as aborted, with
/// nothing of the epoch applied. So does a line that is no answer, and the
/// ending says which of the two it was: nobody said no to the second. A
/// yes that names the ask's epoch and holds no token is such a line.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn a_no_to_the_ask_ends_the_run_as_aborted_with_exit_130_before_the_epoch_s_first_operation() {
    for (answers, by) in [
        (Say::No, "No"),
        (Say::Line("yes please\n".to_owned()), "NotAnAnswer"),
        (
            Say::Line(yes_that_names_an_epoch(ProgramThenCommand::ASKED)),
            "NotAnAnswer",
        ),
    ] {
        let fixture = ProgramThenCommand::previewed(FIRES);

        let run = fixture.apply(&["--answers"], std::slice::from_ref(&answers));

        assert_eq!(run.code, Some(130), "answered {answers:?}: {run}");
        assert_eq!(run.events_named("EpochReady").len(), 1, "{run}");
        let aborted =
            json!({ "RunEnded": { "Aborted": { "resource_epoch": 3, "at": "Ask", "by": by } } });
        assert_eq!(run.events.last(), Some(&aborted), "{run}");
        assert!(fixture.target.join("tool").is_file(), "{run}");
        assert!(!fixture.target.join("installed").exists(), "{run}");
        assert!(!fixture.target.join("fired").exists(), "{run}");
        assert_eq!(applied_epochs(&run), [0, 1], "{run}");
    }
}

/// Whoever started the worker was to answer, and has gone by the time the
/// run asks: its stdin has closed with no answer on it. That is nobody
/// there, and no "no": the run ends as one that needs approval, with
/// nothing of the epoch applied.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn a_starter_that_left_with_no_answer_to_the_ask_ends_the_run_as_needing_approval_and_exits_4() {
    let fixture = ProgramThenCommand::previewed(FIRES);

    let run = fixture.apply(&["--answers"], &[]);

    fixture.needed_approval_with_nothing_of_the_epoch_applied(&run);
}

// Used by tests that rest on Unix alone.
#[cfg(unix)]
impl ProgramThenCommand {
    /// Assert that `run`, an apply held to the change set, ended at its
    /// ask as one that needs approval, with exit 4, and that every epoch
    /// before the command's was applied and nothing of the command's.
    pub(crate) fn needed_approval_with_nothing_of_the_epoch_applied(&self, run: &Run) {
        assert_eq!(run.code, Some(4), "{run}");
        assert_eq!(run.events_named("EpochReady").len(), 1, "{run}");
        let ended = &run.events.last().expect("a final event")["RunEnded"]["NeedsApproval"];
        assert_eq!(ended["resource_epoch"], 3, "{run}");
        assert_eq!(ended["ask"], "Unknown", "{run}");
        assert!(self.target.join("tool").is_file(), "{run}");
        assert!(!self.target.join("installed").exists(), "{run}");
        assert!(!self.target.join("fired").exists(), "{run}");
        assert_eq!(applied_epochs(run), [0, 1], "{run}");
    }
}

/// A yes written unseen approves nothing. The starter writes one that is
/// whole and holds a token it made up, and leaves: before the run has
/// asked, as the worker starts, or once the ask stands, by a writer that
/// took nothing from it. No token but the ask's own names the ask, and
/// nothing held that one before the ask was written, so the line is
/// dropped, and the run finds nobody there: it ends as one that needs
/// approval, with nothing of the epoch applied.
// Rests on `command`, a resource type for Linux and macOS alone, and on a
// shell script as the program its probe runs.
#[cfg(unix)]
#[test]
fn a_yes_that_holds_a_token_it_guessed_fed_before_the_ask_or_once_it_stands_and_then_a_closed_stdin_ends_the_run_as_needing_approval_and_exits_4()
 {
    // As the worker starts.
    let fixture = ProgramThenCommand::previewed(FIRES);
    let mut worker = start_worker(
        fixture.scratch.dir.path(),
        &fixture.plan,
        &["--change-set", &fixture.approved, "--answers"],
        &[],
    );
    let mut stdin = worker.stdin.take().expect("the worker's stdin is a pipe");
    std::io::Write::write_all(&mut stdin, guessed_yes().as_bytes()).expect("write the guess");
    drop(stdin);
    let (code, stdout, stderr) = wait_for(worker);
    let run = Run::of(code, stdout, stderr);
    fixture.needed_approval_with_nothing_of_the_epoch_applied(&run);

    // Once the ask stands.
    let fixture = ProgramThenCommand::previewed(FIRES);
    let run = fixture.apply(&["--answers"], &[Say::Line(guessed_yes())]);
    fixture.needed_approval_with_nothing_of_the_epoch_applied(&run);
}

/// `--answers` says who answers a run's asks. A run that only parses asks
/// nothing, so the worker refuses the flag beside it before it writes a
/// line. A preview and an apply under `--yes` may each ask one thing, the
/// password `sudo` wants, so the flag is taken beside both.
#[test]
fn answers_is_refused_beside_parse_only_which_asks_nothing_and_taken_beside_preview_and_beside_yes()
{
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());

    let (code, stdout) = run_refused(scratch.dir.path(), &plan, &["--answers", "--parse-only"]);
    assert_eq!(code, Some(2));
    assert_eq!(stdout, "");
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);

    for args in [&["--answers", "--preview"][..], &["--answers", "--yes"]] {
        let run = scratch.run(&plan, args);
        assert_eq!(run.code, Some(0), "{args:?}: {run}");
    }
}

/// `--change-set-name` says what a change set is called, and names no
/// change set of its own.
#[test]
fn change_set_name_is_refused_without_a_change_set() {
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());

    for args in [
        &["--change-set-name", "preview.jsonl"][..],
        &["--change-set-name", "preview.jsonl", "--yes"],
        &["--change-set-name", "preview.jsonl", "--preview"],
    ] {
        let (code, stdout) = run_refused(scratch.dir.path(), &plan, args);
        assert_eq!(code, Some(2), "{args:?}");
        assert_eq!(stdout, "", "{args:?}");
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);
}

/// The file the worker reads may be a copy that is gone once the run has
/// ended, so a refusal names the change set as the worker was told to,
/// and by its file where it was told nothing.
#[test]
fn a_change_set_that_is_refused_is_named_by_its_change_set_name_and_else_by_its_file() {
    let scratch = Scratch::new();
    let target = scratch.target();
    let approved = scratch.keep(change_set(&scratch.preview(&chain_plan(&target))));
    // The plan now manages another thing than the one that was previewed.
    let other = chain_plan(&target.join("other"));
    let message = |run: &Run| {
        assert_eq!(run.code, Some(3), "{run}");
        let error = failure(run);
        assert_eq!(error["kind"], "ChangeSet", "{run}");
        error["message"].as_str().expect("a message").to_owned()
    };

    let named = scratch.run(
        &other,
        &[
            "--change-set",
            &approved,
            "--change-set-name",
            "my preview.jsonl",
        ],
    );
    let unnamed = scratch.apply_held_to(&other, &approved);

    let refused = "cannot be applied: it is of another plan: ";
    let named_message = message(&named);
    assert!(
        named_message.starts_with(&format!("the change set at my preview.jsonl {refused}")),
        "{named}"
    );
    assert!(!named_message.contains(&approved), "{named}");
    assert!(
        message(&unnamed).starts_with(&format!("the change set at {approved} {refused}")),
        "{unnamed}"
    );

    // Where the worker's own file cannot be read, the message holds that
    // file beside the name: the file that was handed over may read well.
    let missing = scratch
        .dir
        .path()
        .join("no-such-file")
        .display()
        .to_string();
    let unread = scratch.run(
        &other,
        &[
            "--change-set",
            &missing,
            "--change-set-name",
            "my preview.jsonl",
        ],
    );
    assert!(
        message(&unread).starts_with(&format!(
            "the change set at my preview.jsonl cannot be applied: \
             the file the worker was given, {missing}, cannot be read: "
        )),
        "{unread}"
    );
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);
}

#[test]
fn a_change_set_whose_digest_is_not_its_content_s_is_refused_before_any_probe() {
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());
    // What the change set holds is changed, and the digest it states is
    // left: the file's change is taken out of it.
    let mut edited = change_set(&scratch.preview(&plan)).clone();
    let answers = edited["answers"].as_array_mut().expect("a list of answers");
    let file = answers.last_mut().expect("the file's answer");
    assert_eq!(file["resource_type"], "file");
    file["answer"] = json!({ "NoChange": {} });

    let run = scratch.apply_held_to(&plan, &scratch.keep(&edited));

    assert_eq!(run.code, Some(3), "{run}");
    let error = failure(&run);
    assert_eq!(error["kind"], "ChangeSet", "{run}");
    let message = error["message"].as_str().expect("a message");
    assert!(message.contains("states the digest"), "{run}");
    assert_eq!(
        run.events_named("ResourceStatesNodeStart").len(),
        0,
        "{run}"
    );
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{run}");
}

/// A change set approves the plan it was made of. Here the plan gained an
/// item after its preview.
#[test]
fn a_change_set_of_another_plan_is_refused_before_any_probe() {
    let scratch = Scratch::new();
    let target = scratch.target();
    let plan = chain_plan(&target);
    let approved = scratch.keep(change_set(&scratch.preview(&plan)));
    let grown = format!(
        r#"{plan}  - module: "@resource/directory"
    id: "third"
    params:
      state: "present"
      path: {}
"#,
        in_a_plan(&target.join("third"))
    );

    let run = scratch.apply_held_to(&grown, &approved);

    assert_eq!(run.code, Some(3), "{run}");
    let error = failure(&run);
    assert_eq!(error["kind"], "ChangeSet", "{run}");
    let message = error["message"].as_str().expect("a message");
    let third = key_of("directory", &target.join("third"));
    assert!(message.contains("it is of another plan"), "{run}");
    assert!(message.contains(&third), "{run}");
    assert_eq!(
        run.events_named("ResourceStatesNodeStart").len(),
        0,
        "{run}"
    );
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{run}");
}

/// A change set is the whole approval. `--yes` beside it would approve
/// what it does not hold, a preview applies nothing, and a run that only
/// parses probes nothing. The worker refuses each pair by name, before it
/// writes a line.
#[test]
fn a_change_set_is_refused_beside_yes_beside_preview_and_beside_parse_only() {
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());
    let approved = scratch.keep(change_set(&scratch.preview(&plan)));

    for other in ["--yes", "--preview", "--parse-only"] {
        let args = ["--change-set", &approved, other];
        let (code, stdout) = run_refused(scratch.dir.path(), &plan, &args);
        assert_eq!(code, Some(2), "--change-set {other}");
        assert_eq!(stdout, "", "--change-set {other}");
    }
    assert_eq!(scratch.target_holds(), [] as [&str; 0]);
}

#[test]
fn an_apply_with_no_change_set_applies_the_epochs_answered_yes_and_stops_at_the_first_no() {
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());

    let run = scratch.run_answering(&plan, &["--answers"], &[Say::Yes, Say::No]);

    assert_eq!(run.code, Some(130), "{run}");
    assert_eq!(run.events_named("EpochReady").len(), 2, "{run}");
    let aborted =
        json!({ "RunEnded": { "Aborted": { "resource_epoch": 1, "at": "Ask", "by": "No" } } });
    assert_eq!(run.events.last(), Some(&aborted), "{run}");
    // The first epoch was answered yes and applied. The second was
    // answered no: neither its change nor its handler was run.
    assert_eq!(scratch.target_holds(), ["first"], "{run}");

    // Run again, the epoch that was told no asks again. Told yes, it is
    // applied.
    let run = scratch.run_answering(&plan, &["--answers"], &[Say::Yes]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(scratch.target_holds(), CHAIN_APPLIED, "{run}");
}

/// An apply with no change set asks before its first epoch. With nobody
/// there to answer it ends as one that needs approval, which holds no
/// difference: no change set approved anything. Nothing is applied.
#[test]
fn an_apply_with_no_change_set_and_none_attached_ends_at_its_first_ask_as_needing_approval() {
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());

    // A yes to the ask is written on a stdin the worker was not told to
    // read.
    let run = scratch.run_answering(&plan, &[], &[Say::Yes]);

    assert_eq!(run.code, Some(4), "{run}");
    assert_eq!(run.events_named("EpochReady").len(), 1, "{run}");
    let ended = json!({ "RunEnded": { "NeedsApproval": {
        "resource_epoch": 0,
        "ask": "Epoch",
        "differences": [],
    } } });
    assert_eq!(run.events.last(), Some(&ended), "{run}");
    assert!(
        run.stderr.contains(
            "resource epoch 1 of 2 needs approval, and nobody was there to answer the ask"
        ),
        "{run}"
    );
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{run}");
}

/// Under `--yes` the worker still sends the ask of each epoch that changes
/// something, where a front end that answers would read it: before the
/// epoch's first operations. It reads no answer.
#[test]
fn an_apply_under_yes_asks_before_each_epoch_and_reads_no_answer() {
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());

    // A no to the first ask is written on the worker's stdin, which
    // `--yes` never reads.
    let run = scratch.run_answering(&plan, &["--yes"], &[Say::No]);

    assert_eq!(run.code, Some(0), "{run}");
    let asked: Vec<&Value> = run
        .events_named("EpochReady")
        .iter()
        .map(|ask| &ask["resource_epoch"])
        .collect();
    assert_eq!(asked, [&json!(0), &json!(1)], "one ask an epoch: {run}");
    for resource_epoch in [0, 1] {
        let ask = first_at(&run, "EpochReady", resource_epoch);
        let added = first_at(&run, "OperationsApplyEpochAdded", resource_epoch);
        assert!(
            ask < added,
            "epoch {resource_epoch} is asked about before its operations: {run}"
        );
    }
    assert_eq!(scratch.target_holds(), CHAIN_APPLIED, "{run}");
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
}

/// The place in `run`'s stream of its first event `name` of the epoch
/// `resource_epoch`. Panics where there is none.
fn first_at(run: &Run, name: &str, resource_epoch: usize) -> usize {
    let at = run.events.iter().position(|event| {
        event
            .get(name)
            .is_some_and(|payload| payload["resource_epoch"] == json!(resource_epoch))
    });
    at.unwrap_or_else(|| panic!("no {name} of epoch {resource_epoch}: {run}"))
}

/// The token of each ask `run` wrote, in order.
fn tokens(run: &Run) -> Vec<String> {
    let asks = run.events_named("EpochReady");
    let tokens = asks.iter().map(|ask| ask["token"].as_str());
    tokens
        .map(|token| token.expect("an ask holds a token").to_owned())
        .collect()
}

/// A yes that holds the token of an earlier ask approves nothing of a
/// later one. The first epoch's ask is answered yes, and the second's with
/// that same line again, which is whole and was a yes a moment before. It
/// is dropped: the starter then leaves, and the run ends as one that needs
/// approval at the second epoch, with nothing of it applied.
#[test]
fn an_answer_that_holds_the_token_of_an_earlier_ask_approves_nothing_of_a_later_one() {
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());

    let run = scratch.run_answering(&plan, &["--answers"], &[Say::Yes, Say::YesToAsk(0)]);

    assert_eq!(run.code, Some(4), "{run}");
    assert_eq!(run.events_named("EpochReady").len(), 2, "{run}");
    let ended = json!({ "RunEnded": { "NeedsApproval": {
        "resource_epoch": 1,
        "ask": "Epoch",
        "differences": [],
    } } });
    assert_eq!(run.events.last(), Some(&ended), "{run}");
    assert_eq!(scratch.target_holds(), ["first"], "{run}");
}

/// Each ask holds a token of its own, made at random as the run asks: two
/// asks of one run hold two, and the same ask in two runs of one plan
/// holds two. So nothing read from an earlier ask, or from an earlier run
/// of the plan, names an ask to come.
#[test]
fn two_asks_of_one_run_hold_two_tokens_and_the_same_ask_in_two_runs_of_one_plan_holds_two() {
    let scratch = Scratch::new();
    let plan = chain_plan(&scratch.target());

    // The first run is told no at its first ask, so nothing is applied,
    // and the second run meets that ask again.
    let first = scratch.run_answering(&plan, &["--answers"], &[Say::No]);
    assert_eq!(first.code, Some(130), "{first}");
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{first}");
    let second = scratch.run_answering(&plan, &["--yes"], &[]);
    assert_eq!(second.code, Some(0), "{second}");

    let (first, second) = (tokens(&first), tokens(&second));
    assert_eq!((first.len(), second.len()), (1, 2));
    assert_ne!(second[0], second[1], "two asks of one run");
    assert_ne!(first[0], second[0], "the same ask in two runs");
}
