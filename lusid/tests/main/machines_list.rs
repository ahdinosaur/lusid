//! `machines list --json` prints the project's machines as one JSON array
//! on stdout, and nothing else there. A `lusid.toml` with a machine id that
//! is not one name lists none. A machine's plan file is shown by its name,
//! its place in the project, however the project is named.

use std::fs;
// Used by a test that rests on Unix alone.
#[cfg(unix)]
use std::{os::unix::fs::symlink, path::Path};

use serde_json::{Value, json};

use lusid_system::{Arch, Hostname};

use crate::harness::{PLAN_NAME, ScratchProject, directory_plan, this_os};

/// Give `project` a second machine, `web`, whose plan file is
/// `plans/web.lusid`.
fn add_web(project: &ScratchProject) {
    let mut config = fs::read_to_string(project.config_file()).expect("read lusid.toml");
    config.push_str(
        r#"
[machines.web]
hostname = "web-a"
arch = "aarch64"
os = { type = "linux", linux = "arch" }
plan = "./plans/web.lusid"
set = "lusid-test"
remote = { host = "web-a.lan", port = 2222 }
"#,
    );
    fs::write(project.config_file(), config).expect("write lusid.toml");
}

#[test]
fn machines_list_json_prints_the_machines_as_one_array_and_nothing_else() {
    let project = ScratchProject::new();
    add_web(&project);

    let run = project.lusid(&["machines", "list", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let machines: Value = serde_json::from_str(&run.stdout)
        .unwrap_or_else(|error| panic!("stdout is not one JSON value ({error}): {run}"));
    let expected = json!([
        {
            "id": "scratch",
            "plan": PLAN_NAME,
            "hostname": Hostname::get().expect("read this machine's hostname"),
            "arch": Arch::get(),
            "os": this_os(),
            "remote": null,
        },
        {
            "id": "web",
            "plan": "plans/web.lusid",
            "hostname": "web-a",
            "arch": "aarch64",
            "os": { "type": "linux", "linux": "arch" },
            "remote": { "user": "root", "host": "web-a.lan", "port": 2222 },
        },
    ]);
    assert_eq!(machines, expected, "{run}");
}

// Rests on a link, which lusid's tests make on Unix alone.
#[cfg(unix)]
#[test]
fn machines_list_json_gives_each_plan_by_its_name_whether_config_is_relative_absolute_or_a_symlink()
{
    let project = ScratchProject::new();
    add_web(&project);
    let project_dir = project.project_dir();
    let scratch = project_dir
        .parent()
        .expect("the project is in the temp dir");
    let link = scratch.join("linked-project");
    symlink(&project_dir, &link).expect("link to the project");

    let relative = Path::new(project_dir.file_name().expect("the project has a name"));
    for (dir, config) in [
        (scratch, relative),
        (scratch, project_dir.as_path()),
        (scratch, link.as_path()),
        (project_dir.as_path(), Path::new("lusid.toml")),
    ] {
        let run = project.lusid_naming_the_project(dir, config, &["machines", "list", "--json"]);

        assert_eq!(run.code, Some(0), "{config:?} in {dir:?}: {run}");
        let machines: Value = serde_json::from_str(&run.stdout)
            .unwrap_or_else(|error| panic!("stdout is not one JSON value ({error}): {run}"));
        let plans: Vec<&Value> = machines
            .as_array()
            .expect("the machines are an array")
            .iter()
            .map(|machine| &machine["plan"])
            .collect();
        assert_eq!(
            plans,
            [&json!(PLAN_NAME), &json!("plans/web.lusid")],
            "{config:?} in {dir:?}: {run}"
        );
    }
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

#[test]
fn the_machines_table_shows_each_plan_by_its_name() {
    let project = ScratchProject::new();
    add_web(&project);

    let run = project.lusid(&["machines", "list"]);

    assert_eq!(run.code, Some(0), "{run}");
    let rows: Vec<Vec<&str>> = run
        .stdout
        .lines()
        .filter(|line| line.starts_with('│'))
        .map(|line| {
            line.split(['│', '┆'])
                .map(str::trim)
                .filter(|cell| !cell.is_empty())
                .collect()
        })
        .collect();
    let plans: Vec<(&str, &str)> = rows.iter().skip(1).map(|row| (row[0], row[1])).collect();
    assert_eq!(
        plans,
        [("scratch", PLAN_NAME), ("web", "plans/web.lusid")],
        "{run}"
    );
    let project_dir = project.project_dir();
    assert!(
        !run.stdout.contains(&*project_dir.to_string_lossy()),
        "the table holds no location: {run}"
    );
}
