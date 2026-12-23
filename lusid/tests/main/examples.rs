//! The macos example, `examples/macos`: its plans read as sound, and the
//! script its recipes hold a second apply to tells an apply that changed
//! nothing from every other ending.
//!
//! Nothing here applies the example: its plan is for a Mac, and changes
//! the Mac it is applied on. `docs/contributing.md`, "The macos example",
//! says how it is applied on one and taken back.

use std::path::{Path, PathBuf};

use crate::harness::ScratchProject;

/// The example's directory, from the crate's directory as cargo and
/// nextest name it to the test's process.
fn example() -> PathBuf {
    let crate_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR is set: cargo and nextest name the crate to a test");
    Path::new(&crate_dir)
        .parent()
        .expect("the crate is in the repository")
        .join("examples/macos")
}

#[test]
fn check_of_the_macos_example_finds_its_plan_and_its_take_back_sound_for_each_side() {
    let project = ScratchProject::new();
    let example = example();

    let run = project.lusid_naming_the_project(&example, &example.join("lusid.toml"), &["check"]);

    assert_eq!(run.code, Some(0), "{run}");
    for sound in [
        "[sound] mac-machine: macos.lusid: ",
        "[sound] mac-user: macos.lusid: ",
        "[sound] mac-machine-back: take-back.lusid: ",
        "[sound] mac-user-back: take-back.lusid: ",
    ] {
        assert!(run.stdout.contains(sound), "{sound:?} is said: {run}");
    }
}

/// The end of the plain log of the example's user's side on a Mac, as
/// `lusid --no-tui apply mac-user --yes` wrote it there, with the user's
/// name as `me`: of a first apply, which made each thing, of a second,
/// which found each, and of a second that wrote the setting again.
// Rests on `sh`, which runs the example's script.
#[cfg(unix)]
const FIRST_APPLY: &str = "\
[epoch] #2 (resource 4 phase change): 1 operation(s)
[op] 2.0 start
[ok] op 2.0
run succeeded: 6 change(s)
";
// Rests on `sh`, which runs the example's script.
#[cfg(unix)]
const SECOND_APPLY: &str = "\
[probed] launchd@user:lusid.example.agent Launchd(lusid.example.agent, user, plist = /Users/me/lusid-example/lusid.example.agent.plist): Launchd::Loaded(not running)
[ok] launchd@user:lusid.example.agent Launchd(lusid.example.agent, user, plist = /Users/me/lusid-example/lusid.example.agent.plist): no change
run succeeded: no changes
";
// Rests on `sh`, which runs the example's script.
#[cfg(unix)]
const SECOND_APPLY_THAT_CHANGED: &str = "\
[probed] launchd@user:lusid.example.agent Launchd(lusid.example.agent, user, plist = /Users/me/lusid-example/lusid.example.agent.plist): Launchd::Loaded(not running)
[ok] launchd@user:lusid.example.agent Launchd(lusid.example.agent, user, plist = /Users/me/lusid-example/lusid.example.agent.plist): no change
run succeeded: 1 change(s)
";

/// `ended-unchanged.sh` over a log that holds `log`.
// Rests on `sh`, which runs the example's script.
#[cfg(unix)]
fn ended_unchanged(log: &str) -> std::process::Output {
    let dir = tempfile::TempDir::new().expect("create a temp dir for the log");
    let path = dir.path().join("apply.log");
    std::fs::write(&path, log).expect("write the log");
    std::process::Command::new("sh")
        .arg(example().join("ended-unchanged.sh"))
        .arg(&path)
        .output()
        .expect("start sh")
}

// Rests on `sh`, which runs the example's script.
#[cfg(unix)]
#[test]
fn the_macos_example_s_script_passes_a_log_that_ends_with_no_changes() {
    let output = ended_unchanged(SECOND_APPLY);

    assert_eq!(output.status.code(), Some(0), "{output:?}");
}

// Rests on `sh`, which runs the example's script.
#[cfg(unix)]
#[test]
fn the_macos_example_s_script_fails_a_log_that_ends_any_other_way_and_says_the_line_it_ended_on() {
    let failed = "run failed (secrets): Missing /Users/me/project/secrets/lusid-secrets.toml\n";
    let not_last = format!("{SECOND_APPLY}{FIRST_APPLY}");
    for (log, ending) in [
        (SECOND_APPLY_THAT_CHANGED, "run succeeded: 1 change(s)"),
        (FIRST_APPLY, "run succeeded: 6 change(s)"),
        (failed, failed.trim_end()),
        (not_last.as_str(), "run succeeded: 6 change(s)"),
        ("", ""),
    ] {
        let output = ended_unchanged(log);

        assert_eq!(output.status.code(), Some(1), "{log:?}: {output:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.ends_with(&format!("ends:\n{ending}\n")),
            "{log:?}: the line it ended on is said: {stderr}"
        );
    }
}
