//! `lusid runs <machine>` over records a worker wrote with no `lusid`.
//!
//! Each record is a run's that only parses, made by the worker built for
//! the suite, started by hand over the scratch project
//! ([`ScratchProject::parse_by_hand`]). `runs.rs` holds the same command
//! over the records of runs `lusid` started.

use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
};

use lusid_system::Arch;

use crate::harness::{
    MACHINE, ScratchProject, final_line, not_this_machine, this_os, wait_for, within_budget,
};

/// A plan with no item: it names no path, so it is one plan on every
/// system.
const EMPTY_PLAN: &str = "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) => []\n";

/// A project whose worker has kept the record of one parse, and that
/// run's name with its record's text.
fn parsed() -> (ScratchProject, String, String) {
    let project = ScratchProject::new();
    project.write_plan(EMPTY_PLAN);
    let run = project.parse_by_hand();
    let text = fs::read_to_string(project.record_path(&run)).expect("read the parse's record");
    (project, run, text)
}

/// The name of a run that began long after `run` did, of the same kind:
/// for a record a test writes beside the worker's own.
fn later_than(run: &str) -> String {
    format!("2099{}", &run[4..])
}

/// The names of the files in the directory `lusid` unpacks its worker
/// into, in order, and none where no start has made it.
fn unpacked(project: &ScratchProject) -> Vec<String> {
    let entries = match fs::read_dir(project.workers_dir()) {
        Ok(entries) => entries,
        Err(none) if none.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(error) => panic!("read the workers' directory: {error}"),
    };
    let mut names: Vec<String> = entries
        .map(|entry| entry.expect("read the workers' directory").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The workers among `names`, the files of [`unpacked`]: each file named
/// as a worker's, and not the lock one unpacking at a time holds on
/// Windows.
fn workers(names: &[String]) -> Vec<&String> {
    names
        .iter()
        .filter(|name| name.starts_with("lusid-apply"))
        .collect()
}

#[test]
fn runs_lists_the_record_of_a_parse_a_worker_ran_by_hand_and_shows_it_line_for_line() {
    let (project, run, text) = parsed();

    let listing = project.lusid(&["runs", MACHINE]);
    assert_eq!(listing.code, Some(0), "{listing}");
    let rows: Vec<&str> = listing
        .stdout
        .lines()
        .filter(|line| line.contains(&run))
        .collect();
    assert_eq!(rows.len(), 1, "one row names {run}: {listing}");
    assert!(rows[0].contains("succeeded"), "{listing}");

    // Under `--json` the record's lines, byte for byte, and nothing else.
    let shown = project.lusid(&["runs", MACHINE, &run, "--json"]);
    assert_eq!(shown.code, Some(0), "{shown}");
    assert_eq!(shown.stdout, text, "{shown}");

    // The plain log ends on the run's own ending.
    let shown = project.lusid(&["runs", MACHINE, &run, "--no-tui"]);
    assert_eq!(shown.code, Some(0), "{shown}");
    assert!(final_line(&shown).starts_with("run succeeded"), "{shown}");

    // Each start unpacked the one worker this build embeds.
    let names = unpacked(&project);
    assert_eq!(workers(&names).len(), 1, "{names:?}");
}

#[test]
fn a_run_with_no_record_is_refused_by_its_name_and_a_text_that_is_no_run_s_name_before_any_worker_starts()
 {
    let project = ScratchProject::new();
    project.write_plan(EMPTY_PLAN);

    for text in ["../x", "/etc/passwd", "20200101-000000-000-apply/../x"] {
        let shown = project.lusid(&["runs", MACHINE, text]);

        assert_eq!(shown.code, Some(2), "{shown}");
        assert_eq!(shown.stdout, "", "{shown}");
        assert!(shown.stderr.contains("is no run's name"), "{shown}");
    }
    // No worker was unpacked for it.
    assert_eq!(unpacked(&project), Vec::<String>::new());

    // A machine that keeps records, and none of this run.
    project.parse_by_hand();
    let none = "20200101-000000-000-apply";
    for args in [
        vec!["runs", MACHINE, none],
        vec!["runs", MACHINE, none, "--json"],
    ] {
        let shown = project.lusid(&args);

        assert_eq!(shown.code, Some(1), "{shown}");
        assert_eq!(shown.stdout, "", "{shown}");
        let words = format!("machine \"{MACHINE}\" keeps no record of the run {none}");
        assert!(shown.stderr.contains(&words), "{shown}");
        // Nothing was shown, so no line says how a run ended.
        assert!(
            !shown.stderr.lines().any(|line| line.starts_with("run ")),
            "{shown}"
        );
    }
}

/// The hostname is held before the way is taken, so before a worker is
/// unpacked, on every system: a build for Windows says it of an entry
/// whose run it would not start either.
#[test]
fn an_entry_with_no_remote_and_another_hostname_is_refused_by_both_names_before_any_worker_starts()
{
    let project = ScratchProject::new();
    project.write_plan(EMPTY_PLAN);
    project.add_machine("elsewhere", "lusid-test-elsewhere", "");
    // The entry declares this machine's own `arch` and `os`, so the
    // refusal offers this machine's hostname in every build, and the
    // dev VM where a build for Linux has an image of them.
    let refusal = not_this_machine("elsewhere", "lusid-test-elsewhere", Arch::get(), &this_os());

    for args in [
        vec!["runs", "elsewhere"],
        vec!["preview", "elsewhere"],
        vec!["apply", "elsewhere", "--yes"],
    ] {
        let refused = project.lusid(&args);

        assert_eq!(refused.code, Some(1), "{refused}");
        assert_eq!(refused.stdout, "", "{refused}");
        assert!(refused.stderr.contains(&refusal), "{refused}");
    }
    assert_eq!(unpacked(&project), Vec::<String>::new());
    assert!(!project.has_records_dir(), "a worker ran");
}

#[test]
fn following_a_record_with_no_final_event_that_no_run_holds_returns_and_says_the_run_did_not_end() {
    let (project, run, text) = parsed();
    // The record of a run that was ended before its final event: the
    // parse's, with its last line torn part way.
    let killed = later_than(&run);
    let (whole, last) = text
        .trim_end()
        .rsplit_once('\n')
        .expect("the record has lines");
    project.write_record(&killed, &format!("{whole}\n{}", &last[..last.len() / 2]));

    // No worker holds the record, so its run is not in flight: it did
    // not end.
    let listing = project.lusid(&["runs", MACHINE]);
    assert_eq!(listing.code, Some(0), "{listing}");
    let row = |run: &str| listing.stdout.lines().find(|line| line.contains(run));
    assert!(
        row(&killed).is_some_and(|row| row.contains("did not end")),
        "{listing}"
    );
    assert!(
        row(&run).is_some_and(|row| row.contains("succeeded")),
        "{listing}"
    );

    // Following it returns: it is shown as far as its last whole line,
    // and is said not to have ended, by the plain log and by lusid as
    // it exits.
    let did_not_end = format!(
        "the run {killed} of machine \"{MACHINE}\" did not end: its record holds no final \
         event, and no worker holds it"
    );
    let shown = project.lusid(&["runs", MACHINE, &killed]);
    assert_eq!(shown.code, Some(1), "{shown}");
    assert_eq!(
        final_line(&shown),
        "run did not end: its record holds no final event",
        "{shown}"
    );
    assert!(shown.stderr.contains(&did_not_end), "{shown}");
    let shown = project.lusid(&["runs", MACHINE, &killed, "--json"]);
    assert_eq!(shown.code, Some(1), "{shown}");
    assert_eq!(shown.stdout, format!("{whole}\n"), "{shown}");
    assert!(shown.stderr.contains(&did_not_end), "{shown}");
}

/// Two workers at once from one cache: the worker of a `lusid` that
/// follows a run in flight is running when a second `lusid` unpacks its
/// own and starts it. On Windows a running program's file is not
/// written over, so the second start finds the worker there and starts
/// that file.
#[test]
fn a_second_lusid_unpacks_and_starts_its_worker_while_the_worker_of_a_lusid_that_follows_a_run_is_running()
 {
    let (project, run, text) = parsed();
    // A run in flight: the parse's record less its final event, held as
    // a run holds its own.
    let in_flight = later_than(&run);
    let (whole, last) = text
        .trim_end()
        .rsplit_once('\n')
        .expect("the record has lines");
    project.write_record(&in_flight, &format!("{whole}\n"));
    let mut record = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(project.record_path(&in_flight))
        .expect("open the record");
    lusid_apply::hold_as_its_run(&record);

    let mut follower = project.start(&["runs", MACHINE, &in_flight, "--json"], &[]);
    let mut followed = follower.stdout.take().expect("the follower's stdout");
    // It has read the record as far as it goes, so its worker runs.
    let (so_far, mut followed) = within_budget("the follower to read the record", {
        let mut so_far = vec![0; whole.len() + 1];
        move || {
            followed.read_exact(&mut so_far).expect("read the follower");
            (so_far, followed)
        }
    });
    assert_eq!(String::from_utf8_lossy(&so_far), format!("{whole}\n"));

    let listing = project.lusid(&["runs", MACHINE]);
    assert_eq!(listing.code, Some(0), "{listing}");
    let row = listing
        .stdout
        .lines()
        .find(|line| line.contains(&in_flight));
    assert!(
        row.is_some_and(|row| row.contains("in flight")),
        "{listing}"
    );
    // Both started the one worker this build embeds.
    let names = unpacked(&project);
    assert_eq!(workers(&names).len(), 1, "{names:?}");

    // The run ends, and the follower with it, as the run ended.
    record
        .seek(SeekFrom::End(0))
        .expect("seek to the record's end");
    writeln!(record, "{last}").expect("write the final event");
    record.sync_all().expect("sync the record");
    let rest = within_budget("the follower to read the final event", move || {
        let mut rest = String::new();
        followed
            .read_to_string(&mut rest)
            .expect("read the follower");
        rest
    });
    assert_eq!(rest, format!("{last}\n"));
    let ended = wait_for(follower);
    assert_eq!(ended.code, Some(0), "{ended}");
}

/// What only a `lusid` built for Windows does: it holds the directory it
/// unpacks into, and the worker's own file, to its account by an owner
/// and an access list, and writes the worker only where the file does
/// not hold it.
// Rests on a Windows machine's access lists, and on `icacls`, its own
// tool for them.
#[cfg(windows)]
mod on_windows {
    use super::*;

    /// The machine's users' group, as every Windows machine names it: a
    /// well-known SID, of which every account a person signs in to is a
    /// member.
    const USERS: &str = "S-1-5-32-545";

    /// Run `icacls`, Windows's own tool, with `args`. Panics unless it
    /// succeeds.
    fn icacls(args: &[&str]) {
        let owned: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let output = crate::harness::within_budget("icacls", move || {
            std::process::Command::new("icacls")
                .args(&owned)
                .stdin(std::process::Stdio::null())
                .output()
        })
        .expect("start icacls");
        assert!(
            output.status.success(),
            "icacls {args:?}: {}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn a_cached_worker_another_account_could_write_is_refused_by_name_and_so_is_a_cache_directory_one_could()
     {
        // The worker's own file: unpacked by a first start, then given a
        // list that lets every user of the machine write it.
        let (project, _, _) = parsed();
        let listing = project.lusid(&["runs", MACHINE]);
        assert_eq!(listing.code, Some(0), "{listing}");
        let names = unpacked(&project);
        let worker = match workers(&names)[..] {
            [worker] => project.workers_dir().join(worker),
            _ => panic!("one worker was unpacked: {names:?}"),
        };
        let before = fs::read(&worker).expect("read the worker");
        icacls(&[worker.to_str().unwrap(), "/grant", &format!("*{USERS}:M")]);

        let refused = project.lusid(&["runs", MACHINE]);
        assert_eq!(refused.code, Some(1), "{refused}");
        assert_eq!(refused.stdout, "", "{refused}");
        let named = worker.file_name().unwrap().to_str().unwrap();
        for words in [
            "in the cache directory lusid unpacks its worker into",
            named,
            "is not a file that only the account lusid runs as can write",
            USERS,
            "lusid starts no worker from there",
        ] {
            assert!(refused.stderr.contains(words), "{words}: {refused}");
        }
        // It is refused, never replaced.
        assert_eq!(fs::read(&worker).expect("read the worker"), before);

        // The directory: made first, with a list that lets every user
        // write it and what is made in it.
        let project = ScratchProject::new();
        project.write_plan(EMPTY_PLAN);
        let dir = project.workers_dir();
        fs::create_dir_all(&dir).expect("make the workers' directory");
        let grant = format!("*{USERS}:(OI)(CI)M");
        icacls(&[dir.to_str().unwrap(), "/grant", &grant]);

        let refused = project.lusid(&["runs", MACHINE]);
        assert_eq!(refused.code, Some(1), "{refused}");
        assert_eq!(refused.stdout, "", "{refused}");
        for words in [
            "the cache directory lusid unpacks its worker into",
            "is not a directory that only the account lusid runs as can write",
            USERS,
            "no worker is started from it",
        ] {
            assert!(refused.stderr.contains(words), "{words}: {refused}");
        }
        // Nothing was written into it.
        assert_eq!(unpacked(&project), Vec::<String>::new());
    }

    #[test]
    fn a_start_writes_its_worker_again_where_the_cached_file_holds_other_bytes_and_then_removes_another_build_s()
     {
        let (project, _, _) = parsed();
        let listing = project.lusid(&["runs", MACHINE]);
        assert_eq!(listing.code, Some(0), "{listing}");
        let names = unpacked(&project);
        let worker = match workers(&names)[..] {
            [worker] => project.workers_dir().join(worker),
            _ => panic!("one worker was unpacked: {names:?}"),
        };
        let whole = fs::read(&worker).expect("read the worker");
        // The lock one unpacking holds is left beside it.
        assert!(names.contains(&"unpack.lock".to_owned()), "{names:?}");

        // A start that finds its worker there writes nothing, and leaves
        // the worker of another build.
        let other = project
            .workers_dir()
            .join("lusid-apply-0000000000000000.exe");
        fs::write(&other, "another build's").expect("write another build's worker");
        let listing = project.lusid(&["runs", MACHINE]);
        assert_eq!(listing.code, Some(0), "{listing}");
        assert!(other.exists(), "another build's worker was removed");

        // Cut short, as by a `lusid` that was ended as it wrote: the
        // next start writes it whole, and removes the other build's.
        fs::write(&worker, &whole[..whole.len() / 2]).expect("cut the worker short");
        let listing = project.lusid(&["runs", MACHINE]);
        assert_eq!(listing.code, Some(0), "{listing}");
        assert!(fs::read(&worker).expect("read the worker") == whole);
        assert!(!other.exists(), "another build's worker was left");
        let after = unpacked(&project);
        assert_eq!(after, names, "what the directory holds");
    }
}
