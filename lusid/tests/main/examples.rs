//! The macos example, `examples/macos`, and the windows example,
//! `examples/windows`: each one's plans read as sound, and the script its
//! recipes hold a second apply to tells an apply that changed nothing
//! from every other ending.
//!
//! Nothing here applies an example: its plan is for a Mac or for a
//! Windows machine, and changes the machine it is applied on.
//! `docs/contributing.md`, "The macos example" and "The windows example",
//! says how each is applied on one and taken back.

use std::path::{Path, PathBuf};

use crate::harness::ScratchProject;

/// The directory of the example named `name`, from the crate's directory
/// as cargo and nextest name it to the test's process.
fn example(name: &str) -> PathBuf {
    let crate_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .expect("CARGO_MANIFEST_DIR is set: cargo and nextest name the crate to a test");
    Path::new(&crate_dir)
        .parent()
        .expect("the crate is in the repository")
        .join("examples")
        .join(name)
}

#[test]
fn check_of_the_macos_example_finds_its_plan_and_its_take_back_sound_for_each_side() {
    let project = ScratchProject::new();
    let example = example("macos");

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
        .arg(example("macos").join("ended-unchanged.sh"))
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

#[test]
fn check_of_the_windows_example_finds_its_plan_and_its_take_back_sound_for_each_side() {
    let project = ScratchProject::new();
    let example = example("windows");

    let run = project.lusid_naming_the_project(&example, &example.join("lusid.toml"), &["check"]);

    assert_eq!(run.code, Some(0), "{run}");
    for sound in [
        "[sound] win-machine: windows.lusid: ",
        "[sound] win-user: windows.lusid: ",
        "[sound] win-machine-back: take-back.lusid: ",
        "[sound] win-user-back: take-back.lusid: ",
    ] {
        assert!(run.stdout.contains(sound), "{sound:?} is said: {run}");
    }
}

/// The windows example's script, which its recipes hold a second apply
/// to.
// Rests on PowerShell, which runs the example's script.
#[cfg(windows)]
mod on_windows {
    use super::example;

    /// The end of the plain log of the example's user's side on a Windows
    /// machine, as `lusid --no-tui apply win-user --yes` wrote it there,
    /// with the user's name as `me`: of a first apply, which made each
    /// thing, and of a second, which found each.
    const FIRST_APPLY: &str = "\
[epoch] #2 (resource 3 phase change): 1 operation(s)
[op] 2.0 start
[ok] op 2.0
run succeeded: 5 change(s)
";
    const SECOND_APPLY: &str = "\
[probed] scheduled-task:lusid-example-user-task ScheduledTask(lusid-example-user-task, program = C:\\Users\\me\\lusid-example\\hello.cmd, at the user's sign-in): ScheduledTask(program = C:\\Users\\me\\lusid-example\\hello.cmd, at the user's sign-in)
[ok] scheduled-task:lusid-example-user-task ScheduledTask(lusid-example-user-task, program = C:\\Users\\me\\lusid-example\\hello.cmd, at the user's sign-in): no change
run succeeded: no changes
";
    /// The end of the plain log of a preview of the example's user's side
    /// on that machine, over an entry that declared Windows 10 where the
    /// machine is Windows 11. A run that fails ends its log with a line
    /// of `lusid`'s own, colors and all, after the run's last line.
    const RUN_THAT_FAILED: &str = "\
run failed (environment): this machine's OS is windows-11, and its entry declares windows-10: the plan is read for the declared OS, so nothing was probed. Set the entry's `os` to this machine's, or run the plan on the machine it declares
\u{1b}[2m2026-12-23T17:52:28.956335Z\u{1b}[0m \u{1b}[31mERROR\u{1b}[0m \u{1b}[2mlusid\u{1b}[0m\u{1b}[2m:\u{1b}[0m lusid-apply exited with code 2
";

    /// `ended-unchanged.ps1` over a log that holds `log`, in the encoding
    /// `encoded` gives it.
    fn ended_unchanged(log: &str, encoded: fn(&str) -> Vec<u8>) -> std::process::Output {
        let dir = tempfile::TempDir::new().expect("create a temp dir for the log");
        let path = dir.path().join("apply.log");
        std::fs::write(&path, encoded(log)).expect("write the log");
        std::process::Command::new("powershell.exe")
            .args([
                "-NoLogo",
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(example("windows").join("ended-unchanged.ps1"))
            .arg(&path)
            .output()
            .expect("start powershell.exe")
    }

    /// A log as lusid writes it, in UTF-8.
    fn utf8(log: &str) -> Vec<u8> {
        log.as_bytes().to_vec()
    }

    /// A log as Windows PowerShell's `Tee-Object` keeps it in the
    /// example's recipe: UTF-16, little end first, behind its byte order
    /// mark, each line ended with a carriage return and a line feed.
    fn utf16_behind_its_mark(log: &str) -> Vec<u8> {
        std::iter::once(0xFEFF)
            .chain(log.replace('\n', "\r\n").encode_utf16())
            .flat_map(u16::to_le_bytes)
            .collect()
    }

    #[test]
    fn the_windows_example_s_script_passes_a_log_that_ends_with_no_changes() {
        for encoded in [utf8, utf16_behind_its_mark] {
            let output = ended_unchanged(SECOND_APPLY, encoded);

            assert_eq!(output.status.code(), Some(0), "{output:?}");
        }
    }

    #[test]
    fn the_windows_example_s_script_fails_a_log_that_ends_any_other_way_and_says_the_line_it_ended_on()
     {
        let failed = RUN_THAT_FAILED
            .lines()
            .last()
            .expect("the recorded log has a line");
        let not_last = format!("{SECOND_APPLY}{FIRST_APPLY}");
        for (log, ending) in [
            (FIRST_APPLY, "run succeeded: 5 change(s)"),
            (RUN_THAT_FAILED, failed),
            (not_last.as_str(), "run succeeded: 5 change(s)"),
            ("", ""),
        ] {
            for encoded in [utf8, utf16_behind_its_mark] {
                let output = ended_unchanged(log, encoded);

                assert_eq!(output.status.code(), Some(1), "{log:?}: {output:?}");
                let stderr = String::from_utf8_lossy(&output.stderr).replace("\r\n", "\n");
                assert!(
                    stderr.ends_with(&format!("ends:\n{ending}\n")),
                    "{log:?}: the line it ended on is said: {stderr}"
                );
            }
        }
    }
}
