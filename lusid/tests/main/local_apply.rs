//! `lusid apply <machine>` and `lusid preview <machine>`, of a machine
//! that is this one, exit as their worker does.

use crate::harness::{MACHINE, ScratchProject, directory_plan};

#[test]
fn clean_plan_exits_zero_and_a_second_apply_reports_no_changes() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let preview = project.lusid(&["--no-tui", "preview", MACHINE]);
    assert_eq!(preview.code, Some(0), "{preview}");
    assert!(!project.target().exists(), "a preview made the target");

    let first = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);
    assert_eq!(first.code, Some(0), "{first}");
    assert!(project.target().is_dir(), "{first}");
    assert!(
        first.stderr.contains("run succeeded: 1 change(s)"),
        "{first}"
    );

    let second = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);
    assert_eq!(second.code, Some(0), "{second}");
    assert!(
        second.stderr.contains("run succeeded: no changes"),
        "{second}"
    );
}

/// A person who holds `~/.ssh/id_ed25519` applies a project with no
/// secrets: lusid hands the run that key, and the worker, finding no
/// secrets file, decrypts nothing and reads no key. The file here is no
/// key, so a read of it would fail the run.
#[test]
fn a_project_with_no_secrets_file_is_applied_by_a_user_who_holds_the_default_key() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let ssh = project.home().join(".ssh");
    std::fs::create_dir_all(&ssh).expect("make the home's .ssh");
    std::fs::write(ssh.join("id_ed25519"), "no key\n").expect("write the file");

    let run = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(run.stderr.contains("run succeeded: 1 change(s)"), "{run}");
}

#[test]
fn plan_mistake_exits_1() {
    let project = ScratchProject::new();
    // The mistake: no directory has the state "presnt".
    project.write_plan(&directory_plan(&project.target()).replace("present", "presnt"));

    for args in [
        &["--no-tui", "apply", MACHINE, "-y"][..],
        &["--no-tui", "preview", MACHINE][..],
    ] {
        let run = project.lusid(args);
        // 1 is the worker's code for a plan that is wrong.
        assert_eq!(run.code, Some(1), "{args:?}: {run}");
        // The worker's own report, so the failure is the plan's and no other.
        assert!(run.stderr.contains("presnt"), "{args:?}: {run}");
        assert!(!project.target().exists(), "{args:?} made the target");
    }
}

/// An entry that names a lock file that is not there is refused by the
/// file's name, a preview and an apply alike, with no worker started:
/// no run has a record, and nothing of the plan was made. So is one
/// whose lock file is no lock.
#[test]
fn an_entry_that_names_a_lock_that_is_not_there_is_refused_by_name_with_no_worker_started() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    // The scratch machine's entry is the file's last table.
    let config = std::fs::read_to_string(project.config_file()).expect("read lusid.toml");
    let locked = format!("{config}lock = \"./locks/scratch.lock\"\n");
    std::fs::write(project.config_file(), locked).expect("write lusid.toml");

    let refused = |said: &str| {
        for args in [
            &["--no-tui", "preview", MACHINE][..],
            &["--no-tui", "apply", MACHINE, "-y"][..],
        ] {
            let run = project.lusid(args);
            assert_eq!(run.code, Some(1), "{args:?}: {run}");
            assert!(run.stderr.contains(said), "{args:?}: {run}");
            assert!(run.stderr.contains("locks/scratch.lock"), "{args:?}: {run}");
            assert!(!project.has_records_dir(), "{args:?} started a worker");
            assert!(!project.target().exists(), "{args:?} made the target");
        }
    };
    refused("is not there");

    project.write_at("locks/scratch.lock", "packages: [curl]\n");
    refused("is no lock");
}

#[test]
fn clean_apply_needs_no_user_uid_or_runtime_dir() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    // As a system unit starts it: no login session set any of these.
    let run = project.lusid_without(
        &["USER", "UID", "XDG_RUNTIME_DIR"],
        &["--no-tui", "apply", MACHINE, "-y"],
    );
    assert_eq!(run.code, Some(0), "{run}");
    assert!(project.target().is_dir(), "{run}");
}

/// A command item whose `install` writes what its environment holds for
/// `LUSID_LOCAL_SETS` into `<target>/sets-variable`, and `unset` for none.
fn plan_that_reads_the_sets_variable(target: &std::path::Path) -> String {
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
  - module: "@resource/command"
    id: "read"
    params:
      status: "install"
      is_installed: "test -e {target}/sets-variable"
      install: "printf %s \"${{LUSID_LOCAL_SETS-unset}}\" > {target}/sets-variable"
    requires: ["dir"]
"#
    )
}

/// The harness hands `lusid` a directory inside the project's temp dir
/// for the sets of a worker it starts on this machine itself, so no test
/// reads or writes the machine's own `/var/lib/lusid/sets`. A preview
/// makes nothing there, an apply keeps its set there, and no command of
/// the plan finds the variable that asked for it.
#[test]
fn a_run_this_harness_starts_on_the_local_way_is_handed_a_scratch_directory_for_its_sets() {
    let project = ScratchProject::new();
    project.write_plan(&plan_that_reads_the_sets_variable(&project.target()));
    let sets = project.sets_dir();
    assert!(sets.starts_with(project.project_dir().parent().expect("the temp dir")));

    let preview = project.lusid(&["--no-tui", "preview", MACHINE]);
    assert_eq!(preview.code, Some(0), "{preview}");
    assert!(!sets.exists(), "a preview made {sets:?}");

    let apply = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);
    assert_eq!(apply.code, Some(0), "{apply}");
    let set = std::fs::read_to_string(sets.join("lusid-test.json")).expect("read the set");
    let opens = r#"{"version":7,"name":"lusid-test","plan":"plan.lusid","entries":["#;
    assert!(set.starts_with(opens), "{set}");
    let read = std::fs::read_to_string(project.target().join("sets-variable"));
    assert_eq!(read.expect("the command ran"), "unset");

    // A read of the records keeps no set, and is handed no directory.
    let runs = project.lusid(&["runs", MACHINE]);
    assert_eq!(runs.code, Some(0), "{runs}");
}
