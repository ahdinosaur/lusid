//! A file and a directory, on every system the worker is built for: an
//! apply writes them at paths the machine's own way, a second apply finds
//! nothing to change, and a description that stops naming one lusid made
//! takes it back, where it is still what lusid wrote.
//!
//! Each run is the user's own, as [`as_the_user`] makes it, but those
//! of the machine's side in `on_windows`: on Windows a worker applies
//! the side its rights give, and a test hands it either's. Every path
//! is under the test's scratch target, written into the plan as the
//! machine spells it: `/tmp/...` on Linux, and `C:\...` on Windows.

use std::{fs, path::Path};

use serde_json::{Value, json};

use crate::harness::{Run, SET, Say, Scratch, in_a_plan, state_dir};
use crate::users_run::as_the_user;

/// A plan whose `setup` gives `items`, each as its lines.
pub(crate) fn plan_of(items: &[String]) -> String {
    let mut plan =
        String::from("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n");
    if items.is_empty() {
        plan.push_str("  []\n");
    }
    for item in items {
        plan.push_str(item);
    }
    plan
}

/// An item `id` of `module` with `params`, each a line, and what it
/// requires.
fn item(module: &str, id: &str, params: &[String], requires: &[&str]) -> String {
    let mut item = format!("  - module: \"@resource/{module}\"\n    id: \"{id}\"\n");
    if !requires.is_empty() {
        let requires: Vec<String> = requires.iter().map(|id| format!("\"{id}\"")).collect();
        item.push_str(&format!("    requires: [{}]\n", requires.join(", ")));
    }
    item.push_str("    params:\n");
    for param in params {
        item.push_str(&format!("      {param}\n"));
    }
    item
}

/// A directory that is there, at `path`.
fn directory(id: &str, path: &Path) -> String {
    let params = [
        "state: \"present\"".to_owned(),
        format!("path: {}", in_a_plan(path)),
    ];
    item("directory", id, &params, &[])
}

/// A file at `path` that holds what the project's `source` holds.
fn sourced(id: &str, source: &str, path: &Path, requires: &[&str]) -> String {
    let params = [
        "state: \"sourced\"".to_owned(),
        format!("source: \"./{source}\""),
        format!("path: {}", in_a_plan(path)),
    ];
    item("file", id, &params, requires)
}

/// A file that is there, at `path`, made empty where it is not.
pub(crate) fn present(id: &str, path: &Path) -> String {
    let params = [
        "state: \"present\"".to_owned(),
        format!("path: {}", in_a_plan(path)),
    ];
    item("file", id, &params, &[])
}

/// Put `bytes` in the file `name` of the scratch project, which a plan
/// reads as `./<name>`.
fn put_source(scratch: &Scratch, name: &str, bytes: &[u8]) {
    let source = scratch.dir.path().join("project").join(name);
    fs::create_dir_all(source.parent().expect("a source lies in the project"))
        .expect("make the source's directory");
    fs::write(source, bytes).expect("write the source");
}

/// Whether `run` ended as succeeded, and whether it changed anything.
fn succeeded(run: &Run, had_changes: bool) {
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        run.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": had_changes } } })),
        "{run}"
    );
}

/// The keys of the user's set of `scratch`, in the set's order.
fn keys_kept(scratch: &Scratch) -> Vec<String> {
    keys_in(&state_dir(scratch.dir.path()).join("sets"))
}

/// The keys of the run's set in the sets' directory `sets`, in the
/// set's order.
fn keys_in(sets: &Path) -> Vec<String> {
    let set = sets.join(format!("{SET}.json"));
    let text = fs::read_to_string(set).expect("read the set");
    let set: Value = serde_json::from_str(&text).expect("the set is whole");
    let entries = set["entries"].as_array().expect("a set holds entries");
    let key = |entry: &Value| entry["key"].as_str().expect("a key").to_owned();
    entries.iter().map(key).collect()
}

/// The key of the `kind`, `file` or `directory`, at `path`.
pub(crate) fn key_of(kind: &str, path: &Path) -> String {
    format!("{kind}:{}", path.display())
}

#[test]
fn an_apply_writes_a_file_and_a_directory_at_paths_written_the_machine_s_way_and_a_second_apply_finds_nothing_to_change()
 {
    let scratch = Scratch::new();
    let target = scratch.target();
    put_source(&scratch, "motd", b"hello from the project\n");
    put_source(&scratch, "tree/top.txt", b"top\n");
    put_source(&scratch, "tree/nested/inner.txt", b"inner\n");
    let (notes, motd, empty) = (
        target.join("notes"),
        target.join("notes").join("motd.txt"),
        target.join("empty.txt"),
    );
    let tree = target.join("tree");
    let tree_item = item(
        "directory",
        "tree",
        &[
            "state: \"sourced\"".to_owned(),
            "source: \"./tree\"".to_owned(),
            format!("path: {}", in_a_plan(&tree)),
        ],
        &[],
    );
    let plan = plan_of(&[
        directory("notes", &notes),
        sourced("motd", "motd", &motd, &["notes"]),
        present("empty", &empty),
        tree_item,
    ]);

    let run = scratch.run(&plan, &as_the_user(&["--yes"]));

    succeeded(&run, true);
    assert_eq!(scratch.target_holds(), ["empty.txt", "notes", "tree"]);
    assert_eq!(
        fs::read(&motd).expect("read the file"),
        b"hello from the project\n"
    );
    assert_eq!(fs::read(&empty).expect("read the file"), b"");
    assert_eq!(
        fs::read(tree.join("top.txt")).expect("read the copy"),
        b"top\n"
    );
    let inner = tree.join("nested").join("inner.txt");
    assert_eq!(fs::read(inner).expect("read the copy"), b"inner\n");
    // Nothing was left beside what the plan names.
    let in_notes: Vec<_> = fs::read_dir(&notes).expect("read the directory").collect();
    assert_eq!(in_notes.len(), 1, "{in_notes:?}");
    // Each thing is kept under its path as the plan wrote it.
    let mut kept = keys_kept(&scratch);
    kept.sort();
    let mut wanted = vec![
        key_of("directory", &notes),
        key_of("directory", &tree),
        key_of("file", &empty),
        key_of("file", &motd),
    ];
    wanted.sort();
    assert_eq!(kept, wanted, "{run}");

    let again = scratch.run(&plan, &as_the_user(&["--yes"]));
    succeeded(&again, false);
    assert!(
        again.events_named("OperationApplyStart").is_empty(),
        "{again}"
    );
    assert!(again.events_named("EpochReady").is_empty(), "{again}");

    // A source that changed is written again, over the file, whole.
    put_source(&scratch, "motd", b"a second word\n");
    let edited = scratch.run(&plan, &as_the_user(&["--yes"]));
    succeeded(&edited, true);
    assert_eq!(fs::read(&motd).expect("read the file"), b"a second word\n");
    let in_notes: Vec<_> = fs::read_dir(&notes).expect("read the directory").collect();
    assert_eq!(in_notes.len(), 1, "{in_notes:?}");
    succeeded(&scratch.run(&plan, &as_the_user(&["--yes"])), false);
}

#[test]
fn a_plan_that_keeps_one_made_item_and_stops_naming_a_directory_and_the_file_in_it_removes_both_and_leaves_a_file_that_was_changed_since()
 {
    let scratch = Scratch::new();
    let target = scratch.target();
    put_source(&scratch, "motd", b"as lusid wrote it\n");
    let kept = target.join("kept.txt");
    let (notes, motd) = (target.join("notes"), target.join("notes").join("motd.txt"));
    let edited = target.join("edited.txt");
    let keeps = present("kept", &kept);
    let first = plan_of(&[
        keeps.clone(),
        directory("notes", &notes),
        sourced("motd", "motd", &motd, &["notes"]),
        sourced("edited", "motd", &edited, &[]),
    ]);
    succeeded(&scratch.run(&first, &as_the_user(&["--yes"])), true);
    assert_eq!(scratch.target_holds(), ["edited.txt", "kept.txt", "notes"]);
    // A person's edit, after lusid's write.
    fs::write(&edited, b"a person's own words\n").expect("edit the file");

    let run = scratch.run(&plan_of(&[keeps]), &as_the_user(&["--yes"]));

    succeeded(&run, true);
    assert_eq!(scratch.target_holds(), ["edited.txt", "kept.txt"], "{run}");
    assert_eq!(
        fs::read(&edited).expect("read the file"),
        b"a person's own words\n"
    );
    let came = |key: &str| {
        let removals = run.events_named("Removal");
        let of_the_key = removals.iter().find(|removal| removal["key"] == key);
        of_the_key.unwrap_or_else(|| panic!("no removal of {key}: {run}"))["came"].clone()
    };
    assert_eq!(
        came(&key_of("file", &motd)),
        json!({ "Removed": {} }),
        "{run}"
    );
    assert_eq!(
        came(&key_of("directory", &notes)),
        json!({ "Removed": {} }),
        "{run}"
    );
    assert_eq!(
        came(&key_of("file", &edited)),
        json!({ "Left": { "why": "NotAsWritten", "dropped": true } }),
        "{run}"
    );
    // The file went before the directory that held it.
    let removed: Vec<&Value> = run
        .events_named("Removal")
        .into_iter()
        .filter(|removal| removal["came"] == json!({ "Removed": {} }))
        .map(|removal| &removal["key"])
        .collect();
    assert_eq!(
        removed,
        [
            &json!(key_of("file", &motd)),
            &json!(key_of("directory", &notes))
        ]
    );
    assert_eq!(keys_kept(&scratch), [key_of("file", &kept)], "{run}");

    // Taken back once: the next apply finds nothing to change.
    let again = scratch.run(
        &plan_of(&[present("kept", &kept)]),
        &as_the_user(&["--yes"]),
    );
    succeeded(&again, false);
    assert!(again.events_named("Removal").is_empty(), "{again}");
}

#[test]
fn an_ask_about_a_file_s_change_is_answered_on_the_run_s_own_worker_s_stdin_and_the_change_is_made_on_a_yes_and_not_on_a_no()
 {
    let scratch = Scratch::new();
    let motd = scratch.target().join("motd.txt");
    put_source(&scratch, "motd", b"hello\n");
    let plan = plan_of(&[sourced("motd", "motd", &motd, &[])]);

    let refused = scratch.run_answering(&plan, &as_the_user(&["--answers"]), &[Say::No]);

    assert_eq!(refused.code, Some(130), "{refused}");
    let asks = refused.events_named("EpochReady");
    assert_eq!(asks.len(), 1, "{refused}");
    assert_eq!(
        asks[0]["summary"]["change_labels"][0]["atom"],
        key_of("file", &motd)
    );
    assert!(
        refused.events_named("OperationApplyStart").is_empty(),
        "{refused}"
    );
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{refused}");

    let approved = scratch.run_answering(&plan, &as_the_user(&["--answers"]), &[Say::Yes]);

    succeeded(&approved, true);
    assert_eq!(approved.events_named("EpochReady").len(), 1, "{approved}");
    assert_eq!(fs::read(&motd).expect("read the file"), b"hello\n");

    // With nobody there to answer, nothing is written either.
    fs::remove_file(&motd).expect("remove the file");
    let unanswered = scratch.run(&plan, &as_the_user(&[]));
    assert_eq!(unanswered.code, Some(4), "{unanswered}");
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{unanswered}");
}

/// An item marked `sudo: true` is the machine's side: the administrator's
/// on Windows, and root's on Linux and on a Mac. A user's run leaves it,
/// says so before its first probe, and applies the rest.
#[test]
fn a_user_s_run_leaves_a_file_marked_sudo_to_the_machine_s_side_says_so_and_writes_the_file_that_is_its_own()
 {
    let scratch = Scratch::new();
    let (own, machines) = (
        scratch.target().join("own.txt"),
        scratch.target().join("machines.txt"),
    );
    let marked = item(
        "file",
        "machines",
        &[
            "state: \"present\"".to_owned(),
            format!("path: {}", in_a_plan(&machines)),
            "sudo: true".to_owned(),
        ],
        &[],
    );
    let plan = plan_of(&[present("own", &own), marked]);

    let run = scratch.run(&plan, &as_the_user(&["--yes"]));

    succeeded(&run, true);
    let leaves = run.events_named("RunLeaves");
    assert_eq!(leaves.len(), 1, "{run}");
    assert_eq!(leaves[0]["side"], "user", "{run}");
    assert_eq!(
        leaves[0]["atoms"],
        json!([key_of("file", &machines)]),
        "{run}"
    );
    assert_eq!(scratch.target_holds(), ["own.txt"], "{run}");
    assert_eq!(keys_kept(&scratch), [key_of("file", &own)], "{run}");
}

/// What only a worker built for Windows does with a file and a
/// directory.
// Rests on a worker built for Windows, which holds a plan's paths to
// Windows's spelling and makes no link, on a junction, which Windows
// alone has, and on the rights a test hands such a worker.
#[cfg(windows)]
mod on_windows {
    use super::*;
    use crate::harness::{sets_dir, start_worker, wait_for};

    /// What hands a worker an administrator's rights, by the test's
    /// door, whatever the session the suite runs in holds: its run is
    /// the machine's side, and keeps the machine's set in the directory
    /// every run here is handed.
    const AS_AN_ADMINISTRATOR: [&str; 2] = ["--rights", "administrator"];

    /// `args` after what makes the run an administrator's.
    fn as_an_administrator<'args>(args: &[&'args str]) -> Vec<&'args str> {
        [&AS_AN_ADMINISTRATOR[..], args].concat()
    }

    /// Run the worker over `plan` as an administrator's, with `args`,
    /// on a machine whose `PATH` names no directory: a tool it started
    /// for a file or a directory, as a worker for Unix starts `install`
    /// and `stat` under `sudo`, would not be found, and its run would
    /// fail.
    fn as_an_administrator_with_no_tool(scratch: &Scratch, plan: &str, args: &[&str]) -> Run {
        let no_path = [("PATH", String::new())];
        let worker = start_worker(
            scratch.dir.path(),
            plan,
            &as_an_administrator(args),
            &no_path,
        );
        let (code, stdout, stderr) = wait_for(worker);
        Run::of(code, stdout, stderr)
    }

    /// `item` marked as the machine's: the lines of an item of
    /// `module`, with `sudo: true` among its params.
    fn marked(module: &str, id: &str, params: &[String], requires: &[&str]) -> String {
        let params = [params, &["sudo: true".to_owned()]].concat();
        item(module, id, &params, requires)
    }

    /// The one `RunLeaves` of `run`: its side, and the atoms it leaves
    /// to the other.
    fn leaves(run: &Run) -> (Value, Value) {
        let leaves = run.events_named("RunLeaves");
        assert_eq!(leaves.len(), 1, "{run}");
        (leaves[0]["side"].clone(), leaves[0]["atoms"].clone())
    }

    /// An administrator's worker has the rights from its start, so what
    /// a worker for Unix does through a tool under `sudo` it does
    /// itself: it writes the items marked `sudo: true`, leaves the rest
    /// and says so, and keeps the machine's set. A standard user's run
    /// of the same plan writes the rest and leaves the marked ones.
    /// Each second apply finds nothing to change, and a marked file the
    /// plan stops naming is taken back by the administrator's run.
    #[test]
    fn an_administrator_s_apply_writes_the_items_marked_sudo_itself_and_leaves_the_rest_and_a_standard_user_s_writes_the_rest()
     {
        let scratch = Scratch::new();
        let dir = scratch.dir.path();
        let target = scratch.target();
        put_source(&scratch, "motd", b"the machine's word\n");
        let own = target.join("own.txt");
        let (held, motd) = (target.join("held"), target.join("held").join("motd.txt"));
        let held_item = marked(
            "directory",
            "held",
            &[
                "state: \"present\"".to_owned(),
                format!("path: {}", in_a_plan(&held)),
            ],
            &[],
        );
        let motd_item = marked(
            "file",
            "motd",
            &[
                "state: \"sourced\"".to_owned(),
                "source: \"./motd\"".to_owned(),
                format!("path: {}", in_a_plan(&motd)),
            ],
            &["held"],
        );
        let plan = plan_of(&[present("own", &own), held_item.clone(), motd_item]);
        let machines = [key_of("directory", &held), key_of("file", &motd)];

        let run = as_an_administrator_with_no_tool(&scratch, &plan, &["--yes"]);

        succeeded(&run, true);
        assert_eq!(
            leaves(&run),
            (json!("machine"), json!([key_of("file", &own)])),
            "{run}"
        );
        assert_eq!(scratch.target_holds(), ["held"], "{run}");
        assert_eq!(
            fs::read(&motd).expect("read the file"),
            b"the machine's word\n"
        );
        // The machine's set holds them, and no set of the user's was
        // made.
        assert_eq!(keys_in(&sets_dir(dir)), machines, "{run}");
        assert!(!state_dir(dir).join("sets").exists(), "{run}");
        let again = as_an_administrator_with_no_tool(&scratch, &plan, &["--yes"]);
        succeeded(&again, false);

        // The same plan, by a standard user: the rest, and none of the
        // machine's.
        let users = scratch.run(&plan, &as_the_user(&["--yes"]));
        succeeded(&users, true);
        assert_eq!(leaves(&users), (json!("user"), json!(machines)), "{users}");
        assert_eq!(scratch.target_holds(), ["held", "own.txt"], "{users}");
        assert_eq!(keys_kept(&scratch), [key_of("file", &own)], "{users}");
        assert_eq!(keys_in(&sets_dir(dir)), machines, "{users}");
        succeeded(&scratch.run(&plan, &as_the_user(&["--yes"])), false);

        // A marked file the plan stops naming is the administrator's to
        // take back: its removal reads and removes the file itself too.
        let less = plan_of(&[present("own", &own), held_item]);
        let took = as_an_administrator_with_no_tool(&scratch, &less, &["--yes"]);
        succeeded(&took, true);
        let removals = took.events_named("Removal");
        assert_eq!(removals.len(), 1, "{took}");
        assert_eq!(removals[0]["key"], key_of("file", &motd), "{took}");
        assert_eq!(removals[0]["came"], json!({ "Removed": {} }), "{took}");
        assert!(!motd.exists() && held.is_dir(), "{took}");
        assert_eq!(keys_in(&sets_dir(dir)), [key_of("directory", &held)]);
    }

    /// The machine's users' group, as every Windows machine names it: a
    /// well-known SID.
    const USERS: &str = "S-1-5-32-545";

    /// A thing the machine's set holds is never a user's run to remove:
    /// a user's run reads the set an administrator's wrote, and names
    /// it for a key its own plan stopped naming. A machine's set that
    /// another account can write could say anything, so it refuses the
    /// administrator's run and the user's by name, before any probe.
    #[test]
    fn a_user_s_run_reads_the_set_an_administrator_s_wrote_and_a_machine_s_set_another_account_can_write_refuses_both_by_name()
     {
        let scratch = Scratch::new();
        let dir = scratch.dir.path();
        let (shared, own) = (
            scratch.target().join("shared.txt"),
            scratch.target().join("own.txt"),
        );
        let params = [
            "state: \"present\"".to_owned(),
            format!("path: {}", in_a_plan(&shared)),
        ];
        // The user makes both, and the administrator then names one as
        // the machine's.
        let both = plan_of(&[present("own", &own), present("shared", &shared)]);
        succeeded(&scratch.run(&both, &as_the_user(&["--yes"])), true);
        let machines = plan_of(&[marked("file", "shared", &params, &[])]);
        let found = scratch.run(&machines, &as_an_administrator(&["--yes"]));
        succeeded(&found, false);
        assert_eq!(keys_in(&sets_dir(dir)), [key_of("file", &shared)]);

        let less = plan_of(&[present("own", &own)]);
        let run = scratch.run(&less, &as_the_user(&["--yes"]));

        succeeded(&run, false);
        let unnamed = run.events_named("SetHoldsUnnamed");
        assert_eq!(unnamed.len(), 1, "{run}");
        assert_eq!(
            unnamed[0]["held_by_others"],
            json!([{
                "key": key_of("file", &shared),
                "paths": ["shared"],
                "sets": [format!("{SET} (the machine's)")],
            }]),
            "{run}"
        );
        // The user's set drops it, and the file stays: it is the
        // machine's now.
        assert!(run.events_named("Removal").is_empty(), "{run}");
        assert_eq!(scratch.target_holds(), ["own.txt", "shared.txt"], "{run}");
        assert_eq!(keys_kept(&scratch), [key_of("file", &own)], "{run}");

        let set = sets_dir(dir).join(format!("{SET}.json"));
        let granted = std::process::Command::new("icacls")
            .arg(&set)
            .args(["/grant", &format!("*{USERS}:M")])
            .output()
            .expect("start icacls");
        assert!(granted.status.success(), "{granted:?}");
        for (plan, args) in [
            (&machines, as_an_administrator(&["--yes"])),
            (&machines, as_an_administrator(&["--preview"])),
            (&less, as_the_user(&["--yes"])),
            (&less, as_the_user(&["--preview"])),
        ] {
            let refused = scratch.run(plan, &args);

            assert_eq!(refused.code, Some(2), "{args:?}: {refused}");
            let ended = refused.events.last().expect("a final event");
            let error = &ended["RunEnded"]["Failed"]["error"];
            assert_eq!(error["kind"], "Environment", "{refused}");
            let message = error["message"].as_str().expect("a message");
            for said in [
                set.to_str().expect("a scratch path is UTF-8"),
                "is not its writers' alone to write",
                USERS,
            ] {
                assert!(message.contains(said), "{said:?} is not in: {message}");
            }
            assert!(
                refused.events_named("ResourceStateStart").is_empty(),
                "{refused}"
            );
        }
    }

    /// The one plan error of `run`, which ended before any probe: its
    /// message.
    fn plan_error(run: &Run) -> String {
        assert_eq!(run.code, Some(1), "{run}");
        assert!(run.events_named("ResourceStateStart").is_empty(), "{run}");
        let ended = run.events.last().expect("a final event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Plan", "{run}");
        assert_eq!(error["file"], "plan.lusid", "{run}");
        error["message"].as_str().expect("a message").to_owned()
    }

    #[test]
    fn a_run_on_windows_refuses_a_unix_path_a_mode_and_a_linked_state_as_the_plan_is_read_and_writes_nothing()
     {
        let scratch = Scratch::new();
        put_source(&scratch, "motd", b"hello\n");
        let path = scratch.target().join("motd.txt");
        let with = |params: &[&str]| {
            let mut lines = vec![format!("path: {}", in_a_plan(&path))];
            lines.extend(params.iter().map(|param| (*param).to_owned()));
            plan_of(&[item("file", "motd", &lines, &[])])
        };

        let unix = plan_of(&[item(
            "file",
            "motd",
            &[
                "state: \"present\"".to_owned(),
                "path: \"/etc/motd\"".to_owned(),
            ],
            &[],
        )]);
        let run = scratch.run(&unix, &as_the_user(&["--yes"]));
        assert!(
            plan_error(&run)
                .ends_with("must start at a drive's root for windows, as \"C:\\Users\""),
            "{run}"
        );

        let run = scratch.run(
            &with(&["state: \"present\"", "mode: 0o644"]),
            &as_the_user(&["--yes"]),
        );
        assert!(
            plan_error(&run).contains("`@resource/file` takes no `mode` for windows"),
            "{run}"
        );

        let linked = with(&["state: \"linked\"", "source: \"./motd\""]);
        let run = scratch.run(&linked, &as_the_user(&["--yes"]));
        assert!(
            plan_error(&run).contains("`@resource/file` takes no `state: \"linked\"` for windows"),
            "{run}"
        );
        assert_eq!(scratch.target_holds(), [] as [&str; 0]);
    }

    /// Make a junction at `link` that leads to `to`, with `cmd`'s own
    /// `mklink /J`, which asks no right of a standard user.
    fn junction(link: &Path, to: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(link)
            .arg(to)
            .output()
            .expect("start cmd");
        assert!(made.status.success(), "{made:?}");
    }

    /// A directory lusid made that a person replaced with a junction is
    /// no directory of lusid's: the removal reads the path itself, leaves
    /// the junction and what it leads to, and drops the entry.
    #[test]
    fn a_dropped_directory_that_is_a_junction_by_now_is_left_with_what_it_leads_to() {
        let scratch = Scratch::new();
        let target = scratch.target();
        let (kept, notes) = (target.join("kept.txt"), target.join("notes"));
        let keeps = present("kept", &kept);
        let first = plan_of(&[keeps.clone(), directory("notes", &notes)]);
        succeeded(&scratch.run(&first, &as_the_user(&["--yes"])), true);
        let theirs = scratch.dir.path().join("theirs");
        fs::create_dir(&theirs).expect("make the directory");
        fs::write(theirs.join("data"), b"theirs").expect("write the file");
        fs::remove_dir(&notes).expect("remove lusid's directory");
        junction(&notes, &theirs);

        let run = scratch.run(&plan_of(&[keeps]), &as_the_user(&["--yes"]));

        assert_eq!(run.code, Some(0), "{run}");
        let removals = run.events_named("Removal");
        assert_eq!(removals.len(), 1, "{run}");
        assert_eq!(
            removals[0]["came"],
            json!({ "Left": { "why": "NotADirectory", "dropped": true } }),
            "{run}"
        );
        assert_eq!(scratch.target_holds(), ["kept.txt", "notes"], "{run}");
        assert_eq!(
            fs::read(theirs.join("data")).expect("read the file"),
            b"theirs"
        );
        fs::remove_dir(&notes).expect("remove the junction itself");
    }

    /// A file's `state: "absent"` reads the path itself: a junction there
    /// is a link, and is removed, and what it leads to stays.
    #[test]
    fn a_file_s_absent_state_removes_a_junction_at_its_path_and_never_what_it_leads_to() {
        let scratch = Scratch::new();
        let gone = scratch.target().join("gone");
        let theirs = scratch.dir.path().join("theirs");
        fs::create_dir(&theirs).expect("make the directory");
        fs::write(theirs.join("data"), b"theirs").expect("write the file");
        junction(&gone, &theirs);
        let params = [
            "state: \"absent\"".to_owned(),
            format!("path: {}", in_a_plan(&gone)),
        ];
        let plan = plan_of(&[item("file", "gone", &params, &[])]);

        let run = scratch.run(&plan, &as_the_user(&["--yes"]));

        succeeded(&run, true);
        assert_eq!(scratch.target_holds(), [] as [&str; 0], "{run}");
        assert_eq!(
            fs::read(theirs.join("data")).expect("read the file"),
            b"theirs"
        );
        succeeded(&scratch.run(&plan, &as_the_user(&["--yes"])), false);
    }

    /// `keep_only` on Windows: an entry whose name differs from a kept
    /// one by case alone is that entry, and stays with all it holds. A
    /// junction that is not kept is removed itself, and what it leads to
    /// stays.
    #[test]
    fn keep_only_keeps_an_entry_named_in_another_case_and_removes_a_junction_and_never_what_it_leads_to()
     {
        let scratch = Scratch::new();
        let held = scratch.target().join("held");
        fs::create_dir_all(held.join("Notes")).expect("make the kept entry");
        fs::write(held.join("Notes").join("motd.txt"), b"kept").expect("write the file");
        fs::write(held.join("old.txt"), b"old").expect("write the file");
        let theirs = scratch.dir.path().join("theirs");
        fs::create_dir(&theirs).expect("make the directory");
        fs::write(theirs.join("data"), b"theirs").expect("write the file");
        junction(&held.join("link"), &theirs);
        let params = [
            "state: \"present\"".to_owned(),
            format!("path: {}", in_a_plan(&held)),
            "keep_only: [\"notes\"]".to_owned(),
        ];
        let plan = plan_of(&[item("directory", "held", &params, &[])]);

        let run = scratch.run(&plan, &as_the_user(&["--yes"]));

        succeeded(&run, true);
        let left: Vec<_> = fs::read_dir(&held)
            .expect("read the directory")
            .map(|entry| entry.expect("an entry").file_name())
            .collect();
        assert_eq!(left, ["Notes"], "{run}");
        let kept = fs::read(held.join("Notes").join("motd.txt")).expect("read the file");
        assert_eq!(kept, b"kept", "{run}");
        assert_eq!(
            fs::read(theirs.join("data")).expect("read the file"),
            b"theirs"
        );
        succeeded(&scratch.run(&plan, &as_the_user(&["--yes"])), false);
    }
}
