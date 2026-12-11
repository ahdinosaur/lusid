//! A worker on a listed machine: one that holds a list of the kinds of
//! change it takes at `/etc/lusid/list.toml`. Each test runs the worker
//! behind an overlay over this machine's `/etc` ([`Listed`]), so the
//! worker reads the one file it reads on any machine.
//!
//! The machine's entry in `lusid.toml` may say two things of the list,
//! which the worker is handed as `--listed` and `--kinds`: the tests at
//! the end hold what each does to a run.

use std::path::Path;

use serde_json::{Value, json};

use crate::harness::{Listed, Run, Say};

/// Two files under the target, `first` and then `second`, which requires
/// it: two resource epochs.
fn two_files(target: &Path) -> String {
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "first"
    params:
      state: "present"
      path: "{target}/first"
  - module: "@resource/file"
    id: "second"
    params:
      state: "present"
      path: "{target}/second"
    requires: ["first"]
"#
    )
}

/// A list of each of `kinds`: a key and its change.
fn list_of(kinds: &[(String, &str)]) -> String {
    let mut text = String::from("version = 1\n");
    for (key, change) in kinds {
        text.push_str(&format!(
            "\n[[kind]]\nkey = \"{key}\"\nchange = \"{change}\"\n"
        ));
    }
    text
}

/// A list that allows no change.
const ALLOWS_NOTHING: &str = "version = 1\n";

/// The key of the file `name` under the target.
fn file_key(target: &Path, name: &str) -> String {
    format!("file:{}/{name}", target.display())
}

/// The error of a run its machine's list refused: the run exited 5, and
/// its final event is a failure of the kind `OffTheList`.
fn refused(run: &Run) -> &Value {
    assert_eq!(run.code, Some(5), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "OffTheList", "{run}");
    error
}

/// A change off the list, as the final event holds it.
fn added(key: &str) -> Value {
    json!({ "Change": { "key": key, "kind": "Added" } })
}

fn holds_nothing(listed: &Listed, run: &Run) {
    let held = listed.scratch.target_holds();
    assert_eq!(held, [] as [&str; 0], "{run}");
}

#[test]
fn a_refused_run_s_final_event_has_the_error_off_the_list_with_each_change_off_the_list_and_the_worker_exits_5()
 {
    let listed = Listed::with_list(ALLOWS_NOTHING);
    let target = listed.target();
    let run = listed.run(&two_files(&target), &["--yes"]);

    let error = refused(&run);
    assert_eq!(error["check"], json!({ "Whole": {} }), "{run}");
    let (first, second) = (file_key(&target, "first"), file_key(&target, "second"));
    assert_eq!(
        error["off"],
        json!([added(&first), added(&second)]),
        "{run}"
    );
    let message = error["message"].as_str().expect("the error's message");
    for named in [
        "/etc/lusid/list.toml",
        &format!("{first} would be added"),
        &format!("{second} would be added"),
        "nothing was removed and no operation was run",
    ] {
        assert!(message.contains(named), "{named}: {run}");
    }
    assert_eq!(run.events_named("OperationApplyStart").len(), 0, "{run}");
    holds_nothing(&listed, &run);
}

#[test]
fn an_apply_under_yes_is_refused_as_one_held_to_a_change_set_is() {
    let listed = Listed::new();
    let target = listed.target();
    let plan = two_files(&target);
    // The list holds the first file's change alone.
    listed.write_list(&list_of(&[(file_key(&target, "first"), "added")]));

    let preview = listed.run(&plan, &["--preview"]);
    let change_set = preview.events_named("ChangeSet")[0].clone();
    let kept = listed.scratch.dir.path().join("change-set.json");
    std::fs::write(&kept, change_set.to_string()).expect("keep the change set");

    let off = json!([added(&file_key(&target, "second"))]);
    let held = listed.run(&plan, &["--change-set", &kept.display().to_string()]);
    assert_eq!(refused(&held)["off"], off, "{held}");
    assert_eq!(
        held.events_named("ResourceStatesNodeStart").len(),
        0,
        "{held}"
    );
    holds_nothing(&listed, &held);

    let yes = listed.run(&plan, &["--yes"]);
    assert_eq!(refused(&yes)["off"], off, "{yes}");
    assert_eq!(refused(&yes)["check"], refused(&held)["check"], "{yes}");
    holds_nothing(&listed, &yes);
}

#[test]
fn an_apply_with_no_change_set_probes_every_atom_it_covers_before_its_first_ask_about_a_change_and_before_its_first_operation()
 {
    let listed = Listed::new();
    let target = listed.target();
    let plan = two_files(&target);
    let write = |kinds: &[(String, &str)]| listed.write_list(&list_of(kinds));

    // The second file is in the second epoch, which an apply with no
    // change set probes only after the first epoch's operations. Here
    // its change refuses the run before anybody is asked about the
    // first epoch: so it was probed before the first ask.
    write(&[(file_key(&target, "first"), "added")]);
    for args in [&["--answers"][..], &["--yes"]] {
        let run = listed.run_with(&plan, args, &[], &[Say::Yes, Say::Yes]);
        let error = refused(&run);
        assert_eq!(error["check"], json!({ "Whole": {} }), "{args:?}: {run}");
        let off = json!([added(&file_key(&target, "second"))]);
        assert_eq!(error["off"], off, "{args:?}: {run}");
        assert_eq!(run.events_named("EpochReady").len(), 0, "{args:?}: {run}");
        assert_eq!(run.events_named("OperationApplyStart").len(), 0, "{run}");
        holds_nothing(&listed, &run);
    }

    // With both on the list the apply runs, asked an epoch at a time as
    // on any machine. The first pass sends no event: each atom's probe
    // starts once in the stream.
    write(&[
        (file_key(&target, "first"), "added"),
        (file_key(&target, "second"), "added"),
    ]);
    let run = listed.run_with(&plan, &["--answers"], &[], &[Say::Yes, Say::Yes]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(run.events_named("EpochReady").len(), 2, "{run}");
    assert_eq!(
        run.events_named("ResourceStatesNodeStart").len(),
        2,
        "{run}"
    );
    assert_eq!(listed.scratch.target_holds(), ["first", "second"], "{run}");
}

#[test]
fn a_machine_with_no_list_runs_as_before() {
    let listed = Listed::new();
    let target = listed.target();
    let plan = two_files(&target);

    let preview = listed.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let run = listed.run(&plan, &["--yes"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(listed.scratch.target_holds(), ["first", "second"], "{run}");
}

#[test]
fn no_argument_of_the_worker_s_but_the_offline_one_and_no_word_of_the_sender_s_keeps_the_list_unread_or_names_another_file()
 {
    let listed = Listed::with_list(ALLOWS_NOTHING);
    let target = listed.target();
    let plan = two_files(&target);
    // A list elsewhere that allows everything, which nothing reads.
    let elsewhere = listed.scratch.dir.path().join("list.toml");
    let allows_both = list_of(&[
        (file_key(&target, "first"), "added"),
        (file_key(&target, "second"), "added"),
    ]);
    std::fs::write(&elsewhere, allows_both).expect("write the other list");
    let elsewhere = elsewhere.display().to_string();

    let yes = [Say::Yes, Say::Yes, Say::Yes];
    let named_elsewhere = [
        ("LUSID_LIST", elsewhere.as_str()),
        ("LUSID_LIST_PATH", elsewhere.as_str()),
        (
            "XDG_CONFIG_HOME",
            listed.scratch.dir.path().to_str().expect("a path"),
        ),
    ];
    for (args, env) in [
        (&["--yes"][..], &[][..]),
        (&["--preview"], &[]),
        (&["--answers"], &[]),
        (&["--yes", "--select", "second"], &[]),
        (&["--yes"], &named_elsewhere),
    ] {
        let run = listed.run_with(&plan, args, env, &yes);
        refused(&run);
        assert_eq!(run.events_named("OperationApplyStart").len(), 0, "{run}");
        holds_nothing(&listed, &run);
    }

    // No argument names a list: the worker takes none of these words.
    for word in ["--list", "--list-file", "--no-list"] {
        let (code, stdout) = listed.run_refused(&plan, &["--yes", word, &elsewhere]);
        assert_eq!(code, Some(2), "{word}");
        assert_eq!(stdout, "", "{word}");
        assert_eq!(listed.scratch.target_holds(), [] as [&str; 0], "{word}");
    }
}

#[test]
fn an_offline_run_applies_the_whole_description_with_a_list_in_place_unread() {
    // One list that allows nothing, and one that is no list at all: a
    // worker told its machine is not booted reads neither.
    for list in [ALLOWS_NOTHING, "this is no list\n"] {
        let listed = Listed::with_list(list);
        let target = listed.target();
        let run = listed.run(&two_files(&target), &["--offline", "--yes"]);
        assert_eq!(run.code, Some(0), "{run}");
        assert_eq!(listed.scratch.target_holds(), ["first", "second"], "{run}");
    }
}

#[test]
fn a_list_that_cannot_be_read_or_is_no_list_refuses_every_run_before_any_probe_and_is_never_read_as_no_list()
 {
    let no_list =
        || Listed::with_list("version = 1\n[[kind]]\nkey = \"file:/etc/*\"\nchange = \"added\"\n");
    for (listed, named) in [
        (no_list(), "is no list"),
        (Listed::with_list(""), "is no list"),
        (Listed::with_a_list_that_cannot_be_read(), "cannot be read"),
    ] {
        let target = listed.target();
        let plan = two_files(&target);
        for args in [
            &["--yes"][..],
            &["--preview"],
            &["--answers"],
            &["--parse-only"],
        ] {
            let run = listed.run(&plan, args);
            assert_eq!(run.code, Some(2), "{args:?}: {run}");
            let ended = run.events.last().expect("a final event");
            let error = &ended["RunEnded"]["Failed"]["error"];
            assert_eq!(error["kind"], "Environment", "{args:?}: {run}");
            let message = error["message"].as_str().expect("the error's message");
            assert!(message.contains("/etc/lusid/list.toml"), "{args:?}: {run}");
            assert!(message.contains(named), "{named}, {args:?}: {run}");
            let probes = run.events_named("ResourceStatesNodeStart").len();
            assert_eq!(probes, 0, "{args:?}: {run}");
            holds_nothing(&listed, &run);
        }
    }
}

#[test]
fn a_preview_of_a_listed_machine_with_a_change_off_the_list_sends_its_change_set_and_then_ends_as_the_apply_would()
 {
    let listed = Listed::with_list(ALLOWS_NOTHING);
    let target = listed.target();
    let plan = two_files(&target);

    let preview = listed.run(&plan, &["--preview"]);
    let error = refused(&preview);
    assert_eq!(preview.events_named("ChangeSet").len(), 1, "{preview}");
    let before_last = &preview.events[preview.events.len() - 2];
    assert!(before_last.get("ChangeSet").is_some(), "{preview}");
    let answers = before_last["ChangeSet"]["answers"]
        .as_array()
        .expect("answers");
    assert_eq!(answers.len(), 2, "{preview}");

    let apply = listed.run(&plan, &["--yes"]);
    assert_eq!(refused(&apply)["off"], error["off"], "{apply}");
    assert_eq!(refused(&apply)["check"], error["check"], "{apply}");
    holds_nothing(&listed, &apply);
}

#[test]
fn a_directory_change_at_a_directory_above_the_list_s_file_refuses_the_run_whatever_the_list_holds()
{
    // The list holds every change at each of the directory's keys.
    let every = |key: &str| ["added", "modified", "removed"].map(|change| (key.to_owned(), change));
    let kinds = [
        every("directory:/etc/lusid"),
        every("directory.mode:/etc/lusid"),
    ]
    .concat();
    let listed = Listed::with_list(&list_of(&kinds));
    // A mode the plan does not want, whatever the test's umask is.
    use std::os::unix::fs::PermissionsExt as _;
    let above = listed.scratch.dir.path().join("etc-upper/lusid");
    std::fs::set_permissions(&above, std::fs::Permissions::from_mode(0o755))
        .expect("set the mode of the scratch /etc/lusid");
    let plan = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "above"
    params:
      state: "present"
      path: "/etc/lusid"
      mode: 0o700
"#;
    for args in [&["--yes"][..], &["--preview"]] {
        let run = listed.run(plan, args);
        let error = refused(&run);
        let off = json!([{ "ListFile": { "key": "directory.mode:/etc/lusid" } }]);
        assert_eq!(error["off"], off, "{args:?}: {run}");
        assert_eq!(run.events_named("OperationApplyStart").len(), 0, "{run}");
    }
    let mode = std::fs::metadata(&above).expect("the scratch /etc/lusid");
    assert_eq!(
        mode.permissions().mode() & 0o777,
        0o755,
        "the mode was changed"
    );
}

#[test]
fn a_command_atom_refuses_the_run_whatever_the_list_holds_and_its_is_installed_is_not_run() {
    let scratch = Listed::new();
    let target = scratch.target();
    let target = target.display();
    let plan = format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "seed"
    params:
      status: "install"
      install: "touch {target}/ran"
      is_installed: "touch {target}/probed"
"#
    );
    // The command's key, from a preview of a machine with no list.
    let unlisted = scratch.run(&plan, &["--preview"]);
    assert_eq!(unlisted.code, Some(0), "{unlisted}");
    let key = unlisted.events_named("ChangeSet")[0]["answers"][0]["atom"]
        .as_str()
        .expect("the command's key")
        .to_owned();
    assert!(key.starts_with("command:"), "{unlisted}");
    assert_eq!(scratch.scratch.target_holds(), ["probed"], "{unlisted}");

    let every = ["added", "modified", "removed"].map(|change| (key.clone(), change));
    let listed = Listed::with_list(&list_of(&every));
    let plan = plan.replace(&target.to_string(), &listed.target().display().to_string());
    for args in [&["--yes"][..], &["--preview"], &["--answers"]] {
        let run = listed.run(&plan, args);
        let error = refused(&run);
        let off = error["off"].as_array().expect("what is off the list");
        assert_eq!(off.len(), 1, "{args:?}: {run}");
        let named = off[0]["Command"]["key"].as_str().expect("a command");
        assert!(named.starts_with("command:"), "{args:?}: {run}");
        assert_eq!(run.events_named("ChangeSet").len(), 0, "{args:?}: {run}");
        assert_eq!(
            run.events_named("ResourceStatesNodeStart").len(),
            0,
            "{run}"
        );
        // Neither the probe's words nor the install's ran.
        holds_nothing(&listed, &run);
    }
}

/// The word after `--kinds`: each of `kinds`, a key and its change.
fn kinds_of(kinds: &[(String, &str)]) -> String {
    let kinds: Vec<Value> = kinds
        .iter()
        .map(|(key, change)| json!({ "key": key, "change": change }))
        .collect();
    Value::from(kinds).to_string()
}

/// A run that ended before any probe as failed with the kind
/// `Environment`, exit 2: the message of its error.
fn refused_as_it_started(run: &Run) -> &str {
    assert_eq!(run.code, Some(2), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Environment", "{run}");
    assert_eq!(
        run.events_named("ResourceStatesNodeStart").len(),
        0,
        "{run}"
    );
    assert_eq!(run.events_named("OperationApplyStart").len(), 0, "{run}");
    error["message"].as_str().expect("the error's message")
}

#[test]
fn a_change_the_machine_s_list_allows_and_the_entry_does_not_refuses_the_run_by_the_change_s_name()
{
    let listed = Listed::new();
    let target = listed.target();
    let plan = two_files(&target);
    let (first, second) = (file_key(&target, "first"), file_key(&target, "second"));
    // The machine's list allows both files, and the entry the first.
    listed.write_list(&list_of(&[
        (first.clone(), "added"),
        (second.clone(), "added"),
    ]));
    let kinds = kinds_of(&[(first, "added")]);

    for args in [&["--yes"][..], &["--preview"], &["--answers"]] {
        let run = listed.run(&plan, &[args, &["--kinds", &kinds]].concat());
        let error = refused(&run);
        assert_eq!(error["check"], json!({ "Whole": {} }), "{run}");
        assert_eq!(error["off"], json!([added(&second)]), "{run}");
        let message = error["message"].as_str().expect("the error's message");
        for named in [
            &format!("{second} would be added"),
            "which the `kinds` of its entry in `lusid.toml` narrow",
            "/etc/lusid/list.toml",
        ] {
            assert!(message.contains(named), "{named}: {run}");
        }
        assert_eq!(run.events_named("OperationApplyStart").len(), 0, "{run}");
        holds_nothing(&listed, &run);
    }

    // An entry that takes both kinds lets the run through, as the
    // machine's list does.
    let both = kinds_of(&[
        (file_key(&target, "first"), "added"),
        (second.clone(), "added"),
    ]);
    let run = listed.run(&plan, &["--yes", "--kinds", &both]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(listed.scratch.target_holds(), ["first", "second"], "{run}");
}

#[test]
fn a_kind_the_entry_names_and_the_machine_s_list_does_not_is_still_refused() {
    let listed = Listed::new();
    let target = listed.target();
    let plan = two_files(&target);
    let (first, second) = (file_key(&target, "first"), file_key(&target, "second"));
    let both = kinds_of(&[(first.clone(), "added"), (second.clone(), "added")]);

    // The machine's list allows the first file, and the entry names both.
    listed.write_list(&list_of(&[(first.clone(), "added")]));
    for words in [&["--kinds", &both][..], &["--listed", "--kinds", &both]] {
        let run = listed.run(&plan, &[&["--yes"], words].concat());
        assert_eq!(refused(&run)["off"], json!([added(&second)]), "{run}");
        holds_nothing(&listed, &run);
    }

    // Nor does the entry turn a list off that allows nothing.
    listed.write_list(ALLOWS_NOTHING);
    let run = listed.run(&plan, &["--yes", "--kinds", &both]);
    let off = json!([added(&first), added(&second)]);
    assert_eq!(refused(&run)["off"], off, "{run}");
    holds_nothing(&listed, &run);
}

#[test]
fn an_entry_that_says_the_machine_is_listed_on_a_target_with_no_list_is_refused_by_name_with_no_operation_started()
 {
    let listed = Listed::new();
    let target = listed.target();
    let plan = two_files(&target);
    let both = kinds_of(&[
        (file_key(&target, "first"), "added"),
        (file_key(&target, "second"), "added"),
    ]);

    for args in [
        &["--yes"][..],
        &["--preview"],
        &["--answers"],
        &["--parse-only"],
        // The entry's kinds do not stand in for the list that is gone.
        &["--yes", "--kinds", &both],
    ] {
        let run = listed.run(&plan, &[args, &["--listed"]].concat());
        let message = refused_as_it_started(&run);
        for named in ["/etc/lusid/list.toml", "holds no list", "`listed = true`"] {
            assert!(message.contains(named), "{named}, {args:?}: {run}");
        }
        holds_nothing(&listed, &run);
    }

    // With its list in place, the machine runs as its list has it.
    listed.write_list(&list_of(&[
        (file_key(&target, "first"), "added"),
        (file_key(&target, "second"), "added"),
    ]));
    let run = listed.run(&plan, &["--yes", "--listed"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(listed.scratch.target_holds(), ["first", "second"], "{run}");
}

#[test]
fn the_kinds_of_an_entry_hold_a_run_on_a_machine_with_no_list_and_kinds_that_do_not_read_refuse_it()
{
    let listed = Listed::new();
    let target = listed.target();
    let plan = two_files(&target);
    let (first, second) = (file_key(&target, "first"), file_key(&target, "second"));

    let run = listed.run(&plan, &["--yes", "--kinds", &kinds_of(&[(first, "added")])]);
    let error = refused(&run);
    assert_eq!(error["off"], json!([added(&second)]), "{run}");
    let message = error["message"].as_str().expect("the error's message");
    assert!(message.contains("the machine holds no list"), "{run}");
    assert!(message.contains("the entry's `kinds`"), "{run}");
    holds_nothing(&listed, &run);

    for kinds in ["nonsense", r#"[{"key":"file:/etc/*","change":"added"}]"#] {
        let run = listed.run(&plan, &["--yes", "--kinds", kinds]);
        let message = refused_as_it_started(&run);
        assert!(message.contains("`--kinds`"), "{kinds}: {run}");
        holds_nothing(&listed, &run);
    }
}

#[test]
fn an_offline_worker_reads_neither_what_its_entry_says_of_the_list() {
    // A machine with no list, whose entry says it is listed, and kinds
    // that allow nothing, and kinds that do not read: a worker told its
    // machine is not booted reads none of them.
    for words in [
        &["--listed"][..],
        &["--kinds", "[]"],
        &["--listed", "--kinds", "nonsense"],
    ] {
        let listed = Listed::new();
        let target = listed.target();
        let args = [&["--offline", "--yes"], words].concat();
        let run = listed.run(&two_files(&target), &args);
        assert_eq!(run.code, Some(0), "{words:?}: {run}");
        let held = listed.scratch.target_holds();
        assert_eq!(held, ["first", "second"], "{words:?}: {run}");
    }
}
