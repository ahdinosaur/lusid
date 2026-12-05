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
