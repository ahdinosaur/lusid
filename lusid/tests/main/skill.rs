//! The skill `skills/lusid-plans`: the page that teaches an agent to write
//! a plan and take it to a machine, and the example project beside it.
//! What the page shows is held to the `lusid` it ships beside: its example
//! is a sound project, each command line it shows reads, each MCP tool it
//! names is served, and each file it links is there.

use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
};

use clap::Parser;

use crate::harness::ScratchProject;

/// The page.
const PAGE: &str = include_str!("../../../skills/lusid-plans/SKILL.md");

/// Where a link of the page to a file of this repository starts. The page
/// links by URL, since a user copies the skill out of the repository.
const REPOSITORY: &str = "https://github.com/ahdinosaur/lusid/blob/main/";

/// The words the page writes with a `_` that are no tool's name: fields of
/// a plan item, and an argument of a tool.
const NO_TOOLS: [&str; 5] = [
    "is_installed",
    "on_change",
    "required_by",
    "change_set",
    "would_be_left",
];

/// The tools of the loop, which the page must name.
const LOOP_TOOLS: [&str; 4] = [
    "plan_rehearse",
    "plan_preview",
    "change_set_apply",
    "run_events",
];

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crate is in the repository")
        .to_owned()
}

fn skill() -> PathBuf {
    repository().join("skills/lusid-plans")
}

/// The page's lines outside its fences, and the lines inside them with the
/// language of each one's fence.
struct Lines {
    prose: Vec<&'static str>,
    fenced: Vec<(&'static str, &'static str)>,
}

fn page_lines() -> Lines {
    let mut lines = Lines {
        prose: Vec::new(),
        fenced: Vec::new(),
    };
    let mut fence = None;
    for line in PAGE.lines() {
        match (fence, line.trim_start().strip_prefix("```")) {
            (None, Some(language)) => fence = Some(language),
            (Some(_), Some(_)) => fence = None,
            (Some(language), None) => lines.fenced.push((language, line)),
            (None, None) => lines.prose.push(line),
        }
    }
    assert!(fence.is_none(), "a fence of the page is not closed");
    lines
}

/// Every text the page's prose writes between two backticks.
fn code_spans() -> Vec<&'static str> {
    page_lines()
        .prose
        .iter()
        .flat_map(|line| line.split('`').skip(1).step_by(2))
        .collect()
}

/// Every `lusid` command line the page shows: a line of a fence, or a text
/// between two backticks, that starts with the program's name and goes on.
/// The name alone is no command line.
fn command_lines() -> Vec<&'static str> {
    let lines = page_lines();
    let fenced = lines.fenced.iter().map(|(_, line)| line.trim());
    fenced
        .chain(code_spans())
        .filter(|line| {
            let mut words = line.split_whitespace();
            words.next() == Some("lusid") && words.next().is_some()
        })
        .collect()
}

/// Every target of a link of the page: the text between `](` and `)`.
fn link_targets() -> Vec<&'static str> {
    PAGE.split("](")
        .skip(1)
        .map(|rest| rest.split(')').next().expect("a split has a first part"))
        .collect()
}

/// Copy every file under `from` into `project`, at its place under `from`.
fn copy_into(project: &ScratchProject, from: &Path, below: &Path) {
    for entry in fs::read_dir(from.join(below)).expect("read the example's directory") {
        let entry = entry.expect("read an entry of the example");
        let name = below.join(entry.file_name());
        if entry.file_type().expect("read the entry's type").is_dir() {
            copy_into(project, from, &name);
        } else {
            let text = fs::read_to_string(entry.path()).expect("read a file of the example");
            project.write_at(name.to_str().expect("a UTF-8 name"), &text);
        }
    }
}

#[test]
fn check_over_the_skill_s_example_project_exits_0_and_calls_every_machine_s_plan_sound() {
    let example = skill().join("example");
    // The copy holds the example's `lusid.toml` too, in place of the
    // scratch project's own.
    let project = ScratchProject::new();
    copy_into(&project, &example, Path::new(""));

    let run = project.lusid(&["check"]);

    assert_eq!(run.code, Some(0), "{run}");
    let lines: Vec<&str> = run.stdout.lines().collect();
    assert!(!lines.is_empty(), "the example declares a machine: {run}");
    for line in lines {
        assert!(line.starts_with("[sound] "), "{run}");
    }
}

#[test]
fn each_lusid_command_line_the_skill_s_page_shows_is_one_the_command_line_reads() {
    let shown = command_lines();

    let mut verbs = BTreeSet::new();
    for line in &shown {
        // The words are split at spaces alone, so a line that needs a
        // shell's quoting to read would be held to another line than a
        // shell hands `lusid`.
        assert!(
            !line.contains(['"', '\'', '\\', '$', '|', ';', '&']),
            "the command line `{line}` needs a shell to split it"
        );
        // A redirection is the shell's, and `lusid` is handed what stands
        // before it.
        let words: Vec<&str> = line
            .split_whitespace()
            .take_while(|word| *word != ">")
            .collect();
        if let Err(error) = lusid::Cli::try_parse_from(&words) {
            panic!("the page shows `{line}`, which the command line refuses: {error}");
        }
        verbs.insert(words.get(1).copied().unwrap_or_default());
    }

    // The loop, by the verbs: a page that lost its fence would show no
    // line, and hold to nothing.
    for verb in ["check", "apply", "preview", "mcp"] {
        assert!(
            verbs.contains(verb),
            "the page shows no `lusid {verb}` line: {shown:?}"
        );
    }
    let lines = page_lines();
    let languages: BTreeSet<&str> = lines.fenced.iter().map(|(language, _)| *language).collect();
    assert_eq!(
        languages,
        BTreeSet::from(["sh"]),
        "every fence of the page holds command lines: a plan's text is a file of the example, which a check reads"
    );
    for (_, line) in &lines.fenced {
        assert!(
            shown.contains(&line.trim()),
            "the fenced line `{line}` is no `lusid` command line"
        );
    }
}

#[test]
fn each_mcp_tool_the_skill_s_page_names_is_in_the_server_s_tools_list() {
    let project = ScratchProject::new();
    let (tools, run) = project.mcp(&["mcp"], async |client| {
        client.list_all_tools().await.expect("list the tools")
    });
    assert_eq!(run.code, Some(0), "{run}");
    let served: BTreeSet<&str> = tools.iter().map(|tool| tool.name.as_ref()).collect();

    // A tool's name is lowercase words joined by `_`, and the page writes
    // each in backticks. Whatever else it writes so is in `NO_TOOLS`.
    let named: BTreeSet<&str> = code_spans()
        .into_iter()
        .filter(|span| span.contains('_'))
        .filter(|span| span.chars().all(|c| c.is_ascii_lowercase() || c == '_'))
        .filter(|span| !NO_TOOLS.contains(span))
        .collect();

    for name in &named {
        assert!(
            served.contains(name),
            "the page names `{name}`, which the server does not list: {served:?}"
        );
    }
    for name in LOOP_TOOLS {
        assert!(
            named.contains(name),
            "the page does not name the tool `{name}`: {named:?}"
        );
    }
    for word in NO_TOOLS {
        assert!(
            code_spans().contains(&word),
            "the page no longer writes `{word}`: take it out of `NO_TOOLS`"
        );
        assert!(
            !served.contains(word),
            "`{word}` is a tool now: take it out of `NO_TOOLS`"
        );
    }
}

#[test]
fn the_skill_s_page_names_the_catalog_tool_and_the_resources_page_and_each_file_it_links_is_there()
{
    assert!(
        code_spans().contains(&"resource_types"),
        "the page names the catalog tool"
    );
    let resources = format!("{REPOSITORY}docs/reference/resources.md");
    let targets = link_targets();
    assert!(
        targets.contains(&resources.as_str()),
        "the page links `docs/reference/resources.md`, for an agent with no MCP server: {targets:?}"
    );

    for target in targets {
        let file = target.split('#').next().expect("a split has a first part");
        let (root, name) = match file.strip_prefix(REPOSITORY) {
            Some(name) => (repository(), name),
            None => {
                assert!(
                    !file.contains("://"),
                    "the page links {target}, which no test can hold to this repository"
                );
                (skill(), file)
            }
        };
        assert!(
            root.join(name).exists(),
            "the page links {target}, and {name} is not there"
        );
    }
}
