//! An apt package lusid installed, and that the description stops
//! naming, is removed with the packages its install added that nothing
//! left needs, and its configuration files stay. An item's
//! `state: "absent"` asks for the same of a package lusid found.
//!
//! Each test runs this machine's own `apt-get` and `dpkg` over a scratch
//! archive and a scratch root, with no network and as the test's user:
//! the worker finds an `apt-get` and a `dpkg-query` first on its `PATH`
//! that point the real ones at the root, by `APT_CONFIG` and
//! `DPKG_ROOT`. The packages are made here with `dpkg-deb`, and hold no
//! script. So a test here needs `apt-get`, `dpkg-deb`, `dpkg-query` and
//! `sha256sum`, and fails by the program's name on a machine with none.
//!
//! The archive: `app` depends on `lib-a` and `lib-shared` and ships a
//! configuration file, `other` depends on `lib-shared`, and `plugin`
//! depends on `app`.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use serde_json::{Value, json};

use crate::harness::{Run, Scratch, run_worker_with_programs, sets_dir};
use crate::preview::change_set;
use crate::set::set_file;

/// A `sudo` that grants: it runs the command it is handed, which may
/// open with variables for its environment, as apt's does.
pub(crate) const GRANTS: &str = "#!/bin/sh
[ \"$1\" = -A ] || { echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }
shift
exec env \"$@\"
";

/// Where this machine holds `program`, by its `PATH`.
fn real(program: &str) -> PathBuf {
    let path = std::env::var_os("PATH").expect("a PATH");
    std::env::split_paths(&path)
        .map(|dir| dir.join(program))
        .find(|candidate| candidate.is_file())
        .unwrap_or_else(|| panic!("this test needs {program}, which this machine's PATH lacks"))
}

/// Run `command` to its end and return its stdout. Panics where it
/// fails, with what it wrote.
fn ran(command: &mut Command) -> String {
    let output = command
        .output()
        .unwrap_or_else(|error| panic!("start {command:?}: {error}"));
    assert!(
        output.status.success(),
        "{command:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("the command writes UTF-8")
}

/// A machine whose packages a test may install and remove: a scratch
/// root that dpkg holds as having no package, and an archive apt reads
/// from a directory.
struct ScratchApt {
    scratch: Scratch,
    /// The `sh` scripts the worker finds ahead of this machine's own.
    programs: Vec<(&'static str, String)>,
}

impl ScratchApt {
    /// A machine whose apt has read the archive's index, as one where
    /// `apt-get update` has run.
    fn new() -> Self {
        let machine = Self::with_no_lists();
        let (_, apt_get) = machine
            .programs
            .iter()
            .find(|(name, _)| *name == "apt-get")
            .expect("the stand-in");
        ran(Command::new("/bin/sh").args(["-c", apt_get, "apt-get", "update"]));
        machine
    }

    /// A machine whose apt has read no index yet, so knows no package
    /// until an install's `apt-get update`.
    fn with_no_lists() -> Self {
        let scratch = Scratch::where_a_program_runs();
        let dir = scratch.dir.path();
        let archive = dir.join("archive");
        fs::create_dir(&archive).expect("make the archive");
        let mut index = String::new();
        for (name, depends, has_conffile) in [
            ("lib-a", "", false),
            ("lib-shared", "", false),
            ("app", "lib-a, lib-shared", true),
            ("other", "lib-shared", false),
            ("plugin", "app", false),
        ] {
            index.push_str(&package(dir, &archive, name, depends, has_conffile));
        }
        fs::write(archive.join("Packages"), index).expect("write the archive's index");

        let root = dir.join("root");
        for made in [
            "var/lib/dpkg/info",
            "var/lib/dpkg/updates",
            "var/lib/apt/lists/partial",
            "var/cache/apt/archives/partial",
            "var/log/apt",
            "etc/apt/apt.conf.d",
            "etc/apt/preferences.d",
            "etc/apt/sources.list.d",
            "etc/apt/trusted.gpg.d",
        ] {
            fs::create_dir_all(root.join(made)).expect("make the root's directory");
        }
        fs::write(root.join("var/lib/dpkg/status"), "").expect("write dpkg's status");
        let sources = format!("deb [trusted=yes] file://{} ./\n", archive.display());
        fs::write(root.join("etc/apt/sources.list"), sources).expect("write the sources");
        // No lock: the locks are root's on a real machine, and the test
        // is not root. No sandbox user, for the same reason.
        let conf = format!(
            "Dir \"{root}\";\n\
             Dir::State::status \"{root}/var/lib/dpkg/status\";\n\
             DPkg::Options {{ \"--root={root}\"; \"--force-not-root\"; }};\n\
             Debug::NoLocking \"true\";\n\
             APT::Sandbox::User \"\";\n",
            root = root.display()
        );
        let conf_path = dir.join("apt.conf");
        fs::write(&conf_path, conf).expect("write apt's configuration");

        let pointed = |program: &str| {
            format!(
                "APT_CONFIG='{}' DPKG_ROOT='{}' exec '{}' \"$@\"\n",
                conf_path.display(),
                root.display(),
                real(program).display()
            )
        };
        let script = |program: &str| format!("#!/bin/sh\n{}", pointed(program));
        let programs = vec![
            ("sudo", GRANTS.to_owned()),
            ("apt-get", script("apt-get")),
            ("dpkg-query", script("dpkg-query")),
        ];
        Self { scratch, programs }
    }

    fn root(&self) -> PathBuf {
        self.scratch.dir.path().join("root")
    }

    /// Run the worker over `plan` on this machine.
    fn run(&self, plan: &str, args: &[&str]) -> Run {
        let programs: Vec<(&str, &str)> = self
            .programs
            .iter()
            .map(|(name, script)| (*name, script.as_str()))
            .collect();
        run_worker_with_programs(self.scratch.dir.path(), plan, args, &programs)
    }

    /// What dpkg says of each package it knows in the root: its name and
    /// its status, as `install ok installed`.
    fn packages(&self) -> BTreeMap<String, String> {
        let listed = ran(Command::new(real("dpkg-query"))
            .env("DPKG_ROOT", self.root())
            .args(["-W", "-f=${Package}\t${Status}\n"]));
        listed
            .lines()
            .filter_map(|line| line.split_once('\t'))
            .map(|(name, status)| (name.to_owned(), status.to_owned()))
            .collect()
    }

    /// The packages dpkg holds as installed in the root.
    fn installed(&self) -> Vec<String> {
        let packages = self.packages().into_iter();
        packages
            .filter(|(_, status)| status == "install ok installed")
            .map(|(name, _)| name)
            .collect()
    }

    /// Every file under the root, by its path there, with its bytes.
    fn files(&self) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut dirs = vec![self.root()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(&dir).expect("read a directory of the root") {
                let path = entry.expect("read an entry of the root").path();
                if path.is_dir() {
                    files.insert(path.clone(), Vec::new());
                    dirs.push(path);
                } else {
                    let holds = fs::read(&path).expect("read a file of the root");
                    files.insert(path, holds);
                }
            }
        }
        files
    }

    /// The set's entry of `key`, and `None` where the set holds none.
    fn entry(&self, key: &str) -> Option<Value> {
        let sets = sets_dir(self.scratch.dir.path());
        let text = fs::read_to_string(set_file(&sets)).expect("read the set");
        let set: Value = serde_json::from_str(&text).expect("the set is JSON");
        let entries = set["entries"].as_array().expect("entries");
        entries.iter().find(|entry| entry["key"] == key).cloned()
    }
}

/// Build the package `name` into `archive`, and return its paragraph of
/// the archive's index. It ships one file, and a configuration file
/// under `/etc` where `has_conffile`.
fn package(dir: &Path, archive: &Path, name: &str, depends: &str, has_conffile: bool) -> String {
    let tree = dir.join("packages").join(name);
    let share = tree.join("usr/share").join(name);
    fs::create_dir_all(tree.join("DEBIAN")).expect("make the package's control directory");
    fs::create_dir_all(&share).expect("make the package's directory");
    fs::write(share.join("data"), "shipped\n").expect("write the package's file");
    let mut control = format!(
        "Package: {name}\nVersion: 1.0\nArchitecture: all\nMaintainer: A Test <test@example.invalid>\nDescription: a package of the scratch archive\n"
    );
    if !depends.is_empty() {
        control.push_str(&format!("Depends: {depends}\n"));
    }
    fs::write(tree.join("DEBIAN/control"), control).expect("write the control file");
    if has_conffile {
        fs::create_dir_all(tree.join("etc")).expect("make the package's etc");
        fs::write(tree.join(format!("etc/{name}.conf")), "as shipped\n").expect("write it");
        let conffiles = format!("/etc/{name}.conf\n");
        fs::write(tree.join("DEBIAN/conffiles"), conffiles).expect("write the conffiles");
    }
    let file = format!("{name}_1.0_all.deb");
    let built = archive.join(&file);
    ran(Command::new(real("dpkg-deb"))
        .arg("--root-owner-group")
        .arg("--build")
        .arg(&tree)
        .arg(&built));
    let fields = ran(Command::new(real("dpkg-deb")).arg("-f").arg(&built));
    let digest = ran(Command::new(real("sha256sum")).arg(&built));
    let digest = digest.split(' ').next().expect("a digest");
    let size = fs::metadata(&built).expect("read the package").len();
    format!(
        "{}\nFilename: ./{file}\nSize: {size}\nSHA256: {digest}\n\n",
        fields.trim_end()
    )
}

/// A plan of one apt item for each of `packages`, each a name and what
/// its item says beside it, as `state: "absent"`.
fn plan_of(packages: &[(&str, &str)]) -> String {
    let mut plan =
        "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) =>\n".to_owned();
    for (name, more) in packages {
        plan.push_str(&format!(
            "  - module: \"@resource/apt\"\n    id: \"{name}\"\n    params:\n      package: \"{name}\"\n"
        ));
        if !more.is_empty() {
            plan.push_str(&format!("      {more}\n"));
        }
    }
    plan
}

/// The removal a change set holds of `key`.
fn removal_of<'found>(change_set: &'found Value, key: &str) -> &'found Value {
    let removals = change_set["removals"].as_array().expect("removals");
    let mut of_key = removals.iter().filter(|removal| removal["key"] == key);
    let removal = of_key.next().expect("the change set holds the removal");
    &removal["change"]
}

/// An apply installs `app` and `other`, and the set's entry for each
/// lists the packages its install added: the package and those apt
/// pulled in. With the item of `app` dropped, a preview's change set
/// holds the removal with every package it takes, and the preview
/// leaves the root byte for byte as it was. The apply removes `app` and
/// `lib-a`, which nothing left needs, by name, with no purge and no
/// autoremove: `lib-shared` stays, since `other` needs it, and `app`'s
/// configuration file is left.
#[test]
fn a_dropped_package_lusid_installed_is_removed_with_what_its_install_added_that_nothing_left_needs_and_its_configuration_file_is_left()
 {
    let machine = ScratchApt::new();
    let both = plan_of(&[("app", ""), ("other", "")]);

    // A preview simulates each install, and writes nothing.
    let before = machine.files();
    let preview = machine.run(&both, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(machine.files(), before, "a preview's probes write nothing");

    let installed = machine.run(&both, &["--yes"]);

    assert_eq!(installed.code, Some(0), "{installed}");
    assert_eq!(
        machine.installed(),
        ["app", "lib-a", "lib-shared", "other"],
        "{installed}"
    );
    let app = machine.entry("apt:app").expect("the set holds the package");
    assert_eq!(app["first"], json!({ "thing": "made" }), "{installed}");
    assert_eq!(app["added"], json!(["lib-a", "lib-shared", "app"]));
    let other = machine
        .entry("apt:other")
        .expect("the set holds the package");
    assert_eq!(other["added"], json!(["lib-shared", "other"]));
    let conf = machine.root().join("etc/app.conf");
    assert_eq!(fs::read_to_string(&conf).expect("read it"), "as shipped\n");

    // An apply that finds each installed adds none and takes none away.
    let again = machine.run(&both, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    let app = machine.entry("apt:app").expect("the set holds the package");
    assert_eq!(
        app["added"],
        json!(["lib-a", "lib-shared", "app"]),
        "{again}"
    );

    let less = plan_of(&[("other", "")]);
    let before = machine.files();
    let preview = machine.run(&less, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let removed = json!({ "Apt": { "Remove": {
        "packages": ["app", "lib-a"],
        "takes": ["app", "lib-a"],
    } } });
    assert_eq!(*removal_of(change_set(&preview), "apt:app"), removed);
    assert_eq!(machine.files(), before, "a preview's probes write nothing");

    let apply = machine.run(&less, &["--yes"]);

    assert_eq!(apply.code, Some(0), "{apply}");
    let removed_by_name: Vec<&str> = apply
        .events_named("OperationsApplyEpochAdded")
        .into_iter()
        .filter(|added| added["phase"] == "Removal")
        .flat_map(|added| added["operations"].as_array().expect("operations"))
        .filter_map(|operation| operation["Apt"]["Remove"]["packages"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(removed_by_name, ["app", "lib-a"], "{apply}");
    assert_eq!(machine.installed(), ["lib-shared", "other"], "{apply}");
    let packages = machine.packages();
    assert_eq!(
        packages.get("app").map(String::as_str),
        Some("deinstall ok config-files"),
        "a remove and no purge: {apply}"
    );
    assert_eq!(fs::read_to_string(&conf).expect("read it"), "as shipped\n");
    assert!(!machine.root().join("usr/share/app/data").exists());
    assert_eq!(machine.entry("apt:app"), None, "{apply}");
    assert!(machine.entry("apt:other").is_some(), "{apply}");
}

/// A package whose removal takes one the plan still names is refused by
/// that package's name, a preview and an apply alike, with nothing
/// removed and its entry kept. And an item's `state: "absent"` removes a
/// package lusid found, where dropping its item would only forget it.
#[test]
fn a_removal_that_would_take_a_package_the_plan_names_is_refused_and_an_item_s_word_removes_a_package_lusid_found()
 {
    let machine = ScratchApt::new();
    let first = plan_of(&[("app", "")]);
    assert_eq!(machine.run(&first, &["--yes"]).code, Some(0));
    // `plugin` needs `app`, and comes in a later apply: lusid found
    // `app`'s packages by then, and made `plugin`.
    let both = plan_of(&[("app", ""), ("plugin", "")]);
    let installed = machine.run(&both, &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    let all = ["app", "lib-a", "lib-shared", "plugin"];
    assert_eq!(machine.installed(), all, "{installed}");

    let app_dropped = plan_of(&[("plugin", "")]);
    for args in [["--preview"], ["--yes"]] {
        let before = machine.files();
        let refused = machine.run(&app_dropped, &args);
        assert_eq!(refused.code, Some(1), "{refused}");
        let ended = refused.events.last().expect("a last event");
        let message = ended["RunEnded"]["Failed"]["error"]["message"]
            .as_str()
            .unwrap_or_else(|| panic!("the run ended as failed: {refused}"));
        assert!(
            message.contains(
                "the removal of apt:app would take apt:plugin, which the plan still names (plugin)"
            ),
            "{message}"
        );
        assert_eq!(machine.installed(), all, "{refused}");
        assert!(machine.entry("apt:app").is_some(), "{refused}");
        if args == ["--preview"] {
            assert_eq!(machine.files(), before, "a preview's probes write nothing");
        }
    }

    // The word: `plugin` goes by its item, and `app` stays as the plan
    // names it.
    let worded = plan_of(&[("app", ""), ("plugin", "state: \"absent\"")]);
    let removed = machine.run(&worded, &["--yes"]);
    assert_eq!(removed.code, Some(0), "{removed}");
    assert_eq!(
        machine.installed(),
        ["app", "lib-a", "lib-shared"],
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

/// A package apt's lists do not hold as its item is probed, as on a
/// machine where `apt-get update` has not run, is installed all the
/// same, and its entry holds none of the packages the install added:
/// the simulation could not say. Its removal then takes the package
/// alone, and what came with it stays.
#[test]
fn a_package_apt_did_not_know_at_its_probe_has_an_entry_that_holds_none_and_its_removal_takes_it_alone()
 {
    let machine = ScratchApt::with_no_lists();
    let both = plan_of(&[("app", ""), ("other", "")]);
    let installed = machine.run(&both, &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    let app = machine.entry("apt:app").expect("the set holds the package");
    assert_eq!(app["first"], json!({ "thing": "made" }), "{installed}");
    assert_eq!(app.get("added"), None, "{installed}");

    let apply = machine.run(&plan_of(&[("other", "")]), &["--yes"]);

    assert_eq!(apply.code, Some(0), "{apply}");
    assert_eq!(
        machine.installed(),
        ["lib-a", "lib-shared", "other"],
        "{apply}"
    );
    assert_eq!(machine.entry("apt:app"), None, "{apply}");
}
