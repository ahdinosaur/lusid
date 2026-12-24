//! A locked machine refuses, before any probe, a fetch of its plan that
//! is not pinned and a source of apt's that its lock does not hold. A
//! machine with no lock is refused nothing.
//!
//! Each test runs the worker on the test's own machine, with a lock
//! written by hand. What the machine holds of apt's is the scratch's:
//! an `apt-config` written here names the sources files of the scratch,
//! and a `dpkg-query` that knows no package stands for dpkg, so no test
//! reads the sources or the packages of the machine it runs on.

use std::{fs, path::Path};

use crate::{
    git::{git, repository},
    harness::{Run, Scratch, run_worker_with_programs},
};

/// A `sudo` that grants: it runs the command it is handed, which may
/// open with variables for its environment, as apt's does.
pub(crate) const GRANTS: &str = "#!/bin/sh
[ \"$1\" = -A ] || { echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }
shift
exec env \"$@\"
";

/// The one source the scratch machine holds, in its one-line file.
const MACHINE_S: (&str, &str) = ("http://deb.debian.org/debian", "trixie");

/// A source in a part of the scratch machine's, which [`lock`] is not
/// told of.
const TOOLS: &str =
    "Types: deb\nURIs: https://apt.example.com/tools\nSuites: stable\nComponents: main\n";

/// A scratch machine that holds [`MACHINE_S`] as its one source.
fn machine() -> Scratch {
    let scratch = Scratch::where_a_program_runs();
    let apt = scratch.dir.path().join("apt");
    fs::create_dir_all(apt.join("sources.list.d")).expect("make apt's directory");
    let (uri, suite) = MACHINE_S;
    fs::write(
        apt.join("sources.list"),
        format!("deb {uri} {suite} main\n"),
    )
    .expect("write the sources");
    scratch
}

/// Write a lock that holds each of `sources` and no package, and return
/// its path.
fn lock(scratch: &Scratch, sources: &[(&str, &str)]) -> String {
    let mut lock = "version = 1\n".to_owned();
    for (uri, suite) in sources {
        lock.push_str(&format!(
            "\n[[source]]\nuri = \"{uri}\"\nsuite = \"{suite}\"\n"
        ));
    }
    let path = scratch.dir.path().join("machine.lock");
    fs::write(&path, lock).expect("write the lock");
    path.to_string_lossy().into_owned()
}

fn run(scratch: &Scratch, plan: &str, args: &[&str]) -> Run {
    let apt = scratch.dir.path().join("apt");
    let apt_config = format!(
        "#!/bin/sh\nprintf \"LIST='%s'\\nPARTS='%s'\\n\" '{}' '{}'\n",
        apt.join("sources.list").display(),
        apt.join("sources.list.d/").display()
    );
    let programs = [
        ("sudo", GRANTS),
        ("apt-config", apt_config.as_str()),
        ("dpkg-query", "#!/bin/sh\nexit 0\n"),
    ];
    run_worker_with_programs(scratch.dir.path(), plan, args, &programs)
}

/// A plan of one item, `item`.
fn plan(item: &str) -> String {
    format!("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n{item}")
}

/// A checkout of `repo` at `version`, under the scratch target.
fn checkout(repo: &Path, scratch: &Scratch, version: &str) -> String {
    plan(&format!(
        r#"  - module: "@resource/git"
    id: "dotfiles"
    params:
      repo: "{}"
      path: "{}/dotfiles"
      version: "{version}"
"#,
        repo.display(),
        scratch.target().display()
    ))
}

/// An apt repository whose key is trusted as its URL serves it.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const REPO_WITH_NO_FINGERPRINTS: &str = r#"  - module: "@resource/apt-repo"
    id: "tools"
    params:
      name: "lusid-test-not-pinned"
      uris: ["https://apt.example.com/tools"]
      suites: ["stable"]
      components: ["main"]
      key_url: "https://apt.example.com/tools/key.asc"
"#;

/// A pacman package, which no lock holds.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const PACMAN_PACKAGE: &str = r#"  - module: "@resource/pacman"
    id: "editor"
    params:
      package: "lusid-test-not-pinned"
"#;

/// An upgrade of every package pacman holds, which no lock holds
/// either.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
const PACMAN_UPGRADE: &str = r#"  - module: "@resource/pacman-upgrade"
    id: "upgrade"
"#;

/// The message of the error `run` ended with.
fn message(run: &Run) -> &str {
    let ended = run.events.last().expect("a final event");
    let message = &ended["RunEnded"]["Failed"]["error"]["message"];
    message.as_str().unwrap_or_default()
}

/// The run ended as a plan error whose message holds `named`, with no
/// probe started.
fn assert_refused_by_its_item(run: &Run, named: &str) {
    assert_eq!(run.code, Some(1), "{run}");
    let ended = run.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Plan", "{run}");
    assert_eq!(error["file"], "plan.lusid", "{run}");
    assert!(
        message(run).contains(named),
        "the error names the item: {run}"
    );
    assert_no_probe(run);
}

fn assert_no_probe(run: &Run) {
    assert_eq!(
        run.events_named("ResourceStatesNodeStart").len(),
        0,
        "no probe was started: {run}"
    );
}

/// The run was refused nothing as it began: it went on to its probes,
/// and its end says nothing of a lock.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
fn assert_refused_nothing(run: &Run) {
    assert!(
        !run.events_named("ResourceStatesNodeStart").is_empty(),
        "the run probes its plan: {run}"
    );
    assert!(!message(run).contains("locked"), "{run}");
}

#[test]
fn on_a_locked_machine_a_git_item_that_follows_a_branch_is_refused_by_its_name_and_one_at_a_commit_runs()
 {
    let scratch = machine();
    let repo = scratch.dir.path().join("repo");
    repository(&repo);
    let lock = lock(&scratch, &[MACHINE_S]);
    let made = scratch.target().join("dotfiles");

    let follows = checkout(&repo, &scratch, "live");
    for mode in ["--yes", "--preview"] {
        let run = run(&scratch, &follows, &[mode, "--lock", &lock]);
        assert_refused_by_its_item(
            &run,
            &format!("dotfiles in plan.lusid (git:{})", made.display()),
        );
        assert!(
            message(&run).contains("its `version`, \"live\", is no commit's full id"),
            "{run}"
        );
        assert!(!made.exists(), "nothing was cloned: {run}");
    }

    let commit = git(&repo, &["rev-parse", "live"]);
    let at_a_commit = checkout(&repo, &scratch, &commit);
    let run = run(&scratch, &at_a_commit, &["--yes", "--lock", &lock]);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(git(&made, &["rev-parse", "HEAD"]), commit, "{run}");
}

// Rests on apt_repo and pacman, resource types for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn on_a_locked_machine_an_apt_repo_item_whose_key_has_no_fingerprints_and_a_pacman_item_are_each_refused()
 {
    let scratch = machine();
    let lock = lock(&scratch, &[MACHINE_S]);
    for (item, named, why) in [
        (
            REPO_WITH_NO_FINGERPRINTS,
            "tools in plan.lusid (apt-repo:lusid-test-not-pinned)",
            "its key is trusted as `key_url` serves it",
        ),
        (
            PACMAN_PACKAGE,
            "editor in plan.lusid (pacman:lusid-test-not-pinned)",
            "a lock holds no package of its type yet",
        ),
    ] {
        let plan = plan(item);
        for mode in ["--yes", "--preview"] {
            let run = run(&scratch, &plan, &[mode, "--lock", &lock]);
            assert_refused_by_its_item(&run, named);
            assert!(message(&run).contains(why), "{run}");
        }
    }
}

/// On a locked machine a plan with the `pacman-upgrade` item is refused
/// by the item's name, an apply and a preview alike, before any probe:
/// no lock holds a package of pacman's. A run that leaves the item out
/// is refused nothing.
// Rests on pacman-upgrade, a resource type for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn a_plan_with_the_pacman_upgrade_item_is_refused_by_name_on_a_locked_machine_before_any_probe() {
    let scratch = machine();
    let lock = lock(&scratch, &[MACHINE_S]);
    let plan = plan(PACMAN_UPGRADE);
    for mode in ["--yes", "--preview"] {
        let run = run(&scratch, &plan, &[mode, "--lock", &lock]);
        assert_refused_by_its_item(&run, "upgrade in plan.lusid (pacman-upgrade:packages)");
        assert!(
            message(&run).contains("a lock holds no package of its type yet"),
            "{run}"
        );
    }

    let repo = scratch.dir.path().join("repo");
    repository(&repo);
    let commit = git(&repo, &["rev-parse", "live"]);
    let both = format!("{}{PACMAN_UPGRADE}", checkout(&repo, &scratch, &commit));
    let rest = run(
        &scratch,
        &both,
        &["--preview", "--lock", &lock, "--select", "dotfiles"],
    );
    assert_refused_nothing(&rest);
    assert_eq!(rest.code, Some(0), "{rest}");
}

#[test]
fn on_a_locked_machine_an_apt_source_the_lock_does_not_hold_is_refused_by_the_source_s_name() {
    let scratch = machine();
    let part = scratch.dir.path().join("apt/sources.list.d/tools.sources");
    fs::write(&part, TOOLS).expect("write the part");
    let repo = scratch.dir.path().join("repo");
    repository(&repo);
    let commit = git(&repo, &["rev-parse", "live"]);
    let plan = checkout(&repo, &scratch, &commit);

    let held = lock(&scratch, &[MACHINE_S]);
    for mode in ["--yes", "--preview"] {
        let run = run(&scratch, &plan, &[mode, "--lock", &held]);
        assert_eq!(run.code, Some(2), "{run}");
        let ended = run.events.last().expect("a final event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Environment", "{run}");
        assert!(
            message(&run).contains(
                "the machine holds a source of apt's that its lock does not hold: \
                 https://apt.example.com/tools stable."
            ),
            "{run}"
        );
        assert_no_probe(&run);
        assert!(!scratch.target().join("dotfiles").exists(), "{run}");
    }

    // The lock that holds both sources refuses nothing.
    let both = lock(
        &scratch,
        &[MACHINE_S, ("https://apt.example.com/tools/", "stable")],
    );
    let run = run(&scratch, &plan, &["--yes", "--lock", &both]);
    assert_eq!(run.code, Some(0), "{run}");
}

// Rests on apt_repo and pacman, resource types for Linux alone.
#[cfg(target_os = "linux")]
#[test]
fn the_same_plans_on_a_machine_with_no_lock_are_refused_nothing() {
    // A machine that holds a source no lock holds, and has no lock.
    let machine = || {
        let scratch = machine();
        let part = scratch.dir.path().join("apt/sources.list.d/tools.sources");
        fs::write(&part, TOOLS).expect("write the part");
        scratch
    };

    let scratch = machine();
    let repo = scratch.dir.path().join("repo");
    repository(&repo);
    let follows = checkout(&repo, &scratch, "live");
    let applied = run(&scratch, &follows, &["--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert!(scratch.target().join("dotfiles").exists(), "{applied}");

    for item in [REPO_WITH_NO_FINGERPRINTS, PACMAN_PACKAGE] {
        let scratch = machine();
        assert_refused_nothing(&run(&scratch, &plan(item), &["--preview"]));
    }
}

/// A repository whose default branch is named as the full id of a commit
/// that is not its tip. A clone holds a local branch of that name, and
/// `git checkout <id>` would take the branch. A checkout pinned to the
/// id is at the commit all the same, on no branch, and stays there.
#[test]
fn a_checkout_pinned_to_a_commit_is_at_it_where_the_repository_s_default_branch_shares_its_name() {
    let scratch = machine();
    let repo = scratch.dir.path().join("repo");
    repository(&repo);
    let pinned = git(&repo, &["rev-parse", "main"]);
    let tip = git(&repo, &["rev-parse", "live"]);
    assert_ne!(pinned, tip);
    git(
        &repo,
        &["update-ref", &format!("refs/heads/{pinned}"), &tip],
    );
    git(
        &repo,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{pinned}")],
    );

    let lock = lock(&scratch, &[MACHINE_S]);
    let plan = checkout(&repo, &scratch, &pinned);
    let made = scratch.target().join("dotfiles");
    for _ in 0..2 {
        let run = run(&scratch, &plan, &["--yes", "--lock", &lock]);
        assert_eq!(run.code, Some(0), "{run}");
        assert_eq!(git(&made, &["rev-parse", "HEAD"]), pinned, "{run}");
        let on_a_branch = std::process::Command::new("git")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .arg("-C")
            .arg(&made)
            .args(["symbolic-ref", "--quiet", "HEAD"])
            .status()
            .expect("start git");
        assert!(!on_a_branch.success(), "HEAD is on no branch: {run}");
    }
}
