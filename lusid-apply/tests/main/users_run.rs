//! A user's own run of a plan that holds no item, on every system the
//! worker is built for: a preview and an apply that take the user's
//! side, keep the user's set under the worker's state directory and
//! read the machine's sets beside it.
//!
//! A worker for Linux or for a Mac is told the side, by `--side user`.
//! One built for Windows reads the rights it was started with, which
//! say the side, so the tests of that reading are built for Windows
//! alone. A plan with no item needs no path spelled for a system, so
//! every test here is one plan on every system. `files` holds a user's
//! run of a plan that writes.

use std::{fs, path::Path};

use serde_json::{Value, json};

use lusid_apply::{SetError, Sets};

use crate::harness::{
    Gate, Run, SET, Scratch, events_of, listed, records, sets_dir, sets_in, start_worker,
    state_dir, users_sets, wait_for, within_budget,
};
use crate::parse::EMPTY_PLAN;

/// What tells a worker built for this system that its run is the
/// user's own: `--side user` on Linux and on a Mac. On Windows the
/// rights the worker holds say so, and the test hands it a standard
/// user's by its door, so these tests run the same in a session that
/// holds an administrator's. The harness hands a run there the same
/// rights where its test hands none, and adds none to these.
#[cfg(unix)]
const AS_THE_USER: [&str; 2] = ["--side", "user"];
#[cfg(windows)]
const AS_THE_USER: [&str; 2] = ["--rights", "standard"];

/// `args` after what makes the run the user's own.
pub(crate) fn as_the_user<'args>(args: &[&'args str]) -> Vec<&'args str> {
    [&AS_THE_USER[..], args].concat()
}

/// How long a writer that found the sets locked waits before it tries
/// again.
const BETWEEN_TRIES: std::time::Duration = std::time::Duration::from_millis(10);

/// How a run of [`EMPTY_PLAN`] ends.
fn succeeded() -> Value {
    json!({ "RunEnded": { "Succeeded": { "had_changes": false } } })
}

/// The one event of `run` named `name`, as the stream holds it under
/// that name.
fn the_event<'run>(run: &'run Run, name: &str) -> &'run Value {
    let events = run.events_named(name);
    assert_eq!(events.len(), 1, "one {name}: {run}");
    events[0]
}

/// The message `run` failed with, of the kind `Environment`, with exit
/// code 2.
fn refused_by_its_environment(run: &Run) -> String {
    assert_eq!(run.code, Some(2), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Environment", "{run}");
    error["message"].as_str().expect("a message").to_owned()
}

/// An entry of a set, of a thing lusid found as wanted: dropping it
/// from a plan forgets it and removes nothing.
fn found(key: &str) -> Value {
    json!({
        "key": key,
        "paths": ["item"],
        "requires": [],
        "sudo": false,
        "first": { "thing": "found" },
    })
}

/// Put the set `name` in `sets`, holding `entries`, as a set's file
/// stands there: its owner's alone to write.
fn put_set(sets: &Path, name: &str, entries: &[Value]) {
    fs::create_dir_all(sets).expect("make the sets' directory");
    let path = sets.join(format!("{name}.json"));
    let set = json!({ "version": 7, "name": name, "plan": "plan.lusid", "entries": entries });
    fs::write(&path, format!("{set}\n")).expect("write the set");
    // Whatever the umask: a directory or a file its group can write is
    // refused.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;

        let mode = |mode| fs::Permissions::from_mode(mode);
        fs::set_permissions(sets, mode(0o755)).expect("set the directory's mode");
        fs::set_permissions(&path, mode(0o644)).expect("set the set's mode");
    }
}

/// The entries of the set `name` in `sets`, by their keys.
fn keys_of(sets: &Path, name: &str) -> Vec<String> {
    let text = fs::read_to_string(sets.join(format!("{name}.json"))).expect("read the set");
    let set: Value = serde_json::from_str(&text).expect("the set is whole");
    assert_eq!(set["name"], name, "{text}");
    let entries = set["entries"].as_array().expect("a set holds entries");
    let key = |entry: &Value| entry["key"].as_str().expect("a key").to_owned();
    entries.iter().map(key).collect()
}

#[test]
fn a_user_s_apply_of_a_plan_with_no_item_ends_as_succeeded_keeps_its_record_and_writes_its_set_under_the_user_s_state_directory()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();

    let run = scratch.run(EMPTY_PLAN, &as_the_user(&["--yes"]));

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(run.events.last(), Some(&succeeded()), "{run}");
    assert_eq!(the_event(&run, "RunLeaves")["side"], "user", "{run}");
    // No operation ran. On Windows the run reached no `sudo` either: a
    // command under one is refused at its start there, which would have
    // failed the run.
    assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");

    let kept = records(dir);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert!(kept[0].0.ends_with("-apply"), "{kept:?}");
    assert_eq!(kept[0].1, run.stdout, "the record's lines are stdout's");

    // The set is the user's own, whole, with nothing left beside it,
    // and the machine's sets were read and not made.
    assert_eq!(sets_in(&users_sets(dir)), [format!("{SET}.json")]);
    assert_eq!(keys_of(&users_sets(dir), SET), [] as [&str; 0]);
    assert!(!sets_dir(dir).exists(), "the machine's sets were made");

    // A second apply finds the set, and changes nothing.
    let again = scratch.run(EMPTY_PLAN, &as_the_user(&["--yes"]));
    assert_eq!(again.code, Some(0), "{again}");
    // The set is there now, and holds nothing the plan stopped naming.
    assert_eq!(the_event(&run, "SetHoldsUnnamed")["no_set"], true);
    assert!(again.events_named("SetHoldsUnnamed").is_empty(), "{again}");
    assert_eq!(sets_in(&users_sets(dir)), [format!("{SET}.json")]);
}

#[test]
fn a_user_s_preview_held_at_a_named_event_is_read_as_in_flight_and_ends_as_succeeded_once_let_go_with_nothing_written()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let gate = Gate::new(dir);
    let worker = start_worker(
        dir,
        EMPTY_PLAN,
        &as_the_user(&["--preview"]),
        &[gate.hold_at("PipelineInfo")],
    );
    let held = gate.held(&worker);

    let rows = listed(&scratch);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(
        (rows[0]["in_flight"].clone(), rows[0]["ended"].clone()),
        (json!(true), Value::Null),
        "the preview is in flight: {rows:?}"
    );
    assert_eq!(rows[0]["started"]["kind"], "Preview", "{rows:?}");

    drop(held);
    let (code, stdout, stderr) = wait_for(worker);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    let events = events_of(&stdout);
    assert_eq!(events.last(), Some(&succeeded()), "{stdout}");
    assert!(
        events
            .iter()
            .any(|event| event["ChangeSet"]["side"] == "user"),
        "the change set is the user's side's: {stdout}"
    );
    let rows = listed(&scratch);
    assert_eq!(rows[0]["in_flight"], json!(false), "{rows:?}");
    assert_eq!(
        json!({ "RunEnded": rows[0]["ended"]["ending"] }),
        succeeded(),
        "{rows:?}"
    );
    // A preview reads its sets and makes none.
    assert!(!users_sets(dir).exists(), "a preview made its sets");
    assert!(!sets_dir(dir).exists(), "a preview made the machine's sets");
}

/// A thing the machine's description still holds is never a user's run
/// to drop without a word: the run reads every set of the machine's,
/// the one of its own name among them, and names each that holds a key
/// its plan stopped naming. A write that a killed writer left beside
/// the user's set stands in no apply's way.
#[test]
fn a_user_s_run_reads_the_machine_s_sets_from_a_handed_directory_and_names_each_that_holds_a_key_its_plan_stopped_naming()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let (both, own) = ("file:/lusid-test/both", "file:/lusid-test/own");
    put_set(&users_sets(dir), SET, &[found(both), found(own)]);
    put_set(&sets_dir(dir), SET, &[found(both)]);
    put_set(&sets_dir(dir), "infra", &[found(both)]);
    let half = users_sets(dir).join(format!("{SET}.json.new"));
    fs::write(&half, "{\"version\":7,\"na").expect("leave a part");
    let machines = ["infra.json".to_owned(), format!("{SET}.json")];

    let held_by_others = |run: &Run| {
        let unnamed = the_event(run, "SetHoldsUnnamed");
        assert_eq!(unnamed["no_set"], false, "{run}");
        let forgotten: Vec<&Value> = unnamed["forgotten"]
            .as_array()
            .expect("a list")
            .iter()
            .map(|listed| &listed["key"])
            .collect();
        assert_eq!(forgotten, [own], "{run}");
        unnamed["held_by_others"].clone()
    };
    let named = json!([{
        "key": both,
        "paths": ["item"],
        "sets": ["infra (the machine's)", format!("{SET} (the machine's)")],
    }]);

    // A preview says it, and writes nothing.
    let preview = scratch.run(EMPTY_PLAN, &as_the_user(&["--preview"]));
    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(held_by_others(&preview), named, "{preview}");
    assert_eq!(keys_of(&users_sets(dir), SET), [both, own]);
    assert!(half.exists(), "a preview writes nothing");

    // An apply says it, and drops both keys from the user's set alone.
    let apply = scratch.run(EMPTY_PLAN, &as_the_user(&["--yes"]));
    assert_eq!(apply.code, Some(0), "{apply}");
    assert_eq!(held_by_others(&apply), named, "{apply}");
    assert_eq!(keys_of(&users_sets(dir), SET), [] as [&str; 0]);
    assert_eq!(sets_in(&users_sets(dir)), [format!("{SET}.json")]);
    assert_eq!(sets_in(&sets_dir(dir)), machines);
    assert_eq!(keys_of(&sets_dir(dir), SET), [both]);
    assert_eq!(keys_of(&sets_dir(dir), "infra"), [both]);
}

/// A machine's set that cannot be read might hold any key, so it refuses
/// a user's run before any probe, by its file's name, and is never read
/// as holding nothing.
#[test]
fn a_user_s_run_is_refused_a_machine_s_set_that_does_not_read_by_the_set_s_name_and_keeps_no_set() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    put_set(&sets_dir(dir), "infra", &[]);
    let infra = sets_dir(dir).join("infra.json");
    fs::write(&infra, "{").expect("spoil the set");

    for args in [&["--preview"][..], &["--yes"][..]] {
        let run = scratch.run(EMPTY_PLAN, &as_the_user(args));

        let message = refused_by_its_environment(&run);
        let named = infra.display().to_string();
        for said in [named.as_str(), "does not read as a set"] {
            assert!(message.contains(said), "{said:?} is not in: {message}");
        }
        assert!(!users_sets(dir).exists(), "{args:?}: a set was kept");
    }
}

/// An apply is the one writer of its sets from its first write to its
/// end, by a lock that goes with its process. A second apply of the
/// same user is refused before it reads its sets, by the first run's
/// name: a user's records hold one apply at a time, and a user's sets
/// lie beside them. So the sets' own lock is held here against a second
/// writer in another process, the test's own, which is refused while
/// the apply is held and takes the sets once that worker has been ended
/// where it stood.
#[test]
fn a_second_apply_is_refused_while_an_apply_is_held_and_a_second_writer_is_refused_its_sets_until_that_worker_has_gone()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let gate = Gate::new(dir);
    // The set's report is written once the apply is its sets' writer.
    let mut worker = start_worker(
        dir,
        EMPTY_PLAN,
        &as_the_user(&["--yes"]),
        &[gate.hold_at("SetHoldsUnnamed")],
    );
    let held = gate.held(&worker);
    let (first, _) = records(dir).remove(0);

    let second = scratch.run(EMPTY_PLAN, &as_the_user(&["--yes"]));
    assert_eq!(second.code, Some(2), "{second}");
    let error = &second.events.last().expect("a final event")["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "ApplyInFlight", "{second}");
    assert_eq!(error["run"], json!(first), "{second}");

    let sets = Sets::of_a_user(&state_dir(dir), Sets::handed(sets_dir(dir)));
    let set = SET.parse().expect("a set's name");

    // The apply has written its set, and holds its directory.
    assert_eq!(keys_of(&users_sets(dir), SET), [] as [&str; 0]);
    let refused = sets.keep(&set, "second.lusid").unwrap_err();
    assert!(
        matches!(&refused, SetError::Written { dir, .. } if *dir == users_sets(scratch.dir.path())),
        "{refused:?}"
    );
    // A reader reads beside the writer.
    let read = sets.read(&set).expect("read the set");
    assert_eq!(read.expect("the set is there").plan, "plan.lusid");

    // The worker is ended outright, where it stands.
    worker.kill().expect("end the worker");
    within_budget("the ended worker to have gone", move || {
        worker.wait().expect("wait on the worker")
    });
    drop(held);

    // The lock goes with the worker's process. Windows promises no time
    // for its release once that process has ended, so the next writer
    // tries until it holds the sets.
    let kept = within_budget("the ended worker's lock to be free", move || {
        loop {
            match sets.keep(&set, "second.lusid") {
                Ok(kept) => break kept,
                Err(SetError::Written { .. }) => std::thread::sleep(BETWEEN_TRIES),
                Err(refused) => panic!("{refused:?}"),
            }
        }
    });
    assert_eq!(kept.set().plan, "second.lusid");
}

/// What only a worker built for Windows does: read the rights it was
/// started with, leave a `user` item and a `windows-service` item to
/// the side that holds an administrator's, read a `scheduled-task` of
/// each side, hold a sets' directory by its access list, and leave
/// its console and wait on no reader where it was told to carry on.
/// One test here starts no worker: it reads this machine's own winget
/// for its version list, as a worker does.
// Rests on a worker built for Windows, which reads the rights it was
// started with: a worker for Linux or for a Mac is told its side.
#[cfg(windows)]
mod on_windows {
    use std::{
        os::windows::io::{FromRawHandle, OwnedHandle},
        process::Command,
        time::Duration,
    };

    use lusid_apply_stdio::PackageManager;

    use super::*;
    use crate::harness::{run_with_the_session_s_rights, start_worker_writing_to, this_os};

    /// Run `program`, a tool of Windows's own, with `args`, and return
    /// what it printed. Panics unless it succeeds.
    fn ran(program: &str, args: &[&str]) -> String {
        let output = Command::new(program).args(args).output().unwrap();
        assert!(
            output.status.success(),
            "{program} {args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).into_owned()
    }

    /// Whether the session these tests run in holds an administrator's
    /// rights, read another way than the worker reads it: by the
    /// integrity level `whoami` prints for this process's token, which
    /// is high, or the system's, only for one that holds them. Each is
    /// a well-known SID, whatever language the machine speaks.
    fn this_session_holds_an_administrator_s_rights() -> bool {
        let groups = ran("whoami", &["/groups", "/fo", "csv", "/nh"]);
        let (medium, high, system) = ("S-1-16-8192", "S-1-16-12288", "S-1-16-16384");
        let holds = |level: &str| groups.contains(&format!("\"{level}\""));
        assert!(
            holds(medium) || holds(high) || holds(system),
            "the session's integrity level is none of the three: {groups}"
        );
        holds(high) || holds(system)
    }

    /// A `user` item is the machine's on Windows, with no mark on it. A
    /// standard user's run leaves it to the machine's side and says so.
    /// An administrator's preview reads this machine's accounts for it,
    /// finds none of a name lusid never makes, and shows the account as
    /// one to make. Neither makes an account: no test of the suite does.
    #[test]
    fn a_standard_user_s_run_leaves_a_user_item_to_the_machine_s_side_and_an_administrator_s_preview_reads_the_account_as_one_to_make()
     {
        let scratch = Scratch::new();
        let plan = "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n  \
                    - module: \"@resource/user\"\n    id: \"account\"\n    params:\n      \
                    state: \"present\"\n      name: \"lusid-no-such-user\"\n      \
                    append_groups: [\"Users\"]\n";
        let account = "user:lusid-no-such-user";

        let users = scratch.run(plan, &["--rights", "standard", "--yes"]);
        assert_eq!(users.code, Some(0), "{users}");
        let leaves = the_event(&users, "RunLeaves");
        assert_eq!(leaves["side"], "user", "{users}");
        assert_eq!(leaves["atoms"], json!([account]), "{users}");
        assert_eq!(users.events.last(), Some(&succeeded()), "{users}");

        let preview = scratch.run(plan, &["--rights", "administrator", "--preview"]);
        assert_eq!(preview.code, Some(0), "{preview}");
        let change = the_event(&preview, "ResourceChangesNode");
        assert_eq!(change["atom"], account, "{preview}");
        let made = &change["change"]["User"]["Create"];
        assert_eq!(made["name"], "lusid-no-such-user", "{preview}");
        assert_eq!(made["append_groups"], json!(["Users"]), "{preview}");
        assert!(preview.events_named("OperationApplyStart").is_empty());
    }

    /// A `registry` value under `HKCU` is the user's side's, and one
    /// under `HKLM`, marked, the machine's. A standard user's preview
    /// reads this machine's registry for the first, finds no key of a
    /// name lusid never makes and shows the value as one to write in a
    /// new key, and leaves the second. An administrator's preview does
    /// the reverse. Neither makes a key: no test of the suite writes the
    /// registry.
    #[test]
    fn a_standard_user_s_preview_reads_a_registry_value_of_the_user_s_hive_as_one_to_write_and_an_administrator_s_the_machine_s_and_neither_makes_a_key()
     {
        let scratch = Scratch::new();
        // As a plan's source writes them: `\\` is one `\` there.
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/registry"
    id: "own"
    params:
      key: "HKCU\\Software\\lusid-no-such-key"
      name: "level"
      type: "REG_DWORD"
      data: 2
  - module: "@resource/registry"
    id: "machine"
    params:
      key: "HKLM\\SOFTWARE\\lusid-no-such-key"
      name: "level"
      type: "REG_SZ"
      data: "two"
      sudo: true
"#;
        let own = r"registry:HKCU\Software\lusid-no-such-key\\level";
        let machine = r"registry:HKLM\SOFTWARE\lusid-no-such-key\\level";

        for (rights, side, reads, data, leaves) in [
            ("standard", "user", own, json!({ "Dword": 2 }), machine),
            (
                "administrator",
                "machine",
                machine,
                json!({ "Sz": "two" }),
                own,
            ),
        ] {
            let preview = scratch.run(plan, &["--rights", rights, "--preview"]);
            assert_eq!(preview.code, Some(0), "{preview}");
            let left = the_event(&preview, "RunLeaves");
            assert_eq!(left["side"], side, "{preview}");
            assert_eq!(left["atoms"], json!([leaves]), "{preview}");
            let change = the_event(&preview, "ResourceChangesNode");
            assert_eq!(change["atom"], reads, "{preview}");
            let write = &change["change"]["Registry"]["Write"];
            assert_eq!(write["data"], data, "{preview}");
            // A change says nothing of the key: the value is not set.
            assert_eq!(write["over"], "NotSet", "{preview}");
            assert!(preview.events_named("OperationApplyStart").is_empty());
        }

        for key in [
            r"HKCU\Software\lusid-no-such-key",
            r"HKLM\SOFTWARE\lusid-no-such-key",
        ] {
            let query = Command::new("reg").args(["query", key]).output().unwrap();
            assert!(!query.status.success(), "{key} is there: {query:?}");
        }
    }

    /// A `winget` package of an item with no mark is the user's side's,
    /// and one of an item marked `sudo: true` the machine's. A standard
    /// user's preview asks this machine's winget for the first, in the
    /// user's scope, is told that no package of an id no source holds
    /// is installed, and shows it as one to install, and leaves the
    /// second. An administrator's preview does the reverse, in the
    /// machine's scope. Neither installs: no test of the suite does.
    ///
    /// Rests on winget, which comes with Windows 11, and on its source's
    /// index, which winget keeps a copy of and fetches where it holds
    /// none: a machine that has never reached the source fails here.
    #[test]
    fn a_standard_user_s_preview_reads_a_winget_package_of_the_user_s_as_one_to_install_and_an_administrator_s_the_machine_s_and_neither_installs()
     {
        let scratch = Scratch::new();
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/winget"
    id: "own"
    params:
      id: "lusid.NoSuchPackage"
  - module: "@resource/winget"
    id: "machine"
    params:
      id: "lusid.NoSuchPackage"
      sudo: true
"#;
        let own = "winget@user:lusid.NoSuchPackage";
        let machine = "winget:lusid.NoSuchPackage";

        for (rights, side, reads, scope, leaves) in [
            ("standard", "user", own, "User", machine),
            ("administrator", "machine", machine, "Machine", own),
        ] {
            let preview = scratch.run(plan, &["--rights", rights, "--preview"]);
            assert_eq!(preview.code, Some(0), "{preview}");
            let left = the_event(&preview, "RunLeaves");
            assert_eq!(left["side"], side, "{preview}");
            assert_eq!(left["atoms"], json!([leaves]), "{preview}");
            let change = the_event(&preview, "ResourceChangesNode");
            assert_eq!(change["atom"], reads, "{preview}");
            assert_eq!(
                change["change"]["Winget"]["Install"]["package"],
                json!({ "id": "lusid.NoSuchPackage", "scope": scope }),
                "{preview}"
            );
            assert!(preview.events_named("OperationApplyStart").is_empty());
        }
    }

    /// A standard user's preview of thirty `winget` items in one epoch
    /// reads each package. The worker probes the atoms of an epoch
    /// together, so it starts thirty `winget list` at once, and of the
    /// `winget` that start in one millisecond one alone runs: each
    /// other ends having read nothing, and the worker starts it again.
    /// So the preview shows every package as one to install. On a
    /// Windows 11 machine 6 of 25 such previews came to a `winget` that
    /// was started again. It installs nothing: no test of the suite
    /// does.
    ///
    /// The worker starts a `winget list` again too where it exits with
    /// 0x80071130, as one may that reads while another `winget` of the
    /// user brings winget's source up to date.
    ///
    /// Rests on winget and on its source's index, as the preview above
    /// does.
    #[test]
    fn a_standard_user_s_preview_of_thirty_winget_items_in_one_epoch_reads_each_package() {
        let scratch = Scratch::new();
        let ids: Vec<String> = (0..30).map(|n| format!("lusid.NoSuchPackage{n}")).collect();
        let mut plan =
            String::from("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n");
        for (n, id) in ids.iter().enumerate() {
            plan.push_str(&format!(
                "  - module: \"@resource/winget\"\n    id: \"package{n}\"\n    params:\n      id: \"{id}\"\n"
            ));
        }

        let preview = scratch.run(&plan, &["--rights", "standard", "--preview"]);
        assert_eq!(preview.code, Some(0), "{preview}");
        let mut installs: Vec<&str> = preview
            .events_named("ResourceChangesNode")
            .into_iter()
            .filter_map(|change| change["change"]["Winget"]["Install"]["package"]["id"].as_str())
            .collect();
        installs.sort_unstable();
        let mut wanted: Vec<&str> = ids.iter().map(String::as_str).collect();
        wanted.sort_unstable();
        assert_eq!(installs, wanted, "{preview}");
        assert!(preview.events_named("OperationApplyStart").is_empty());
    }

    /// This machine's own winget, read as a run reads it ahead of its
    /// first `winget` operation and again as it ends, gives a version
    /// list: each package at a version, winget's own package among
    /// them. It starts no worker, and installs nothing: no test of the
    /// suite does.
    ///
    /// Rests on winget and on its source's index, as the preview above
    /// does, and on winget's own package, `Microsoft.AppInstaller`,
    /// which carries `winget` and which winget's source holds.
    #[test]
    fn this_machine_s_own_winget_reads_as_a_version_list_that_holds_winget_s_own_package() {
        // Longer than the reading takes: one start of `winget` took 13
        // seconds on a machine where winget first fetched what it
        // lacked of its source, and one that starts in the same
        // millisecond as another test's `winget` is started again.
        let limit = Duration::from_secs(300);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("build a runtime");
        let read = async { tokio::time::timeout(limit, PackageManager::Winget.versions()).await };
        let versions = runtime
            .block_on(read)
            .expect("the reading of winget ends in time")
            .expect("this machine's winget reads");

        let own = versions.get("Microsoft.AppInstaller");
        assert!(
            own.is_some(),
            "winget's own package is listed: {versions:?}"
        );
        for (package, version) in &versions {
            assert!(!package.is_empty() && !version.is_empty(), "{versions:?}");
        }
    }

    /// A `windows-service` item is the machine's, with no mark on it. A
    /// standard user's run leaves it to the machine's side and says so.
    /// An administrator's preview asks this machine's service manager
    /// for it, finds no service of a name lusid never makes, and shows
    /// the service as one to make from the item's program and to start.
    /// Neither makes a service: no test of the suite does.
    #[test]
    fn a_standard_user_s_run_leaves_a_windows_service_item_to_the_machine_s_side_and_an_administrator_s_preview_reads_the_service_as_one_to_make_and_neither_makes_one()
     {
        let scratch = Scratch::new();
        // As a plan's source writes a path: `\\` is one `\` there.
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/windows-service"
    id: "service"
    params:
      name: "lusid-no-such-service"
      program: "C:\\lusid-no-such-directory\\service.exe"
      account: "LocalService"
"#;
        let service = "windows-service:lusid-no-such-service";

        let users = scratch.run(plan, &["--rights", "standard", "--yes"]);
        assert_eq!(users.code, Some(0), "{users}");
        let leaves = the_event(&users, "RunLeaves");
        assert_eq!(leaves["side"], "user", "{users}");
        assert_eq!(leaves["atoms"], json!([service]), "{users}");
        assert_eq!(users.events.last(), Some(&succeeded()), "{users}");

        let preview = scratch.run(plan, &["--rights", "administrator", "--preview"]);
        assert_eq!(preview.code, Some(0), "{preview}");
        let change = the_event(&preview, "ResourceChangesNode");
        assert_eq!(change["atom"], service, "{preview}");
        assert_eq!(
            change["change"]["WindowsService"]["Make"],
            json!({
                "name": "lusid-no-such-service",
                "made_from": {
                    "program": "C:\\lusid-no-such-directory\\service.exe",
                    "account": "LocalService",
                },
                "start": "Auto",
                "run": true,
            }),
            "{preview}"
        );
        assert!(preview.events_named("OperationApplyStart").is_empty());

        // `sc.exe` exits with the service manager's own error, 1060, for
        // a name no service has.
        let query = Command::new("sc.exe")
            .args(["query", "lusid-no-such-service"])
            .output()
            .unwrap();
        assert_eq!(query.status.code(), Some(1060), "{query:?}");
    }

    /// A `scheduled-task` of an item with no mark is the user's side's,
    /// and one of an item marked `sudo: true` the machine's. A standard
    /// user's preview asks this machine's Task Scheduler for the first,
    /// finds no task of a name lusid never registers, and shows it as
    /// one to register at the user's sign-in, and leaves the second. An
    /// administrator's preview does the reverse, for a task at the
    /// machine's start. Neither registers a task: no test of the suite
    /// does.
    #[test]
    fn a_standard_user_s_preview_reads_a_scheduled_task_of_the_user_s_as_one_to_register_and_an_administrator_s_the_machine_s_and_neither_registers_one()
     {
        let scratch = Scratch::new();
        // As a plan's source writes a path: `\\` is one `\` there.
        let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/scheduled-task"
    id: "own"
    params:
      name: "lusid-no-such-task"
      program: "C:\\lusid-no-such-directory\\job.exe"
      arguments: "--quiet"
  - module: "@resource/scheduled-task"
    id: "machine"
    params:
      name: "lusid-no-such-machine-task"
      program: "C:\\lusid-no-such-directory\\job.exe"
      account: "LocalService"
      sudo: true
"#;
        let own = "scheduled-task:lusid-no-such-task";
        let machine = "scheduled-task:lusid-no-such-machine-task";

        for (rights, side, reads, registers, leaves) in [
            (
                "standard",
                "user",
                own,
                json!({
                    "name": "lusid-no-such-task",
                    "task": {
                        "program": "C:\\lusid-no-such-directory\\job.exe",
                        "arguments": "--quiet",
                        "runs": "AtSignIn",
                    },
                }),
                machine,
            ),
            (
                "administrator",
                "machine",
                machine,
                json!({
                    "name": "lusid-no-such-machine-task",
                    "task": {
                        "program": "C:\\lusid-no-such-directory\\job.exe",
                        "arguments": "",
                        "runs": { "AtBoot": { "account": "LocalService" } },
                    },
                }),
                own,
            ),
        ] {
            let preview = scratch.run(plan, &["--rights", rights, "--preview"]);
            assert_eq!(preview.code, Some(0), "{preview}");
            let left = the_event(&preview, "RunLeaves");
            assert_eq!(left["side"], side, "{preview}");
            assert_eq!(left["atoms"], json!([leaves]), "{preview}");
            let change = the_event(&preview, "ResourceChangesNode");
            assert_eq!(change["atom"], reads, "{preview}");
            assert_eq!(
                change["change"]["ScheduledTask"]["Register"], registers,
                "{preview}"
            );
            assert!(preview.events_named("OperationApplyStart").is_empty());
        }

        // `schtasks` fails for a name no task has.
        for name in ["lusid-no-such-task", "lusid-no-such-machine-task"] {
            let query = Command::new("schtasks")
                .args(["/query", "/tn", name])
                .output()
                .unwrap();
            assert!(!query.status.success(), "{name} is registered: {query:?}");
        }
    }

    /// The test's door, `--rights`, hands a worker the rights it is to
    /// read itself as holding, so each side's decisions run in whatever
    /// session the suite runs in. An entry's `side` is held to them.
    #[test]
    fn a_worker_handed_a_standard_user_s_rights_takes_the_user_s_side_and_one_handed_an_administrator_s_the_machine_s_and_a_side_that_differs_is_refused_by_name()
     {
        let scratch = Scratch::new();
        let dir = scratch.dir.path();

        for args in [
            &["--rights", "standard", "--yes"][..],
            // An entry's `side` is held to the rights.
            &["--rights", "standard", "--side", "user", "--yes"],
            &["--rights", "standard", "--preview"],
        ] {
            let run = scratch.run(EMPTY_PLAN, args);
            assert_eq!(run.code, Some(0), "{args:?}: {run}");
            assert_eq!(the_event(&run, "RunLeaves")["side"], "user", "{run}");
        }
        assert_eq!(sets_in(&users_sets(dir)), [format!("{SET}.json")]);
        fs::remove_dir_all(users_sets(dir)).expect("take the set away");
        assert!(!sets_dir(dir).exists(), "the machine's sets were made");

        // An administrator's rights give the machine's side, whose set
        // is the machine's: here, in the directory the test handed.
        for args in [
            &["--rights", "administrator", "--yes"][..],
            &["--rights", "administrator", "--side", "machine", "--yes"],
            &["--rights", "administrator", "--preview"],
        ] {
            let run = scratch.run(EMPTY_PLAN, args);
            assert_eq!(run.code, Some(0), "{args:?}: {run}");
            assert_eq!(the_event(&run, "RunLeaves")["side"], "machine", "{run}");
        }
        assert_eq!(sets_in(&sets_dir(dir)), [format!("{SET}.json")]);
        assert!(!users_sets(dir).exists(), "a user's set was kept");
        fs::remove_dir_all(sets_dir(dir)).expect("take the set away");

        for (args, says) in [
            (
                &["--rights", "administrator", "--side", "user"][..],
                "its worker holds an administrator's rights, which apply the machine's side",
            ),
            (
                &["--rights", "standard", "--side", "machine"],
                "its worker holds a standard user's rights, which apply the user's side",
            ),
        ] {
            for mode in ["--yes", "--preview"] {
                let run = scratch.run(EMPTY_PLAN, &[args, &[mode]].concat());

                let message = refused_by_its_environment(&run);
                assert!(message.contains(says), "{args:?}: {message}");
                // Nothing of the plan was read, and no set was kept.
                assert!(run.events_named("PipelineInfo").is_empty(), "{run}");
                assert!(!users_sets(dir).exists(), "{args:?}: a set was kept");
                assert!(!sets_dir(dir).exists(), "{args:?}: a set was kept");
            }
        }

        // A run that only parses reads nothing of its machine, its
        // rights among it.
        let parse = scratch.run(EMPTY_PLAN, &["--rights", "administrator", "--parse-only"]);
        assert_eq!(parse.code, Some(0), "{parse}");
    }

    /// The real reading, with no door: the worker takes the side the
    /// session's own rights give. A standard user's session applies the
    /// user's side and keeps the user's set, and one that holds an
    /// administrator's rights applies the machine's and keeps the
    /// machine's, in the directory the test handed.
    #[test]
    fn a_worker_handed_no_rights_reads_the_ones_its_session_holds_and_takes_the_side_they_give() {
        let scratch = Scratch::new();
        let dir = scratch.dir.path();

        let run = run_with_the_session_s_rights(dir, EMPTY_PLAN, &["--yes"]);

        assert_eq!(run.code, Some(0), "{run}");
        let (side, kept, not_kept) = match this_session_holds_an_administrator_s_rights() {
            true => ("machine", sets_dir(dir), users_sets(dir)),
            false => ("user", users_sets(dir), sets_dir(dir)),
        };
        assert_eq!(the_event(&run, "RunLeaves")["side"], side, "{run}");
        assert_eq!(sets_in(&kept), [format!("{SET}.json")]);
        assert!(!not_kept.exists(), "the other side's set was kept");
    }

    /// The directory a test hands the worker for the machine's sets is
    /// held to the worker's own account. One that another account can
    /// write is refused by name before any probe, and nothing of it is
    /// read.
    #[test]
    fn a_handed_directory_of_the_machine_s_sets_that_another_account_can_write_refuses_a_user_s_run_by_name()
     {
        /// The machine's users' group, as every Windows machine names
        /// it: a well-known SID.
        const USERS: &str = "S-1-5-32-545";

        let scratch = Scratch::new();
        let dir = scratch.dir.path();
        put_set(&sets_dir(dir), "infra", &[found("file:/lusid-test/theirs")]);
        // Every user reads it, as every user reads a machine's sets.
        let handed = sets_dir(dir);
        let read = format!("*{USERS}:(OI)(CI)RX");
        ran("icacls", &[handed.to_str().unwrap(), "/grant", &read]);
        let run = scratch.run(EMPTY_PLAN, &["--rights", "standard", "--preview"]);
        assert_eq!(run.code, Some(0), "{run}");

        let write = format!("*{USERS}:(OI)(CI)M");
        ran("icacls", &[handed.to_str().unwrap(), "/grant", &write]);
        for mode in ["--preview", "--yes"] {
            let run = scratch.run(EMPTY_PLAN, &["--rights", "standard", mode]);

            let message = refused_by_its_environment(&run);
            for said in [
                handed.to_str().unwrap(),
                "is not its writers' alone to write",
                USERS,
            ] {
                assert!(message.contains(said), "{said:?} is not in: {message}");
            }
            assert!(run.events_named("SetHoldsUnnamed").is_empty(), "{run}");
            assert!(!users_sets(dir).exists(), "{mode}: a set was kept");
        }
    }

    /// A lock holds apt's packages, and a read of one off a machine
    /// starts `sudo`. A worker built for Windows is refused it by name
    /// before it reads its rights, so a user's run there reaches no
    /// `sudo` by it.
    #[test]
    fn a_preview_that_would_write_a_lock_is_refused_by_name_and_names_no_sudo() {
        let scratch = Scratch::new();

        let run = scratch.run(
            EMPTY_PLAN,
            &["--rights", "standard", "--preview", "--write-lock"],
        );

        assert_eq!(
            refused_by_its_environment(&run),
            "lusid has no Windows case of a machine's lock read off the machine yet"
        );
        assert!(!run.stdout.contains("sudo"), "{run}");
        assert!(!run.stderr.contains("sudo"), "{run}");
    }

    /// The declared system is held against the machine's own: an entry
    /// that declares another release of Windows than this machine's is
    /// refused by both names, before anything of the plan is read.
    #[test]
    fn a_worker_handed_another_release_of_windows_than_its_machine_s_refuses_by_the_names_of_both()
    {
        let scratch = Scratch::new();
        let (declared, named) = match this_os()["windows"].as_u64() {
            Some(11) => (
                10,
                "this machine's OS is windows-11, and its entry declares windows-10",
            ),
            Some(10) => (
                11,
                "this machine's OS is windows-10, and its entry declares windows-11",
            ),
            other => panic!("this machine's release of Windows is {other:?}"),
        };
        let system = json!({
            "hostname": "lusid-test-declared",
            "arch": "x86-64",
            "os": { "type": "windows", "windows": declared },
            "user": { "name": "lusid-test-user", "home": r"C:\Users\lusid-test-user" },
        });

        for mode in ["--preview", "--yes"] {
            let (code, stdout, stderr) = crate::harness::run_handed(
                scratch.dir.path(),
                EMPTY_PLAN,
                Some(&system),
                Some(SET),
                &["--rights", "standard", mode],
            );
            let run = Run::of(code, stdout, stderr);

            let message = refused_by_its_environment(&run);
            assert!(message.contains(named), "{message}");
            assert!(run.events_named("PipelineInfo").is_empty(), "{run}");
        }
    }

    /// The processes on this test's console, by their ids.
    fn on_this_console() -> Vec<u32> {
        use windows_sys::Win32::System::Console::GetConsoleProcessList;

        // The console is the whole suite's, so how many are on it is not
        // this test's to bound: the call says how many ids it wants room
        // for, and is asked again with that room.
        let mut found = vec![0; 64];
        loop {
            let room = u32::try_from(found.len()).expect("a console holds few processes");
            // SAFETY: `found` lives through the call, which writes no
            // more ids into it than the count it is given.
            let count = unsafe { GetConsoleProcessList(found.as_mut_ptr(), room) } as usize;
            assert_ne!(count, 0, "this test has a console");
            if count <= found.len() {
                found.truncate(count);
                return found;
            }
            found.resize(count, 0);
        }
    }

    /// A console is what stands on Windows where Unix has a terminal:
    /// its Ctrl-C and its close reach every process on it. A worker told
    /// to carry on has left its starter's, and one not told is on it.
    #[test]
    fn a_held_worker_told_to_carry_on_has_left_its_starter_s_console_and_one_not_told_is_on_it() {
        assert!(
            on_this_console().contains(&std::process::id()),
            "this test is on a console"
        );
        for (carries_on, args) in [(true, &["--yes", "--carry-on"][..]), (false, &["--yes"])] {
            let scratch = Scratch::new();
            let dir = scratch.dir.path();
            let gate = Gate::new(dir);
            let args = as_the_user(args);
            let worker = start_worker(dir, EMPTY_PLAN, &args, &[gate.hold_at("PipelineInfo")]);
            let held = gate.held(&worker);

            let on_it = on_this_console().contains(&worker.id());
            assert_eq!(on_it, !carries_on, "{args:?}");

            drop(held);
            let (code, stdout, stderr) = wait_for(worker);
            assert_eq!(code, Some(0), "{args:?}: {stdout}\n{stderr}");
        }
    }

    /// A pipe that holds `room` bytes and no more, as its two ends: the
    /// reader's, then the writer's. Rust makes none of a given size.
    fn a_pipe_of(room: u32) -> (OwnedHandle, OwnedHandle) {
        use windows_sys::Win32::System::Pipes::CreatePipe;

        let (mut reader, mut writer) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: the two handles live through the call, which writes
        // them, and a null pointer asks for the default security.
        let made = unsafe { CreatePipe(&mut reader, &mut writer, std::ptr::null(), room) };
        assert_ne!(made, 0, "make a pipe: {}", std::io::Error::last_os_error());
        // SAFETY: the call succeeded, so each is an open handle that
        // nothing else owns.
        unsafe {
            (
                OwnedHandle::from_raw_handle(reader),
                OwnedHandle::from_raw_handle(writer),
            )
        }
    }

    /// A starter that lives and does not read holds no run. The worker's
    /// stderr is a pipe far smaller than its log at its most verbose,
    /// whose reader lives and reads nothing, so a worker that waited on
    /// it would never end. This one goes to its end: its stderr took
    /// what it had room for, and the rest of the log is dropped.
    #[test]
    fn an_apply_told_to_carry_on_goes_to_its_end_while_its_starter_lives_and_reads_nothing_of_a_log_longer_than_its_pipe_holds()
     {
        use std::io::Read;

        let args = as_the_user(&["--yes", "--carry-on", "--log", "trace"]);

        // The whole log, by a starter that reads it.
        let read = Scratch::new();
        let worker = start_worker(read.dir.path(), EMPTY_PLAN, &args, &[]);
        let (code, _, whole_log) = wait_for(worker);
        assert_eq!(code, Some(0), "{whole_log}");

        const ROOM: u32 = 512;
        assert!(whole_log.len() > 4 * ROOM as usize, "{whole_log}");
        let scratch = Scratch::new();
        let dir = scratch.dir.path();
        let (stdout, to_stdout) = a_pipe_of(4096);
        let (stderr, to_stderr) = a_pipe_of(ROOM);
        let mut worker = start_worker_writing_to(dir, EMPTY_PLAN, &args, to_stdout, to_stderr);
        let ended = within_budget("a worker nobody reads to end", move || {
            worker.wait().expect("wait on the worker")
        });
        assert_eq!(ended.code(), Some(0));

        // The worker has gone, so its stderr reads to its end: less
        // than the log, since the pipe had no room for the rest.
        let mut took = Vec::new();
        std::fs::File::from(stderr)
            .read_to_end(&mut took)
            .expect("read what stderr took");
        assert!(
            !took.is_empty() && took.len() < whole_log.len() / 2,
            "stderr took {} bytes of a log of {}",
            took.len(),
            whole_log.len()
        );
        drop(stdout);
        let kept = records(dir);
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert_eq!(events_of(&kept[0].1).last(), Some(&succeeded()), "{kept:?}");
    }
}
