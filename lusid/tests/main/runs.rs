//! `lusid runs <machine>` lists the runs a machine keeps a record of, and
//! `lusid runs <machine> <run>` shows one of them from its record. The
//! scratch project's machine is this one, so its records are in the
//! project's temp dir.

use std::fs;

use lusid_apply_stdio::{AppUpdate, RunEnding, RunErrorKind, RunKind, Runs};

use crate::harness::{
    FAILING_PROBE_PLAN, MACHINE, PLAN_NAME, Run, ScratchProject, directory_plan, ending,
    final_line, lines,
};

/// A plan that does not read: its `setup` is no function.
const PLAN_WITH_A_MISTAKE: &str = "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: 3\n";

/// The name of the one run `project` keeps a record of.
fn only_run(project: &ScratchProject) -> String {
    let mut records = project.records();
    assert_eq!(records.len(), 1, "one run leaves one record");
    records.remove(0).0
}

/// The row of `listing`'s table that names `run`. Panics unless one does.
fn row<'run>(listing: &'run Run, run: &str) -> &'run str {
    let rows: Vec<&str> = listing
        .stdout
        .lines()
        .filter(|line| line.contains(run))
        .collect();
    assert_eq!(rows.len(), 1, "one row names {run}: {listing}");
    rows[0]
}

#[test]
fn after_an_apply_runs_lists_the_run_with_how_it_ended_and_a_run_that_failed_as_failed_with_its_kind()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let apply = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let applied = only_run(&project);
    project.write_plan(PLAN_WITH_A_MISTAKE);
    let preview = project.lusid(&["preview", MACHINE]);
    assert_eq!(preview.code, Some(1), "{preview}");
    let failed = project.records().remove(1).0;

    let listing = project.lusid(&["runs", MACHINE]);

    assert_eq!(listing.code, Some(0), "{listing}");
    let applied_row = row(&listing, &applied);
    assert!(applied_row.contains("apply"), "{listing}");
    assert!(applied_row.contains(PLAN_NAME), "{listing}");
    assert!(
        applied_row.contains("succeeded: changes applied"),
        "{listing}"
    );
    let failed_row = row(&listing, &failed);
    assert!(failed_row.contains("preview"), "{listing}");
    assert!(failed_row.contains("failed (plan)"), "{listing}");
    // Newest first: the preview began after the apply.
    let at = |run: &str| listing.stdout.find(run).expect("the run is listed");
    assert!(at(&failed) < at(&applied), "{listing}");
    // A listing is no run: it kept no record of its own.
    assert_eq!(project.records().len(), 2, "{listing}");
}

#[test]
fn runs_under_json_is_one_document_that_holds_each_run_s_name_what_it_was_when_it_began_and_how_it_ended()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let apply = project.lusid(&["apply", MACHINE, "--yes", "--json"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let applied = only_run(&project);
    project.write_plan(PLAN_WITH_A_MISTAKE);
    let preview = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(preview.code, Some(1), "{preview}");

    let listing = project.lusid(&["runs", MACHINE, "--json"]);

    assert_eq!(listing.code, Some(0), "{listing}");
    assert_eq!(listing.stdout.matches('\n').count(), 1, "{listing}");
    let runs: Runs = serde_json::from_str(&listing.stdout)
        .unwrap_or_else(|error| panic!("the listing is one JSON document ({error}): {listing}"));
    let [failed, succeeded] = &runs.runs[..] else {
        panic!("two runs are listed, newest first: {listing}");
    };

    // Each row is what its run's stream said: the first line's time, the
    // second line's payload, and the final event with its time.
    for (row, live) in [(succeeded, &apply), (failed, &preview)] {
        let live_lines = lines(live);
        let (first, last) = (&live_lines[0], &live_lines[live_lines.len() - 1]);
        let AppUpdate::RunStarted(start) = &live_lines[1].event else {
            panic!("the second line says what the run is: {live}");
        };
        assert_eq!(row.run, start.run, "{listing}");
        assert_eq!(row.began, Some(first.at), "{listing}");
        assert_eq!(row.started.as_ref(), Some(start), "{listing}");
        let ended = row.ended.as_ref().expect("the run ended");
        assert_eq!(ended.at, last.at, "{listing}");
        assert_eq!(ended.ending, ending(live), "{listing}");
        assert_eq!(row.unread, None, "{listing}");
    }
    assert_eq!(succeeded.run.to_string(), applied, "{listing}");
    let started = succeeded.started.as_ref().expect("checked above");
    assert_eq!(
        (started.kind, started.plan.as_str()),
        (RunKind::Apply, PLAN_NAME)
    );
    assert_eq!(failed.run.kind(), RunKind::Preview, "{listing}");
    let ended = failed.ended.as_ref().expect("checked above");
    assert!(
        matches!(
            &ended.ending,
            RunEnding::Failed { error } if matches!(error.kind, RunErrorKind::Plan { .. })
        ),
        "{listing}"
    );
}

#[test]
fn runs_of_one_run_under_json_writes_the_lines_the_live_run_wrote_byte_for_byte() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let apply = project.lusid(&["apply", MACHINE, "--yes", "--json"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let applied = only_run(&project);
    // A run that failed, whose live `lusid` exited 1.
    project.write_plan(FAILING_PROBE_PLAN);
    let preview = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(preview.code, Some(1), "{preview}");
    let failed = project.records().remove(1).0;

    for (run, live) in [(&applied, &apply), (&failed, &preview)] {
        let shown = project.lusid(&["runs", MACHINE, run, "--json"]);

        // The read is what succeeded or failed: it exits 0 for a run that
        // failed, whose final event says so.
        assert_eq!(shown.code, Some(0), "{shown}");
        assert_eq!(shown.stdout, live.stdout, "{shown}");
    }
    assert_eq!(project.records().len(), 2, "a read kept a record");
}

#[test]
fn runs_of_one_run_ends_with_the_line_the_live_run_s_plain_log_ended_with() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let apply = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let applied = only_run(&project);
    project.write_plan(FAILING_PROBE_PLAN);
    let preview = project.lusid(&["preview", MACHINE]);
    assert_eq!(preview.code, Some(1), "{preview}");
    let failed = project.records().remove(1).0;

    for (run, live) in [(&applied, &apply), (&failed, &preview)] {
        let shown = project.lusid(&["runs", MACHINE, run]);

        assert_eq!(shown.code, Some(0), "{shown}");
        assert_eq!(final_line(&shown), final_line(live), "{shown}");
        assert_eq!(
            shown.stderr.lines().last(),
            Some(final_line(live)),
            "{shown}"
        );
        // The plain log is on stderr, as a live run's is.
        assert_eq!(shown.stdout, "", "{shown}");
    }
    assert_eq!(final_line(&apply), "run succeeded: 1 change(s)", "{apply}");
    assert!(
        final_line(&preview).starts_with("run failed (probe): "),
        "{preview}"
    );
}

#[test]
fn a_run_name_with_no_record_is_refused_by_that_name() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let apply = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let none = "20200101-000000-000-apply";

    for args in [
        vec!["runs", MACHINE, none],
        vec!["runs", MACHINE, none, "--json"],
    ] {
        let shown = project.lusid(&args);

        assert_eq!(shown.code, Some(1), "{shown}");
        assert_eq!(shown.stdout, "", "{shown}");
        assert!(
            shown.stderr.contains(&format!(
                "machine \"{MACHINE}\" keeps no record of the run {none}"
            )),
            "{shown}"
        );
        // Nothing was shown, so no line says how a run ended.
        assert!(
            !shown.stderr.lines().any(|line| line.starts_with("run ")),
            "{shown}"
        );
    }
}

#[test]
fn a_text_that_is_no_run_s_name_is_refused_before_any_worker_starts() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    for text in ["../x", "/etc/passwd", "20200101-000000-000-apply/../x"] {
        let shown = project.lusid(&["runs", MACHINE, text]);

        assert_eq!(shown.code, Some(2), "{shown}");
        assert_eq!(shown.stdout, "", "{shown}");
        assert!(shown.stderr.contains("is no run's name"), "{shown}");
    }
    // No worker was staged: the cache a local start writes it to is empty.
    let staged = fs::read_dir(project.cache())
        .expect("read the cache")
        .count();
    assert_eq!(staged, 0, "a worker was staged");
}

#[test]
fn a_record_with_no_final_event_that_no_worker_holds_is_listed_as_a_run_that_did_not_end_and_shown_as_far_as_it_goes()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let apply = project.lusid(&["apply", MACHINE, "--yes", "--json"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let applied = only_run(&project);
    // The record of a run that was killed before its final event: the
    // apply's, with its last line torn part way.
    let killed = "20991231-235959-000-apply";
    let (whole, last) = apply
        .stdout
        .trim_end()
        .rsplit_once('\n')
        .expect("the stream has lines");
    let torn = &last[..last.len() / 2];
    project.write_record(killed, &format!("{whole}\n{torn}"));

    let listing = project.lusid(&["runs", MACHINE]);

    assert_eq!(listing.code, Some(0), "{listing}");
    // No worker holds the record, so its run is not in flight: it did not
    // end.
    assert!(row(&listing, killed).contains("did not end"), "{listing}");
    assert!(
        row(&listing, &applied).contains("succeeded: changes applied"),
        "{listing}"
    );

    // It is shown as far as its last whole line, and says it has not
    // ended, and the read succeeded.
    let shown = project.lusid(&["runs", MACHINE, killed]);

    assert_eq!(shown.code, Some(0), "{shown}");
    assert_eq!(
        final_line(&shown),
        "run not ended: its record holds no final event",
        "{shown}"
    );
    let shown = project.lusid(&["runs", MACHINE, killed, "--json"]);
    assert_eq!(shown.code, Some(0), "{shown}");
    assert_eq!(shown.stdout, format!("{whole}\n"), "{shown}");
}
