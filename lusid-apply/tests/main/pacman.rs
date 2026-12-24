//! A pacman or an aur package lusid installed, and that the description
//! stops naming, is removed with the packages its install added that
//! nothing left needs. An item's `state: "absent"` asks for the same of
//! a package lusid found.
//!
//! No machine of the suite has pacman, so a `pacman` written here stands
//! in for it: [`PACMAN`], a `sh` script that keeps the packages it holds
//! as installed in a directory and answers the calls lusid makes as
//! pacman 7.0.0 answered each over a scratch root. It holds the answers
//! and no more of pacman. What pacman itself does on a remove, its
//! `.pacsave` among it, is pacman's, and no test here proves it.
//!
//! The packages it knows: `app` depends on `lib-a` and `lib-shared`,
//! `other` depends on `lib-shared`, and `plugin` depends on `app`.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::apt::version_lists;
use crate::harness::{Run, Scratch, run_worker_with_programs, sets_dir};
use crate::pinned::GRANTS;
use crate::preview::{answer, change_set};
use crate::set::set_file;

/// The stand-in. `@DB@` is the directory that holds a file for each
/// installed package, which says `explicit` or `dep`, and `@CALLS@` the
/// file it appends each call's arguments to.
///
/// - `-Q <package>` prints the package and its version, or fails with
///   `error: package '<package>' was not found`.
/// - `-Q` alone prints every installed package and its version, in the
///   order of the names. Where none is installed it prints nothing and
///   exits 1, as that pacman did over a database that holds no package.
/// - `-S` adds its targets and what they depend on, and with `--print`
///   prints those names instead, what a target depends on before it.
/// - `-R` removes its targets alone, and fails where an installed
///   package requires one. `--cascade` takes each such package with it.
///   `--recursive` takes each dependency that was not installed
///   explicitly and that nothing left requires. `--print` prints the
///   names instead.
const PACMAN: &str = r#"#!/bin/sh
db='@DB@'
echo "$*" >> '@CALLS@'
deps_of() {
  case $1 in
    app) echo "lib-a lib-shared" ;;
    other) echo "lib-shared" ;;
    plugin) echo "app" ;;
  esac
}
has() { case " $1 " in *" $2 "*) return 0 ;; esac; return 1; }
installed() { [ -e "$db/$1" ]; }

op=$1; shift
print=; cascade=; recursive=; targets=
while [ $# -gt 0 ]; do
  case $1 in
    --print) print=1 ;;
    --print-format) shift ;;
    --cascade) cascade=1 ;;
    --recursive) recursive=1 ;;
    --) shift; targets="$*"; break ;;
    -*) ;;
    *) targets="$targets $1" ;;
  esac
  shift
done

case $op in
  -Q)
    if [ -z "$targets" ]; then
      none=1
      for p in $(ls "$db"); do echo "$p 1.0-1"; none=0; done
      exit $none
    fi
    for t in $targets; do
      installed "$t" || { echo "error: package '$t' was not found" >&2; exit 1; }
      echo "$t 1.0-1"
    done ;;
  -Syu) ;;
  -S)
    adds=
    add() {
      installed "$1" && return
      has "$adds" "$1" && return
      for d in $(deps_of "$1"); do add "$d"; done
      adds="$adds $1"
    }
    for t in $targets; do
      has "lib-a lib-shared app other plugin" "$t" || { echo "error: target not found: $t" >&2; exit 1; }
    done
    for t in $targets; do add "$t"; done
    for p in $adds; do
      if [ -n "$print" ]; then echo "$p"
      elif has "$targets" "$p"; then echo explicit > "$db/$p"
      else echo dep > "$db/$p"
      fi
    done ;;
  -R)
    for t in $targets; do
      installed "$t" || { echo "error: target not found: $t" >&2; exit 1; }
    done
    set=$targets
    # Whether an installed package that is not going requires $1.
    required() {
      for q in $(ls "$db"); do
        has "$set" "$q" && continue
        has "$(deps_of "$q")" "$1" && { by=$q; return 0; }
      done
      return 1
    }
    grew=$cascade
    while [ -n "$grew" ]; do
      grew=
      for q in $(ls "$db"); do
        has "$set" "$q" && continue
        for d in $(deps_of "$q"); do
          if has "$set" "$d"; then set="$q $set"; grew=1; break; fi
        done
      done
    done
    grew=$recursive
    while [ -n "$grew" ]; do
      grew=
      for m in $set; do
        for d in $(deps_of "$m"); do
          installed "$d" || continue
          has "$set" "$d" && continue
          [ "$(cat "$db/$d")" = dep ] || continue
          required "$d" && continue
          set="$set $d"; grew=1
        done
      done
    done
    for t in $set; do
      if required "$t"; then
        echo "error: failed to prepare transaction (could not satisfy dependencies)" >&2
        echo ":: removing $t breaks dependency '$t' required by $by" >&2
        exit 1
      fi
    done
    for p in $set; do
      if [ -n "$print" ]; then echo "$p"; else rm "$db/$p"; fi
    done ;;
  *) echo "the stand-in pacman knows no $op" >&2; exit 97 ;;
esac
"#;

/// A machine whose packages a test may install and remove, through the
/// stand-in.
struct ScratchPacman {
    scratch: Scratch,
    pacman: String,
}

impl ScratchPacman {
    /// A machine that holds each of `found` as installed explicitly, by
    /// someone other than lusid.
    fn holding(found: &[&str]) -> Self {
        let scratch = Scratch::where_a_program_runs();
        let dir = scratch.dir.path();
        let db = dir.join("db");
        fs::create_dir(&db).expect("make the stand-in's database");
        for package in found {
            fs::write(db.join(package), "explicit\n").expect("write the package");
        }
        let pacman = PACMAN
            .replace("@DB@", &db.display().to_string())
            .replace("@CALLS@", &dir.join("calls").display().to_string());
        Self { scratch, pacman }
    }

    fn dir(&self) -> &Path {
        self.scratch.dir.path()
    }

    /// Run the worker over `plan` on this machine.
    fn run(&self, plan: &str, args: &[&str]) -> Run {
        let programs = [("sudo", GRANTS), ("pacman", self.pacman.as_str())];
        run_worker_with_programs(self.dir(), plan, args, &programs)
    }

    /// The packages the stand-in holds as installed.
    fn installed(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.dir().join("db"))
            .expect("read the stand-in's database")
            .map(|entry| entry.expect("read an entry").file_name())
            .map(|name| name.to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// Each call of the stand-in since the last time this was asked, as
    /// its arguments.
    fn calls(&self) -> Vec<String> {
        let calls: PathBuf = self.dir().join("calls");
        let text = fs::read_to_string(&calls).unwrap_or_default();
        fs::write(&calls, "").expect("empty the calls");
        text.lines().map(str::to_owned).collect()
    }

    /// The set's entry of `key`, and `None` where the set holds none.
    fn entry(&self, key: &str) -> Option<Value> {
        let text = fs::read_to_string(set_file(&sets_dir(self.dir()))).expect("read the set");
        let set: Value = serde_json::from_str(&text).expect("the set is JSON");
        let entries = set["entries"].as_array().expect("entries");
        entries.iter().find(|entry| entry["key"] == key).cloned()
    }
}

/// A plan of one item for each of `packages`: its type, its package and
/// what the item says beside it, as `state: "absent"`.
fn plan_of(packages: &[(&str, &str, &str)]) -> String {
    let mut plan =
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n".to_owned();
    for (resource_type, name, more) in packages {
        plan.push_str(&format!(
            "  - module: \"@resource/{resource_type}\"\n    id: \"{name}\"\n    params:\n      package: \"{name}\"\n"
        ));
        if !more.is_empty() {
            plan.push_str(&format!("      {more}\n"));
        }
    }
    plan
}

/// The message of a run that ended as failed.
fn refusal(run: &Run) -> &str {
    let ended = run.events.last().expect("a last event");
    ended["RunEnded"]["Failed"]["error"]["message"]
        .as_str()
        .unwrap_or_else(|| panic!("the run ended as failed: {run}"))
}

/// Whether a call of the stand-in changes nothing: a query, or a print.
fn only_reads(call: &str) -> bool {
    call == "-Q" || call.starts_with("-Q ") || call.contains(" --print ")
}

/// An apply installs `app` and `other`, and the set's entry for each
/// lists the packages its install added, as pacman printed them before
/// it. With the item of `app` dropped, a preview's change set holds the
/// removal with every package it takes, and the preview changes nothing.
/// The apply removes `app` and `lib-a`, which nothing left needs, each
/// by name in one plain remove: `lib-shared` stays, since `other` needs
/// it.
#[test]
fn a_dropped_pacman_package_lusid_installed_is_removed_with_what_its_install_added_that_nothing_left_needs()
 {
    let machine = ScratchPacman::holding(&[]);
    let both = plan_of(&[("pacman", "app", ""), ("pacman", "other", "")]);

    let preview = machine.run(&both, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let calls = machine.calls();
    assert!(calls.iter().all(|call| only_reads(call)), "{calls:?}");
    assert!(machine.installed().is_empty(), "{preview}");

    let installed = machine.run(&both, &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    let all = ["app", "lib-a", "lib-shared", "other"];
    assert_eq!(machine.installed(), all, "{installed}");
    let app = machine
        .entry("pacman:app")
        .expect("the set holds the package");
    assert_eq!(app["first"], json!({ "thing": "made" }), "{installed}");
    assert_eq!(app["added"], json!(["lib-a", "lib-shared", "app"]));
    let other = machine
        .entry("pacman:other")
        .expect("the set holds the package");
    assert_eq!(other["added"], json!(["lib-shared", "other"]));

    // An apply that finds each installed adds none and takes none away.
    let again = machine.run(&both, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    let app = machine
        .entry("pacman:app")
        .expect("the set holds the package");
    assert_eq!(
        app["added"],
        json!(["lib-a", "lib-shared", "app"]),
        "{again}"
    );
    machine.calls();

    let less = plan_of(&[("pacman", "other", "")]);
    let preview = machine.run(&less, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let removals = change_set(&preview)["removals"]
        .as_array()
        .expect("removals");
    let [removal] = &removals[..] else {
        panic!("one removal: {preview}");
    };
    assert_eq!(removal["key"], "pacman:app");
    assert_eq!(
        removal["change"],
        json!({ "Pacman": { "Remove": {
            "packages": ["app", "lib-a"],
            "takes": ["app", "lib-a"],
        } } })
    );
    let calls = machine.calls();
    assert!(calls.iter().all(|call| only_reads(call)), "{calls:?}");
    assert_eq!(machine.installed(), all, "{preview}");

    let apply = machine.run(&less, &["--yes"]);

    assert_eq!(apply.code, Some(0), "{apply}");
    let changed: Vec<String> = machine
        .calls()
        .into_iter()
        .filter(|call| !only_reads(call))
        .collect();
    assert_eq!(changed, ["-R --noconfirm --color=never -- app lib-a"]);
    assert_eq!(machine.installed(), ["lib-shared", "other"], "{apply}");
    assert_eq!(machine.entry("pacman:app"), None, "{apply}");
    assert!(machine.entry("pacman:other").is_some(), "{apply}");
}

/// A dropped package whose removal takes one the plan still names, by
/// an item of the other type, is refused by that package's key, a
/// preview and an apply alike, with nothing removed and its entry kept.
/// And an aur item's `state: "absent"` removes a package lusid found,
/// with pacman's own remove.
#[test]
fn a_pacman_removal_that_would_take_a_package_an_aur_item_names_is_refused_and_an_aur_item_s_word_removes_a_package_lusid_found()
 {
    // `plugin` is there already, as an AUR helper leaves it: the aur
    // item finds it, and starts no helper.
    let machine = ScratchPacman::holding(&["plugin"]);
    let kept = [("pacman", "other", ""), ("aur", "plugin", "")];
    let every = plan_of(&[("pacman", "app", ""), kept[0], kept[1]]);
    let installed = machine.run(&every, &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    let all = ["app", "lib-a", "lib-shared", "other", "plugin"];
    assert_eq!(machine.installed(), all, "{installed}");
    let found = machine.entry("aur:plugin").expect("the set holds it");
    assert_eq!(found["first"], json!({ "thing": "found" }), "{installed}");
    machine.calls();

    let app_dropped = plan_of(&kept);
    for args in [["--preview"], ["--yes"]] {
        let refused = machine.run(&app_dropped, &args);
        assert_eq!(refused.code, Some(1), "{refused}");
        let message = refusal(&refused);
        assert!(
            message.contains(
                "the removal of pacman:app would take aur:plugin, which the plan still names (plugin)"
            ),
            "{message}"
        );
        let calls = machine.calls();
        assert!(calls.iter().all(|call| only_reads(call)), "{calls:?}");
        assert_eq!(machine.installed(), all, "{refused}");
        assert!(machine.entry("pacman:app").is_some(), "{refused}");
    }

    // The word: `plugin` goes by its item, and `app` stays as the plan
    // names it.
    let worded = plan_of(&[
        ("pacman", "app", ""),
        kept[0],
        ("aur", "plugin", "state: \"absent\""),
    ]);
    let removed = machine.run(&worded, &["--yes"]);
    assert_eq!(removed.code, Some(0), "{removed}");
    let changed: Vec<String> = machine
        .calls()
        .into_iter()
        .filter(|call| !only_reads(call))
        .collect();
    assert_eq!(changed, ["-R --noconfirm --color=never -- plugin"]);
    assert_eq!(
        machine.installed(),
        ["app", "lib-a", "lib-shared", "other"],
        "{removed}"
    );
    // Gone already: the item has nothing to do.
    let again = machine.run(&worded, &["--yes"]);
    assert_eq!(
        again.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": false } } })),
        "{again}"
    );
}

/// A pacman item's `state: "absent"` removes a package lusid found, and
/// a package that requires it goes too: pacman was read to take it, the
/// preview's change holds it, and the remove names both.
#[test]
fn a_pacman_item_s_word_takes_a_package_that_requires_its_own_and_shows_it() {
    let machine = ScratchPacman::holding(&["lib-shared", "other"]);
    let worded = plan_of(&[("pacman", "lib-shared", "state: \"absent\"")]);

    let preview = machine.run(&worded, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let found = &answer(change_set(&preview), "pacman:lib-shared")["answer"]["Change"];
    assert_eq!(found["kind"], "Removed", "{preview}");
    assert_eq!(
        found["change"],
        json!({ "Pacman": { "Remove": {
            "packages": ["lib-shared"],
            "takes": ["other", "lib-shared"],
        } } }),
        "{preview}"
    );

    let removed = machine.run(&worded, &["--yes"]);
    assert_eq!(removed.code, Some(0), "{removed}");
    let changed: Vec<String> = machine
        .calls()
        .into_iter()
        .filter(|call| !only_reads(call))
        .collect();
    // Each package the change holds is named, and nothing cascades.
    assert_eq!(
        changed,
        ["-R --noconfirm --color=never -- lib-shared other"]
    );
    assert!(machine.installed().is_empty(), "{removed}");
}

/// An apply that installs a package leaves two version lists in its
/// record, as `pacman -Q` gave each: one from before its first operation
/// of pacman's, the upgrade an install starts with, and one from after
/// its last. On a machine that holds no package the list before holds
/// none. An apply that finds each package installed starts no operation
/// of pacman's, and takes no list.
#[test]
fn the_stand_in_s_install_leaves_a_record_with_a_version_list_before_and_one_after() {
    let machine = ScratchPacman::holding(&["lib-shared"]);
    let plan = plan_of(&[("pacman", "app", "")]);

    let installed = machine.run(&plan, &["--yes"]);

    assert_eq!(installed.code, Some(0), "{installed}");
    let lists = version_lists(machine.dir());
    let before = json!({
        "manager": "Pacman",
        "taken": "Before",
        "packages": { "lib-shared": "1.0-1" },
    });
    let after = json!({
        "manager": "Pacman",
        "taken": "After",
        "packages": { "app": "1.0-1", "lib-a": "1.0-1", "lib-shared": "1.0-1" },
    });
    assert_eq!(lists, [before, after.clone()], "{installed}");
    // The list before is in the record ahead of the upgrade, and no
    // later call of the stand-in changes a package after the list after.
    let calls = machine.calls();
    let bare = |call: &&String| call.as_str() == "-Q";
    let first_list = calls.iter().position(|call| call == "-Q").expect("a list");
    let upgrade = calls.iter().position(|call| call.starts_with("-Syu"));
    assert!(Some(first_list) < upgrade, "{calls:?}");
    assert_eq!(calls.iter().filter(bare).count(), 2, "{calls:?}");
    assert_eq!(calls.last().map(String::as_str), Some("-Q"), "{calls:?}");

    let again = machine.run(&plan, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    assert_eq!(version_lists(machine.dir()), [] as [Value; 0], "{again}");

    let empty = ScratchPacman::holding(&[]);
    let installed = empty.run(&plan, &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    let none = json!({ "manager": "Pacman", "taken": "Before", "packages": {} });
    assert_eq!(version_lists(empty.dir()), [none, after], "{installed}");
}
