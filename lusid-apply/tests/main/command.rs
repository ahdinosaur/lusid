//! A `command` item is known to be as wanted only by its `is_installed`, so
//! a plan that gives none is refused as a plan error at the item, in an
//! apply and in a preview, and neither of its commands is ever started.

use crate::harness::{Run, Scratch};

/// A plan of one `command` item of `status`, whose `command` param, its
/// `install` or its `uninstall`, makes the file `ran` under the target.
/// `is_installed` is appended to the item's params as it is.
fn command_plan(scratch: &Scratch, status: &str, is_installed: &str) -> String {
    let target = scratch.target();
    let target = target.display();
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "seed"
    params:
      status: "{status}"
      {status}: "touch {target}/ran"
{is_installed}"#
    )
}

/// The run ended as a plan error in the `command` item, whose message
/// holds `named`, with no probe started and neither command run.
fn assert_refused_at_the_item(scratch: &Scratch, run: &Run, named: &str) {
    assert_eq!(run.code, Some(1), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Plan", "{run}");
    assert_eq!(error["file"], "plan.lusid", "{run}");
    let line = error["span"]["start"]["line"].as_u64().expect("a line");
    assert!((5..=10).contains(&line), "the error is in the item: {run}");
    let message = error["message"].as_str().expect("the error's message");
    assert!(message.contains(named), "{named}: {run}");
    assert_eq!(
        run.events_named("ResourceStatesNodeStart").len(),
        0,
        "no probe was started: {run}"
    );
    assert_eq!(scratch.target_holds(), [] as [&str; 0], "{run}");
}

const MISSING: &str = r#"Missing required field "is_installed""#;
const BLANK: &str = "`is_installed` is blank";

/// Each way a plan gives no `is_installed`, with what its error says.
const NO_IS_INSTALLED: [(&str, &str); 3] = [
    ("", MISSING),
    ("      is_installed: \"\"\n", BLANK),
    ("      is_installed: \"  \"\n", BLANK),
];

#[test]
fn an_apply_of_a_command_item_with_no_is_installed_is_refused_at_the_item_and_runs_neither_install_nor_uninstall()
 {
    for status in ["install", "uninstall"] {
        for (is_installed, named) in NO_IS_INSTALLED {
            let scratch = Scratch::new();
            let plan = command_plan(&scratch, status, is_installed);

            let run = scratch.run(&plan, &["--yes"]);

            assert_refused_at_the_item(&scratch, &run, named);
        }
    }
}

#[test]
fn a_preview_of_a_command_item_with_no_is_installed_is_refused_at_the_item_and_answers_no_change_set()
 {
    for status in ["install", "uninstall"] {
        for (is_installed, named) in NO_IS_INSTALLED {
            let scratch = Scratch::new();
            let plan = command_plan(&scratch, status, is_installed);

            let run = scratch.run(&plan, &["--preview"]);

            assert_refused_at_the_item(&scratch, &run, named);
            assert_eq!(run.events_named("ChangeSet").len(), 0, "{run}");
        }
    }
}

/// The way to say "run it on every apply" is an `is_installed` that always
/// answers against the item's status, which the plan writes out.
#[test]
fn a_command_item_whose_is_installed_always_answers_against_its_status_runs_its_command_on_every_apply()
 {
    for (status, is_installed) in [("install", "false"), ("uninstall", "true")] {
        let scratch = Scratch::new();
        let plan = command_plan(
            &scratch,
            status,
            &format!("      is_installed: \"{is_installed}\"\n"),
        )
        .replace("touch ", "echo ran >> ");

        scratch.apply(&plan);
        scratch.apply(&plan);

        let ran = std::fs::read_to_string(scratch.target().join("ran")).expect("the command ran");
        assert_eq!(ran, "ran\nran\n", "{status}");
    }
}
