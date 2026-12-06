//! `machines list --json` prints the project's machines as one JSON array
//! on stdout, and nothing else there. A `lusid.toml` with a machine id that
//! is not one name lists none.

use std::fs;

use serde_json::{Value, json};

use lusid_system::{Arch, Hostname};

use crate::harness::{ScratchProject, directory_plan};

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
fn a_machine_id_that_is_not_one_name_is_refused_by_name_before_any_machine_is_reached() {
    // An id names its machine's dev VM's directory: `web/../scratch` would
    // name the VM of `scratch`, and `..` a directory that is not lusid's.
    let hostname = Hostname::get().expect("read this machine's hostname");
    for (key, id, why) in [
        (r#""web/../scratch""#, "web/../scratch", "it holds a `/`"),
        (r#""..""#, "..", "it is `..`"),
        (r#""""#, "", "it is empty"),
    ] {
        let project = ScratchProject::new();
        project.write_plan(&directory_plan(&project.target()));
        project.add_machine(key, hostname.as_ref(), "");
        let refusal = format!("machine id {id:?} is not one name: {why}");

        let run = project.lusid(&["machines", "list"]);
        assert_eq!(run.code, Some(1), "{run}");
        assert_eq!(run.stdout, "", "{run}");
        assert!(run.stderr.contains(&refusal), "{run}");

        // A verb that would reach the machine stops at the same refusal,
        // with no worker started on this one.
        let run = project.lusid(&["preview", id, "--json"]);
        assert_eq!(run.code, Some(1), "{run}");
        assert_eq!(run.stdout, "", "{run}");
        assert!(run.stderr.contains(&refusal), "{run}");
        assert!(!project.has_records_dir(), "no worker ran: {run}");
    }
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
