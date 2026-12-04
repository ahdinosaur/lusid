//! `lusid dev apply`, as far as it goes with no VM.

use crate::harness::{ScratchProject, directory_plan};

#[test]
fn dev_apply_that_cannot_name_lusids_own_directories_fails_before_any_vm() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    // Neither variable says where lusid's data directory is, which a VM is
    // kept under.
    let run = project.lusid_without(
        &["HOME", "XDG_DATA_HOME"],
        &["--no-tui", "dev", "apply", "--machine", "scratch", "-y"],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        run.stderr
            .contains("failed to set up lusid's directories and HTTP client for the dev VM"),
        "{run}"
    );
}
