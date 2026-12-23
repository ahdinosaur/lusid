//! The MCP server over a machine whose `sudo` asks for a password. No tool
//! carries one: a run a tool starts waits at the password's ask for a
//! person at a terminal, and each tool says so and does not wait with it.

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::fs;
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::io::{BufRead as _, BufReader, Read as _, Write as _};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use serde_json::Value;
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use serde_json::json;

use crate::harness::ScratchProject;
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::harness::{MACHINE, wait_until_over, within_budget};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::mcp::{call_with, plan_preview, text, value};
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use crate::mcp_runs::run_events;

/// The password the stub `sudo` grants on.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const PASSWORD: &str = "rehearsal-hunter2";

/// A `sudo` that wants [`PASSWORD`] once for each process that starts it,
/// as `sudo` keeps its grant for a parent with no terminal: it runs the
/// helper `SUDO_ASKPASS` names and reads the password from its stdout.
/// Where the helper gives none, or another, it runs nothing and exits 1.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn sudo_that_asks(grants: &std::path::Path) -> String {
    format!(
        "#!/bin/sh
[ \"$1\" = -A ] || {{ echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }}
shift
granted='{grants}'.$PPID
if [ ! -e \"$granted\" ]; then
  password=$(\"$SUDO_ASKPASS\" '[sudo] password for me: ')
  [ \"$password\" = '{PASSWORD}' ] || {{ echo 'sudo: a password is required' >&2; exit 1; }}
  : > \"$granted\"
fi
exec \"$@\"
",
        grants = grants.display()
    )
}

/// A plan whose one item has a probe under `sudo`, so that a preview of
/// it authenticates.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const PRIVILEGED_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "tool"
    params:
      status: "install"
      is_installed: "false"
      install: "true"
      sudo: true
"#;

/// A scratch project whose plan has a privileged step, and the `PATH` of
/// a `lusid` whose worker finds [`sudo_that_asks`] as its `sudo`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn where_sudo_asks() -> (ScratchProject, String) {
    let project = ScratchProject::where_a_program_runs();
    project.write_plan(PRIVILEGED_PLAN);
    let grants = project.keep("granted", "");
    let sudo = project.keep("sudo", &sudo_that_asks(&grants));
    fs::set_permissions(&sudo, fs::Permissions::from_mode(0o755)).expect("make the stub run");
    let bin = sudo.parent().expect("the stub is in a directory");
    let path = std::env::var("PATH").expect("a PATH of text");
    (project, format!("{}:{path}", bin.display()))
}

/// A front end that answers, attached to a run and standing at the
/// password's ask: the reading worker, what it writes, and the token of
/// the ask it read.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
struct AtTheAsk {
    front_end: std::process::Child,
    /// Held to the end: a reading worker whose stdout has no reader ends.
    followed: BufReader<std::process::ChildStdout>,
    token: String,
}

/// Attach to the run `run` as a front end that answers, and read as far
/// as the password's ask, as a real one does before it writes.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn attached_at_the_ask(project: &ScratchProject, run: &str) -> AtTheAsk {
    let mut front_end = project.attach_answering(run);
    let followed = front_end.stdout.take().expect("the front end's stdout");
    let (followed, token) = within_budget("the front end to read the ask", move || {
        let mut followed = BufReader::new(followed);
        loop {
            let mut line = String::new();
            let read = followed.read_line(&mut line).expect("read the record");
            assert_ne!(read, 0, "the record ended before the password's ask");
            let line: Value = serde_json::from_str(&line).expect("a line is one JSON value");
            if let Some(ask) = line["event"].get("SudoAsks") {
                let token = ask["token"].as_str().expect("a token").to_owned();
                return (followed, token);
            }
        }
    });
    AtTheAsk {
        front_end,
        followed,
        token,
    }
}

// Used by tests that rest on Unix alone.
#[cfg(unix)]
impl AtTheAsk {
    /// Write the password's line for the ask on the reading worker's
    /// stdin, which passes it on into the run's road, and read what the
    /// run writes to its end, as a screen does. Then leave.
    fn gives_the_password(self) {
        let Self {
            mut front_end,
            mut followed,
            token,
        } = self;
        let line = json!({ "token": token, "action": "password", "password": PASSWORD });
        let mut stdin = front_end.stdin.take().expect("the stdin is a pipe");
        writeln!(stdin, "{line}").expect("write the password's line");
        within_budget("the front end to follow the run to its end", move || {
            let mut rest = String::new();
            followed.read_to_string(&mut rest).expect("read the record");
            drop(stdin);
            front_end.wait().expect("wait on the front end");
        });
    }
}

/// `plan_preview` waits for its run, and the server starts one worker at a
/// time, so a preview that waited ten minutes for a password would hold
/// every later call. It returns as the run asks, with a tool error that
/// names the run, what it waits for and the command that attaches, and
/// leaves the run to wait. `run_events` then says the same under `waits`,
/// and another call is answered meanwhile. A person who attaches by the
/// run's road and gives the password lets the preview go on to its end.
// Rests on the suite's stand-in for `sudo`, a shell script.
#[cfg(unix)]
#[test]
fn the_preview_tool_returns_at_the_password_s_ask_with_what_the_run_waits_for_and_the_command_that_attaches_and_a_later_call_is_answered_while_that_preview_waits()
 {
    let (project, path) = where_sudo_asks();

    let ((preview, standing, machines, ended), server) =
        project.mcp_in(&[("PATH", path)], &["mcp"], async |client| {
            let preview = plan_preview(client, MACHINE).await;
            let kept = project.records();
            assert_eq!(kept.len(), 1, "one run: {kept:?}");
            let run = kept[0].0.clone();

            // The preview stands at its ask, and the server answers.
            let standing = run_events(client, MACHINE, &run, 0).await;
            let machines = call_with(client, "machines_list", json!({})).await;

            // A person attaches, as `lusid runs <machine> <run>` does on a
            // terminal, and gives the password by the run's road.
            let front_end = attached_at_the_ask(&project, &run);
            let record = project.record_file(&run);
            tokio::task::spawn_blocking(move || {
                front_end.gives_the_password();
                wait_until_over(&record);
            })
            .await
            .expect("answer the run, and wait until it is over");
            let ended = run_events(client, MACHINE, &run, 0).await;
            ((preview, run), standing, machines, ended)
        });

    let (preview, run) = preview;
    let attach = format!("`lusid runs {MACHINE} {run}`");
    assert_eq!(preview.is_error, Some(true), "{preview:?}");
    let said = text(&preview);
    assert!(
        said.contains(&format!("the run {run} waits for the sudo password")),
        "{said}"
    );
    assert!(said.contains(&attach), "{said}");
    assert!(said.contains("within 10 minutes"), "{said}");
    assert!(said.contains("keeps no change set"), "{said}");

    let standing = value(&standing);
    assert_eq!(
        standing["waits"],
        json!({
            "for": "sudo-password",
            "attach": attach.trim_matches('`'),
            "within": "10 minutes",
        }),
        "{standing}"
    );
    assert_eq!(standing["ended"], Value::Null, "{standing}");
    assert_ne!(machines.is_error, Some(true), "{machines:?}");

    let ended = value(&ended);
    assert_eq!(ended["waits"], Value::Null, "{ended}");
    assert_eq!(ended["ended"]["how"], "succeeded", "{ended}");
    assert!(!server.stdout.contains(PASSWORD), "{server}");
    assert!(!server.stderr.contains(PASSWORD), "{server}");
}

/// Every property of `schema`, a JSON schema, by its name, at any depth.
fn property_names(schema: &Value, names: &mut Vec<String>) {
    match schema {
        Value::Object(fields) => {
            if let Some(Value::Object(properties)) = fields.get("properties") {
                names.extend(properties.keys().cloned());
            }
            fields
                .values()
                .for_each(|field| property_names(field, names));
        }
        Value::Array(items) => items.iter().for_each(|item| property_names(item, names)),
        _ => {}
    }
}

/// No tool carries a password: no tool's input has a field one could go
/// in. The server's forms are held beside them, in `lusid/src/mcp/mod.rs`,
/// by `each_form_of_the_server_has_one_field_a_box_to_tick_and_none_for_a_password`.
#[test]
fn no_tool_s_input_schema_has_a_field_for_a_password() {
    let project = ScratchProject::new();

    let (tools, server) = project.mcp(&["mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools")
    });

    assert_eq!(server.code, Some(0), "{server}");
    assert!(!tools.is_empty(), "{server}");
    for tool in &tools {
        let schema = Value::Object(tool.input_schema.as_ref().clone());
        let mut names = Vec::new();
        property_names(&schema, &mut names);
        // Every field a tool takes is one of these, so a new one is read
        // here before it ships.
        for name in &names {
            assert!(
                [
                    "machine",
                    "dev",
                    "select",
                    "change_set",
                    "run",
                    "from",
                    "before",
                    "operation",
                    "matching",
                    "types"
                ]
                .contains(&name.as_str()),
                "{}: {name}",
                tool.name
            );
        }
    }
}
