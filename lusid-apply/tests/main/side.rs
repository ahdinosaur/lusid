//! A run told it is a user's own (`--side user`) keeps a managed set of
//! that user's, under their state directory, starts no `sudo`, and is
//! refused each thing it holds that needs root, before any probe. A run
//! told nothing keeps the machine's set, as root.
//!
//! Every worker here runs on a [`ScratchVarLib`], handed no `--sets`: its
//! `/var/lib` is a scratch directory, its state directory is the test's,
//! and its `sudo` is a script.

// Rests on a `ScratchVarLib`, each test here: a user namespace and a
// mount namespace of Linux's, with a scratch directory at `/var/lib`.
#![cfg(target_os = "linux")]

use std::{
    fs,
    os::unix::fs::{MetadataExt as _, PermissionsExt as _, symlink},
    path::{Path, PathBuf},
};

use serde_json::{Value, json};

use crate::entries::readings_in;
use crate::harness::{Run, SET, ScratchVarLib, Who, grants_root};
use crate::set::{A_PROBE_STARTS, failed_with, names_in, the_set_as_root_s};

/// The worker every test here runs, by the name of its directory.
const WORKER: &str = "worker";

/// What tells a worker its run is a user's own, with every ask of an
/// apply answered.
const USER_S_APPLY: [&str; 3] = ["--side", "user", "--yes"];

/// What tells a worker its run is a user's own, in a preview.
const USER_S_PREVIEW: [&str; 3] = ["--side", "user", "--preview"];

/// A machine, and a `sudo` on it that grants nobody anything and writes
/// a line into a log each time it is started: a test reads from the log
/// that no `sudo` was.
struct Machine {
    machine: ScratchVarLib,
    sudo: String,
}

impl Machine {
    fn new() -> Self {
        let machine = ScratchVarLib::new();
        let log = machine.dir_of(WORKER).join("sudo.log");
        let sudo = format!(
            "#!/bin/sh\necho \"$@\" >> {}\necho 'lusid-test-user is not in the sudoers file.' >&2\nexit 1\n",
            log.display()
        );
        Self { machine, sudo }
    }

    /// The worker's own directory.
    fn dir(&self) -> PathBuf {
        self.machine.dir_of(WORKER)
    }

    /// The worker's home.
    fn home(&self) -> PathBuf {
        self.dir().join("home")
    }

    /// The user's own sets: under the state directory the harness hands
    /// the worker as `XDG_STATE_HOME`.
    fn sets(&self) -> PathBuf {
        self.dir().join("state/lusid/sets")
    }

    /// The user's own set.
    fn set(&self) -> PathBuf {
        self.sets().join(format!("{SET}.json"))
    }

    /// A plan of a file in the worker's home for each of `names`, each
    /// with the one source, which the project is given here.
    fn files(&self, names: &[&str]) -> String {
        files_in(&self.dir(), &self.home(), names)
    }

    /// Run the worker over `plan` as a user that is not root.
    fn run(&self, plan: &str, args: &[&str]) -> Run {
        let run = self
            .machine
            .run(WORKER, Who::NotRoot, plan, args, &self.sudo, &[]);
        assert!(
            !self.dir().join("sudo.log").exists(),
            "the run started sudo: {run}"
        );
        run
    }

    /// Each entry of the user's own set: its key and its first reading.
    fn readings(&self) -> Vec<(String, Value)> {
        readings_in(&fs::read_to_string(self.set()).expect("read the user's set"))
    }

    /// The key of the file `name` in the worker's home, with a reading.
    fn file(&self, name: &str, first: &str) -> (String, Value) {
        let key = format!("file:{}/{name}", self.home().display());
        (key, json!({ "thing": first }))
    }
}

/// A plan of a file under `target` for each of `names`, each with the
/// one source, which the project of the worker in `dir` is given here.
fn files_in(dir: &Path, target: &Path, names: &[&str]) -> String {
    let files = dir.join("project/files");
    fs::create_dir_all(&files).expect("make the project's files");
    fs::write(files.join("motd"), "as wanted\n").expect("write the source");
    let item = |name: &&str| {
        format!(
            r#"  - module: "@resource/file"
    id: "{name}"
    params:
      state: "sourced"
      source: "./files/motd"
      path: "{}/{name}"
"#,
            target.display()
        )
    };
    let items: String = names.iter().map(item).collect();
    format!("name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n{items}")
}

/// The permission bits of what stands at `path`.
fn mode_of(path: &Path) -> u32 {
    let found = fs::symlink_metadata(path).expect("read what stands there");
    found.permissions().mode() & 0o7777
}

/// A user with no admin rights applies a description of a file in their
/// home: the run starts no `sudo`, so nobody is asked for a password,
/// and is refused nothing. Their set lies under their own state
/// directory, theirs alone to write, and holds the file as made. Nothing
/// is made under the machine's `/var/lib`.
#[test]
fn a_user_whose_sudo_grants_nothing_applies_a_file_in_their_home_with_no_sudo_and_their_set_under_their_state_directory_holds_it_as_made()
 {
    let machine = Machine::new();
    let plan = machine.files(&["made"]);

    let run = machine.run(&plan, &USER_S_APPLY);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(names_in(&machine.home()), ["made"], "{run}");
    assert_eq!(machine.readings(), [machine.file("made", "made")], "{run}");
    assert_eq!(names_in(&machine.sets()), [format!("{SET}.json")]);
    let own = fs::metadata("/proc/self").expect("read this process's own entry in /proc");
    for (path, mode) in [(machine.sets(), 0o755), (machine.set(), 0o644)] {
        let found = fs::symlink_metadata(&path).expect("read what stands there");
        assert_eq!(found.uid(), own.uid(), "{}", path.display());
        assert_eq!(mode_of(&path), mode, "{}", path.display());
    }
    assert_eq!(machine.machine.var_lib_holds(), [] as [&str; 0], "{run}");
}

/// A second apply by that user changes nothing. A file their description
/// stops naming is removed on their own set, with no `sudo` started, and
/// its entry is dropped.
#[test]
fn a_second_apply_by_that_user_changes_nothing_and_a_file_their_description_stops_naming_is_removed_on_their_set()
 {
    let machine = Machine::new();
    let plan = machine.files(&["made", "stays"]);
    let first = machine.run(&plan, &USER_S_APPLY);
    assert_eq!(first.code, Some(0), "{first}");

    let again = machine.run(&plan, &USER_S_APPLY);

    assert_eq!(again.code, Some(0), "{again}");
    assert!(
        again.events_named("OperationApplyStart").is_empty(),
        "{again}"
    );
    assert_eq!(
        again.events_named("RunEnded"),
        [&json!({ "Succeeded": { "had_changes": false } })],
        "{again}"
    );

    let less = machine.run(&machine.files(&["stays"]), &USER_S_APPLY);

    assert_eq!(less.code, Some(0), "{less}");
    let removals = less.events_named("Removal");
    assert_eq!(removals.len(), 1, "{less}");
    assert_eq!(removals[0]["key"], machine.file("made", "").0, "{less}");
    assert_eq!(removals[0]["came"], json!({ "Removed": {} }), "{less}");
    assert_eq!(names_in(&machine.home()), ["stays"], "{less}");
    assert_eq!(machine.readings(), [machine.file("stays", "made")]);
    assert_eq!(machine.machine.var_lib_holds(), [] as [&str; 0], "{less}");
}

/// A user's run of a plan with an item that needs root is refused before
/// any probe, a preview as an apply, by a message that names the item:
/// nothing is made, no set is written and no `sudo` is started.
#[test]
fn a_user_s_run_of_a_plan_with_an_item_that_needs_root_is_refused_before_any_probe_by_a_message_that_names_the_item()
 {
    let machine = Machine::new();
    let raised = machine.home().join("raised");
    let plan = format!(
        r#"{}  - module: "@resource/file"
    id: "raised"
    params:
      state: "present"
      path: "{}"
      sudo: true
"#,
        machine.files(&["made"]),
        raised.display()
    );

    for args in [USER_S_PREVIEW, USER_S_APPLY] {
        let refused = machine.run(&plan, &args);

        assert_eq!(refused.code, Some(1), "{args:?}: {refused}");
        assert!(refused.events_named(A_PROBE_STARTS).is_empty(), "{refused}");
        let ended = refused.events_named("RunEnded")[0];
        let error = &ended["Failed"]["error"];
        assert_eq!(error["kind"], "Plan", "{refused}");
        assert_eq!(error["file"], "plan.lusid", "{refused}");
        assert_eq!(error["span"], Value::Null, "{refused}");
        let message = failed_with(&refused);
        for named in [
            "raised in plan.lusid".to_owned(),
            format!("file:{}", raised.display()),
            "needs root".to_owned(),
        ] {
            assert!(message.contains(&named), "{named:?} is named: {message}");
        }
        assert!(!message.contains("made in plan.lusid"), "{message}");
        assert_eq!(names_in(&machine.home()), [] as [&str; 0], "{refused}");
        assert!(!machine.sets().exists(), "{refused}");
    }
}

/// A user's sets and each set of them are held to three things, as the
/// machine's are: a real directory or file, the user's own, and one
/// nobody else can write. A set that fails one, or does not read, is
/// refused by name before any probe, a preview as an apply, and never
/// read as no set.
#[test]
fn a_user_s_set_that_is_a_link_or_that_another_user_can_write_or_does_not_read_is_refused_by_name_and_never_read_as_no_set()
 {
    let machine = Machine::new();
    let plan = machine.files(&["made"]);
    let applied = machine.run(&plan, &USER_S_APPLY);
    assert_eq!(applied.code, Some(0), "{applied}");
    let (sets, set) = (machine.sets(), machine.set());
    let kept = fs::read_to_string(&set).expect("read the user's set");
    let chmod = |path: &Path, mode: u32| {
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set the mode");
    };
    let refused_by = |said: &str| {
        for args in [USER_S_PREVIEW, USER_S_APPLY] {
            let refused = machine.run(&plan, &args);
            assert_eq!(refused.code, Some(2), "{said}, {args:?}: {refused}");
            assert!(refused.events_named(A_PROBE_STARTS).is_empty(), "{refused}");
            let message = failed_with(&refused);
            assert!(message.contains(said), "{said:?} is said: {message}");
            let named = match said.contains("directory") {
                true => &sets,
                false => &set,
            };
            let named = named.to_string_lossy();
            assert!(message.contains(&*named), "{named} is named: {message}");
        }
    };

    chmod(&set, 0o664);
    refused_by("is not a file that uid");
    chmod(&set, 0o644);

    fs::write(&set, "no set").expect("write over the set");
    refused_by("does not read as a set");

    fs::remove_file(&set).expect("remove the set");
    fs::write(sets.join("elsewhere"), &kept).expect("write the set elsewhere");
    symlink(sets.join("elsewhere"), &set).expect("link the set");
    refused_by("is no real file");
    fs::remove_file(&set).expect("remove the link");
    fs::rename(sets.join("elsewhere"), &set).expect("put the set back");
    // The copy was written under the test's own umask.
    chmod(&set, 0o644);

    chmod(&sets, 0o777);
    refused_by("the sets' directory");
    chmod(&sets, 0o755);

    let again = machine.run(&plan, &USER_S_APPLY);
    assert_eq!(again.code, Some(0), "{again}");
    assert_eq!(machine.readings(), [machine.file("made", "made")]);
}

/// A thing a set of the machine's holds is never a user's run to remove:
/// the user's run reads the machine's sets, and a file its description
/// stops naming that the machine's description holds is dropped from the
/// user's set and left, with the machine's set named.
#[test]
fn a_file_a_user_s_description_stops_naming_that_a_set_of_the_machine_s_holds_is_left_and_the_machine_s_set_is_named()
 {
    let machine = Machine::new();
    let first = machine.run(&machine.files(&["shared", "stays"]), &USER_S_APPLY);
    assert_eq!(first.code, Some(0), "{first}");
    let root_s = files_in(
        &machine.machine.dir_of("root"),
        &machine.home(),
        &["shared"],
    );
    machine.machine.apply_of_set("infra", "root", &root_s);

    let less = machine.run(&machine.files(&["stays"]), &USER_S_APPLY);

    assert_eq!(less.code, Some(0), "{less}");
    let unnamed = less.events_named("SetHoldsUnnamed")[0];
    assert_eq!(unnamed["removing"], json!([]), "{less}");
    let held = &unnamed["held_by_others"];
    assert_eq!(held[0]["key"], machine.file("shared", "").0, "{less}");
    assert_eq!(held[0]["sets"], json!(["infra (the machine's)"]), "{less}");
    assert_eq!(names_in(&machine.home()), ["shared", "stays"], "{less}");
    assert_eq!(machine.readings(), [machine.file("stays", "made")]);
}

/// A run told no side is the machine's: root's, and that of a
/// user whose `sudo` grants root, each keep the machine's set, which is
/// root's, and no set under the worker's state directory. Root's run is
/// never a user's: one told so is refused by name, with nothing made.
#[test]
fn a_run_by_root_and_by_a_user_whose_sudo_grants_root_keeps_the_machine_s_set_and_root_is_refused_a_user_s_run()
 {
    for who in [Who::Root, Who::NotRoot] {
        let machine = ScratchVarLib::new();
        let dir = machine.dir_of(WORKER);
        let plan = files_in(&dir, &dir.join("target"), &["made"]);

        let run = machine.run(WORKER, who, &plan, &["--yes"], &grants_root(), &[]);

        assert_eq!(run.code, Some(0), "{who:?}: {run}");
        assert_eq!(machine.var_lib_holds(), the_set_as_root_s(), "{who:?}");
        assert!(!dir.join("state/lusid/sets").exists(), "{who:?}: {run}");
    }

    let machine = ScratchVarLib::new();
    let dir = machine.dir_of(WORKER);
    let plan = files_in(&dir, &dir.join("target"), &["made"]);
    for args in [USER_S_PREVIEW, USER_S_APPLY] {
        let refused = machine.run(WORKER, Who::Root, &plan, &args, &grants_root(), &[]);

        assert_eq!(refused.code, Some(2), "{args:?}: {refused}");
        assert!(refused.events_named(A_PROBE_STARTS).is_empty(), "{refused}");
        let message = failed_with(&refused);
        assert!(message.contains("its worker is root"), "{message}");
        assert_eq!(names_in(&dir.join("target")), [] as [&str; 0]);
        assert_eq!(machine.var_lib_holds(), [] as [&str; 0], "{refused}");
    }
}
