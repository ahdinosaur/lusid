//! A `git` item with a `version` is on that version from the first apply
//! that clones it, so what requires the item reads that version in the
//! same apply.

use std::path::Path;
use std::process::Command;

use serde_json::json;

use crate::harness::Scratch;

/// Run `git` in `dir`, with no config of the machine's or its user's, and
/// return what it printed, trimmed.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .expect("start git");
    assert!(
        output.status.success(),
        "git {args:?} in {dir:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repository at `dir` whose default branch is `main`, and whose branch
/// `live` holds the file `load.zsh`, which `main` does not.
fn repository(dir: &Path) {
    std::fs::create_dir(dir).expect("create the repository's directory");
    git(dir, &["init", "--quiet", "--initial-branch=main", "."]);
    git(dir, &["config", "user.email", "test@example.invalid"]);
    git(dir, &["config", "user.name", "test"]);
    git(dir, &["commit", "--quiet", "--allow-empty", "-m", "main"]);
    git(dir, &["checkout", "--quiet", "-b", "live"]);
    std::fs::write(dir.join("load.zsh"), "live\n").expect("write load.zsh");
    git(dir, &["add", "load.zsh"]);
    git(dir, &["commit", "--quiet", "-m", "live"]);
    git(dir, &["checkout", "--quiet", "main"]);
}

/// A plan that clones `repo` to `checkout` at `live`, and an item that
/// requires it and copies the checkout's `load.zsh` to `copied`.
fn plan(repo: &Path, checkout: &Path, copied: &Path) -> String {
    let (repo, checkout, copied) = (repo.display(), checkout.display(), copied.display());
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/git"
    id: "clone"
    params:
      repo: "{repo}"
      path: "{checkout}"
      version: "live"
      update: false
  - module: "@resource/command"
    id: "reads"
    requires: ["clone"]
    params:
      status: "install"
      install: "cp {checkout}/load.zsh {copied}"
      is_installed: "test -e {copied}"
"#
    )
}

#[test]
fn the_first_apply_of_a_git_item_leaves_the_clone_on_its_version_and_the_second_changes_nothing() {
    let scratch = Scratch::new();
    let repo = scratch.dir.path().join("repo");
    repository(&repo);
    let checkout = scratch.target().join("checkout");
    let copied = scratch.target().join("copied");
    let plan = plan(&repo, &checkout, &copied);

    let first = scratch.run(&plan, &["--yes"]);

    assert_eq!(first.code, Some(0), "{first}");
    assert_eq!(
        git(&checkout, &["symbolic-ref", "--short", "HEAD"]),
        "live",
        "{first}"
    );
    assert_eq!(
        std::fs::read_to_string(&copied).expect("the requiring item read the checkout"),
        "live\n",
        "{first}"
    );

    let second = scratch.run(&plan, &["--yes"]);

    assert_eq!(second.code, Some(0), "{second}");
    let unchanged = json!({ "RunEnded": { "Succeeded": { "had_changes": false } } });
    assert_eq!(second.events.last(), Some(&unchanged), "{second}");
}
