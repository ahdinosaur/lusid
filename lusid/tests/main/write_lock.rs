//! `lusid preview <machine> --write-lock`: the preview that writes a
//! machine's lock into the project.
//!
//! The test of a lock written into a root enters a real root, a
//! [`ScratchRoot`], as `root_apply` does, and fails by name on a machine
//! that gives the test no root in a user namespace
//! ([`ScratchProject::lusid_as_root`]). The root holds no package
//! manager, so a script stands in for each program the worker asks:
//! `apt-config`, `apt-get`, `apt-cache` and `dpkg-query`, each answering
//! as apt 3.0.4 does. The worker's own suite runs the real ones over a
//! scratch archive (`lusid-apply/tests/main/apt.rs`).

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::fs;
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use std::os::unix::fs::PermissionsExt;

// Used by tests that rest on Unix alone.
#[cfg(unix)]
use rmcp::model::CallToolRequestParams;
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use serde_json::json;

// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use lusid_apply::Lock;

// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
use crate::harness::ScratchRoot;
use crate::harness::{MACHINE, ScratchProject};

/// The lock's place in the project, as the entry names it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
const PLACE: &str = "locks/scratch.lock";

/// A plan that wants one package installed.
const PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/apt"
    id: "app"
    params:
      package: "app"
"#;

/// A project whose machine's entry names [`PLACE`] as its lock, and
/// whose plan is [`PLAN`]. The file is not there.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
fn locked_project() -> ScratchProject {
    let project = ScratchProject::new();
    let config = fs::read_to_string(project.config_file()).expect("read lusid.toml");
    let config = format!("{config}lock = \"{PLACE}\"\n");
    fs::write(project.config_file(), config).expect("write lusid.toml");
    project.write_plan(PLAN);
    project
}

/// Where apt keeps its lists, in a root.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const LISTS: &str = "/var/lib/apt/lists";

/// Give `root` two sources of apt's, one its entry pins to an instant
/// and one it pins to none, one installed package, `curl`, and a stand-in
/// for each program the worker asks. The stand-in `apt-get` writes a
/// file under [`LISTS`] for an update, as a fetch does, and says that an
/// upgrade with `app` would bring `curl` up and add `app`.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
fn with_apt(root: &ScratchRoot) {
    fs::create_dir_all(root.at("etc/apt")).expect("make apt's directory");
    fs::create_dir_all(root.at(LISTS)).expect("make apt's lists");
    let sources = "\
deb [snapshot=20261201T000000Z] http://deb.example.com/debian trixie main
deb https://apt.example.com/tools stable main
";
    fs::write(root.at("etc/apt/sources.list"), sources).expect("write the sources");
    let programs = [
        (
            "apt-config",
            "echo \"LIST='/etc/apt/sources.list'\"\necho \"PARTS='/etc/apt/sources.list.d'\"\n"
                .to_owned(),
        ),
        (
            "apt-get",
            format!(
                "for word in \"$@\"; do\n  if [ \"$word\" = update ]; then echo fetched > {LISTS}/fetched; exit 0; fi\ndone\n\
                 echo 'Inst app (1.0 localhost [all])'\n\
                 echo 'Inst curl [8.14.1-1] (8.14.1-2 Debian:13.1/stable [amd64])'\n"
            ),
        ),
        (
            "dpkg-query",
            "printf 'curl\\t8.14.1-1\\tamd64\\tinstalled\\n'\n".to_owned(),
        ),
        (
            "apt-cache",
            format!(
                "cat <<'SHOWN'\nPackage: app\nVersion: 1.0\nArchitecture: all\nSHA256: {}\n\nPackage: curl\nVersion: 8.14.1-2\nArchitecture: amd64\nSHA256: {}\nSHOWN\n",
                "a".repeat(64),
                "b".repeat(64)
            ),
        ),
    ];
    for (name, script) in programs {
        let path = root.at("usr/bin").join(name);
        fs::write(&path, format!("#!/bin/sh\n{script}")).expect("write a stand-in");
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).expect("make it a program");
    }
}

// Rests on a build for Linux, which alone builds a root, and on a user
// namespace, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn writing_a_lock_into_a_root_needs_no_yes_and_leaves_a_lock_at_the_path_the_entry_names_that_the_lock_s_own_parse_reads_back()
 {
    let root = ScratchRoot::new();
    with_apt(&root);
    let project = locked_project();
    let before = root.listing();

    let run = project.lusid_as_root(&[
        "--no-tui",
        "preview",
        MACHINE,
        "--root",
        &root.arg(),
        "--write-lock",
    ]);

    assert_eq!(run.code, Some(0), "{run}");
    let lock = Lock::read(&project.project_dir().join(PLACE))
        .unwrap_or_else(|error| panic!("the lock's own parse reads the file back: {error}\n{run}"));
    let packages: Vec<(&str, &str, &str, &str)> = lock
        .packages
        .iter()
        .map(|held| {
            (
                held.name.as_str(),
                held.version.as_str(),
                held.arch.as_str(),
                &held.sha256[..1],
            )
        })
        .collect();
    assert_eq!(
        packages,
        [
            ("app", "1.0", "all", "a"),
            ("curl", "8.14.1-2", "amd64", "b")
        ],
        "{run}"
    );
    let sources: Vec<(&str, &str, Option<&str>)> = lock
        .sources
        .iter()
        .map(|held| {
            (
                held.uri.as_str(),
                held.suite.as_str(),
                held.snapshot.as_deref(),
            )
        })
        .collect();
    assert_eq!(
        sources,
        [
            (
                "http://deb.example.com/debian",
                "trixie",
                Some("20261201T000000Z")
            ),
            ("https://apt.example.com/tools", "stable", None),
        ],
        "{run}"
    );
    assert!(
        run.stderr
            .contains(&format!("lock: wrote {PLACE}: 2 package(s) of 2 source(s)")),
        "{run}"
    );

    // The root differs only under apt's own lists.
    let changed = root.changed_since(&before);
    assert_eq!(changed, [format!("added: {LISTS}/fetched")], "{run}");
}

// Rests on a build for Linux, which alone builds a root, and on a user
// namespace, which Linux alone has.
#[cfg(target_os = "linux")]
#[test]
fn a_source_that_can_be_pinned_to_no_instant_is_named_in_the_preview_s_output_and_one_at_an_instant_is_not()
 {
    let root = ScratchRoot::new();
    with_apt(&root);
    let project = locked_project();

    let run = project.lusid_as_root(&[
        "--no-tui",
        "preview",
        MACHINE,
        "--root",
        &root.arg(),
        "--write-lock",
    ]);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(
        run.stderr.contains(
            "lock: the source https://apt.example.com/tools stable is pinned to no instant"
        ),
        "{run}"
    );
    assert!(
        !run.stderr
            .contains("the source http://deb.example.com/debian trixie is pinned to no instant"),
        "{run}"
    );
}

// Rests on an entry's `lock`, which holds apt's packages: a `lusid.toml`
// whose Windows entry has one does not load.
#[cfg(unix)]
#[test]
fn writing_a_lock_on_a_way_in_that_is_neither_a_root_nor_the_dev_vm_with_no_yes_is_refused_and_no_fetch_is_started()
 {
    let project = locked_project();

    // The local way, with no --yes and no terminal: the test's stdin is
    // closed.
    let run = project.lusid(&["--no-tui", "preview", MACHINE, "--write-lock"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        run.stderr
            .contains("writing the lock of the machine scratch waits for a yes"),
        "{run}"
    );
    // No worker was started, and only a worker fetches.
    assert!(!project.has_records_dir(), "a worker ran: {run}");
    assert!(
        !project.project_dir().join(PLACE).exists(),
        "a lock was written: {run}"
    );
}

#[test]
fn writing_the_lock_of_a_machine_whose_entry_names_none_is_refused_by_name_before_anything_is_started()
 {
    let project = ScratchProject::new();
    project.write_plan(PLAN);

    let run = project.lusid(&["--no-tui", "preview", MACHINE, "--write-lock", "--yes"]);

    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        run.stderr
            .contains("the entry of the machine scratch names no lock"),
        "{run}"
    );
    assert!(!project.has_records_dir(), "a worker ran: {run}");
}

/// The MCP server's preview is given no yes: the yes that writes a lock
/// is a person's, on their own command. So its tool takes no word that
/// would write a lock, a call that holds one is refused, and a preview
/// of a locked machine whose lock is not there is refused as any is,
/// and writes none.
// Rests on an entry's `lock`, which holds apt's packages: a `lusid.toml`
// whose Windows entry has one does not load.
#[cfg(unix)]
#[test]
fn the_mcp_server_s_plan_preview_writes_no_lock_and_takes_no_word_that_would() {
    let project = locked_project();

    let ((tools, with_the_word, plain), run) = project.mcp(&["mcp"], async |client| {
        let tools = client.list_all_tools().await.expect("list the tools");
        let mut calls = Vec::new();
        for word in ["write_lock", "yes"] {
            let arguments = json!({ "machine": MACHINE, word: true });
            let arguments = arguments.as_object().expect("an object").clone();
            let call = CallToolRequestParams::new("plan_preview").with_arguments(arguments);
            // Refused as the protocol's error or as the tool's.
            let refused = match client.call_tool(call).await {
                Err(error) => error.to_string(),
                Ok(result) => {
                    assert_eq!(result.is_error, Some(true), "{word}: {result:?}");
                    format!("{result:?}")
                }
            };
            calls.push((word, refused));
        }
        let plain = crate::mcp::plan_preview(client, MACHINE).await;
        (tools, calls, plain)
    });

    assert_eq!(run.code, Some(0), "{run}");
    let tool = tools
        .iter()
        .find(|tool| tool.name == "plan_preview")
        .expect("the server lists plan_preview");
    let schema = serde_json::to_value(&tool.input_schema).expect("encode the schema");
    let properties: Vec<&str> = schema["properties"]
        .as_object()
        .expect("the tool's properties")
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(properties, ["dev", "machine", "select"], "{schema}");
    for (word, refused) in &with_the_word {
        assert!(
            refused.contains(word),
            "{word} is refused by name: {refused}"
        );
    }
    assert_eq!(plain.is_error, Some(true), "{plain:?}");
    assert!(
        crate::mcp::text(&plain).contains("is not there"),
        "the missing lock refuses the preview: {plain:?}"
    );
    assert!(
        !project.project_dir().join(PLACE).exists(),
        "the server wrote a lock: {run}"
    );
}
