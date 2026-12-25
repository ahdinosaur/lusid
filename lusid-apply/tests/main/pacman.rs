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
//!
//! An upgrade of every package, a `pacman-upgrade` item, runs over the
//! same stand-in. Each answer it gives there is one pacman 7.0.0 gave
//! over a scratch root and a scratch repository:
//! `operation/src/operations/pacman/upgrade.rs` has the readings.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::apt::version_lists;
use crate::harness::{
    Run, Say, Scratch, run_worker_with_programs, run_worker_with_programs_answering, sets_dir,
};
use crate::pinned::GRANTS;
use crate::preview::{answer, change_set};
use crate::set::set_file;

/// The stand-in. `@DB@` is the directory that holds a file for each
/// installed package, which says `explicit` or `dep`, and `@CALLS@` the
/// file it appends each call's arguments to. Beside `@DB@` stand
/// `versions`, with a file for each installed package that is at
/// another version than 1.0-1, `sync`, the databases as pacman last
/// fetched them, with a file for each package they hold a version of,
/// and `ignored`, a file of the packages `pacman.conf` has pacman
/// ignore. A file of `sync` holds the version on its first line, and
/// then a line `replaces <package>` where the package replaces one, and
/// a line `conflicts <package>` where it conflicts with one, and a
/// line `provides <name>` where it provides a name beside its own. And
/// `provides` holds a file for each installed package that provides
/// such a name and that the databases do not hold, with that name.
/// `groups` holds a file for each group the databases list, with the
/// packages they list in it.
///
/// - `-Q <package>` prints the package and its version. Where no
///   package of that name is installed and one that provides the name
///   is, it prints that one and its version. Else it fails with
///   `error: package '<package>' was not found`.
/// - `-Q` alone prints every installed package and its version, in the
///   order of the names. Where none is installed it prints nothing and
///   exits 1, as that pacman did over a database that holds no package.
///   `-Qq` prints the names alone, and `-Qq -- <package>` that name, or
///   fails as `-Q <package>` does.
/// - `-Sgq -- <group>` prints each package the databases list in the
///   group, and prints nothing and exits 1 where they list none.
/// - `-T -- <package>` prints each package that is not installed and
///   exits 127, and prints nothing and exits 0 where each is. It reads
///   a name alone: no version, and nothing a package provides.
/// - `-Qqu` prints the name of each installed package the databases
///   hold another version of, an ignored one among them, and prints
///   nothing and exits 1 where there is none.
/// - `-Su` takes each installed package to the version the databases
///   hold, but one that is ignored, by `pacman.conf` or by `--ignore`.
///   A package of the databases that replaces an installed one is
///   installed and the installed one removed, as pacman does under
///   `--noconfirm`, unless either is ignored. With `--print` it prints
///   each package it would install instead, by `--print-format`: the
///   name, the version for `%v`, and what the package replaces for
///   `%R`, after a space that is there where it replaces nothing too.
///   For `%H` it prints ` / `, what the package conflicts with, and
///   ` / ` again, before what it provides, which is nothing here.
/// - `-S --nodeps --nodeps --print` prints each target with the version
///   the databases hold, an ignored one too.
/// - `-S` adds its targets and what they depend on, and with `--print`
///   prints those names instead, what a target depends on before it. A
///   target is a package the stand-in knows or one the databases hold.
///   A target that is neither stands, with `--print`, for a package of
///   the databases that provides its name, or where nothing provides
///   it for each package of the group of that name, one that is
///   installed too. Without `--print` such a target ends the stand-in
///   by a word of its own: lusid installs a package by its own name
///   alone. A target that is none of those fails as `target not
///   found`, whatever is installed.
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
ver=${db%/*}/versions; sync=${db%/*}/sync
version_of() { if [ -e "$ver/$1" ]; then cat "$ver/$1"; else echo 1.0-1; fi; }
held_as() { [ -e "$sync/$1" ] && sed -n 1p "$sync/$1"; }
# What the package $1 of the databases provides beside its own name.
provides() { sed -n 's/^provides //p' "$sync/$1" 2>/dev/null; }
# The installed package that provides the name $1, as $by.
provided() {
  for q in $(ls "$db"); do
    has "$(cat "${db%/*}/provides/$q" 2>/dev/null) $(provides "$q")" "$1" && { by=$q; return 0; }
  done
  return 1
}
# The package of the databases that provides the name $1, as $by.
provider() {
  for q in $(ls "$sync"); do
    has "$(provides "$q")" "$1" && { by=$q; return 0; }
  done
  return 1
}
# The packages the databases list in the group $1.
members() { cat "${db%/*}/groups/$1" 2>/dev/null; }

op=$1; shift
print=; format=; cascade=; recursive=; nodeps=; ignored=; targets=
while [ $# -gt 0 ]; do
  case $1 in
    --print) print=1 ;;
    --print-format) shift; format=$1 ;;
    --ignore) shift; ignored="$ignored $(echo "$1" | tr ',' ' ')" ;;
    --nodeps) nodeps=1 ;;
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
      for p in $(ls "$db"); do echo "$p $(version_of "$p")"; none=0; done
      exit $none
    fi
    for t in $targets; do
      installed "$t" || provided "$t" || { echo "error: package '$t' was not found" >&2; exit 1; }
      installed "$t" && by=$t
      echo "$by $(version_of "$by")"
    done ;;
  -Qq)
    for t in $targets; do
      installed "$t" || { echo "error: package '$t' was not found" >&2; exit 1; }
      echo "$t"
    done
    [ -z "$targets" ] || exit 0
    none=1
    for p in $(ls "$db"); do echo "$p"; none=0; done
    exit $none ;;
  -Qqu)
    none=1
    for p in $(ls "$db"); do
      held=$(held_as "$p")
      if [ -n "$held" ] && [ "$held" != "$(version_of "$p")" ]; then echo "$p"; none=0; fi
    done
    exit $none ;;
  -Sgq)
    none=1
    for t in $targets; do for m in $(members "$t"); do echo "$m"; none=0; done; done
    exit $none ;;
  -T)
    unmet=0
    for t in $targets; do installed "$t" || { echo "$t"; unmet=127; }; done
    exit $unmet ;;
  -Syu) ;;
  -Su)
    ignored="$ignored $(cat "${db%/*}/ignored" 2>/dev/null | tr '\n' ' ')"
    # $1 at the version $2, which replaces $3 where there is one.
    takes() {
      if [ -z "$print" ]; then
        [ -z "$3" ] || rm -f "$db/$3" "$ver/$3"
        [ -e "$db/$1" ] || echo explicit > "$db/$1"
        echo "$2" > "$ver/$1"
        return
      fi
      line=$1
      case $format in *%v*) line="$line $2" ;; esac
      case $format in *%R*) line="$line $3" ;; esac
      case $format in *%H*) line="$line / $(sed -n 's/^conflicts //p' "$sync/$1") / " ;; esac
      echo "$line"
    }
    replaced=
    for r in $(ls "$sync"); do
      q=$(sed -n 's/^replaces //p' "$sync/$r")
      [ -n "$q" ] && installed "$q" && ! installed "$r" || continue
      has "$ignored" "$q" || has "$ignored" "$r" && continue
      replaced="$replaced $q"
      takes "$r" "$(held_as "$r")" "$q"
    done
    for p in $(ls "$db"); do
      has "$replaced" "$p" || has "$ignored" "$p" && continue
      held=$(held_as "$p")
      [ -n "$held" ] && [ "$held" != "$(version_of "$p")" ] || continue
      takes "$p" "$held" ""
    done ;;
  -S)
    if [ -n "$nodeps" ] && [ -n "$print" ]; then
      for t in $targets; do
        held=$(held_as "$t")
        [ -n "$held" ] || { echo "error: target not found: $t" >&2; exit 1; }
        echo "$t $held"
      done
      exit 0
    fi
    adds=
    add() {
      installed "$1" && return
      has "$adds" "$1" && return
      for d in $(deps_of "$1"); do add "$d"; done
      adds="$adds $1"
    }
    known() { has "lib-a lib-shared app other plugin" "$1" || [ -e "$sync/$1" ]; }
    for t in $targets; do
      known "$t" || provider "$t" || [ -n "$(members "$t")" ] || { echo "error: target not found: $t" >&2; exit 1; }
    done
    there=
    for t in $targets; do
      if known "$t"; then add "$t"; continue; fi
      [ -n "$print" ] || { echo "the stand-in pacman installs no name that is no package's own: $t" >&2; exit 97; }
      if provider "$t"; then echo "$by"; continue; fi
      for m in $(members "$t"); do
        installed "$m" && there="$there $m"
        add "$m"
      done
    done
    for p in $adds $there; do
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
        for held in ["versions", "sync", "provides", "groups"] {
            fs::create_dir(dir.join(held)).expect("make the stand-in's directory");
        }
        let pacman = PACMAN
            .replace("@DB@", &db.display().to_string())
            .replace("@CALLS@", &dir.join("calls").display().to_string());
        let machine = Self { scratch, pacman };
        for package in found {
            machine.holds(package);
        }
        machine
    }

    fn dir(&self) -> &Path {
        self.scratch.dir.path()
    }

    /// Run the worker over `plan` on this machine.
    fn run(&self, plan: &str, args: &[&str]) -> Run {
        let programs = [("sudo", GRANTS), ("pacman", self.pacman.as_str())];
        run_worker_with_programs(self.dir(), plan, args, &programs)
    }

    /// [`Self::run`], answered with `answers`, one at each ask.
    fn run_answering(&self, plan: &str, args: &[&str], answers: &[Say]) -> Run {
        let programs = [("sudo", GRANTS), ("pacman", self.pacman.as_str())];
        run_worker_with_programs_answering(self.dir(), plan, args, &programs, answers)
    }

    /// Have the databases, as pacman last fetched them, hold `package`
    /// at `version`.
    fn publish(&self, package: &str, version: &str) {
        fs::write(
            self.dir().join("sync").join(package),
            format!("{version}\n"),
        )
        .expect("write the databases' package");
    }

    /// [`Self::publish`], of a package whose file says `more` beside
    /// its version, as `replaces other`.
    fn publish_saying(&self, package: &str, version: &str, more: &str) {
        let held = format!("{version}\n{more}\n");
        fs::write(self.dir().join("sync").join(package), held)
            .expect("write the databases' package");
    }

    /// [`Self::publish`], of a package that replaces `replaced`.
    fn publish_replacing(&self, package: &str, version: &str, replaced: &str) {
        self.publish_saying(package, version, &format!("replaces {replaced}"));
    }

    /// [`Self::publish`], of a package that conflicts with `other`.
    fn publish_conflicting(&self, package: &str, version: &str, other: &str) {
        self.publish_saying(package, version, &format!("conflicts {other}"));
    }

    /// [`Self::publish`], of a package that provides `name` beside its
    /// own.
    fn publish_providing(&self, package: &str, version: &str, name: &str) {
        self.publish_saying(package, version, &format!("provides {name}"));
    }

    /// Have the machine hold `package` as installed explicitly, by
    /// someone other than lusid.
    fn holds(&self, package: &str) {
        fs::write(self.dir().join("db").join(package), "explicit\n").expect("write the package");
    }

    /// Have `package`, which the databases do not hold, provide `name`
    /// beside its own.
    fn provides(&self, package: &str, name: &str) {
        fs::write(self.dir().join("provides").join(package), name)
            .expect("write the provided name");
    }

    /// Have the databases list each of `packages` in `group`.
    fn lists(&self, group: &str, packages: &[&str]) {
        fs::write(self.dir().join("groups").join(group), packages.join(" "))
            .expect("write the group");
    }

    /// Have the set hold its entry of `key` under `name`, a key of the
    /// same type: what a lusid that installed a name that is no
    /// package's own left, with the packages its install added.
    fn holds_under(&self, key: &str, name: &str) {
        let set = set_file(&sets_dir(self.dir()));
        let held = fs::read_to_string(&set).expect("read the set");
        let renamed = held.replace(&format!("\"{key}\""), &format!("\"{name}\""));
        assert_ne!(held, renamed, "the set holds {key}");
        fs::write(&set, renamed).expect("write the set");
    }

    /// The `sh` script that has the databases hold `package` at
    /// `version`, as [`Self::publish`] does, for a run of the worker to
    /// have run in its middle.
    fn publishes_later(&self, package: &str, version: &str) -> String {
        let held = self.dir().join("sync").join(package);
        format!("echo '{version}' > '{}'", held.display())
    }

    /// Have `pacman.conf` hold `package` back, as its `IgnorePkg` does.
    fn ignores(&self, package: &str) {
        fs::write(self.dir().join("ignored"), format!("{package}\n"))
            .expect("write the ignored package");
    }

    /// The version the stand-in holds `package` at.
    fn version(&self, package: &str) -> String {
        let held = fs::read_to_string(self.dir().join("versions").join(package));
        held.map_or("1.0-1".to_owned(), |version| version.trim().to_owned())
    }

    /// Every file of the stand-in's own: what it holds as installed, at
    /// which version, and its databases.
    fn database(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        for held in ["db", "versions", "sync"] {
            let entries = fs::read_dir(self.dir().join(held)).expect("read the directory");
            for entry in entries {
                let path = entry.expect("read an entry").path();
                files.insert(path.clone(), fs::read(&path).expect("read the file"));
            }
        }
        files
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
    let queries = ["-Q ", "-T ", "-Sgq "];
    let queries = call == "-Q" || queries.iter().any(|query| call.starts_with(query));
    queries || call.contains(" --print ")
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

/// A package is installed where pacman holds it by its own name. On a
/// machine that holds `jack2`, which provides `jack`, and no `jack`,
/// `pacman -Q jack` answers with `jack2`: an item of `jack` is not as
/// wanted, and where the databases hold a `jack` its preview offers the
/// install, for a `pacman` item and an `aur` item alike. An item that
/// wants `jack` gone has nothing to do, and asks pacman for no removal,
/// which pacman would refuse.
#[test]
fn a_preview_of_a_pacman_item_whose_name_another_installed_package_provides_offers_the_install() {
    let machine = ScratchPacman::holding(&["jack2"]);
    machine.provides("jack2", "jack");
    machine.publish("jack", "1.0-1");
    let before = machine.database();

    for (resource_type, install, calls) in [
        (
            "pacman",
            json!({ "Pacman": { "Install": { "package": "jack" } } }),
            &[
                "-Q jack",
                "-S --noconfirm --print --print-format %n -- jack",
            ][..],
        ),
        (
            "aur",
            json!({ "Aur": { "Install": { "package": "jack" } } }),
            &["-Q jack"][..],
        ),
    ] {
        let key = format!("{resource_type}:jack");
        let wanted = plan_of(&[(resource_type, "jack", "")]);

        let preview = machine.run(&wanted, &["--preview"]);

        assert_eq!(preview.code, Some(0), "{preview}");
        let found = &answer(change_set(&preview), &key)["answer"]["Change"];
        assert_eq!(found["kind"], "Added", "{preview}");
        assert_eq!(found["change"], install, "{preview}");
        assert_eq!(machine.calls(), calls, "{preview}");

        let gone = plan_of(&[(resource_type, "jack", "state: \"absent\"")]);

        let preview = machine.run(&gone, &["--preview"]);

        assert_eq!(preview.code, Some(0), "{preview}");
        let found = answer(change_set(&preview), &key);
        assert_eq!(found["answer"], json!({ "NoChange": {} }), "{preview}");
        assert_eq!(machine.calls(), ["-Q jack"], "{preview}");
    }
    assert_eq!(machine.database(), before, "no preview wrote a thing");
}

/// Where the databases hold no `jack`, an item of `jack` beside a
/// `jack2` that provides the name is read from pacman's print of the
/// install. With no package in the databases that provides the name
/// the print fails, and the install is offered: its refresh may bring
/// the package. With `jack2` there the print names it, so pacman would
/// install no package named `jack`: the probe fails by both names, and
/// an apply starts nothing.
#[test]
fn a_pacman_item_whose_name_only_a_package_of_the_databases_provides_fails_its_probe_by_both_names()
{
    let machine = ScratchPacman::holding(&["jack2"]);
    machine.provides("jack2", "jack");
    let wanted = plan_of(&[("pacman", "jack", "")]);
    let print = "-S --noconfirm --print --print-format %n -- jack";

    let preview = machine.run(&wanted, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let found = &answer(change_set(&preview), "pacman:jack")["answer"]["Change"];
    assert_eq!(found["kind"], "Added", "{preview}");
    assert_eq!(machine.calls(), ["-Q jack", print], "{preview}");

    machine.publish_providing("jack2", "1.0-1", "jack");
    let before = machine.database();

    let preview = machine.run(&wanted, &["--preview"]);

    assert_eq!(preview.code, Some(1), "{preview}");
    let found = answer(change_set(&preview), "pacman:jack");
    let said = found["answer"]["Failed"]["error"]
        .as_str()
        .unwrap_or_else(|| panic!("the probe failed: {preview}"));
    let names_both = "pacman holds no package named jack and would install none of that name: \
                      jack2 1.0-1, which the machine holds, provides it";
    assert!(said.contains(names_both), "{preview}");
    assert_eq!(machine.calls(), ["-Q jack", print], "{preview}");

    let applied = machine.run(&wanted, &["--yes"]);

    assert_eq!(applied.code, Some(1), "{applied}");
    let ended = applied.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Probe", "{applied}");
    assert_eq!(error["atom"], "pacman:jack", "{applied}");
    assert_eq!(changing(machine.calls()), [] as [&str; 0], "{applied}");
    assert_eq!(machine.database(), before, "the apply wrote nothing");
}

/// A group is no package: `desk` is a name pacman's databases list `app`
/// and `tool` under, and pacman holds no package of that name. An item
/// of it fails its probe by the group's packages, in a preview and in
/// an apply, which installs nothing, and in the preview after it. It
/// fails the same on a machine that holds each package of the group.
/// A plan that names the packages installs them, and a group's entry of
/// an earlier lusid is forgotten once the plan names it no longer.
#[test]
fn a_pacman_item_of_a_group_fails_its_probe_by_the_group_s_packages_and_an_apply_installs_nothing()
{
    let machine = ScratchPacman::holding(&["tool"]);
    machine.publish("tool", "1.0-1");
    machine.lists("desk", &["app", "tool"]);
    let group = plan_of(&[("pacman", "desk", "")]);
    let reads = [
        "-Q desk",
        "-S --noconfirm --print --print-format %n -- desk",
        "-Sgq -- desk",
    ];
    let by_its_packages = "pacman holds no package named desk: it is a group, of app, tool, and \
                           an item names a package by its own name, so name each of them";

    for args in [["--preview"], ["--yes"], ["--preview"]] {
        let failed = machine.run(&group, &args);

        assert_eq!(failed.code, Some(1), "{failed}");
        assert!(failed.to_string().contains(by_its_packages), "{failed}");
        assert_eq!(machine.calls(), reads, "{failed}");
        assert_eq!(machine.installed(), ["tool"], "{failed}");
    }

    let items = [
        ("pacman", "app", ""),
        ("pacman", "tool", ""),
        ("pacman", "other", ""),
    ];
    let packages = plan_of(&items);
    let named = machine.run(&packages, &["--yes"]);

    assert_eq!(named.code, Some(0), "{named}");
    let all = ["app", "lib-a", "lib-shared", "other", "tool"];
    assert_eq!(machine.installed(), all, "{named}");

    let beside = plan_of(&[("pacman", "desk", ""), items[0], items[1], items[2]]);
    let failed = machine.run(&beside, &["--preview"]);

    assert_eq!(failed.code, Some(1), "{failed}");
    assert!(failed.to_string().contains(by_its_packages), "{failed}");
    assert_eq!(machine.installed(), all, "{failed}");

    // A set may hold the group's name with what its install added, from
    // a lusid that installed a group by its name. Dropped, its entry is
    // forgotten: pacman is asked for no removal, and each package stays.
    machine.holds_under("pacman:app", "pacman:desk");
    machine.calls();

    let dropped = machine.run(&packages, &["--yes"]);

    assert_eq!(dropped.code, Some(0), "{dropped}");
    assert_eq!(changing(machine.calls()), [] as [&str; 0], "{dropped}");
    assert_eq!(machine.installed(), all, "{dropped}");
    assert_eq!(machine.entry("pacman:desk"), None, "{dropped}");
}

/// A name that is no package's own and no group's is one pacman would
/// install another package for: on a machine that holds nothing of
/// `jack`, with a `jack2` in the databases that provides it, the probe
/// fails by the name and by the package pacman's print names, and an
/// apply installs nothing.
#[test]
fn a_pacman_item_of_a_name_a_package_of_the_databases_only_provides_fails_its_probe_before_any_install()
 {
    let machine = ScratchPacman::holding(&[]);
    machine.publish_providing("jack2", "1.0-1", "jack");
    let named = plan_of(&[("pacman", "jack", ""), ("pacman", "other", "")]);

    for args in [["--preview"], ["--yes"]] {
        let failed = machine.run(&named, &args);

        assert_eq!(failed.code, Some(1), "{failed}");
        let names_both = "pacman holds no package named jack and would install none of that \
                          name: its print of the install names jack2, and an item names a \
                          package by its own name";
        assert!(failed.to_string().contains(names_both), "{failed}");
        assert_eq!(changing(machine.calls()), [] as [&str; 0], "{failed}");
        assert!(machine.installed().is_empty(), "{failed}");
    }
}

/// A set may hold a name that a package only provides, with that
/// package as what its install added, from a lusid that left such an
/// install to pacman: the entry here is written as that one wrote it.
/// Dropping the item is then no removal lusid can make by the item's
/// name, and nothing there would forget a package it installed: the
/// undo's probe fails by the package, with the package and the entry
/// kept, though pacman names another package as the one that provides
/// the name. Naming the package itself keeps it, and the entry of the
/// name is forgotten.
#[test]
fn the_undo_of_a_name_whose_install_added_the_package_that_provides_it_fails_by_that_package_and_keeps_its_entry()
 {
    let machine = ScratchPacman::holding(&[]);
    machine.publish_providing("jack2", "1.0-1", "jack");
    let itself = plan_of(&[("pacman", "jack2", ""), ("pacman", "other", "")]);
    let installed = machine.run(&itself, &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    assert_eq!(machine.installed(), ["jack2", "lib-shared", "other"]);
    machine.holds_under("pacman:jack2", "pacman:jack");
    let entry = machine
        .entry("pacman:jack")
        .expect("the set holds the name");
    assert_eq!(entry["first"], json!({ "thing": "made" }), "{installed}");
    assert_eq!(entry["added"], json!(["jack2"]), "{installed}");
    // A second package that provides the name, which `-Q jack` names.
    machine.holds("ajack");
    machine.provides("ajack", "jack");
    let all = ["ajack", "jack2", "lib-shared", "other"];
    machine.calls();

    let dropped = plan_of(&[("pacman", "other", "")]);
    for args in [["--preview"], ["--yes"]] {
        let refused = machine.run(&dropped, &args);

        assert_eq!(refused.code, Some(1), "{refused}");
        let names_each = "pacman holds no package named jack to remove, where ajack 1.0-1 \
                          provides that name, and still holds what its install added: jack2";
        assert!(refused.to_string().contains(names_each), "{refused}");
        assert_eq!(changing(machine.calls()), [] as [&str; 0], "{refused}");
        assert_eq!(machine.installed(), all, "{refused}");
        assert!(machine.entry("pacman:jack").is_some(), "{refused}");
    }

    let kept = machine.run(&itself, &["--yes"]);

    assert_eq!(kept.code, Some(0), "{kept}");
    assert_eq!(changing(machine.calls()), [] as [&str; 0], "{kept}");
    assert_eq!(machine.installed(), all, "{kept}");
    assert_eq!(machine.entry("pacman:jack"), None, "{kept}");
    let found = machine.entry("pacman:jack2").expect("the set holds it");
    assert_eq!(found["first"], json!({ "thing": "found" }), "{kept}");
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

/// The item that upgrades every package pacman holds, as a plan's
/// lines, under the id `upgrade`.
const UPGRADE_ITEM: &str = "  - module: \"@resource/pacman-upgrade\"\n    id: \"upgrade\"\n";

/// The key of the upgrade item's one atom.
const UPGRADE_KEY: &str = "pacman-upgrade:packages";

/// A plan of the upgrade item alone.
fn plan_with_the_upgrade() -> String {
    format!("{}{UPGRADE_ITEM}", plan_of(&[]))
}

/// The upgrade's change, as a change set holds one that names each of
/// `packages`: its name, the version installed, and the version the
/// upgrade installs.
fn upgrade_of(packages: &[(&str, &str, &str)]) -> Value {
    let packages: Vec<Value> = packages
        .iter()
        .map(|(package, from, to)| json!({ "package": package, "from": from, "to": to }))
        .collect();
    json!({ "PacmanUpgrade": { "Upgrade": { "packages": packages } } })
}

/// What a run leaves of the upgrade item's atom where the upgrade
/// leaves each of `packages` where it is, as a change set and an event
/// hold it.
fn left_of(packages: &[(&str, &str, &str, &str)]) -> Value {
    let packages: Vec<Value> = packages
        .iter()
        .map(|(package, at, waits, reason)| {
            json!({ "package": package, "at": at, "waits": waits, "reason": reason })
        })
        .collect();
    json!({ "Packages": packages })
}

/// A machine that holds `app`, `lib-a` and `other`, each at 1.0-1, and
/// whose databases hold `app` at 1.1-1: one installed package is held
/// one behind.
fn machine_one_behind() -> ScratchPacman {
    let machine = ScratchPacman::holding(&["app", "lib-a", "other"]);
    machine.publish("app", "1.1-1");
    machine
}

/// The calls of the stand-in that change a package: neither a query
/// nor a print.
fn changing(calls: Vec<String>) -> Vec<String> {
    let changes = |call: &String| !only_reads(call) && !call.starts_with("-Qq");
    calls.into_iter().filter(changes).collect()
}

/// Over a machine that is held one package behind, a preview of a plan
/// with the upgrade item names that package with its old version and
/// its new, as the one change of the item's atom. The stand-in's
/// database is as it was, and every call of it is a query or a print:
/// the probe refreshes nothing and upgrades nothing.
#[test]
fn a_preview_of_the_pacman_upgrade_item_names_the_package_held_one_behind_with_its_old_version_and_its_new_and_leaves_the_stand_in_s_database_as_it_was()
 {
    let machine = machine_one_behind();
    let before = machine.database();

    let preview = machine.run(&plan_with_the_upgrade(), &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let found = answer(change_set(&preview), UPGRADE_KEY);
    assert_eq!(found["answer"]["Change"]["kind"], "Modified", "{preview}");
    assert_eq!(
        found["answer"]["Change"]["change"],
        upgrade_of(&[("app", "1.0-1", "1.1-1")]),
        "{preview}"
    );
    assert_eq!(machine.database(), before, "the preview wrote nothing");
    let calls = machine.calls();
    assert_eq!(
        calls,
        [
            "-Q",
            "-Su --noconfirm --print --print-format %n %v %R / %H / %P",
            "-Qqu"
        ],
        "{preview}"
    );
}

/// An apply held to that preview's change set upgrades the package to
/// the version the change named, and the run's record holds pacman's
/// version list from before the upgrade and the one from after, which
/// differ in that package alone. The upgrade is one operation, a
/// `pacman -Su` with no refresh, started once the operation has read
/// again what pacman would install.
#[test]
fn the_stand_in_s_upgrade_leaves_a_record_with_a_version_list_before_and_one_after_that_differ_in_that_package_alone()
 {
    let machine = machine_one_behind();
    let plan = plan_with_the_upgrade();
    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let approved = machine.dir().join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");
    machine.calls();

    let applied = machine.run(&plan, &["--change-set", &approved.to_string_lossy()]);

    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(machine.version("app"), "1.1-1", "{applied}");
    let held = |app: &str| json!({ "app": app, "lib-a": "1.0-1", "other": "1.0-1" });
    let before = json!({ "manager": "Pacman", "taken": "Before", "packages": held("1.0-1") });
    let after = json!({ "manager": "Pacman", "taken": "After", "packages": held("1.1-1") });
    assert_eq!(version_lists(machine.dir()), [before, after], "{applied}");
    let calls = machine.calls();
    assert_eq!(
        changing(calls.clone()),
        ["-Su --noconfirm --color=never"],
        "{applied}"
    );
    // The operation's own reading comes just before its upgrade.
    let upgrade = calls
        .iter()
        .position(|call| call == "-Su --noconfirm --color=never")
        .expect("the upgrade");
    assert_eq!(
        calls[upgrade - 2..upgrade],
        [
            "-Qq",
            "-Su --noconfirm --print --print-format %n %v %R / %H / %P"
        ],
        "{calls:?}"
    );
    let entry = machine.entry(UPGRADE_KEY).expect("the set holds the atom");
    assert_eq!(entry["first"], json!({ "thing": "changed" }), "{applied}");
}

/// Once the upgrade is applied, a second apply changes nothing, starts
/// no operation and takes no version list, and its preview says that
/// the item's atom would not change.
#[test]
fn a_second_apply_of_the_pacman_upgrade_item_changes_nothing_and_its_preview_says_so() {
    let machine = machine_one_behind();
    let plan = plan_with_the_upgrade();
    let first = machine.run(&plan, &["--yes"]);
    assert_eq!(first.code, Some(0), "{first}");
    assert_eq!(machine.version("app"), "1.1-1", "{first}");
    machine.calls();

    let second = machine.run(&plan, &["--yes"]);

    assert_eq!(second.code, Some(0), "{second}");
    assert_eq!(
        second.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": false } } })),
        "{second}"
    );
    assert_eq!(second.events_named("OperationApplyStart").len(), 0);
    assert_eq!(version_lists(machine.dir()), [] as [Value; 0], "{second}");
    assert_eq!(changing(machine.calls()), [] as [&str; 0], "{second}");

    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let found = answer(change_set(&preview), UPGRADE_KEY);
    assert_eq!(found["answer"], json!({ "NoChange": {} }), "{preview}");
}

/// A package whose upgrade would replace it is left where it is, and
/// the preview and the run each name it, with the version it stays at
/// and the package that waits to replace it. Here the databases hold
/// `newother`, which replaces `other`: pacman under `--noconfirm`
/// would remove `other` for it. The change names `app` alone, the
/// upgrade is told to ignore `other`, and `other` is still installed
/// after it, with no `newother`.
#[test]
fn a_package_whose_upgrade_would_replace_it_is_left_where_it_is_and_the_preview_and_the_run_each_name_it()
 {
    let machine = machine_one_behind();
    machine.publish_replacing("newother", "2.0-1", "other");
    let plan = plan_with_the_upgrade();
    let left = left_of(&[("other", "1.0-1", "newother 2.0-1", "Replaced")]);
    let names_what_is_left = json!({ "atom": UPGRADE_KEY, "left": left });
    let before = machine.database();

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(machine.database(), before, "the preview wrote nothing");
    let found = answer(change_set(&preview), UPGRADE_KEY);
    assert_eq!(
        found["answer"]["Change"]["change"],
        upgrade_of(&[("app", "1.0-1", "1.1-1")]),
        "{preview}"
    );
    assert_eq!(found["left_offline"], left, "{preview}");
    assert_eq!(
        preview.events_named("ResourceLeftOffline"),
        [&names_what_is_left],
        "{preview}"
    );
    machine.calls();

    let applied = machine.run(&plan, &["--yes"]);

    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(
        applied.events_named("ResourceLeftOffline"),
        [&names_what_is_left],
        "{applied}"
    );
    assert_eq!(
        changing(machine.calls()),
        ["-Su --noconfirm --ignore other --color=never"],
        "{applied}"
    );
    assert_eq!(machine.installed(), ["app", "lib-a", "other"], "{applied}");
    assert_eq!(machine.version("app"), "1.1-1", "{applied}");
    assert_eq!(machine.version("other"), "1.0-1", "{applied}");
}

/// A conflict that waits fails the probe, and no change is offered.
/// With a new version of `app` that conflicts with `other`, which the
/// machine holds, pacman's print names the upgrade all the same, and
/// its `pacman -Su --noconfirm` would fail with nothing changed. So the
/// preview's answer for the item's atom is a failed probe that names
/// both packages, and it changes nothing. An apply ends at that probe,
/// and starts no `pacman` that changes a package.
#[test]
fn a_preview_of_a_machine_where_a_conflict_waits_names_both_packages_and_offers_no_change() {
    let machine = machine_one_behind();
    machine.publish_conflicting("app", "1.1-1", "other");
    let plan = plan_with_the_upgrade();
    let before = machine.database();

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(1), "{preview}");
    let found = answer(change_set(&preview), UPGRADE_KEY);
    let said = found["answer"]["Failed"]["error"]
        .as_str()
        .unwrap_or_else(|| panic!("the probe failed: {preview}"));
    let names_both = "app 1.1-1 conflicts with other, which the machine holds";
    assert!(said.contains(names_both), "{preview}");
    assert_eq!(machine.database(), before, "the preview wrote nothing");
    assert_eq!(
        machine.calls(),
        [
            "-Q",
            "-Su --noconfirm --print --print-format %n %v %R / %H / %P",
            "-T -- other",
            "-Qq -- other"
        ],
        "{preview}"
    );

    let applied = machine.run(&plan, &["--yes"]);

    assert_eq!(applied.code, Some(1), "{applied}");
    let ended = applied.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "Probe", "{applied}");
    assert_eq!(error["atom"], UPGRADE_KEY, "{applied}");
    assert_eq!(changing(machine.calls()), [] as [&str; 0], "{applied}");
    assert_eq!(machine.database(), before, "the apply wrote nothing");
}

/// A package `pacman.conf` has pacman ignore is left too, and named
/// with the version that waits for it. Where it is the one package
/// that waits, the item's atom would not change, and is not as wanted
/// either: the package is beside that answer, and an apply starts
/// nothing.
#[test]
fn a_package_pacman_conf_holds_back_is_named_as_left_beside_no_change_and_an_apply_starts_nothing()
{
    let machine = machine_one_behind();
    machine.ignores("app");
    let plan = plan_with_the_upgrade();
    let left = left_of(&[("app", "1.0-1", "1.1-1", "Ignored")]);

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let found = answer(change_set(&preview), UPGRADE_KEY);
    assert_eq!(found["answer"], json!({ "NoChange": {} }), "{preview}");
    assert_eq!(found["left_offline"], left, "{preview}");
    machine.calls();

    let applied = machine.run(&plan, &["--yes"]);

    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(
        applied.events_named("ResourceLeftOffline"),
        [&json!({ "atom": UPGRADE_KEY, "left": left })],
        "{applied}"
    );
    assert_eq!(applied.events_named("OperationApplyStart").len(), 0);
    assert_eq!(changing(machine.calls()), [] as [&str; 0], "{applied}");
    assert_eq!(machine.version("app"), "1.0-1", "{applied}");
}

/// A yes held to its versions. With a newer version come into pacman's
/// databases between the preview and the apply, the apply held to the
/// preview's change set stops before the upgrade, as not as approved:
/// it starts no operation and upgrades nothing. The final event names
/// each package that is not as approved, with the versions approved and
/// the versions found: the one whose newer version came, and one that
/// waits now and was in no approved upgrade.
#[test]
fn an_apply_held_to_a_pacman_upgrade_s_change_set_stops_where_a_newer_version_has_appeared_installs_nothing_and_names_the_package()
 {
    let machine = machine_one_behind();
    let plan = plan_with_the_upgrade();
    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let approved = machine.dir().join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");
    // Nobody approved either of these.
    machine.publish("app", "1.2-1");
    machine.publish("other", "1.0-2");
    let before = machine.database();
    machine.calls();

    let applied = machine.run(&plan, &["--change-set", &approved.to_string_lossy()]);

    assert_eq!(applied.code, Some(3), "{applied}");
    let ended = applied.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "NotAsApproved", "{applied}");
    assert_eq!(
        error["differences"],
        json!([{
            "atom": UPGRADE_KEY,
            "difference": { "OtherUpgrade": { "predicted": false, "packages": [
                {
                    "package": "app",
                    "approved": { "from": "1.0-1", "to": "1.1-1", "left": false },
                    "found": { "from": "1.0-1", "to": "1.2-1", "left": false },
                },
                {
                    "package": "other",
                    "approved": null,
                    "found": { "from": "1.0-1", "to": "1.0-2", "left": false },
                },
            ] } },
        }]),
        "{applied}"
    );
    let said = refusal(&applied);
    assert!(
        said.contains(
            "pacman-upgrade:packages would upgrade other than was approved: app 1.0-1 -> 1.2-1 \
             (approved: 1.0-1 -> 1.1-1), other 1.0-1 -> 1.0-2 (not approved)"
        ),
        "{said}"
    );
    assert_eq!(applied.events_named("OperationApplyStart").len(), 0);
    assert_eq!(changing(machine.calls()), [] as [&str; 0], "{applied}");
    assert_eq!(machine.database(), before, "the apply wrote nothing");
}

/// An apply that asks before its epoch holds an upgrade to the versions
/// the ask's probe read, by the operation's own check. Here a newer
/// version comes into pacman's databases once the run has asked and
/// before its yes: the operation's print then names another version
/// than its change did, and no upgrade is started. The package is at
/// its old version, and the run ends as failed by the package's name.
#[test]
fn an_apply_that_asks_before_its_epoch_starts_no_upgrade_where_a_newer_version_came_into_pacman_s_databases_after_the_ask_s_probe()
 {
    let machine = machine_one_behind();
    let plan = plan_with_the_upgrade();
    let newer_comes = machine.publishes_later("app", "1.2-1");

    let applied = machine.run_answering(&plan, &["--answers"], &[Say::YesOnceRan(newer_comes)]);

    assert_eq!(applied.code, Some(1), "{applied}");
    let asks = applied.events_named("EpochReady");
    let [ask] = &asks[..] else {
        panic!("one ask: {applied}");
    };
    assert_eq!(
        ask["summary"]["change_labels"],
        json!([{
            "atom": UPGRADE_KEY,
            "kind": "Modified",
            "summary": "PacmanUpgrade::Upgrade(app 1.0-1 -> 1.1-1)",
        }]),
        "what the ask showed: {applied}"
    );
    let said = refusal(&applied);
    assert!(
        said.contains(
            "pacman would now install app 1.2-1, where 1.1-1 was approved, so nothing was \
             upgraded"
        ),
        "{said}"
    );
    assert_eq!(changing(machine.calls()), [] as [&str; 0], "{applied}");
    assert_eq!(machine.version("app"), "1.0-1", "{applied}");
}
