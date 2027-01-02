//! `--help` of a build for Linux lists every command and every flag, as
//! the command line itself gives them, and no closing word of what the
//! build does not hold, since it holds them all. What a build for macOS
//! lists is held by the tests of `lusid/src/holds.rs`, on every system.

use clap::CommandFactory as _;

use crate::harness::ScratchProject;

/// Whether `printed` is what `lusid`'s own command line prints as the
/// help of the command `path` names, with nothing a build adds to it:
/// the long form or the short one, as clap picks for `--help` by whether
/// the command holds any long text.
fn is_the_command_line_s_own(printed: &str, path: &[&str]) -> bool {
    let mut command = lusid::Cli::command();
    command.build();
    let mut at = &mut command;
    for name in path {
        at = at
            .find_subcommand_mut(name)
            .unwrap_or_else(|| panic!("the command line has a `{name}`"));
    }
    printed == at.render_long_help().to_string() || printed == at.render_help().to_string()
}

#[test]
fn help_of_a_build_for_linux_lists_every_command_and_flag_and_closes_with_no_word_of_the_build() {
    let project = ScratchProject::new();

    let top = project.lusid(&["--help"]);
    assert_eq!(top.code, Some(0), "{top}");
    for command in [
        "check", "preview", "apply", "runs", "ssh", "machines", "secrets", "notices", "mcp",
    ] {
        let line = format!("\n  {command} ");
        assert!(top.stdout.contains(&line), "no `{command}`: {top}");
    }
    assert!(is_the_command_line_s_own(&top.stdout, &[]), "{top}");

    let flags_of: [(&str, &[&str]); 5] = [
        (
            "preview",
            &[
                "--dev",
                "--root",
                "--select",
                "--json",
                "--write-lock",
                "--yes",
            ],
        ),
        (
            "apply",
            &[
                "--dev",
                "--root",
                "--yes",
                "--step",
                "--change-set",
                "--select",
                "--json",
            ],
        ),
        ("runs", &["--dev", "--json", "--from", "--cancel"]),
        ("ssh", &["--dev"]),
        ("mcp", &["--reading"]),
    ];
    for (command, flags) in flags_of {
        let help = project.lusid(&[command, "--help"]);
        assert_eq!(help.code, Some(0), "{help}");
        for flag in flags {
            let listed = help.stdout.lines().any(|line| {
                line.trim_start()
                    .split([' ', ','])
                    .any(|word| word == *flag)
            });
            assert!(listed, "`{command} --help` lists no `{flag}`: {help}");
        }
        assert!(
            is_the_command_line_s_own(&help.stdout, &[command]),
            "{help}"
        );
        // The closing words are a build's that holds less, and this one
        // holds every way in.
        assert!(
            !help.stdout.contains("This build of lusid does not hold"),
            "{help}"
        );
    }
    assert!(
        !top.stdout.contains("This build of lusid does not hold"),
        "{top}"
    );
}
