//! A run of `lusid` leaves its worker's record inside the project's temp
//! dir, where the harness hands every run its state directory.

use lusid_apply_stdio::{AppUpdate, RunKind};

use crate::harness::{MACHINE, PLAN_NAME, ScratchProject, directory_plan, events};

#[test]
fn an_apply_of_a_scratch_project_leaves_its_record_inside_the_project_s_temp_dir() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));

    let run = project.lusid(&["apply", MACHINE, "--yes", "--json"]);

    assert_eq!(run.code, Some(0), "{run}");
    let records = project.records();
    assert_eq!(records.len(), 1, "one run leaves one record: {run}");
    let (name, record) = &records[0];
    // Under `--json` the worker's lines are passed on as they were
    // written, so the record is what `lusid` printed.
    assert_eq!(record, &run.stdout, "{run}");
    let started = events(&run)
        .into_iter()
        .find_map(|event| match event {
            AppUpdate::RunStarted(start) => Some(start),
            _ => None,
        })
        .expect("the stream says what the run is");
    assert_eq!(&started.run.to_string(), name, "{run}");
    assert_eq!(started.kind, RunKind::Apply, "{run}");
    assert_eq!(started.plan, PLAN_NAME, "{run}");
}
