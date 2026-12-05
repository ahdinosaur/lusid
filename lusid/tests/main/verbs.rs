//! `lusid preview <machine>`, `lusid apply <machine>` and `lusid ssh
//! <machine>`: the verb, then the machine. How the machine is reached is
//! read from its entry in `lusid.toml`, and `--dev` takes its dev VM in
//! place of it.

use lusid_apply_stdio::{RunEnding, STREAM_VERSION};
use lusid_system::Hostname;

use crate::harness::{
    MACHINE, Run, ScratchProject, directory_plan, ending, final_line, lines, opening,
    version_opening,
};
use crate::preview::{change_set, would_change};

/// A hostname that is no machine's the tests run on.
const ANOTHER_HOSTNAME: &str = "lusid-test-another-machine";

/// Whether `run` started a worker: the plain log has a line for the final
/// event of every run that did, and a worker's stream has a line.
fn started_a_worker(run: &Run) -> bool {
    !run.stdout.is_empty() || run.stderr.lines().any(|line| line.starts_with("run "))
}

#[test]
fn preview_of_a_machine_prints_its_changes_and_leaves_the_target_as_it_was_and_apply_yes_leaves_it_as_the_plan_wants()
 {
    let project = ScratchProject::new();
    let target = project.target();
    project.write_plan(&directory_plan(&target));

    // The machine's entry has no `remote` and this machine's hostname, so
    // the worker runs here.
    let preview = project.lusid(&["preview", MACHINE]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let changes = would_change(&preview);
    assert_eq!(changes.len(), 1, "{preview}");
    let directory = format!("directory:{} ", target.display());
    assert!(changes[0].starts_with(&directory), "{preview}");
    assert!(changes[0].contains(": added: "), "{preview}");
    assert_eq!(
        final_line(&preview),
        "run succeeded: 1 atom(s) would change",
        "{preview}"
    );
    assert_eq!(preview.stdout, "", "{preview}");
    assert!(!target.exists(), "a preview made the target: {preview}");

    let apply = project.lusid(&["apply", MACHINE, "--yes"]);

    assert_eq!(apply.code, Some(0), "{apply}");
    assert_eq!(final_line(&apply), "run succeeded: 1 change(s)", "{apply}");
    assert!(target.is_dir(), "{apply}");
}

#[test]
fn apply_of_a_machine_applies_the_change_set_its_preview_wrote_under_json() {
    let project = ScratchProject::new();
    let target = project.target();
    project.write_plan(&directory_plan(&target));
    let preview = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let kept = project.keep("preview.jsonl", &preview.stdout);
    assert!(!target.exists(), "a preview made the target: {preview}");

    // No `--yes`, and no terminal: the change set is the approval.
    let apply = project.lusid(&[
        "apply",
        MACHINE,
        "--change-set",
        &kept.display().to_string(),
    ]);

    assert_eq!(apply.code, Some(0), "{apply}");
    assert_eq!(final_line(&apply), "run succeeded: 1 change(s)", "{apply}");
    // No epoch asked to be applied.
    assert!(!apply.stderr.contains("ready]"), "{apply}");
    assert!(target.is_dir(), "{apply}");
}

#[test]
fn under_json_each_verb_writes_the_worker_s_stream_on_stdout_and_nothing_else() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let version = version_opening(STREAM_VERSION);

    let cases = [
        (
            &["preview", MACHINE, "--json"][..],
            RunEnding::Succeeded { had_changes: false },
        ),
        (
            &["apply", MACHINE, "--yes", "--json"][..],
            RunEnding::Succeeded { had_changes: true },
        ),
    ];
    for (args, ended) in cases {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(0), "{args:?}: {run}");
        // Every line of stdout is an event, or `lines` panics. The first
        // is the version, as the worker writes it, and the numbers count
        // the lines with none missing, to the final event.
        let lines = lines(&run);
        assert_eq!(opening(&run), version, "{args:?}: {run}");
        let numbers: Vec<u64> = lines.iter().map(|line| line.seq).collect();
        let counted: Vec<u64> = (0..lines.len() as u64).collect();
        assert_eq!(numbers, counted, "{args:?}: {run}");
        assert_eq!(ending(&run), ended, "{args:?}: {run}");
        // The plain log is the other renderer's, and is not printed.
        assert!(
            !run.stderr.lines().any(|line| line.starts_with("run ")),
            "{args:?}: {run}"
        );
    }

    // The directory is there now, so a second preview's change set
    // answers for it and holds no change: the stream is the worker's, as
    // it found the machine.
    let preview = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let change_set = change_set(&preview);
    assert_eq!(change_set.answers().len(), 1, "{preview}");
    assert_eq!(change_set.count_changes(), 0, "{preview}");
}

#[test]
fn a_machine_lusid_toml_does_not_hold_is_refused_by_its_name_and_no_worker_starts() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    for args in [
        &["preview", "no-such-machine"][..],
        &["preview", "no-such-machine", "--json"][..],
        &["apply", "no-such-machine", "--yes"][..],
        &["apply", "no-such-machine", "--dev", "--yes"][..],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        assert!(
            run.stderr.contains("machine id not found: no-such-machine"),
            "{args:?}: {run}"
        );
        assert!(!started_a_worker(&run), "{args:?}: {run}");
        assert!(!project.target().exists(), "{args:?}: {run}");
    }
}

#[test]
fn a_machine_with_no_remote_and_another_hostname_is_refused_with_both_hostnames_and_no_worker_starts()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    project.add_machine("elsewhere", ANOTHER_HOSTNAME, "");
    let this_hostname = Hostname::get().expect("read this machine's hostname");

    for args in [
        &["preview", "elsewhere"][..],
        &["apply", "elsewhere", "--yes"][..],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        assert!(
            run.stderr.contains(&format!(
                "machine \"elsewhere\" is not this machine: its hostname is \
                 {ANOTHER_HOSTNAME}, and this machine's is {this_hostname}"
            )),
            "{args:?}: {run}"
        );
        assert!(!started_a_worker(&run), "{args:?}: {run}");
        assert!(!project.target().exists(), "{args:?}: {run}");
    }
}

/// The entry has a `remote` and this machine's hostname. It is reached
/// over SSH all the same, so the run gets as far as the operator's SSH
/// key, which the scratch home does not hold: no connection is tried, and
/// no worker runs here.
#[test]
fn a_machine_with_a_remote_is_reached_over_ssh_when_it_is_named_on_the_machine_it_declares() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let this_hostname = Hostname::get().expect("read this machine's hostname");
    project.add_machine(
        "over-ssh",
        this_hostname.as_ref(),
        r#"remote = { host = "127.0.0.1", port = 1 }"#,
    );

    for args in [
        &["preview", "over-ssh"][..],
        &["apply", "over-ssh", "--yes"][..],
    ] {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        assert!(
            run.stderr
                .contains("failed to load operator SSH private key from"),
            "{args:?}: {run}"
        );
        assert!(!started_a_worker(&run), "{args:?}: {run}");
        assert!(!project.target().exists(), "{args:?}: {run}");
    }

    // The same machine and the same plan under an entry with no `remote`
    // is applied here, with no SSH: two entries reach one machine both
    // ways.
    let here = project.lusid(&["apply", MACHINE, "--yes"]);
    assert_eq!(here.code, Some(0), "{here}");
    assert!(project.target().is_dir(), "{here}");
}

/// `--dev` takes the dev VM's way for an entry of either kind, in place of
/// the machine. The run stops where lusid looks for the directory a VM is
/// kept under, before any VM, and nothing is applied to this machine.
#[test]
fn the_dev_flag_takes_the_way_of_the_dev_vm_in_place_of_the_machine() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    project.add_machine(
        "over-ssh",
        ANOTHER_HOSTNAME,
        r#"remote = { host = "127.0.0.1", port = 1 }"#,
    );

    for args in [
        &["apply", MACHINE, "--dev", "--yes"][..],
        &["preview", MACHINE, "--dev"][..],
        &["apply", "over-ssh", "--dev", "--yes"][..],
    ] {
        // Neither variable says where lusid's data directory is.
        let run = project.lusid_without(&["HOME", "XDG_DATA_HOME"], args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        assert!(
            run.stderr
                .contains("failed to set up lusid's directories and HTTP client for the dev VM"),
            "{args:?}: {run}"
        );
        assert!(!started_a_worker(&run), "{args:?}: {run}");
        assert!(!project.target().exists(), "{args:?}: {run}");
    }
}

#[test]
fn a_change_set_the_worker_refuses_is_named_by_the_file_that_was_handed_over() {
    let project = ScratchProject::new();
    let target = project.target();
    project.write_plan(&directory_plan(&target.join("first")));
    let preview = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let kept = project.keep("preview.jsonl", &preview.stdout);
    let handed_over = kept.display().to_string();
    // The plan now manages another thing than the one that was previewed,
    // so the worker refuses the change set as one of another plan.
    project.write_plan(&directory_plan(&target.join("other")));

    let run = project.lusid(&["apply", MACHINE, "--change-set", &handed_over]);

    assert_eq!(run.code, Some(3), "{run}");
    let line = final_line(&run);
    assert!(
        line.starts_with(&format!(
            "run failed (change-set): the change set at {handed_over} cannot be applied: \
             it is of another plan: "
        )),
        "{run}"
    );
    // The copy lusid staged for its worker is gone by now, and no line
    // names it.
    assert!(!run.stderr.contains("change-set.json"), "{run}");
    assert!(!target.exists(), "{run}");

    // A program reads the same name in the final event.
    let run = project.lusid(&["apply", MACHINE, "--change-set", &handed_over, "--json"]);
    assert_eq!(run.code, Some(3), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run failed: {run}");
    };
    assert!(
        error.message.starts_with(&format!(
            "the change set at {handed_over} cannot be applied: "
        )),
        "{run}"
    );
    assert!(!error.message.contains("change-set.json"), "{run}");
    assert!(!target.exists(), "{run}");
}

/// `local`, `dev` and `remote` are no command: each exits 2 as an
/// unrecognized subcommand, before any project is read, and no worker
/// starts.
#[test]
fn a_command_that_leads_with_how_a_machine_is_reached_is_no_command() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let cases = [
        (&["local", "apply"][..], "local"),
        (&["dev", "apply", "--machine", "x"][..], "dev"),
        (&["remote", "apply", "--machine", "x"][..], "remote"),
    ];
    for (args, word) in cases {
        let run = project.lusid(args);

        // 2 is the code clap exits with on a command line it cannot read.
        assert_eq!(run.code, Some(2), "{args:?}: {run}");
        assert!(
            run.stderr
                .contains(&format!("unrecognized subcommand '{word}'")),
            "{args:?}: {run}"
        );
        assert!(!started_a_worker(&run), "{args:?}: {run}");
        assert!(!project.target().exists(), "{args:?}: {run}");
    }
}

/// `lusid ssh <machine>` reaches the machine as its entry says, through
/// the same function as `preview` and `apply`, and `--dev` takes its dev
/// VM in place of it. Each run stops before a connection: no SSH key in
/// the scratch home, and no directory a VM is kept under.
#[test]
fn ssh_of_a_machine_takes_the_way_its_entry_gives_and_opens_no_shell_on_this_one() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    project.add_machine("elsewhere", ANOTHER_HOSTNAME, "");
    project.add_machine(
        "over-ssh",
        ANOTHER_HOSTNAME,
        r#"remote = { host = "127.0.0.1", port = 1 }"#,
    );
    let this_hostname = Hostname::get().expect("read this machine's hostname");

    let cases = [
        // An entry with no `remote` and this machine's hostname is this
        // machine, which has no shell to open over SSH.
        (
            &["ssh", MACHINE][..],
            format!(
                "machine \"{MACHINE}\" is this machine: its entry has no `remote`, so \
                 `lusid ssh` opens no shell on it - use --dev for a shell in its dev VM"
            ),
        ),
        // One with another hostname is refused as `preview` refuses it.
        (
            &["ssh", "elsewhere"][..],
            format!(
                "machine \"elsewhere\" is not this machine: its hostname is \
                 {ANOTHER_HOSTNAME}, and this machine's is {this_hostname}"
            ),
        ),
        // One with a `remote` is reached over SSH, as far as the key.
        (
            &["ssh", "over-ssh"][..],
            "failed to load operator SSH private key from".to_owned(),
        ),
    ];
    for (args, says) in cases {
        let run = project.lusid(args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        assert!(run.stderr.contains(&says), "{args:?}: {run}");
    }

    for args in [
        &["ssh", MACHINE, "--dev"][..],
        &["ssh", "over-ssh", "--dev"][..],
    ] {
        // Neither variable says where lusid's data directory is.
        let run = project.lusid_without(&["HOME", "XDG_DATA_HOME"], args);

        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        assert!(
            run.stderr
                .contains("failed to set up lusid's directories and HTTP client for the dev VM"),
            "{args:?}: {run}"
        );
    }
}
