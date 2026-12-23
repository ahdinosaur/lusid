//! The worker's reading mode: `--list-runs` and `--show-run` read the
//! records of the runs in the scratch directory, and run no plan.

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::fs;
use std::path::Path;

use lusid_apply_stdio::Runs;
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use lusid_apply_stdio::{RunEnding, RunErrorKind, RunKind};

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::harness::records;
use crate::harness::{Scratch, read_with, records_dir};

/// A plan that holds the directory `dir` under `target` present.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn directory_plan(target: &Path) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/directory"
    id: "dir"
    params:
      state: "present"
      path: "{}/dir"
"#,
        target.display()
    )
}

/// A plan that does not read: its `setup` is no function.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const PLAN_WITH_A_MISTAKE: &str = "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: 3\n";

/// The listing the worker in `dir` writes. Panics unless it exits 0 with
/// one line on stdout.
fn listing(dir: &Path) -> Runs {
    let (code, stdout, stderr) = read_with(dir, &["--list-runs"]);
    assert_eq!(code, Some(0), "{stdout}\n{stderr}");
    assert_eq!(stdout.matches('\n').count(), 1, "one line: {stdout:?}");
    assert!(stdout.ends_with('\n'), "{stdout:?}");
    serde_json::from_str(&stdout).expect("the listing is one JSON document")
}

// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one.
#[cfg(unix)]
#[test]
fn the_worker_lists_each_run_it_kept_a_record_of_newest_first_with_how_it_ended() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let apply = scratch.run(&directory_plan(&scratch.target()), &["--yes"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let failed = scratch.run(PLAN_WITH_A_MISTAKE, &["--preview"]);
    assert_eq!(failed.code, Some(1), "{failed}");

    let listing = listing(dir);

    // The failed preview began last, so it is listed first.
    let names: Vec<String> = listing.runs.iter().map(|run| run.run.to_string()).collect();
    let mut kept: Vec<String> = records(dir).into_iter().map(|(name, _)| name).collect();
    kept.reverse();
    assert_eq!(names, kept);
    let [preview, applied] = &listing.runs[..] else {
        panic!("two runs are listed: {listing:?}");
    };

    let started = applied.started.as_ref().expect("the apply says what it is");
    assert_eq!(started.kind, RunKind::Apply);
    assert_eq!(started.plan, "plan.lusid");
    let ended = applied.ended.as_ref().expect("the apply ended");
    assert_eq!(ended.ending, RunEnding::Succeeded { had_changes: true });
    let began = applied.began.expect("the apply says when it began");
    assert!(began <= ended.at, "{applied:?}");

    assert_eq!(preview.run.kind(), RunKind::Preview);
    let ended = preview.ended.as_ref().expect("the preview ended");
    assert!(
        matches!(
            &ended.ending,
            RunEnding::Failed { error } if matches!(error.kind, RunErrorKind::Plan { .. })
        ),
        "{preview:?}"
    );

    // A read is no run: it left no record of its own.
    assert_eq!(records(dir).len(), 2);
}

#[test]
fn the_worker_lists_no_run_where_none_was_kept_and_makes_no_directory_for_it() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();

    let listing = listing(dir);

    assert_eq!(listing, Runs { runs: Vec::new() });
    assert!(
        !records_dir(dir).exists(),
        "a read made the records' directory"
    );
}

// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one.
#[cfg(unix)]
#[test]
fn the_worker_shows_a_run_s_record_as_the_bytes_its_run_wrote_and_refuses_a_run_with_no_record_by_name()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let apply = scratch.run(&directory_plan(&scratch.target()), &["--yes"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let (name, record) = records(dir).remove(0);

    let (code, stdout, stderr) = read_with(dir, &["--show-run", &name]);

    assert_eq!(code, Some(0), "{stderr}");
    assert_eq!(stdout, apply.stdout);
    assert_eq!(stdout, record);

    // A name of the worker's form that no record is kept under.
    let none = "20200101-000000-000-apply";
    let (code, stdout, stderr) = read_with(dir, &["--show-run", none]);

    assert_eq!(code, Some(5), "{stderr}");
    assert_eq!(stdout, "");
    assert!(
        stderr.contains(&format!("no record of the run {none}")),
        "{stderr}"
    );
    assert_eq!(records(dir).len(), 1, "a read kept a record");
}

// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one.
#[cfg(unix)]
#[test]
fn a_run_name_that_is_not_of_the_worker_s_own_form_is_refused_and_no_file_it_would_name_is_read() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let apply = scratch.run(&directory_plan(&scratch.target()), &["--yes"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let (name, _) = records(dir).remove(0);
    let runs = records_dir(dir);

    // A file each name would lead to, were it joined to the records'
    // directory and given a record's suffix: beside the directory, at an
    // absolute path, under the directory, and a record's own by a detour.
    const HELD: &str = "what-no-read-may-show";
    let beside = runs.parent().expect("the records are in a directory");
    fs::write(beside.join("x.jsonl"), HELD).unwrap();
    let elsewhere = dir.join("elsewhere");
    fs::write(dir.join("elsewhere.jsonl"), HELD).unwrap();
    fs::create_dir(runs.join("sub")).unwrap();
    fs::write(runs.join("sub").join(format!("{name}.jsonl")), HELD).unwrap();
    let absolute = elsewhere.to_string_lossy().into_owned();
    let names = [
        "../x".to_owned(),
        absolute,
        format!("sub/{name}"),
        format!("sub/../{name}"),
        format!("./{name}"),
        format!("{name}.jsonl"),
        format!("{name}/"),
        String::new(),
    ];

    for refused in &names {
        // The name as its own argument, and as the flag's own word.
        for args in [
            vec!["--show-run", refused.as_str()],
            vec!["--log", "trace", "--show-run", refused.as_str()],
        ] {
            let (code, stdout, stderr) = read_with(dir, &args);

            assert_eq!(code, Some(2), "{refused:?}: {stdout}\n{stderr}");
            assert_eq!(stdout, "", "{refused:?}");
            assert!(!stderr.contains(HELD), "{refused:?}: {stderr}");
            assert!(stderr.contains("is no run's name"), "{refused:?}: {stderr}");
        }
    }
}

#[test]
fn a_read_takes_no_argument_of_a_run() {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let root = dir.join("project");
    let root = root.to_string_lossy();

    // A follow and a point are of one run's record, and of nothing else.
    let plan = format!("{root}/plan.lusid");
    const RUN: &str = "20200101-000000-000-apply";
    let refused: [&[&str]; 14] = [
        &["--root", &root, "--plan", &plan, "--follow"],
        // A part is of one run's record too, and has an end, which a
        // follow has not before its run's.
        &["--root", &root, "--plan", &plan, "--within", "64"],
        &["--list-runs", "--within", "64"],
        &["--show-run", RUN, "--within", "64", "--follow"],
        &["--show-run", RUN, "--within", "many"],
        &["--list-runs", "--root", &root],
        &["--list-runs", "--yes"],
        &["--list-runs", "--preview"],
        &["--show-run", "20200101-000000-000-apply", "--parse-only"],
        &["--list-runs", "--show-run", "20200101-000000-000-apply"],
        &["--list-runs", "--follow"],
        &["--list-runs", "--from", "3"],
        &["--follow"],
        &["--show-run", "20200101-000000-000-apply", "--from", "three"],
    ];
    for args in refused {
        let (code, stdout, stderr) = read_with(dir, args);

        assert_eq!(code, Some(2), "{args:?}: {stderr}");
        assert_eq!(stdout, "", "{args:?}");
    }
    assert!(!records_dir(dir).exists(), "a refused read kept a record");
}

// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one.
#[cfg(unix)]
#[test]
fn the_worker_shows_a_record_from_a_point_with_its_version_ahead_and_refuses_to_follow_from_past_a_run_s_end()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let apply = scratch.run(&directory_plan(&scratch.target()), &["--yes"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let (name, record) = records(dir).remove(0);
    let lines: Vec<&str> = record.split_inclusive('\n').collect();
    let ended_at = lines.len() - 1;

    // A run that is over is followed as it is shown.
    for flags in [&["--from", "4"][..], &["--from", "4", "--follow"]] {
        let (code, stdout, stderr) = read_with(dir, &[&["--show-run", &name], flags].concat());

        assert_eq!(code, Some(0), "{flags:?}: {stderr}");
        assert_eq!(
            stdout,
            format!("{}{}", lines[0], lines[4..].concat()),
            "{flags:?}"
        );
    }

    // A follow from past the final event has no ending to come to.
    let past = (ended_at + 1).to_string();
    let (code, stdout, stderr) =
        read_with(dir, &["--show-run", &name, "--follow", "--from", &past]);

    assert_eq!(code, Some(2), "{stderr}");
    assert_eq!(stdout, "");
    assert!(
        stderr.contains(&format!(
            "the run {name} ended at line {ended_at}, and its record holds no line {past}"
        )),
        "{stderr}"
    );
}

/// A plan of one command that prints the numbers 1 to `lines`, each on a
/// line of its own.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn printing_plan(lines: u32) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "noisy"
    params:
      status: "install"
      is_installed: "false"
      install: "seq 1 {lines}"
"#
    )
}

/// The bytes a reader is handed of a record do not grow with the record:
/// `--within` writes the version, the lines from the point that are within
/// the bound, and each line that says how the run ended: of this run's,
/// the line of what it carried in and the final event. So a record read a
/// part at a time is moved once.
// Rests on a plan written for a Unix machine, which is a mistake for a
// Windows one: it names a type that is not for Windows, or takes a
// scratch path into its text as Unix spells one.
#[cfg(unix)]
#[test]
fn the_worker_within_a_bound_writes_no_more_of_a_record_of_many_times_the_bound_than_the_bound_and_the_lines_that_say_how_it_ended_and_every_line_once()
 {
    const WITHIN: usize = 16 * 1024;
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let apply = scratch.run(&printing_plan(5000), &["--yes"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let (name, record) = records(dir).remove(0);
    let lines: Vec<&str> = record.split_inclusive('\n').collect();
    let last = lines.len() - 1;
    // What the run carried in is said ahead of anything it reads of the
    // plan, and a part holds the line whatever its window.
    let carried = lines
        .iter()
        .position(|line| line.contains("HandlersCarriedIn"))
        .expect("an apply says what it carried in");
    assert_eq!(carried, 2, "{}", lines[carried]);
    assert!(record.len() > 32 * WITHIN, "{} bytes", record.len());
    let most = lines[0].len() + WITHIN + lines[carried].len() + lines[last].len();

    let within = WITHIN.to_string();
    let (mut from, mut written, mut parts, mut past_carried) = (1, 0, 0, 0);
    while from <= last {
        let point = from.to_string();
        let args = ["--show-run", &name, "--from", &point, "--within", &within];
        let (code, stdout, stderr) = read_with(dir, &args);
        assert_eq!(code, Some(0), "{stderr}");
        assert!(stdout.len() <= most, "{} bytes from {from}", stdout.len());
        let read: Vec<&str> = stdout.split_inclusive('\n').collect();
        assert_eq!(read[0], lines[0], "the version is ahead of every part");
        assert_eq!(read[read.len() - 1], lines[last], "the final event");
        // A part from past the line of what the run carried in holds it
        // ahead of its window.
        let after_the_version = if from > carried {
            assert_eq!(read[1], lines[carried], "from {from}");
            past_carried += 1;
            &read[2..]
        } else {
            &read[1..]
        };
        // What is between them is the window. The part whose window
        // comes to the record's end holds the final event once.
        let window = if from + after_the_version.len() == last + 1 {
            after_the_version
        } else {
            &after_the_version[..after_the_version.len() - 1]
        };
        assert!(!window.is_empty(), "the window moves on from {from}");
        assert_eq!(window, &lines[from..from + window.len()], "from {from}");
        from += window.len();
        written += stdout.len();
        parts += 1;
    }

    assert_eq!(from, last + 1, "every line was in one window");
    assert!(parts > 32, "{parts} parts");
    // The whole record, and for each part the version and the final
    // event once more, and the line of what the run carried in for each
    // part past it.
    let overhead = (parts - 1) * (lines[0].len() + lines[last].len())
        + lines[0].len()
        + past_carried * lines[carried].len();
    assert_eq!(written, record.len() - lines[0].len() + overhead);
}
