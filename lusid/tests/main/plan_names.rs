//! A plan file is named by its place in the project: its location relative
//! to the directory that holds `lusid.toml`, with no `.` and no `..` in
//! it. The name is what a plan error's `file`, the plain log and each id of
//! the tree call the file, and a relative host path is spelled one way too.

use std::path::Path;
// Used by tests that rest on Unix alone.
#[cfg(unix)]
use std::{fs, os::unix::fs::symlink};

use serde_json::Value;

use lusid_apply_stdio::{RunEnding, RunError, RunErrorKind, SourcePosition};

use crate::atom_names::stream_names;
use crate::harness::{
    MACHINE, PLAN_NAME, Run, ScratchProject, directory_plan, ending, final_line, in_a_plan, key_of,
    text_in_a_plan,
};

/// A plan of one item `id`, a call of the plan file `module` names.
fn calling(module: &str, id: &str) -> String {
    format!(
        r#"name: "caller"
version: "0.1.0"

setup: (params, system) =>
  - module: {}
    id: "{id}"
"#,
        text_in_a_plan(module)
    )
}

/// A plan of one item `id`, which holds the file at `path` to what
/// `source` holds, a host path as the plan writes it.
fn sourcing(id: &str, source: &str, path: &Path) -> String {
    sourcing_from(id, &text_in_a_plan(source), path)
}

/// As [`sourcing`], with the source a rimu expression, which starts on
/// line 9 at column 15.
fn sourcing_from(id: &str, source: &str, path: &Path) -> String {
    format!(
        r#"name: "sourcing"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "{id}"
    params:
      state: "sourced"
      source: {source}
      path: {}
"#,
        in_a_plan(path)
    )
}

/// [`directory_plan`] with its mistake: no directory has the state
/// "presnt", on line 8 from column 14.
fn mistaken_plan(project: &ScratchProject) -> String {
    directory_plan(&project.target()).replace("present", "presnt")
}

/// The error of a preview of `project` that fails on its plan, with the file
/// and the place its kind holds.
fn plan_error(project: &ScratchProject) -> (RunError, String, SourcePosition) {
    let run = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(1), "{run}");
    let RunEnding::Failed { error } = ending(&run) else {
        panic!("the run ended failed: {run}");
    };
    let RunErrorKind::Plan {
        file,
        span: Some(span),
    } = error.kind.clone()
    else {
        panic!("a plan error with its place: {run}");
    };
    (error, file, span.start)
}

/// Every string in `value`, with those nested in it.
fn strings(value: &Value) -> Vec<&str> {
    match value {
        Value::String(string) => vec![string.as_str()],
        Value::Array(items) => items.iter().flat_map(strings).collect(),
        Value::Object(fields) => fields.values().flat_map(strings).collect(),
        _ => Vec::new(),
    }
}

/// Every value held under the field `name` in `value`, at any depth.
pub(crate) fn fields_named<'a>(value: &'a Value, name: &str) -> Vec<&'a Value> {
    match value {
        Value::Array(items) => items
            .iter()
            .flat_map(|item| fields_named(item, name))
            .collect(),
        Value::Object(fields) => fields
            .iter()
            .flat_map(|(key, held)| {
                let mut found = fields_named(held, name);
                if key == name {
                    found.push(held);
                }
                found
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The events of `run`'s stream, each as JSON.
fn stream(run: &Run) -> Vec<Value> {
    run.stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("each line of the stream is JSON"))
        .collect()
}

#[test]
fn a_plan_error_names_its_file_by_its_place_in_the_project_with_its_line_and_column() {
    let project = ScratchProject::new();
    project.plan_at("./plans/./web.lusid");
    project.write_at("plans/web.lusid", &mistaken_plan(&project));

    let (error, file, start) = plan_error(&project);
    assert_eq!(file, "plans/web.lusid");
    assert_eq!((start.line, start.column), (8, 14));
    assert!(error.message.contains("presnt"), "{}", error.message);

    // The plain log's line shows all three.
    let run = project.lusid(&["--no-tui", "preview", MACHINE]);
    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        final_line(&run).starts_with("run failed (plan): plans/web.lusid:8:14: "),
        "{run}"
    );
}

#[test]
fn an_error_in_a_nested_plan_called_through_a_dot_and_a_dot_dot_names_the_nested_file_with_neither()
{
    let project = ScratchProject::new();
    project.plan_at("./plans/web.lusid");
    project.write_at(
        "plans/web.lusid",
        &calling("./../shared/./tools.lusid", "tools"),
    );
    project.write_at("shared/tools.lusid", &mistaken_plan(&project));

    let (_, file, start) = plan_error(&project);
    assert_eq!(file, "shared/tools.lusid");
    assert_eq!((start.line, start.column), (8, 14));

    let run = project.lusid(&["--no-tui", "preview", MACHINE]);
    assert!(
        final_line(&run).starts_with("run failed (plan): shared/tools.lusid:8:14: "),
        "{run}"
    );
}

// Rests on a link, which lusid's tests make on Unix alone.
#[cfg(unix)]
#[test]
fn a_dot_dot_that_follows_a_symlink_is_a_plan_error_that_names_the_symlink() {
    let project = ScratchProject::new();
    // By its text `./linked/../tools.lusid` is the project's `tools.lusid`,
    // which is there. On disk it is `tools.lusid` beside where the
    // symlink leads, outside the project.
    let elsewhere = project.target();
    fs::create_dir_all(elsewhere.join("real")).expect("create where the symlink leads");
    symlink(elsewhere.join("real"), project.project_dir().join("linked"))
        .expect("create the symlink");
    project.write_at("tools.lusid", &directory_plan(&elsewhere.join("made")));
    project.write_plan(&calling("./linked/../tools.lusid", "tools"));

    // The error is at the module's string, on line 5 from column 13.
    let (error, file, start) = plan_error(&project);
    assert_eq!(file, PLAN_NAME);
    assert_eq!((start.line, start.column), (5, 13));
    assert!(
        error
            .message
            .contains(r#"a ".." in it follows the symlink "linked""#),
        "{}",
        error.message
    );

    // A host path is held to the same rule, at the path's place: on
    // line 9 from column 15.
    project.write_plan(&sourcing(
        "motd",
        "./linked/../motd",
        &elsewhere.join("made"),
    ));
    let (error, file, start) = plan_error(&project);
    assert_eq!(file, PLAN_NAME);
    assert_eq!((start.line, start.column), (9, 15));
    assert!(
        error.message.contains(
            r#"Host-path "linked/../motd" cannot be spelled one way: a ".." in it follows the symlink "linked""#
        ),
        "{}",
        error.message
    );

    // A `..` that follows a directory is taken out by the text.
    fs::create_dir(project.project_dir().join("plain")).expect("create a directory");
    project.write_plan(&calling("./plain/../tools.lusid", "tools"));
    let run = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(0), "{run}");

    // A machine's plan is held to the rule too: `lusid` refuses it before
    // any worker starts, and names the machine.
    project.write_plan(&directory_plan(&elsewhere.join("made")));
    project.plan_at("./linked/../plan.lusid");
    let run = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.stdout, "", "{run}");
    assert!(
        run.stderr.contains(
            r#"machine "scratch": the plan "./linked/../plan.lusid" is no plan file of the project"#
        ) && run
            .stderr
            .contains(r#"a ".." in it follows the symlink "linked""#),
        "{run}"
    );
}

/// A run that is staged the project reads a copy that holds no symlink,
/// so it would take the `..` out by the text. A run in a dev VM that
/// mounts the project would end on the mistake, as a run here does.
/// `lusid` reads the plan here first, and starts neither: no VM is brought
/// up and no connection is tried, and the error is the one a check gives.
// Rests on a build for Linux, which alone holds the dev VM and the way
// over SSH.
#[cfg(target_os = "linux")]
#[test]
fn a_dot_dot_that_follows_a_symlink_starts_no_run_in_a_dev_vm_or_over_ssh() {
    let project = ScratchProject::new();
    let elsewhere = project.target();
    fs::create_dir_all(elsewhere.join("real")).expect("create where the symlink leads");
    symlink(elsewhere.join("real"), project.project_dir().join("linked"))
        .expect("create the symlink");
    project.write_at("tools.lusid", &directory_plan(&elsewhere.join("made")));
    // A host in a domain that names no machine.
    project.add_machine("web", "web-a", r#"remote = { host = "web-a.invalid" }"#);

    let plans = [
        calling("./linked/../tools.lusid", "tools"),
        sourcing("motd", "./linked/../motd", &elsewhere.join("made")),
    ];
    for plan in plans {
        project.write_plan(&plan);
        let checked = project.lusid(&["check", "web"]);
        assert_eq!(checked.code, Some(1), "{checked}");
        let mistake = checked
            .stdout
            .trim_end()
            .strip_prefix("[mistake] web ")
            .unwrap_or_else(|| panic!("a check calls the plan a mistake: {checked}"));
        assert!(
            mistake.contains(r#"follows the symlink "linked""#),
            "{checked}"
        );

        // The run in the dev VM is told no directory to keep a VM under,
        // so one that went on past the refusal would stop there, with
        // another error and before any VM.
        let no_data_dir: [&str; 2] = ["HOME", "XDG_DATA_HOME"];
        let runs: [(&[&str], &[&str]); 3] = [
            (&[], &["preview", "web", "--json"]),
            (&[], &["--no-tui", "apply", "web", "-y"]),
            (&no_data_dir, &["preview", MACHINE, "--dev", "--json"]),
        ];
        for (unset, args) in runs {
            let run = project.lusid_without(unset, args);
            assert_eq!(run.code, Some(1), "{args:?}: {run}");
            assert_eq!(run.stdout, "", "{args:?}: {run}");
            assert!(
                run.stderr
                    .contains("the plan has a mistake, and no run was started")
                    && run.stderr.contains(mistake),
                "{args:?}: {run}"
            );
        }
    }
}

/// The dev VM of an entry with no `remote` mounts the project and nothing
/// else of this machine, so a source that a symlink leads to outside the
/// project is not there in the VM. `lusid` reads the plan here first and
/// starts no such run: it names the source and where it leads, and no VM
/// is brought up. A check calls the plan sound, as it reads on this
/// machine.
// Rests on a build for Linux, which alone holds the dev VM.
#[cfg(target_os = "linux")]
#[test]
fn a_source_that_a_symlink_leads_to_outside_the_project_starts_no_run_in_the_dev_vm_of_an_entry_with_no_remote()
 {
    let project = ScratchProject::new();
    let elsewhere = project.target();
    fs::create_dir_all(&elsewhere).expect("create a directory outside the project");
    fs::write(elsewhere.join("zshrc"), "outside\n").expect("write the file outside the project");
    symlink(elsewhere.join("zshrc"), project.project_dir().join("zshrc"))
        .expect("create the symlink");
    project.write_plan(&sourcing("zshrc", "./zshrc", &elsewhere.join("made")));

    let checked = project.lusid(&["check", MACHINE]);
    assert_eq!(checked.code, Some(0), "{checked}");

    // The run is told no directory to keep a VM under, so one that went
    // on past the refusal would stop there, with another error.
    let run = project.lusid_without(
        &["HOME", "XDG_DATA_HOME"],
        &["preview", MACHINE, "--dev", "--json"],
    );

    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.stdout, "", "{run}");
    assert!(
        run.stderr
            .contains("the plan reads zshrc of the project, which leads to ")
            && run.stderr.contains("outside the project")
            && run.stderr.contains("none was started"),
        "{run}"
    );
}

#[test]
fn no_id_in_the_tree_a_preview_sends_holds_an_absolute_path() {
    let project = ScratchProject::new();
    project.plan_at("./plans/web.lusid");
    project.write_at(
        "plans/web.lusid",
        &calling("../shared/tools.lusid", "tools"),
    );
    project.write_at("shared/tools.lusid", &directory_plan(&project.target()));

    let run = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(0), "{run}");
    let events = stream(&run);

    // Each `plan_id` is the name of the file its item stands in.
    let mut plan_ids: Vec<String> = events
        .iter()
        .flat_map(|event| fields_named(event, "plan_id"))
        .map(Value::to_string)
        .collect();
    plan_ids.sort();
    plan_ids.dedup();
    assert_eq!(
        plan_ids,
        [
            r#"{"Path":"plans/web.lusid"}"#,
            r#"{"Path":"shared/tools.lusid"}"#
        ],
        "{run}"
    );

    // And no id of a node holds an absolute path anywhere in it.
    let ids: Vec<&Value> = events
        .iter()
        .flat_map(|event| fields_named(event, "meta"))
        .flat_map(|meta| fields_named(meta, "id"))
        .collect();
    assert!(!ids.is_empty(), "{run}");
    for id in ids {
        let absolute: Vec<&str> = strings(id)
            .into_iter()
            .filter(|string| Path::new(string).has_root())
            .collect();
        assert_eq!(absolute, [""; 0], "{id}: {run}");
    }
}

#[test]
fn a_file_atom_sourced_from_a_dot_path_shows_its_source_with_no_dot_part() {
    let project = ScratchProject::new();
    project.plan_at("./plans/web.lusid");
    project.write_at("plans/files/x", "x\n");
    project.write_at(
        "plans/web.lusid",
        &sourcing("x", "./files/x", &project.target().join("x")),
    );

    let run = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(0), "{run}");

    // The source is named by its place in the project, spelled one way,
    // wherever the stream shows it.
    let events = stream(&run);
    let shown: Vec<&str> = events
        .iter()
        .flat_map(strings)
        .filter(|string| string.ends_with("files/x"))
        .collect();
    assert!(!shown.is_empty(), "{run}");
    for string in shown {
        assert_eq!(string, "plans/files/x", "{run}");
    }
}

/// Two plan files in two directories reach one host file, each by its own
/// relative path. The source has one spelling, so the two items agree and
/// are one atom.
#[test]
fn one_host_file_that_plan_files_in_two_directories_reach_is_one_source() {
    let project = ScratchProject::new();
    let motd = project.target().join("motd");
    project.write_at("shared/motd", "hello\n");
    project.write_at(
        "web/tools.lusid",
        &sourcing("motd", "../shared/motd", &motd),
    );
    let mut plan = sourcing("motd", "./shared/motd", &motd);
    plan.push_str("  - module: \"./web/tools.lusid\"\n    id: \"web\"\n");
    project.write_plan(&plan);

    let run = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        stream_names(&run),
        [(
            key_of("file", &motd),
            vec!["motd".to_owned(), "web/motd".to_owned()]
        )],
        "{run}"
    );
}

#[test]
fn a_plan_outside_the_project_is_refused_by_name() {
    // A machine's plan: `lusid` refuses it before any worker starts.
    let project = ScratchProject::new();
    project.keep("outside.lusid", &directory_plan(&project.target()));
    project.plan_at("../outside.lusid");

    let run = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.stdout, "", "{run}");
    let refusal = format!(
        r#"machine "scratch": the plan "../outside.lusid" is no plan file of the project at {:?}: it is outside the project"#,
        project.project_dir()
    );
    assert!(run.stderr.contains(&refusal), "{run}");

    // A module a plan calls: a plan error at the module's string, on
    // line 5 from column 13.
    let project = ScratchProject::new();
    project.keep("outside.lusid", &directory_plan(&project.target()));
    project.write_plan(&calling("../outside.lusid", "outside"));

    let (error, file, start) = plan_error(&project);
    assert_eq!(file, PLAN_NAME);
    assert_eq!((start.line, start.column), (5, 13));
    assert!(
        error.message.contains(
            r#"module "../outside.lusid" names no plan file of the project: it is outside the project"#
        ),
        "{}",
        error.message
    );

    // A module that is an absolute path is refused wherever it leads, a
    // file of the project among them: the project is another directory on
    // the next machine.
    let project = ScratchProject::new();
    project.write_at("tools.lusid", &directory_plan(&project.target()));
    let absolute = project.project_dir().join("tools.lusid");
    project.write_plan(&calling(&absolute.to_string_lossy(), "tools"));

    let (error, file, start) = plan_error(&project);
    assert_eq!(file, PLAN_NAME);
    assert_eq!((start.line, start.column), (5, 13));
    assert!(
        error.message.contains("it is an absolute path"),
        "{}",
        error.message
    );
}

/// A machine's `plan` that leaves the project and comes back, by the name
/// of the project's directory here, is refused as `lusid.toml` loads: that
/// name is another in the next clone.
#[test]
fn a_plan_that_leaves_the_project_and_comes_back_is_refused_by_a_check_as_an_error_of_lusid_toml_that_names_the_machine()
 {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let dir_name = project
        .project_dir()
        .file_name()
        .expect("the project's directory has a name")
        .to_string_lossy()
        .into_owned();
    let plan = format!("../{dir_name}/{PLAN_NAME}");
    project.plan_at(&plan);

    let run = project.lusid(&["check", MACHINE]);

    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.stdout, "", "{run}");
    let refusal = format!(
        r#"machine "{MACHINE}": the plan "{plan}" is no plan file of the project at {:?}: it is outside the project"#,
        project.project_dir()
    );
    assert!(run.stderr.contains(&refusal), "{run}");
}

/// Hold that the plan of `project` is a plan error that says `refusal`, on
/// line 9 at `column`, in a check, a preview and an apply on this machine,
/// and that the apply made nothing. With `names_no_location`, the message
/// holds no location in the project's temp dir.
fn assert_host_path_refused(
    project: &ScratchProject,
    refusal: &str,
    column: usize,
    names_no_location: bool,
) {
    let place = format!("(plan): {PLAN_NAME}:9:{column}: ");

    let checked = project.lusid(&["check", MACHINE]);
    assert_eq!(checked.code, Some(1), "{checked}");
    assert!(
        checked
            .stdout
            .starts_with(&format!("[mistake] {MACHINE} {place}"))
            && checked.stdout.contains(refusal),
        "{checked}"
    );

    let (error, file, start) = plan_error(project);
    assert_eq!(file, PLAN_NAME);
    assert_eq!((start.line, start.column), (9, column));
    assert!(error.message.contains(refusal), "{}", error.message);
    if names_no_location {
        let temp = project.project_dir();
        let temp = temp.parent().expect("the project is in the temp dir");
        for said in [&error.message, &checked.stdout] {
            assert!(!said.contains(&*temp.to_string_lossy()), "{said}");
        }
    }

    let run = project.lusid(&["--no-tui", "apply", MACHINE, "-y"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert!(
        final_line(&run).starts_with(&format!("run failed {place}")),
        "{run}"
    );
    assert!(!project.target().exists(), "{run}");
}

/// Every file a plan reads lies in the project. A host path that leads
/// outside it names another file where a copy of the project is read, in
/// a dev VM or over SSH, or none.
#[test]
fn a_relative_host_path_that_leads_outside_the_project_is_a_plan_error_at_the_path_s_place_in_a_check_and_a_local_run()
 {
    let project = ScratchProject::new();
    // The file is there: the path is refused for where it leads.
    project.keep("motd", "hello\n");
    project.write_plan(&sourcing("motd", "../motd", &project.target()));
    assert_host_path_refused(
        &project,
        r#"Host-path "../motd" leads outside the project"#,
        15,
        true,
    );

    // From a plan file below the project's directory too, by a path that
    // goes down before it climbs out.
    project.plan_at("./plans/web.lusid");
    project.write_at(
        "plans/web.lusid",
        &sourcing("motd", "./files/../../../motd", &project.target()),
    );
    let (error, file, start) = plan_error(&project);
    assert_eq!(file, "plans/web.lusid");
    assert_eq!((start.line, start.column), (9, 15));
    assert!(
        error
            .message
            .contains(r#"Host-path "./files/../../../motd" leads outside the project"#),
        "{}",
        error.message
    );
}

/// A value of `host_path()` is held to the rule a string is. And an
/// absolute argument is refused wherever it leads, a file of the project
/// among them: the project is another directory on the next machine.
#[test]
fn host_path_called_with_a_path_that_leads_outside_the_project_or_with_an_absolute_path_inside_it_is_a_plan_error_at_its_place_in_a_check_and_a_local_run()
 {
    let project = ScratchProject::new();
    project.keep("motd", "hello\n");
    let plan = sourcing_from("motd", r#"host_path("../motd")"#, &project.target());
    project.write_plan(&plan);
    assert_host_path_refused(
        &project,
        r#"Host-path "../motd" leads outside the project"#,
        15,
        true,
    );

    // The argument stands after `host_path(`, at column 25. The message
    // holds the path as the plan wrote it.
    let project = ScratchProject::new();
    project.write_at("motd", "hello\n");
    let inside = project.project_dir().join("motd");
    let call = format!("host_path({})", in_a_plan(&inside));
    project.write_plan(&sourcing_from("motd", &call, &project.target()));
    assert_host_path_refused(
        &project,
        "a path relative to the plan file that calls host_path()",
        25,
        false,
    );

    // The same file by a relative path is sound.
    let relative = sourcing_from("motd", r#"host_path("./motd")"#, &project.target());
    project.write_plan(&relative);
    let checked = project.lusid(&["check", MACHINE]);
    assert_eq!(checked.code, Some(0), "{checked}");
}

/// Have `project`'s machine take the plan `plan`, and hold that a preview
/// is refused before any worker starts, with the machine named and `why`.
fn assert_plan_refused(project: &ScratchProject, plan: &str, why: &str) {
    project.plan_at(plan);
    let run = project.lusid(&["preview", MACHINE, "--json"]);
    assert_eq!(run.code, Some(1), "{run}");
    assert_eq!(run.stdout, "", "{run}");
    let refusal = format!(
        r#"machine "scratch": the plan {plan:?} is no plan file of the project at {:?}: {why}"#,
        project.project_dir()
    );
    assert!(run.stderr.contains(&refusal), "{run}");
}

#[test]
fn an_absolute_plan_is_refused_by_name_wherever_it_leads() {
    // A file of the project among them: the project is another directory in
    // the next checkout, and through a symlink in this one.
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let inside = project.project_dir().join(PLAN_NAME);
    assert_plan_refused(
        &project,
        &inside.to_string_lossy(),
        "it is an absolute path",
    );

    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    let outside = project.keep("outside.lusid", &directory_plan(&project.target()));
    assert_plan_refused(
        &project,
        &outside.to_string_lossy(),
        "it is an absolute path",
    );
}

#[test]
fn a_plan_that_names_the_project_directory_is_refused_as_naming_no_file() {
    let project = ScratchProject::new();
    project.write_plan(&directory_plan(&project.target()));
    assert_plan_refused(
        &project,
        ".",
        "it names the project's own directory, and no file",
    );
}
