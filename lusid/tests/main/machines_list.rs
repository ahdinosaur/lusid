//! `machines list --json` prints the project's machines as one JSON array
//! on stdout, and nothing else there.

use std::fs;

use serde_json::{Value, json};

use lusid_system::{Arch, Hostname};

use crate::harness::ScratchProject;

#[test]
fn machines_list_json_prints_the_machines_as_one_array_and_nothing_else() {
    let project = ScratchProject::new();
    let mut config = fs::read_to_string(project.config_file()).expect("read lusid.toml");
    config.push_str(
        r#"
[machines.web]
hostname = "web-a"
arch = "aarch64"
os = { type = "linux", linux = "arch" }
plan = "./plans/web.lusid"
remote = { host = "web-a.lan", port = 2222 }
"#,
    );
    fs::write(project.config_file(), config).expect("write lusid.toml");

    let run = project.lusid(&["machines", "list", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let machines: Value = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|error| panic!("stdout is not one JSON value ({error}): {run}"));
    let expected = json!([
        {
            "id": "scratch",
            "plan": project.plan_file(),
            "hostname": Hostname::get().expect("read this machine's hostname"),
            "arch": Arch::get(),
            "os": { "type": "linux", "linux": "debian", "debian": 13 },
            "remote": null,
        },
        {
            "id": "web",
            "plan": project.project_dir().join("plans/web.lusid"),
            "hostname": "web-a",
            "arch": "aarch64",
            "os": { "type": "linux", "linux": "arch" },
            "remote": { "user": "root", "host": "web-a.lan", "port": 2222 },
        },
    ]);
    assert_eq!(machines, expected, "{run}");
}

#[test]
fn machines_list_without_json_still_prints_the_table() {
    let project = ScratchProject::new();

    let run = project.lusid(&["machines", "list"]);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(
        serde_json::from_str::<Value>(&run.stdout).is_err(),
        "stdout is the table, not JSON: {run}"
    );
    let header = run
        .stdout
        .lines()
        .find(|line| line.starts_with('│'))
        .unwrap_or_else(|| panic!("the table has a header row: {run}"));
    let cells: Vec<&str> = header
        .split(['│', '┆'])
        .map(str::trim)
        .filter(|cell| !cell.is_empty())
        .collect();
    assert_eq!(
        cells,
        ["id", "plan", "hostname", "arch", "os", "remote"],
        "{run}"
    );
    assert!(
        run.stdout.contains("scratch"),
        "the table has the machine: {run}"
    );
}
