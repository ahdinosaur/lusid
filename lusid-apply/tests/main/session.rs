//! A worker started with `--session`, as a box that takes sessions alone
//! starts its own under sshd's forced command: nothing of a sender's is on
//! its command line, and it takes each start whole on its stdin. A pipe
//! stands for the session here, which is what sshd gives a command with
//! no terminal.
//!
//! The sessions' directory and the sets' are each a test's door, the
//! first by the worker's environment and the second on its command line,
//! which is the box's own: no word of an opening reaches either.

use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::Path,
};

use serde_json::{Value, json};

use lusid_apply_stdio::STREAM_VERSION;

use crate::harness::{
    Gate, Opening, Scratch, Session, answer_line, asks_for, read_as_far_as, recorded, records,
    records_dir, send, session, sessions_dir, sessions_in, start_session, state_dir, wait_for,
};
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::harness::Listed;

/// A plan of one file under `target`, `made`.
fn one_file(target: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "made"
    params:
      state: "present"
      path: "{}/made"
"#,
        target.display()
    )
}

/// The opening of an apply of [`one_file`] under a yes, with `more` keys
/// in its request.
fn applies_one_file(scratch: &Scratch, more: Value) -> Opening {
    let mut request = asks_for("apply", json!({ "approval": "yes" }));
    for (key, value) in more.as_object().expect("the keys are an object") {
        request[key] = value.clone();
    }
    Opening::asking(&request).plan(&one_file(&scratch.target()))
}

/// Holds that the session `refused` changed nothing in `scratch`: no run
/// began, so no record is kept, nothing the plan manages is there, and
/// no session's directory is left.
fn assert_nothing_changed(scratch: &Scratch, refused: &Session) {
    let dir = scratch.dir.path();
    assert!(scratch.target_holds().is_empty(), "{refused}");
    assert!(!records_dir(dir).exists(), "no record is begun: {refused}");
    assert_eq!(
        sessions_in(dir),
        Vec::<std::path::PathBuf>::new(),
        "{refused}"
    );
}

#[test]
fn a_run_sent_whole_over_a_pipe_applies_a_scratch_plan_with_no_file_of_the_project_on_the_worker_s_side_before_the_session()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    assert!(
        !dir.join("project").exists() && !sessions_dir(dir).exists(),
        "nothing of the project is on the worker's side"
    );

    let ended = session(dir, &applies_one_file(&scratch, json!({})).begins());

    assert_eq!(ended.code, Some(0), "{ended}");
    assert_eq!(scratch.target_holds(), ["made"], "{ended}");
    // The run carries on, with no word for it: after the session's own
    // first line, stdout holds the stream as far as the line that names
    // the run, and the record holds the whole of it.
    let stream = ended.stream();
    assert_eq!(stream.events.len(), 2, "{ended}");
    let name = stream.events[1]["RunStarted"]["run"]
        .as_str()
        .expect("the run's name");
    assert_eq!(
        stream.events[1]["RunStarted"]["plan"], "plan.lusid",
        "{ended}"
    );
    let kept = records(dir);
    assert_eq!(kept.len(), 1, "one record: {kept:?}");
    assert_eq!(kept[0].0, name);
    let run = recorded(dir, ended.code);
    let succeeded = json!({ "RunEnded": { "Succeeded": { "had_changes": true } } });
    assert_eq!(run.events.last(), Some(&succeeded), "{run}");
}

#[test]
fn a_session_that_opens_with_another_version_is_refused_by_name_with_nothing_read_after_and_nothing_changed()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let other = STREAM_VERSION - 1;
    // A whole opening but for its version, so a worker that read on
    // would have its run.
    let request = asks_for("apply", json!({ "approval": "yes" }));
    let opening = Opening::of_version(other)
        .file("request.json", "0600", request.to_string().as_bytes())
        .plan(&one_file(&scratch.target()))
        .begins();

    // The stdin stays open: a worker that waited for its end would not
    // end.
    let mut worker = start_session(dir, &[]);
    send(&mut worker, &opening);
    let held_open = worker.stdin.take();
    let ended = Session::ended(worker);
    drop(held_open);

    let error = ended.refused();
    assert_eq!(error["part"], "Version", "{ended}");
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.contains(&format!("version {other} of the stream")),
        "{ended}"
    );
    assert!(
        message.contains(&format!("speaks version {STREAM_VERSION}")),
        "{ended}"
    );
    assert_nothing_changed(&scratch, &ended);
    assert!(
        !sessions_dir(dir).join("sessions").exists(),
        "no directory is made for a sender of another version: {ended}"
    );
}

#[test]
fn a_session_that_says_its_run_is_offline_is_refused() {
    let scratch = Scratch::new();

    let opening = applies_one_file(&scratch, json!({ "offline": true })).begins();
    let ended = session(scratch.dir.path(), &opening);

    let error = ended.refused();
    assert_eq!(error["part"], "Request", "{ended}");
    let message = error["message"].as_str().expect("a message");
    assert!(message.contains("the key \"offline\""), "{ended}");
    assert_nothing_changed(&scratch, &ended);
}

// Rests on a Listed: a user namespace and a mount namespace with an
// overlay over `/etc`, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_run_sent_over_a_session_to_a_target_with_a_list_is_refused_where_its_change_set_holds_a_change_off_the_list()
 {
    let listed = Listed::with_list("version = 1\n");
    let dir = listed.scratch.dir.path();

    let ended = listed.session(&applies_one_file(&listed.scratch, json!({})).begins());

    assert_eq!(ended.code, Some(5), "{ended}");
    let run = recorded(dir, ended.code);
    let last = run.events.last().expect("a final event");
    let error = &last["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "OffTheList", "{run}");
    let key = format!("file:{}/made", listed.target().display());
    assert_eq!(error["off"][0]["Change"]["key"], key, "{run}");
    assert!(listed.scratch.target_holds().is_empty(), "{run}");

    // The same session to the same target, once its list allows the
    // change, applies it: the list refused the run, and nothing else.
    listed.write_list(&format!(
        "version = 1\n\n[[kind]]\nkey = \"{key}\"\nchange = \"added\"\n"
    ));
    let ended = listed.session(&applies_one_file(&listed.scratch, json!({})).begins());
    assert_eq!(ended.code, Some(0), "{ended}");
    assert_eq!(listed.scratch.target_holds(), ["made"], "{ended}");
}

#[test]
fn a_session_whose_request_holds_a_key_the_worker_does_not_know_or_a_file_s_name_that_is_no_place_under_the_run_s_directory_is_refused_by_name_with_no_file_written_after_it()
 {
    // A key that would name a place on the box, and the key that
    // decrypts the secrets.
    for (key, value) in [
        ("root", json!("/srv/project")),
        ("identity", json!("/root/.ssh/id_ed25519")),
        ("sets", json!("/tmp/sets")),
    ] {
        let scratch = Scratch::new();
        let ended = session(
            scratch.dir.path(),
            &applies_one_file(&scratch, json!({ key: value })).begins(),
        );

        let error = ended.refused();
        assert_eq!(error["part"], "Request", "{ended}");
        let message = error["message"].as_str().expect("a message");
        assert!(message.contains(&format!("the key {key:?}")), "{ended}");
        assert_nothing_changed(&scratch, &ended);
    }

    for name in [
        "../escaped",
        "project/../../../escaped",
        "/tmp/lusid-test-escaped",
        "state/lusid/escaped",
    ] {
        let scratch = Scratch::new();
        let dir = scratch.dir.path();
        let opening = applies_one_file(&scratch, json!({}))
            .file(name, "0644", b"escaped")
            .file("project/after", "0644", b"after")
            .begins();
        let ended = session(dir, &opening);

        let error = ended.refused();
        assert_eq!(error["part"], "Files", "{name}: {ended}");
        let message = error["message"].as_str().expect("a message");
        assert!(message.contains(&format!("{name:?}")), "{name}: {ended}");
        assert_nothing_changed(&scratch, &ended);
        // Nothing of the name's is anywhere the worker could write it.
        for outside in [
            dir.join("escaped"),
            sessions_dir(dir).join("escaped"),
            sessions_dir(dir).join("sessions").join("escaped"),
            state_dir(dir).join("escaped"),
            Path::new("/tmp/lusid-test-escaped").to_path_buf(),
        ] {
            assert!(
                !outside.exists(),
                "{name}: {} was written",
                outside.display()
            );
        }
    }
}

#[test]
fn a_file_sent_with_a_mode_has_that_mode_in_the_run_s_directory_so_a_sourced_script_keeps_its_execute_bit()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let target = scratch.target();
    let plan = format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "script"
    params:
      state: "sourced"
      source: "./files/run.sh"
      path: "{target}/run.sh"
  - module: "@resource/file"
    id: "notes"
    params:
      state: "sourced"
      source: "./files/notes"
      path: "{target}/notes"
"#,
        target = target.display()
    );
    let gate = Gate::new(dir);
    let opening = Opening::asking(&asks_for("apply", json!({ "approval": "yes" })))
        .plan(&plan)
        .file("project/files/run.sh", "0750", b"#!/bin/sh\n")
        .file("project/files/notes", "0640", b"notes\n")
        .begins();

    // Held once the run has named itself, so the run's directory is read
    // while the run stands.
    let mut worker = start_session(dir, &[gate.hold_at("RunStarted")]);
    send(&mut worker, &opening);
    let held = gate.held(&worker);
    let landed = sessions_in(dir);
    assert_eq!(landed.len(), 1, "one session's directory: {landed:?}");
    let mode = |path: &Path| fs::metadata(path).expect("the file is there").mode() & 0o7777;
    assert_eq!(mode(&landed[0].join("project/files/run.sh")), 0o750);
    assert_eq!(mode(&landed[0].join("project/files/notes")), 0o640);
    assert_eq!(mode(&landed[0].join("project/plan.lusid")), 0o644);
    drop(held);
    let ended = Session::ended(worker);

    assert_eq!(ended.code, Some(0), "{ended}");
    assert_eq!(
        mode(&target.join("run.sh")),
        0o750,
        "the script keeps its execute bit"
    );
    assert_eq!(mode(&target.join("notes")), 0o640);
}

#[test]
fn a_session_s_files_land_in_the_directory_the_worker_is_handed_a_session_cut_before_the_line_that_begins_starts_no_run_and_leaves_no_directory_and_the_directory_is_gone_at_the_run_s_end()
 {
    // A session that is cut: before the line that begins, and inside a
    // file.
    let whole = |scratch: &Scratch| applies_one_file(scratch, json!({})).cut();
    for short_by in [0, 5] {
        let scratch = Scratch::new();
        let opening = whole(&scratch);
        let ended = session(scratch.dir.path(), &opening[..opening.len() - short_by]);

        let error = ended.refused();
        assert_eq!(error["part"], "Begin", "{ended}");
        assert_nothing_changed(&scratch, &ended);
    }

    // A run in flight holds its files under the directory the worker was
    // handed, and nowhere else of the scratch directory.
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let gate = Gate::new(dir);
    let mut worker = start_session(dir, &[gate.hold_at("RunStarted")]);
    send(&mut worker, &applies_one_file(&scratch, json!({})).begins());
    let held = gate.held(&worker);
    let landed = sessions_in(dir);
    assert_eq!(landed.len(), 1, "one session's directory: {landed:?}");
    assert!(landed[0].starts_with(sessions_dir(dir)));
    let found = fs::symlink_metadata(&landed[0]).expect("the directory is there");
    assert_eq!(found.mode() & 0o7777, 0o700, "the worker's user's alone");
    assert!(landed[0].join("request.json").is_file());
    assert_eq!(
        fs::read_to_string(landed[0].join("project/plan.lusid")).expect("read the plan"),
        one_file(&scratch.target())
    );
    assert!(!dir.join("project").exists(), "no file lands outside it");

    drop(held);
    let ended = Session::ended(worker);
    assert_eq!(ended.code, Some(0), "{ended}");
    assert_eq!(scratch.target_holds(), ["made"], "{ended}");
    assert!(
        sessions_in(dir).is_empty(),
        "the directory is gone at the run's end"
    );

    // And at the end of a run that failed: its plan does not read.
    let failed = Opening::asking(&asks_for("apply", json!({ "approval": "yes" })))
        .plan("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: 3\n")
        .begins();
    let ended = session(dir, &failed);
    assert_eq!(ended.code, Some(1), "{ended}");
    assert!(sessions_in(dir).is_empty(), "{ended}");
}

#[test]
fn a_session_s_directory_is_gone_at_the_run_s_end_where_a_header_closed_a_directory_of_it_to_its_owner()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    // A directory's header may come after the files in it, and may take
    // the owner's own bits away.
    let mut opening = applies_one_file(&scratch, json!({}))
        .file("project/closed/deeper/file", "0400", b"kept")
        .cut();
    for (name, mode) in [
        ("project/closed/deeper/", "0500"),
        ("project/closed/", "0000"),
    ] {
        opening.extend(format!("{}\n", json!({ "put": name, "mode": mode })).into_bytes());
    }
    opening.extend(b"{\"begin\":true}\n");

    let ended = session(dir, &opening);

    assert_eq!(ended.code, Some(0), "{ended}");
    assert_eq!(scratch.target_holds(), ["made"], "{ended}");
    assert!(sessions_in(dir).is_empty(), "{ended}");
}

#[test]
fn a_worker_refuses_a_directory_for_its_sessions_that_is_not_its_own_alone_and_a_session_s_worker_removes_the_directory_a_killed_worker_left()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let opening = applies_one_file(&scratch, json!({})).begins();

    // Open to other users: refused by name, with nothing made in it and
    // nothing of the session read after its version.
    fs::create_dir(sessions_dir(dir)).expect("make the sessions' directory");
    fs::set_permissions(sessions_dir(dir), fs::Permissions::from_mode(0o755))
        .expect("open the sessions' directory");
    let ended = session(dir, &opening);
    let error = ended.refused();
    assert_eq!(error["part"], "Directory", "{ended}");
    let message = error["message"].as_str().expect("a message");
    assert!(
        message.contains(&sessions_dir(dir).display().to_string())
            && message.contains("is not this worker's own alone")
            && message.contains("its mode is 0755"),
        "{ended}"
    );
    assert_nothing_changed(&scratch, &ended);
    assert!(!sessions_dir(dir).join("sessions").exists(), "{ended}");

    // A worker that is killed while its run stands leaves its directory.
    fs::set_permissions(sessions_dir(dir), fs::Permissions::from_mode(0o700))
        .expect("close the sessions' directory");
    let gate = Gate::new(dir);
    let mut worker = start_session(dir, &[gate.hold_at("RunStarted")]);
    send(&mut worker, &opening);
    let held = gate.held(&worker);
    worker.kill().expect("kill the worker");
    worker.wait().expect("wait on the killed worker");
    drop(held);
    let left = sessions_in(dir);
    assert_eq!(
        left.len(),
        1,
        "a killed worker leaves its directory: {left:?}"
    );
    assert!(left[0].join("project/plan.lusid").is_file());

    // The next session's worker removes it, whatever that session asks:
    // here the listing.
    let ended = session(
        dir,
        &Opening::asking(&json!({ "request": "list" })).begins(),
    );
    assert_eq!(ended.code, Some(0), "{ended}");
    assert!(sessions_in(dir).is_empty(), "{ended}");
}

/// A plan of two files under `target`, `first` and then `second`, which
/// requires it: two resource epochs, and so two asks.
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

/// The opening of a session that follows the run `run`, with `more` keys
/// in its request.
fn follows(run: &str, more: Value) -> Vec<u8> {
    let mut request = json!({ "request": "show", "run": run, "follow": true });
    for (key, value) in more.as_object().expect("the keys are an object") {
        request[key] = value.clone();
    }
    Opening::asking(&request).begins()
}

#[test]
fn an_answer_and_a_cancel_reach_a_run_through_the_session_on_the_starter_s_after_the_line_that_begins_and_by_a_session_that_follows_the_run_and_answers()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let request = asks_for("apply", json!({ "approval": "asked", "answers": true }));
    let opening = Opening::asking(&request)
        .plan(&two_files(&scratch.target()))
        .begins();

    // The starter's session names the run, and stays open: its stdin is
    // the answers' road once the opening is over.
    let mut starter = start_session(dir, &[]);
    send(&mut starter, &opening);
    let (_, _, started) = read_as_far_as(&starter, "RunStarted");
    let run = started["run"].as_str().expect("the run's name").to_owned();

    // The starter reads the ask by a session of its own that follows the
    // run, and answers on the session that started it.
    let mut follower = start_session(dir, &[]);
    send(&mut follower, &follows(&run, json!({})));
    let (_, _, ask) = read_as_far_as(&follower, "EpochReady");
    assert_eq!(ask["resource_epoch"], 0);
    send(&mut starter, answer_line(&ask["token"], "apply").as_bytes());

    // A front end that came later follows the run by a session that
    // answers: each line after its opening is passed onto the run's
    // road. It reads the second ask, and cancels the run there.
    //
    // The ask is read on its own session, never on the starter's
    // follow. The run made its road before its first ask, so the road
    // is there as this session starts, and a session that answers
    // opens the road before it reads the record: this one is attached
    // by the time it has written the second ask. The starter's session
    // closes below, and a run at an ask whose starter has gone, with
    // no other front end attached yet, ends as one that needs
    // approval.
    let mut later = start_session(dir, &[]);
    send(&mut later, &follows(&run, json!({ "answers": true })));
    let (followed, _, _) = read_as_far_as(&later, "EpochReady");
    let second_ask = {
        use std::io::BufRead as _;
        let mut followed = followed;
        crate::harness::within_budget("the run to ask again", move || {
            loop {
                let mut line = String::new();
                let read = followed.read_line(&mut line).expect("read the follow");
                assert_ne!(read, 0, "the follow ended before the second ask");
                let line: Value = serde_json::from_str(&line).expect("a line is JSON");
                if let Some(ask) = line["event"].get("EpochReady") {
                    return ask.clone();
                }
            }
        })
    };
    assert_eq!(second_ask["resource_epoch"], 1);
    send(&mut later, b"{\"action\":\"cancel\"}\n");

    let ended = Session::ended(starter);
    assert_eq!(ended.code, Some(130), "{ended}");
    let recorded = recorded(dir, ended.code);
    let last = recorded.events.last().expect("a final event");
    assert_eq!(last["RunEnded"]["Aborted"]["by"], "Cancel", "{recorded}");
    assert_eq!(
        scratch.target_holds(),
        ["first"],
        "the yes on the starter's session applied the first epoch, and the cancel stopped the run before the second: {recorded}"
    );
    for front_end in [follower, later] {
        let (code, _, stderr) = wait_for(front_end);
        assert_eq!(code, Some(0), "{stderr}");
    }
}

#[test]
fn the_listing_and_a_record_are_read_through_a_session_whose_request_is_a_read_and_a_run_is_canceled_by_one()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let ended = session(dir, &applies_one_file(&scratch, json!({})).begins());
    assert_eq!(ended.code, Some(0), "{ended}");
    let kept = records(dir);
    let (run, record) = (&kept[0].0, &kept[0].1);

    // The listing: after the session's first line, the one line a worker
    // told `--list-runs` writes.
    let listing = session(
        dir,
        &Opening::asking(&json!({ "request": "list" })).begins(),
    );
    assert_eq!(listing.code, Some(0), "{listing}");
    let listed: Value = serde_json::from_str(&listing.stdout).expect("the listing is JSON");
    assert_eq!(listed["runs"][0]["run"], run.as_str(), "{listing}");
    assert_eq!(listing.stdout.lines().count(), 1, "{listing}");

    // A record: its lines, as the run wrote them.
    let shown = session(
        dir,
        &Opening::asking(&json!({ "request": "show", "run": run })).begins(),
    );
    assert_eq!(shown.code, Some(0), "{shown}");
    assert_eq!(&shown.stdout, record, "{shown}");

    // A part of it, from a point: the version, then the lines from
    // there.
    let part = session(
        dir,
        &Opening::asking(&json!({ "request": "show", "run": run, "from": 2 })).begins(),
    );
    assert_eq!(part.code, Some(0), "{part}");
    let lines: Vec<&str> = record.lines().collect();
    let expected = [&lines[..1], &lines[2..]].concat().join("\n") + "\n";
    assert_eq!(part.stdout, expected, "{part}");

    // A run this machine keeps no record of is refused as with no
    // session, and so is the cancel of a run that is over.
    let missing = "20200101-000000-000-apply";
    let no_record = session(
        dir,
        &Opening::asking(&json!({ "request": "show", "run": missing })).begins(),
    );
    assert_eq!(no_record.code, Some(5), "{no_record}");
    assert_eq!(no_record.stdout, "", "{no_record}");
    let over = session(
        dir,
        &Opening::asking(&json!({ "request": "cancel", "run": run })).begins(),
    );
    assert_eq!(over.code, Some(7), "{over}");

    // A read sends no file, and one that does is refused.
    let with_a_file = Opening::asking(&json!({ "request": "list" }))
        .plan(&one_file(&scratch.target()))
        .begins();
    let refused = session(dir, &with_a_file);
    assert_eq!(refused.refused()["part"], "Files", "{refused}");
    assert!(sessions_in(dir).is_empty(), "{refused}");
}

#[test]
fn a_cancel_sent_as_a_session_of_its_own_stops_a_run_in_flight() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let gate = Gate::new(dir);
    let opening = Opening::asking(&asks_for("apply", json!({ "approval": "yes" })))
        .plan(&two_files(&scratch.target()))
        .begins();
    // Held once the plan is read: the run's road is there by then, and
    // nothing of the plan is probed yet.
    let mut starter = start_session(dir, &[gate.hold_at("PipelineInfo")]);
    send(&mut starter, &opening);
    let held = gate.held(&starter);
    let run = records(dir)[0].0.clone();

    let cancel = session(
        dir,
        &Opening::asking(&json!({ "request": "cancel", "run": run })).begins(),
    );
    assert_eq!(cancel.code, Some(0), "{cancel}");
    assert_eq!(
        cancel.stdout, "",
        "a cancel writes nothing after the version: {cancel}"
    );
    drop(held);

    let ended = Session::ended(starter);
    assert_eq!(ended.code, Some(130), "{ended}");
    assert!(scratch.target_holds().is_empty(), "{ended}");
}

#[test]
fn a_worker_started_with_session_takes_no_word_of_a_run_on_its_command_line() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    for args in [
        &["--offline"][..],
        &["--root", "/srv/project"],
        &["--yes"],
        &["--list-runs"],
        &["--carry-on"],
        &["--identity", "/root/.ssh/id_ed25519"],
    ] {
        let (code, stdout, _) = crate::harness::read_with(dir, &[&["--session"], args].concat());
        assert_eq!(code, Some(2), "{args:?}");
        assert_eq!(
            stdout, "",
            "{args:?}: a command line that does not read writes no stream"
        );
    }
}
