//! A `git` item with a `version` is on that version from the first apply
//! that clones it, so what requires the item reads that version in the
//! same apply. And once it is there, the next apply changes nothing,
//! whether the version is a branch, a tag or a short commit.

use std::path::Path;
use std::process::Command;

use serde_json::json;

use crate::harness::Scratch;

/// Run `git` in `dir`, with no config of the machine's or its user's, and
/// return what it printed, trimmed.
pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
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
pub(crate) fn repository(dir: &Path) {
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

/// A plan that clones `repo` twice, once at the tag `v1` and once at the
/// commit `short` names, each with `update` left out.
fn pinned_plan(repo: &Path, tagged: &Path, short: &str, at_commit: &Path) -> String {
    let (repo, tagged, at_commit) = (repo.display(), tagged.display(), at_commit.display());
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/git"
    id: "tagged"
    params:
      repo: "{repo}"
      path: "{tagged}"
      version: "v1"
  - module: "@resource/git"
    id: "at-commit"
    params:
      repo: "{repo}"
      path: "{at_commit}"
      version: "{short}"
"#
    )
}

/// A checkout of a tag or of a short commit leaves `HEAD` detached at the
/// full commit, which is neither as written. The probe reads it as at
/// its version all the same.
#[test]
fn a_second_apply_of_a_git_item_at_a_tag_or_at_a_short_commit_changes_nothing() {
    let scratch = Scratch::new();
    let repo = scratch.dir.path().join("repo");
    repository(&repo);
    git(&repo, &["tag", "--annotate", "-m", "v1", "v1", "live"]);
    let live = git(&repo, &["rev-parse", "live"]);
    let tagged = scratch.target().join("tagged");
    let at_commit = scratch.target().join("at-commit");
    let plan = pinned_plan(&repo, &tagged, &live[..7], &at_commit);

    let first = scratch.run(&plan, &["--yes"]);

    assert_eq!(first.code, Some(0), "{first}");
    for checkout in [&tagged, &at_commit] {
        assert_eq!(git(checkout, &["rev-parse", "HEAD"]), live, "{first}");
    }

    let second = scratch.run(&plan, &["--yes"]);

    assert_eq!(second.code, Some(0), "{second}");
    let unchanged = json!({ "RunEnded": { "Succeeded": { "had_changes": false } } });
    assert_eq!(second.events.last(), Some(&unchanged), "{second}");
}
