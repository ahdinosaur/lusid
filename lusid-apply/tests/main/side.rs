//! A run told it is a user's own (`--side user`) keeps a managed set of
//! that user's, under their state directory, starts no `sudo`, and
//! leaves each thing that needs root, saying so. A run told the machine's
//! side (`--side machine`) applies what needs root and leaves the rest.
//! A run told nothing applies both and keeps the machine's set, as root.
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
use crate::preview::change_set;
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

/// A machine with two accounts, and one description of it: an
/// administrator, whose `sudo` grants root, and a user, whose `sudo`
/// grants nothing and writes a line into a log each time it is started.
/// Each has a worker of its own, and a project that holds the same plan.
struct TwoAccounts {
    machine: ScratchVarLib,
    /// The user's `sudo`.
    grants_nothing: String,
}

/// The administrator's worker, by the name of its directory.
const ADMIN: &str = "admin";

/// What tells a worker to apply the machine's side, with every ask
/// answered.
const MACHINE_S_APPLY: [&str; 3] = ["--side", "machine", "--yes"];

impl TwoAccounts {
    fn new() -> Self {
        let machine = ScratchVarLib::new();
        let log = machine.dir_of(WORKER).join("sudo.log");
        let grants_nothing = format!(
            "#!/bin/sh\necho \"$@\" >> {}\necho 'lusid-test-user is not in the sudoers file.' >&2\nexit 1\n",
            log.display()
        );
        let two = Self {
            machine,
            grants_nothing,
        };
        // The user's home stands before either account applies.
        fs::create_dir_all(two.home()).expect("make the user's home");
        two
    }

    /// Where the description puts each file: the user's home.
    fn home(&self) -> PathBuf {
        self.machine.dir_of(WORKER).join("home")
    }

    /// The description, as the worker named `worker` reads it: a file in
    /// the user's home for each of `users`, and one under `sudo: true`
    /// for each of `machines`, which needs root.
    fn description(&self, worker: &str, users: &[&str], machines: &[&str]) -> String {
        let plan = files_in(&self.machine.dir_of(worker), &self.home(), users);
        let item = |name: &&str| {
            format!(
                r#"  - module: "@resource/file"
    id: "{name}"
    params:
      state: "sourced"
      source: "./files/motd"
      path: "{}/{name}"
      sudo: true
"#,
                self.home().display()
            )
        };
        let machines: String = machines.iter().map(item).collect();
        format!("{plan}{machines}")
    }

    /// Run the administrator's worker over the description.
    fn admin(&self, users: &[&str], machines: &[&str], args: &[&str]) -> Run {
        let plan = self.description(ADMIN, users, machines);
        let sudo = grants_root();
        self.machine
            .run(ADMIN, Who::NotRoot, &plan, args, &sudo, &[])
    }

    /// Run the user's worker over the description. It starts no `sudo`.
    fn user(&self, users: &[&str], machines: &[&str], args: &[&str]) -> Run {
        let plan = self.description(WORKER, users, machines);
        let sudo = &self.grants_nothing;
        let run = self
            .machine
            .run(WORKER, Who::NotRoot, &plan, args, sudo, &[]);
        let log = self.machine.dir_of(WORKER).join("sudo.log");
        assert!(!log.exists(), "the run started sudo: {run}");
        run
    }

    /// The key of the file `name` in the user's home.
    fn key(&self, name: &str) -> String {
        format!("file:{}/{name}", self.home().display())
    }

    /// Each key the machine's set holds.
    fn machine_s_keys(&self) -> Vec<String> {
        let set = self.machine.read(&format!("lusid/sets/{SET}.json"));
        readings_in(&set).into_iter().map(|(key, _)| key).collect()
    }

    /// Each key the user's own set holds.
    fn user_s_keys(&self) -> Vec<String> {
        let set = self.machine.dir_of(WORKER).join("state/lusid/sets");
        let set = fs::read_to_string(set.join(format!("{SET}.json"))).expect("read the set");
        readings_in(&set).into_iter().map(|(key, _)| key).collect()
    }
}

/// What a run says it leaves to the other side, and that it says so
/// before its first probe: the `atoms` of its one `RunLeaves`, which is
/// of `side`.
fn left_by(run: &Run, side: &str) -> Vec<String> {
    let leaves = run.events_named("RunLeaves");
    assert_eq!(
        leaves.len(),
        1,
        "a run of a side says once what it leaves: {run}"
    );
    assert_eq!(leaves[0]["side"], side, "{run}");
    let at = |name: &str| {
        run.events
            .iter()
            .position(|event| event.get(name).is_some())
    };
    let said = at("RunLeaves").expect("the run says what it leaves");
    if let Some(probe) = at(A_PROBE_STARTS) {
        assert!(said < probe, "it is said before the first probe: {run}");
    }
    let left = leaves[0]["atoms"].as_array().expect("a list of keys");
    let key = |key: &Value| key.as_str().expect("a key").to_owned();
    left.iter().map(key).collect()
}

/// Each atom `run` started a probe of, in the keys' order.
fn probed_by(run: &Run) -> Vec<String> {
    let probes = run.events_named(A_PROBE_STARTS);
    let key = |probe: &&Value| probe["atom"].as_str().expect("a key").to_owned();
    let mut probed: Vec<String> = probes.iter().map(key).collect();
    probed.sort();
    probed
}

/// An administrator applies the machine's side of a description that
/// holds both: each item that needs root is applied and recorded in the
/// machine's set, which is root's, and each of the user's is left, with
/// no probe and nothing made, which the stream says before the first
/// probe. No set of a user's is written.
#[test]
fn an_administrator_s_apply_of_the_machine_s_side_applies_and_records_the_machine_s_items_and_leaves_each_of_the_user_s_with_no_probe_and_says_so_before_the_first_probe()
 {
    let two = TwoAccounts::new();

    let run = two.admin(&["made"], &["raised"], &MACHINE_S_APPLY);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(left_by(&run, "machine"), [two.key("made")], "{run}");
    assert_eq!(probed_by(&run), [two.key("raised")], "{run}");
    assert_eq!(names_in(&two.home()), ["raised"], "{run}");
    assert_eq!(two.machine_s_keys(), [two.key("raised")], "{run}");
    assert_eq!(two.machine.var_lib_holds(), the_set_as_root_s(), "{run}");
    let admin_s = two.machine.dir_of(ADMIN).join("state/lusid/sets");
    assert!(!admin_s.exists(), "{run}");
}

/// A user with no admin rights applies the user's side of the same
/// description: each item that needs no root is applied and recorded in
/// a set of their own, and each of the machine's is left, with no probe,
/// no refusal and no `sudo` started, which the stream says before the
/// first probe. A preview is told its side as the apply is, and its
/// change set holds the side and answers for no atom that is left.
#[test]
fn a_user_with_no_admin_rights_applies_the_user_s_side_of_the_same_description_in_a_set_of_their_own_and_leaves_each_of_the_machine_s_and_says_so()
 {
    let two = TwoAccounts::new();

    let preview = two.user(&["made"], &["raised"], &USER_S_PREVIEW);

    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(left_by(&preview, "user"), [two.key("raised")], "{preview}");
    let found = change_set(&preview);
    assert_eq!(found["side"], "user", "{preview}");
    let answers = found["answers"].as_array().expect("a list of answers");
    assert_eq!(answers.len(), 1, "{preview}");
    assert_eq!(answers[0]["atom"], two.key("made"), "{preview}");

    let run = two.user(&["made"], &["raised"], &USER_S_APPLY);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(left_by(&run, "user"), [two.key("raised")], "{run}");
    assert_eq!(probed_by(&run), [two.key("made")], "{run}");
    assert_eq!(names_in(&two.home()), ["made"], "{run}");
    assert_eq!(two.user_s_keys(), [two.key("made")], "{run}");
    assert_eq!(two.machine.var_lib_holds(), [] as [&str; 0], "{run}");
}

/// Each of the two applies, run again, finds nothing to change and ends
/// as succeeded with no changes, which the plain log says as
/// `run succeeded: no changes`. Each still says what it leaves.
#[test]
fn each_of_the_two_applies_run_again_ends_as_succeeded_with_no_changes() {
    let two = TwoAccounts::new();
    let (users, machines) = (["made"], ["raised"]);
    let admin = two.admin(&users, &machines, &MACHINE_S_APPLY);
    assert_eq!(admin.code, Some(0), "{admin}");
    let user = two.user(&users, &machines, &USER_S_APPLY);
    assert_eq!(user.code, Some(0), "{user}");
    assert_eq!(names_in(&two.home()), ["made", "raised"]);

    let again = [
        (
            two.admin(&users, &machines, &MACHINE_S_APPLY),
            "machine",
            "made",
        ),
        (two.user(&users, &machines, &USER_S_APPLY), "user", "raised"),
    ];

    for (run, side, left) in again {
        assert_eq!(run.code, Some(0), "{run}");
        assert!(run.events_named("OperationApplyStart").is_empty(), "{run}");
        assert_eq!(
            run.events_named("RunEnded"),
            [&json!({ "Succeeded": { "had_changes": false } })],
            "{run}"
        );
        assert_eq!(left_by(&run, side), [two.key(left)], "{run}");
    }
    assert_eq!(two.machine_s_keys(), [two.key("raised")]);
    assert_eq!(two.user_s_keys(), [two.key("made")]);
}

/// A run told to apply a side it has no rights for is refused before
/// any probe, a preview as an apply, by a message that names each item
/// of that side, and nothing is made. A user with no admin rights who is
/// told the machine's side is refused so by what came of `sudo`. A user's
/// own run that a selection asks by name for an item that needs root is
/// refused so with no `sudo` started, where the same run with no such
/// name leaves the item.
#[test]
fn a_run_told_to_apply_a_side_it_has_no_rights_for_is_refused_before_any_probe_by_a_message_that_names_each_item()
 {
    let two = TwoAccounts::new();
    let plan = two.description(WORKER, &["made"], &["raised", "also"]);
    let nothing_made = |refused: &Run| {
        assert!(refused.events_named(A_PROBE_STARTS).is_empty(), "{refused}");
        assert_eq!(names_in(&two.home()), [] as [&str; 0], "{refused}");
        assert_eq!(two.machine.var_lib_holds(), [] as [&str; 0], "{refused}");
        assert!(!two.machine.dir_of(WORKER).join("state/lusid/sets").exists());
    };

    for args in [["--side", "machine", "--preview"], MACHINE_S_APPLY] {
        let sudo = &two.grants_nothing;
        let refused = two
            .machine
            .run(WORKER, Who::NotRoot, &plan, &args, sudo, &[]);

        assert_eq!(refused.code, Some(2), "{args:?}: {refused}");
        let message = failed_with(&refused);
        for named in [
            "raised in plan.lusid".to_owned(),
            two.key("raised"),
            "also in plan.lusid".to_owned(),
            two.key("also"),
            "told to apply the machine's side".to_owned(),
            "is not in the sudoers file".to_owned(),
        ] {
            assert!(message.contains(&named), "{named:?} is named: {message}");
        }
        assert!(!message.contains("made in plan.lusid"), "{message}");
        nothing_made(&refused);
        fs::remove_file(two.machine.dir_of(WORKER).join("sudo.log")).expect("sudo was started");
    }

    for rest in [["--preview", "--select"], ["--yes", "--select"]] {
        let args = [
            "--side", "user", rest[0], rest[1], "raised", rest[1], "made",
        ];
        let refused = two.user(&["made"], &["raised", "also"], &args);

        assert_eq!(refused.code, Some(1), "{args:?}: {refused}");
        let ended = refused.events_named("RunEnded")[0];
        let error = &ended["Failed"]["error"];
        assert_eq!(error["kind"], "Plan", "{refused}");
        assert_eq!(error["file"], "plan.lusid", "{refused}");
        let message = failed_with(&refused);
        for named in ["raised in plan.lusid".to_owned(), two.key("raised")] {
            assert!(message.contains(&named), "{named:?} is named: {message}");
        }
        for not_asked in ["made in plan.lusid", "also in plan.lusid"] {
            assert!(!message.contains(not_asked), "{message}");
        }
        nothing_made(&refused);
    }
}

/// A thing one side's description stops naming is removed by that side's
/// run alone: the other side's run, which keeps another set, removes
/// nothing and says nothing of it.
#[test]
fn a_thing_one_side_s_description_stops_naming_is_removed_by_that_side_s_run_alone() {
    let two = TwoAccounts::new();
    let applied = two.admin(&["made", "stays"], &["raised", "kept"], &MACHINE_S_APPLY);
    assert_eq!(applied.code, Some(0), "{applied}");
    let applied = two.user(&["made", "stays"], &["raised", "kept"], &USER_S_APPLY);
    assert_eq!(applied.code, Some(0), "{applied}");
    let removed_by = |run: &Run| -> Vec<String> {
        assert_eq!(run.code, Some(0), "{run}");
        let key = |removal: &&Value| removal["key"].as_str().expect("a key").to_owned();
        run.events_named("Removal").iter().map(key).collect()
    };

    // The description stops naming a file of the user's side.
    let (users, machines) = (["stays"], ["raised", "kept"]);
    let admin = two.admin(&users, &machines, &MACHINE_S_APPLY);
    assert_eq!(removed_by(&admin), [] as [&str; 0], "{admin}");
    assert_eq!(names_in(&two.home()), ["kept", "made", "raised", "stays"]);
    let user = two.user(&users, &machines, &USER_S_APPLY);
    assert_eq!(removed_by(&user), [two.key("made")], "{user}");
    assert_eq!(names_in(&two.home()), ["kept", "raised", "stays"]);

    // And one of the machine's side.
    let machines = ["kept"];
    let user = two.user(&users, &machines, &USER_S_APPLY);
    assert_eq!(removed_by(&user), [] as [&str; 0], "{user}");
    assert_eq!(names_in(&two.home()), ["kept", "raised", "stays"]);
    let admin = two.admin(&users, &machines, &MACHINE_S_APPLY);
    assert_eq!(removed_by(&admin), [two.key("raised")], "{admin}");
    assert_eq!(names_in(&two.home()), ["kept", "stays"]);

    assert_eq!(two.machine_s_keys(), [two.key("kept")]);
    assert_eq!(two.user_s_keys(), [two.key("stays")]);
}

/// An apply held to a change set of the other side is refused as of
/// another plan, before any probe: the user's preview approves nothing
/// of the machine's side, and neither does a preview told no side.
#[test]
fn an_apply_held_to_a_change_set_of_the_other_side_is_refused_as_of_another_plan() {
    let two = TwoAccounts::new();
    let (users, machines) = (["made"], ["raised"]);
    let held_to = |preview: &Run, said: &str| {
        assert_eq!(preview.code, Some(0), "{preview}");
        let path = two.machine.dir_of(ADMIN).join("change-set.json");
        fs::write(&path, change_set(preview).to_string()).expect("write the change set");
        let path = path.to_str().expect("a scratch path is UTF-8");
        let args = ["--side", "machine", "--change-set", path];

        let held = two.admin(&users, &machines, &args);

        assert_eq!(held.code, Some(3), "{held}");
        assert!(held.events_named(A_PROBE_STARTS).is_empty(), "{held}");
        let error = &held.events_named("RunEnded")[0]["Failed"]["error"];
        assert_eq!(error["kind"], "ChangeSet", "{held}");
        let message = failed_with(&held);
        for said in ["it is of another plan", said, "apply the machine's side"] {
            assert!(message.contains(said), "{said:?} is said: {message}");
        }
        assert_eq!(names_in(&two.home()), [] as [&str; 0], "{held}");
    };

    let user_s = two.user(&users, &machines, &USER_S_PREVIEW);
    held_to(&user_s, "the change set is of the user's side");
    let whole = two.admin(&users, &machines, &["--preview"]);
    held_to(&whole, "the change set is of both sides");

    // The machine's own preview approves its apply.
    let machine_s = two.admin(&users, &machines, &["--side", "machine", "--preview"]);
    assert_eq!(machine_s.code, Some(0), "{machine_s}");
    let path = two.machine.dir_of(ADMIN).join("change-set.json");
    fs::write(&path, change_set(&machine_s).to_string()).expect("write the change set");
    let path = path.to_str().expect("a scratch path is UTF-8");
    let held = two.admin(
        &users,
        &machines,
        &["--side", "machine", "--change-set", path],
    );
    assert_eq!(held.code, Some(0), "{held}");
    assert_eq!(names_in(&two.home()), ["raised"], "{held}");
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
