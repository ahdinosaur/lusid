//! An apt package lusid installed, and that the description stops
//! naming, is removed with the packages its install added that nothing
//! left needs, and its configuration files stay. An item's
//! `state: "absent"` asks for the same of a package lusid found.
//!
//! Each test runs this machine's own `apt-get` and `dpkg` over a scratch
//! archive and a scratch root, with no network and as the test's user:
//! the worker finds an `apt-get` and a `dpkg-query` first on its `PATH`
//! that point the real ones at the root, by `APT_CONFIG` and
//! `DPKG_ROOT`, and an `apt-cache` and an `apt-mark` the same way. The
//! packages are made here with `dpkg-deb`, and hold no script. So a
//! test here needs `apt-get`, `apt-cache`, `apt-mark`, `dpkg-deb`,
//! `dpkg-query`, `gzip` and `sha256sum`, and fails by the program's name
//! on a machine with none.
//!
//! The scratch archive stands in for a real one in all but three
//! things, which only a real archive proves: a download over a network,
//! a signed `Release` file with its expiry, and a package's own scripts.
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

use crate::harness::{
    Run, SET, Say, Scratch, built_worker, records, run_plan_file_with_programs, sets_dir,
};
use crate::pinned::GRANTS;
use crate::preview::change_set;
use crate::set::set_file;
use crate::unnamed::UNNAMED;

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
        machine.refresh();
        machine
    }

    /// Have the machine's apt read the archive's index again, as
    /// `apt-get update` does.
    fn refresh(&self) {
        let (_, apt_get) = self
            .programs
            .iter()
            .find(|(name, _)| *name == "apt-get")
            .expect("the stand-in");
        ran(Command::new("/bin/sh").args(["-c", apt_get, "apt-get", "update"]));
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
        write_index(&archive, &index);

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
            ("apt-cache", script("apt-cache")),
            ("apt-config", script("apt-config")),
            ("apt-mark", script("apt-mark")),
            ("dpkg-query", script("dpkg-query")),
        ];
        Self { scratch, programs }
    }

    fn root(&self) -> PathBuf {
        self.scratch.dir.path().join("root")
    }

    /// The `sh` script the worker finds as `program`, for a test to
    /// put its own lines ahead of.
    fn stand_in(&mut self, program: &str) -> &mut String {
        let mut programs = self.programs.iter_mut();
        let (_, script) = programs
            .find(|(name, _)| *name == program)
            .expect("the stand-in");
        script
    }

    /// Have the worker's `dpkg-query` cancel the run that asks it for
    /// the list of every package, the first time it is asked, and then
    /// answer as this machine's own does. It names the run as the newest
    /// record the worker's state directory holds, and writes the cancel
    /// with the built worker, as `lusid runs <machine> <run> --cancel`
    /// does. So the cancel is written while the list is read.
    fn list_cancels_the_run(&mut self) {
        let asked = self.scratch.dir.path().join("list-asked");
        let script = self.stand_in("dpkg-query");
        let real = script.strip_prefix("#!/bin/sh\n").expect("a sh script");
        *script = format!(
            "#!/bin/sh\n\
             if [ \"$1 $2\" = \"-W -f\" ] && [ ! -e '{asked}' ]; then\n\
             : > '{asked}'\n\
             run=$(ls \"$XDG_STATE_HOME/lusid/runs\" | sed -n 's/\\.jsonl$//p' | tail -n 1)\n\
             '{worker}' --cancel-run \"$run\" || exit 9\n\
             fi\n\
             {real}",
            asked = asked.display(),
            worker = Path::new(&built_worker()).display(),
        );
    }

    /// Have the worker's `dpkg-query` fail each time it is asked for
    /// the list of every package, from the `nth` time on, counted from
    /// 1, as one that finds dpkg's database locked. Every other call
    /// goes to this machine's own, as before.
    fn list_fails_from(&mut self, nth: usize) {
        let asked = self.scratch.dir.path().join("lists-asked");
        let script = self.stand_in("dpkg-query");
        let real = script.strip_prefix("#!/bin/sh\n").expect("a sh script");
        *script = format!(
            "#!/bin/sh\n\
             if [ \"$1 $2\" = \"-W -f\" ]; then\n\
             echo asked >> '{asked}'\n\
             if [ \"$(wc -l < '{asked}')\" -ge {nth} ]; then\n\
             echo 'dpkg-query: error: dpkg database is locked' >&2\n\
             exit 2\n\
             fi\n\
             fi\n\
             {real}",
            asked = asked.display(),
        );
    }

    /// Have the worker's `apt-get`, at each simulation, and its
    /// `dpkg-query` count those at work: each writes, as it starts, its
    /// name and how many of the two programs are at work then, itself
    /// among them, as a line of the file this returns. Every call goes
    /// on to this machine's own, as before.
    fn counts_programs_at_work(&mut self) -> PathBuf {
        let dir = self.scratch.dir.path();
        let at_work = dir.join("programs-at-work");
        fs::create_dir(&at_work).expect("make the directory of the programs at work");
        let counts = dir.join("programs-counted");
        for (program, is_counted) in [("apt-get", "[ \"$1\" = \"-s\" ]"), ("dpkg-query", "true")] {
            let script = self.stand_in(program);
            let real = script.strip_prefix("#!/bin/sh\n").expect("a sh script");
            // The real one is started in a subshell, which its `exec`
            // replaces, so this shell is there to take the mark away.
            *script = format!(
                "#!/bin/sh\n\
                 if {is_counted}; then\n\
                 mkdir '{at_work}'/$$ || exit 9\n\
                 echo \"{program} $(ls '{at_work}' | wc -l)\" >> '{counts}'\n\
                 ( {real} )\n\
                 code=$?\n\
                 rmdir '{at_work}'/$$\n\
                 exit $code\n\
                 fi\n\
                 {real}",
                at_work = at_work.display(),
                counts = counts.display(),
            );
        }
        counts
    }

    /// Have a signal end each simulation of the worker's `apt-get`
    /// before it prints a word, as the kernel ends a process where the
    /// machine runs out of memory. Every other call goes to this
    /// machine's own, as before.
    fn simulation_is_killed(&mut self) {
        let script = self.stand_in("apt-get");
        let real = script.strip_prefix("#!/bin/sh\n").expect("a sh script");
        *script = format!(
            "#!/bin/sh\n\
             if [ \"$1\" = \"-s\" ]; then\n\
             kill -KILL $$\n\
             fi\n\
             {real}"
        );
    }

    /// Have each simulation of the worker's `apt-get`, and each build of
    /// apt's cache by its `apt-cache`, end as one that apt refused for
    /// want of memory: with apt's code for an error, and the words apt
    /// 3.0.4 wrote for each under a limit of 40 MB on its address
    /// space. Every other call goes to this machine's own, as before.
    fn apt_is_refused_memory(&mut self) {
        for (program, is_refused) in [
            ("apt-get", "[ \"$1\" = \"-s\" ]"),
            ("apt-cache", "[ \"$last\" = gencaches ]"),
        ] {
            let script = self.stand_in(program);
            let real = script.strip_prefix("#!/bin/sh\n").expect("a sh script");
            *script = format!(
                "#!/bin/sh\n\
                 for last; do :; done\n\
                 if {is_refused}; then\n\
                 echo \"E: Couldn't make mmap of 25165824 bytes - DynamicMMap (12: Cannot allocate memory)\" >&2\n\
                 echo 'E: The package lists or status file could not be parsed or opened.' >&2\n\
                 exit 100\n\
                 fi\n\
                 {real}"
            );
        }
    }

    /// Give the machine a sources file apt cannot read, and return its
    /// path: apt then refuses every command that reads its sources, a
    /// simulation and the build of its cache among them.
    fn has_a_sources_file_apt_cannot_read(&self) -> PathBuf {
        let path = self.root().join("etc/apt/sources.list.d/broken.list");
        fs::write(&path, "this is no source\n").expect("write the sources file");
        path
    }

    /// Have dpkg hold `name` alone, in the `status` dpkg writes for it,
    /// as `install ok installed`, with `fields` beside it, each a line.
    fn holds_alone(&self, name: &str, status: &str, fields: &str) {
        let status = format!(
            "Package: {name}\nStatus: {status}\nVersion: 1.0\nArchitecture: all\n\
             Maintainer: lusid's tests <tests@lusid.invalid>\nDescription: scratch\n\
             {fields}\n"
        );
        fs::write(self.root().join("var/lib/dpkg/status"), status).expect("write dpkg's status");
    }

    /// Run the worker over `plan` on this machine, its stdin closed.
    fn run(&self, plan: &str, args: &[&str]) -> Run {
        self.run_answering(plan, args, &[])
    }

    /// Give the machine's apt a second source, which refuses every
    /// connection: a port of this machine that nothing listens on. apt
    /// counts a source it cannot reach as a transient error, and is
    /// told to try it once.
    fn has_a_source_that_refuses(&self) {
        let free = std::net::TcpListener::bind("127.0.0.1:0").expect("a free port");
        let port = free.local_addr().expect("the port").port();
        drop(free);
        let path = self.root().join("etc/apt/sources.list");
        let mut sources = fs::read_to_string(&path).expect("read the sources");
        sources.push_str(&format!("deb [trusted=yes] http://127.0.0.1:{port}/ ./\n"));
        fs::write(&path, sources).expect("write the sources");
        let path = self.scratch.dir.path().join("apt.conf");
        let mut conf = fs::read_to_string(&path).expect("read apt's configuration");
        conf.push_str("Acquire::Retries \"0\";\n");
        fs::write(&path, conf).expect("write apt's configuration");
    }

    /// [`Self::run`], answered with `answers`, one at each ask.
    fn run_answering(&self, plan: &str, args: &[&str], answers: &[Say]) -> Run {
        self.run_plan_file("plan.lusid", plan, args, answers)
    }

    /// [`Self::run`], as the machine's update entry would have it: over a
    /// plan file of its own, keeping the set [`UPDATE_SET`].
    fn run_update_entry(&self, plan: &str, args: &[&str]) -> Run {
        let args = [args, &["--set", UPDATE_SET]].concat();
        self.run_plan_file("update.lusid", plan, &args, &[])
    }

    /// Run the worker over the project's plan file `name`, which holds
    /// `plan`, on this machine.
    fn run_plan_file(&self, name: &str, plan: &str, args: &[&str], answers: &[Say]) -> Run {
        let programs: Vec<(&str, &str)> = self
            .programs
            .iter()
            .map(|(name, script)| (*name, script.as_str()))
            .collect();
        let dir = self.scratch.dir.path();
        run_plan_file_with_programs(dir, name, plan, args, &programs, answers)
    }

    /// The `sh` script that puts `name` at `version` in the archive and
    /// has the machine's apt read the index again, as
    /// [`Self::publish`] and [`Self::refresh`] do, for a run of the
    /// worker to have run in its middle. Until it runs, the archive's
    /// index is as it was.
    fn publishes_later(&self, name: &str, version: &str) -> String {
        let dir = self.scratch.dir.path();
        let index = dir.join("archive/Packages.gz");
        let later = dir.join("archive/Packages.gz.later");
        let held = fs::read(&index).expect("read the archive's index");
        self.publish(name, version);
        fs::rename(&index, &later).expect("keep the later index");
        fs::write(&index, held).expect("write the archive's index as it was");
        format!(
            "cp '{}' '{}' && '{}' update",
            later.display(),
            index.display(),
            dir.join("bin/apt-get").display()
        )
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

    /// Put `name` at `version` in the archive too, beside what it holds.
    /// The machine's apt knows of it once it reads the archive's index
    /// again, as an install's `apt-get update` does.
    fn publish(&self, name: &str, version: &str) {
        self.publish_with(name, version, "", None);
    }

    /// [`Self::publish`], for a package whose control file holds
    /// `fields` too, each a line as `Depends: lib-a`, and that ships
    /// `conffile` as its configuration file under `/etc`.
    fn publish_with(&self, name: &str, version: &str, fields: &str, conffile: Option<&str>) {
        let dir = self.scratch.dir.path();
        let archive = dir.join("archive");
        let paragraph = package_of(dir, &archive, name, version, fields, conffile);
        let mut held = ran(Command::new(real("gzip"))
            .arg("-dc")
            .arg(archive.join("Packages.gz")));
        held.push_str(&paragraph);
        write_index(&archive, &held);
    }

    /// Write a lock that holds each of `packages`, a name and a version,
    /// and return its path. Each is held to the SHA-256 of the file the
    /// archive holds for it, and to a made-up one where the archive
    /// holds none.
    fn lock(&self, packages: &[(&str, &str)]) -> String {
        let held: Vec<(&str, &str, String)> = packages
            .iter()
            .map(|(name, version)| {
                let digest = self.digest(name, version);
                (*name, *version, digest.unwrap_or_else(|| "0".repeat(64)))
            })
            .collect();
        self.lock_of(&held)
    }

    /// Write a lock that holds each of `packages`, a name, a version and
    /// a SHA-256, and return its path. It holds the machine's one
    /// source, the archive, as a locked machine's lock has to.
    fn lock_of(&self, packages: &[(&str, &str, String)]) -> String {
        let archive = self.scratch.dir.path().join("archive");
        let mut lock = format!(
            "version = 1\n\n[[source]]\nuri = \"file://{}\"\nsuite = \"./\"\n",
            archive.display()
        );
        for (name, version, sha256) in packages {
            lock.push_str(&format!(
                "\n[[package]]\nname = \"{name}\"\nversion = \"{version}\"\narch = \"all\"\nsha256 = \"{sha256}\"\n",
            ));
        }
        let path = self.scratch.dir.path().join("machine.lock");
        fs::write(&path, lock).expect("write the lock");
        path.to_string_lossy().into_owned()
    }

    /// The SHA-256 of the file the archive holds for `name` at
    /// `version`, and `None` where it holds none.
    fn digest(&self, name: &str, version: &str) -> Option<String> {
        let archive = self.scratch.dir.path().join("archive");
        let file = archive.join(format!("{name}_{version}_all.deb"));
        file.is_file().then(|| {
            let summed = ran(Command::new(real("sha256sum")).arg(&file));
            let digest = summed.split_whitespace().next().expect("a digest");
            digest.to_owned()
        })
    }

    /// The packages apt holds as automatically installed in the root.
    fn auto(&self) -> Vec<String> {
        let (_, apt_mark) = self
            .programs
            .iter()
            .find(|(name, _)| *name == "apt-mark")
            .expect("the stand-in");
        let listed = ran(Command::new("/bin/sh").args(["-c", apt_mark, "apt-mark", "showauto"]));
        listed.lines().map(str::to_owned).collect()
    }

    /// Every file under the worker's own cache directory, by its name.
    fn cached(&self) -> Vec<String> {
        let mut found = Vec::new();
        let mut dirs = vec![self.scratch.dir.path().join("cache")];
        while let Some(dir) = dirs.pop() {
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries {
                let path = entry.expect("read an entry of the cache").path();
                match path.is_dir() {
                    true => dirs.push(path),
                    false => found.push(path.file_name().unwrap().to_string_lossy().into_owned()),
                }
            }
        }
        found.sort();
        found
    }

    /// The version dpkg holds `name` installed at.
    fn version(&self, name: &str) -> String {
        let listed = ran(Command::new(real("dpkg-query"))
            .env("DPKG_ROOT", self.root())
            .args(["-W", "-f=${Version}", name]));
        listed.trim().to_owned()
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

/// Write `index` as the archive's index, compressed and with no plain
/// `Packages` beside it, as a real archive may serve one. apt unpacks a
/// compressed index into its lists, so they hold what the archive held
/// at the last `apt-get update`. A plain index of a `file:` source is
/// not always copied: apt 2.8.4, Ubuntu 24.04's, keeps it as a link to
/// the archive's own file, and its lists then hold a version from the
/// moment it is published. apt 3.0.4 copies it.
fn write_index(archive: &Path, index: &str) {
    let plain = archive.join("Packages");
    fs::write(&plain, index).expect("write the archive's index");
    ran(Command::new(real("gzip")).arg("-nf").arg(&plain));
}

/// Build the package `name` into `archive`, and return its paragraph of
/// the archive's index. It ships one file, and a configuration file
/// under `/etc` where `has_conffile`.
fn package(dir: &Path, archive: &Path, name: &str, depends: &str, has_conffile: bool) -> String {
    let fields = match depends {
        "" => String::new(),
        depends => format!("Depends: {depends}"),
    };
    let conffile = has_conffile.then_some("as shipped\n");
    package_of(dir, archive, name, "1.0", &fields, conffile)
}

/// [`package`], at `version`, for a package whose control file holds
/// `fields` too, each a line as `Depends: lib-a`, and that ships
/// `conffile` as its configuration file under `/etc`.
fn package_of(
    dir: &Path,
    archive: &Path,
    name: &str,
    version: &str,
    fields: &str,
    conffile: Option<&str>,
) -> String {
    let tree = dir.join("packages").join(format!("{name}-{version}"));
    let share = tree.join("usr/share").join(name);
    fs::create_dir_all(tree.join("DEBIAN")).expect("make the package's control directory");
    fs::create_dir_all(&share).expect("make the package's directory");
    fs::write(share.join("data"), "shipped\n").expect("write the package's file");
    let mut control = format!(
        "Package: {name}\nVersion: {version}\nArchitecture: all\nMaintainer: A Test <test@example.invalid>\nDescription: a package of the scratch archive\n"
    );
    for field in fields.lines() {
        control.push_str(&format!("{field}\n"));
    }
    fs::write(tree.join("DEBIAN/control"), control).expect("write the control file");
    if let Some(conffile) = conffile {
        fs::create_dir_all(tree.join("etc")).expect("make the package's etc");
        fs::write(tree.join(format!("etc/{name}.conf")), conffile).expect("write it");
        let conffiles = format!("/etc/{name}.conf\n");
        fs::write(tree.join("DEBIAN/conffiles"), conffiles).expect("write the conffiles");
    }
    let file = format!("{name}_{version}_all.deb");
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

/// The answer a preview's change set holds for the atom of `key`.
fn answer_of<'found>(change_set: &'found Value, key: &str) -> &'found Value {
    let atoms = change_set["answers"].as_array().expect("answers");
    let mut of_key = atoms.iter().filter(|atom| atom["atom"] == key);
    of_key.next().expect("the change set answers for the atom")
}

/// A preview of a machine that lacks many packages asks dpkg of each
/// and simulates the install of each, for what it would add, and one
/// of those programs is at work at a time, however many packages there
/// are. A simulation holds apt's package cache in its own memory, so
/// the probes of an epoch take the memory of one.
#[test]
fn a_preview_of_many_packages_that_are_not_installed_has_one_simulation_at_work_at_a_time() {
    let mut machine = ScratchApt::new();
    let mut names: Vec<String> = ["lib-a", "lib-shared", "app", "other", "plugin"]
        .map(str::to_owned)
        .to_vec();
    for nth in 1..=11 {
        let name = format!("more-{nth}");
        machine.publish(&name, "1.0");
        names.push(name);
    }
    machine.refresh();
    let counts = machine.counts_programs_at_work();
    let items: Vec<(&str, &str)> = names.iter().map(|name| (name.as_str(), "")).collect();

    let preview = machine.run(&plan_of(&items), &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    for name in &names {
        let answer = answer_of(change_set(&preview), &format!("apt:{name}"));
        assert_eq!(
            answer["answer"]["Change"]["change"],
            json!({ "Apt": { "Install": { "package": name } } }),
            "{preview}"
        );
    }
    let counted = fs::read_to_string(&counts).expect("read the counts");
    let at_work = |program: &str| -> Vec<&str> {
        let lines = counted.lines().filter_map(|line| line.split_once(' '));
        let of_program = lines.filter(|(started, _)| *started == program);
        of_program.map(|(_, count)| count.trim()).collect()
    };
    for program in ["apt-get", "dpkg-query"] {
        assert_eq!(
            at_work(program),
            vec!["1"; names.len()],
            "one {program} for each package, and none beside another program: {preview}"
        );
    }
}

/// A simulation that a signal ended said nothing of what its install
/// would add: the kernel ends a process so where the machine runs out
/// of memory. Its probe fails, by the signal, in a preview and in an
/// apply, and is never read as an install that adds nothing: the apply
/// starts no operation.
#[test]
fn a_simulation_that_a_signal_ended_fails_its_probe_and_is_not_read_as_an_install_that_adds_nothing()
 {
    let mut machine = ScratchApt::new();
    machine.simulation_is_killed();
    let plan = plan_of(&[("app", "")]);

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(1), "{preview}");
    let answer = answer_of(change_set(&preview), "apt:app");
    let error = answer["answer"]["Failed"]["error"]
        .as_str()
        .unwrap_or_else(|| panic!("the probe failed: {preview}"));
    assert!(error.contains("SIGKILL"), "{error}");

    let apply = machine.run(&plan, &["--yes"]);

    assert_eq!(apply.code, Some(1), "{apply}");
    let message = failure(&apply);
    assert!(message.contains("SIGKILL"), "{message}");
    assert!(
        apply.events_named("OperationApplyStart").is_empty(),
        "{apply}"
    );
    assert!(machine.installed().is_empty(), "{apply}");
}

/// A simulation apt refused for want of memory said nothing of what its
/// install would add, and exits as one of a package apt does not know
/// does. apt then cannot build its cache either, which tells the two
/// apart. Its probe fails, by apt's words, in a preview and in an
/// apply, and is never read as an install that adds nothing: the apply
/// starts no operation.
#[test]
fn a_simulation_apt_refused_for_want_of_memory_fails_its_probe_and_is_not_read_as_an_install_that_adds_nothing()
 {
    let mut machine = ScratchApt::new();
    machine.apt_is_refused_memory();
    let plan = plan_of(&[("app", "")]);

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(1), "{preview}");
    let answer = answer_of(change_set(&preview), "apt:app");
    let error = answer["answer"]["Failed"]["error"]
        .as_str()
        .unwrap_or_else(|| panic!("the probe failed: {preview}"));
    assert!(error.contains("gencaches"), "{error}");
    assert!(error.contains("Cannot allocate memory"), "{error}");

    let apply = machine.run(&plan, &["--yes"]);

    assert_eq!(apply.code, Some(1), "{apply}");
    let message = failure(&apply);
    assert!(message.contains("Cannot allocate memory"), "{message}");
    assert!(
        apply.events_named("OperationApplyStart").is_empty(),
        "{apply}"
    );
    assert!(machine.installed().is_empty(), "{apply}");

    // Behind an item that is still to be applied a preview cannot say,
    // and the apply fails at the probe it makes once the item is applied.
    let behind = behind_a_command("app", "false", "true");
    let preview = machine.run(&behind, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(
        answer_of(change_set(&preview), "apt:app")["answer"],
        json!({ "Unknown": { "waits_on": ["command:first"] } }),
        "{preview}"
    );
    let apply = machine.run(&behind, &["--yes"]);
    assert_eq!(apply.code, Some(1), "{apply}");
    assert_eq!(
        apply.events_named("OperationApplyStart").len(),
        1,
        "the command's operation alone: {apply}"
    );
    let message = failure(&apply);
    assert!(message.contains("Cannot allocate memory"), "{message}");
    assert!(machine.installed().is_empty(), "{apply}");
}

/// A plan of the command item `first`, which is applied where
/// `is_installed` fails and then runs `install`, and of the apt item
/// of `package`, which requires it.
fn behind_a_command(package: &str, is_installed: &str, install: &str) -> String {
    let plan = plan_of(&[(package, "")]);
    let (head, item) = plan.split_once("=>\n").expect("the plan's items");
    format!(
        "{head}=>\n  - module: \"@resource/command\"\n    id: \"first\"\n    params:\n      \
         status: \"install\"\n      is_installed: \"{is_installed}\"\n      \
         install: \"{install}\"\n{item}    requires: [\"first\"]\n"
    )
}

/// On a machine with a sources file apt cannot read, apt refuses a
/// simulation and cannot build its cache, so the probe of a package
/// that is not installed fails, by the file's name, in a preview and in
/// an apply, which starts no operation. Behind an item that mends the
/// sources, which the package's item requires, the atom is unknown in a
/// preview, which names what it waits on, and the apply probes it once
/// the sources are mended: the package is installed, and its entry
/// holds what the install added.
#[test]
fn a_package_on_a_machine_whose_sources_apt_cannot_read_fails_its_probe_and_is_unknown_behind_an_item_that_mends_them()
 {
    let machine = ScratchApt::new();
    let broken = machine.has_a_sources_file_apt_cannot_read();
    let alone = plan_of(&[("app", "")]);

    let preview = machine.run(&alone, &["--preview"]);

    assert_eq!(preview.code, Some(1), "{preview}");
    let answer = answer_of(change_set(&preview), "apt:app");
    let error = answer["answer"]["Failed"]["error"]
        .as_str()
        .unwrap_or_else(|| panic!("the probe failed: {preview}"));
    assert!(error.contains("broken.list"), "{error}");

    let apply = machine.run(&alone, &["--yes"]);

    assert_eq!(apply.code, Some(1), "{apply}");
    assert!(failure(&apply).contains("broken.list"), "{apply}");
    assert!(
        apply.events_named("OperationApplyStart").is_empty(),
        "{apply}"
    );
    assert!(machine.installed().is_empty(), "{apply}");

    let broken = broken.display();
    let mended = behind_a_command(
        "app",
        &format!("test ! -e {broken}"),
        &format!("rm {broken}"),
    );

    let preview = machine.run(&mended, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(
        answer_of(change_set(&preview), "apt:app")["answer"],
        json!({ "Unknown": { "waits_on": ["command:first"] } }),
        "{preview}"
    );

    let apply = machine.run(&mended, &["--yes"]);

    assert_eq!(apply.code, Some(0), "{apply}");
    assert_eq!(
        machine.installed(),
        ["app", "lib-a", "lib-shared"],
        "{apply}"
    );
    let app = machine.entry("apt:app").expect("the set holds the package");
    assert_eq!(
        app["added"],
        json!(["lib-a", "lib-shared", "app"]),
        "{apply}"
    );
}

/// A package apt does not know yet is still read as one, and installed
/// after the install's own update, on a machine whose apt refuses more
/// than that install: one that holds a package whose dependency is not
/// met, installed, on hold or essential. apt builds its cache on each,
/// so the refusal is read as one about the install. A simulation that
/// names no package is refused on each, and with `--fix-broken` on the
/// last two, so it says nothing of whether apt can read its data.
#[test]
fn a_package_apt_did_not_know_at_its_probe_is_installed_on_a_machine_that_holds_a_package_whose_dependency_is_not_met()
 {
    for (status, fields) in [
        ("install ok installed", "Depends: lib-a\n"),
        ("hold ok installed", "Depends: lib-a\n"),
        ("install ok installed", "Essential: yes\nDepends: lib-a\n"),
    ] {
        let machine = ScratchApt::with_no_lists();
        machine.holds_alone("forced", status, fields);
        let plan = plan_of(&[("lib-a", "")]);

        let preview = machine.run(&plan, &["--preview"]);

        assert_eq!(preview.code, Some(0), "{status}, {fields}: {preview}");
        assert_eq!(
            answer_of(change_set(&preview), "apt:lib-a")["answer"]["Change"]["change"],
            json!({ "Apt": { "Install": { "package": "lib-a" } } }),
            "{status}, {fields}: {preview}"
        );

        let apply = machine.run(&plan, &["--yes"]);

        assert_eq!(apply.code, Some(0), "{status}, {fields}: {apply}");
        let installed = machine.packages();
        assert_eq!(
            installed.keys().collect::<Vec<_>>(),
            ["forced", "lib-a"],
            "{status}, {fields}: {apply}"
        );
    }
}

/// The probe of a package apt does not know has apt build its cache,
/// after the simulation apt refused, and a preview that makes it leaves
/// the root byte for byte as it was: apt keeps no cache of the build,
/// on a machine that has read no list and on one that has.
#[test]
fn a_preview_whose_probe_has_apt_build_its_cache_leaves_the_root_byte_for_byte_as_it_was() {
    for machine in [ScratchApt::with_no_lists(), ScratchApt::new()] {
        let before = machine.files();

        let preview = machine.run(&plan_of(&[("no-such-package", "")]), &["--preview"]);

        assert_eq!(preview.code, Some(0), "{preview}");
        assert_eq!(
            answer_of(change_set(&preview), "apt:no-such-package")["answer"]["Change"]["change"],
            json!({ "Apt": { "Install": { "package": "no-such-package" } } }),
            "{preview}"
        );
        assert_eq!(machine.files(), before, "{preview}");
    }
}

/// The message a run that failed ended with.
fn failure(run: &Run) -> String {
    let ended = run.events.last().expect("a final event");
    let message = &ended["RunEnded"]["Failed"]["error"]["message"];
    message
        .as_str()
        .unwrap_or_else(|| panic!("the run failed with a message: {run}"))
        .to_owned()
}

/// On a locked machine an install is of the lock's version, though the
/// archive holds a later one, on a machine whose apt has read no index
/// yet too. The lock's own atom is recorded under its key, as found and
/// of no item. Where apt's lists are read, the set records what the
/// install added, as any install's entry does.
#[test]
fn an_install_on_a_locked_machine_is_at_the_lock_s_version_and_records_what_it_added() {
    let machine = ScratchApt::with_no_lists();
    machine.publish("app", "2.0");
    let lock = machine.lock(&[("app", "1.0"), ("lib-a", "1.0"), ("lib-shared", "1.0")]);
    let plan = plan_of(&[("app", "")]);

    let installed = machine.run(&plan, &["--yes", "--lock", &lock]);

    assert_eq!(installed.code, Some(0), "{installed}");
    assert_eq!(machine.version("app"), "1.0", "{installed}");
    let app = machine.entry("apt:app").expect("the set holds the package");
    assert_eq!(app["first"], json!({ "thing": "made" }), "{installed}");
    let lock_s = machine
        .entry("apt.lock:packages")
        .expect("the set holds the lock's own atom");
    assert_eq!(lock_s["first"], json!({ "thing": "found" }), "{installed}");
    assert_eq!(lock_s["paths"], json!([]), "{installed}");

    // With the lists read, the probe's simulation is of the lock's
    // version, and the entry holds what that install adds.
    let machine = ScratchApt::new();
    machine.publish("app", "2.0");
    let lock = machine.lock(&[("app", "1.0"), ("lib-a", "1.0"), ("lib-shared", "1.0")]);
    let installed = machine.run(&plan, &["--yes", "--lock", &lock]);
    assert_eq!(installed.code, Some(0), "{installed}");
    assert_eq!(machine.version("app"), "1.0", "{installed}");
    let app = machine.entry("apt:app").expect("the set holds the package");
    assert_eq!(
        app["added"],
        json!(["lib-a", "lib-shared", "app"]),
        "{installed}"
    );
}

/// A package the plan names, installed behind the lock, gives a change
/// to the lock's version. The comparison reads dpkg alone: apt's lists
/// here are older than the lock and hold no such version, and the
/// preview leaves the root byte for byte as it was, its lists among
/// them, so nothing was fetched. The apply then brings the package to
/// the lock's version.
#[test]
fn a_package_behind_the_lock_gives_a_change_to_the_lock_s_version_and_the_comparison_runs_no_fetch()
{
    let machine = ScratchApt::new();
    let plan = plan_of(&[("lib-a", "")]);
    let floats = machine.run(&plan, &["--yes"]);
    assert_eq!(floats.code, Some(0), "{floats}");
    assert_eq!(machine.version("lib-a"), "1.0");
    // The archive gains a version the machine's lists do not hold.
    machine.publish("lib-a", "2.0");
    let lock = machine.lock(&[("lib-a", "2.0")]);

    let before = machine.files();
    let preview = machine.run(&plan, &["--preview", "--lock", &lock]);

    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(
        machine.files(),
        before,
        "the preview wrote and fetched nothing"
    );
    let answer = answer_of(change_set(&preview), "apt:lib-a");
    assert_eq!(
        answer["answer"]["Change"]["change"],
        json!({ "Apt": { "Upgrade": { "packages": ["lib-a=2.0"] } } }),
        "{preview}"
    );

    let applied = machine.run(&plan, &["--yes", "--lock", &lock]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(machine.version("lib-a"), "2.0", "{applied}");
    let again = machine.run(&plan, &["--preview", "--lock", &lock]);
    assert_eq!(again.code, Some(0), "{again}");
    let answer = answer_of(change_set(&again), "apt:lib-a");
    assert_eq!(answer["answer"], json!({ "NoChange": {} }), "{again}");
}

/// A package the lock holds and the plan does not name, installed
/// behind the lock, gives a change under the key of the lock's own
/// atom, `apt.lock:packages`, and one at the lock's version gives none.
/// The apply brings it to the lock's version, and installs no package
/// of the lock that the machine lacks.
#[test]
fn a_package_the_plan_does_not_name_is_held_to_the_lock_by_the_lock_s_own_atom() {
    let machine = ScratchApt::new();
    let plan = plan_of(&[("app", "")]);
    let floats = machine.run(&plan, &["--yes"]);
    assert_eq!(floats.code, Some(0), "{floats}");
    machine.publish("lib-a", "2.0");
    let held = |lib_a: &str| {
        machine.lock(&[
            ("app", "1.0"),
            ("lib-a", lib_a),
            ("lib-shared", "1.0"),
            ("other", "1.0"),
        ])
    };

    let level = machine.run(&plan, &["--preview", "--lock", &held("1.0")]);
    assert_eq!(level.code, Some(0), "{level}");
    let answer = answer_of(change_set(&level), "apt.lock:packages");
    assert_eq!(answer["answer"], json!({ "NoChange": {} }), "{level}");

    let lock = held("2.0");
    let behind = machine.run(&plan, &["--preview", "--lock", &lock]);
    assert_eq!(behind.code, Some(0), "{behind}");
    let answer = answer_of(change_set(&behind), "apt.lock:packages");
    assert_eq!(
        answer["answer"]["Change"]["change"],
        json!({ "Apt": { "Upgrade": { "packages": ["lib-a=2.0"] } } }),
        "{behind}"
    );
    assert_eq!(
        answer_of(change_set(&behind), "apt:app")["answer"],
        json!({ "NoChange": {} }),
        "{behind}"
    );

    let applied = machine.run(&plan, &["--yes", "--lock", &lock]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(machine.version("lib-a"), "2.0", "{applied}");
    assert_eq!(
        machine.installed(),
        ["app", "lib-a", "lib-shared"],
        "the lock's atom installs nothing: {applied}"
    );
    let lock_s = machine
        .entry("apt.lock:packages")
        .expect("the set holds the lock's own atom");
    assert_eq!(lock_s["first"], json!({ "thing": "changed" }), "{applied}");
}

/// A package ahead of the lock refuses the run by the package's name,
/// with both roads out, an apply and a preview alike: the root is byte
/// for byte as it was, no probe was made and no set was kept. A package
/// the plan wants that the lock does not hold refuses it too, and so
/// does a lock file that is not there.
#[test]
fn a_package_ahead_of_the_lock_refuses_the_run_of_the_worker_and_so_does_a_lock_that_is_missing() {
    let machine = ScratchApt::new();
    machine.publish("lib-a", "2.0");
    // An install reads the archive's index again, so it takes the later
    // version.
    let plan = plan_of(&[("lib-a", "")]);
    let floats = machine.run(&plan, &["--yes"]);
    assert_eq!(floats.code, Some(0), "{floats}");
    assert_eq!(machine.version("lib-a"), "2.0");
    let lock = machine.lock(&[("lib-a", "1.0")]);
    let sets = sets_dir(machine.scratch.dir.path());
    let set = fs::read(set_file(&sets)).expect("read the set");

    for mode in ["--yes", "--preview"] {
        let before = machine.files();
        let refused = machine.run(&plan, &[mode, "--lock", &lock]);

        assert_eq!(refused.code, Some(2), "{refused}");
        let message = failure(&refused);
        assert!(
            message.contains("lib-a (all) is installed at 2.0, and the lock holds 1.0"),
            "{message}"
        );
        assert!(message.contains("Write the lock again"), "{message}");
        assert!(
            message.contains("put each package back by hand"),
            "{message}"
        );
        assert_eq!(machine.files(), before, "{refused}");
        assert_eq!(fs::read(set_file(&sets)).expect("read the set"), set);
        for event in ["ResourceStatesNodeStart", "OperationApplyStart"] {
            assert!(refused.events_named(event).is_empty(), "{event}: {refused}");
        }
    }

    // An item that wants the package gone is held to no version: the
    // run is refused nothing, and removes it.
    let gone = machine.run(
        &plan_of(&[("lib-a", "state: \"absent\"")]),
        &["--yes", "--lock", &lock],
    );
    assert_eq!(gone.code, Some(0), "{gone}");
    assert!(machine.installed().is_empty(), "{gone}");

    // The lock holds nothing for a package the plan wants.
    let other = machine.run(&plan_of(&[("other", "")]), &["--yes", "--lock", &lock]);
    assert_eq!(other.code, Some(2), "{other}");
    let message = failure(&other);
    assert!(message.contains("does not hold: other"), "{message}");

    let missing = machine.run(&plan, &["--preview", "--lock", "/nowhere/machine.lock"]);
    assert_eq!(missing.code, Some(2), "{missing}");
    let message = failure(&missing);
    assert!(
        message.contains("the lock file /nowhere/machine.lock is not there"),
        "{message}"
    );
}

/// The operations the run started, each as the stream holds it, in the
/// order they started.
fn started(run: &Run) -> Vec<String> {
    let epochs = run.events_named("OperationsApplyEpochAdded");
    let operation = |start: &&Value| {
        let epoch = &start["index"][0];
        let index = start["index"][1].as_u64().expect("an index");
        let of_epoch = epochs.iter().find(|added| added["epoch_index"] == *epoch);
        let of_epoch = of_epoch.expect("the operation's epoch was added");
        of_epoch["operations"][index as usize].to_string()
    };
    let starts = run.events_named("OperationApplyStart");
    starts.iter().map(operation).collect()
}

/// A locked apply downloads every file first and holds each to the
/// SHA-256 its lock holds. Here the lock holds another digest for
/// `lib-a` than the file the archive serves under that version: the run
/// is refused by that package's name, no install operation of the run
/// has started, and no package of the run is installed, `app` and
/// `lib-shared` among them, whose files were as the lock holds them.
#[test]
fn a_package_whose_downloaded_file_differs_from_the_lock_s_sha256_is_refused_by_name_and_no_install_has_started()
 {
    let machine = ScratchApt::new();
    let digest = |name: &str| machine.digest(name, "1.0").expect("the archive's file");
    let another = "0".repeat(64);
    let lock = machine.lock_of(&[
        ("app", "1.0", digest("app")),
        ("lib-a", "1.0", another.clone()),
        ("lib-shared", "1.0", digest("lib-shared")),
    ]);
    let plan = plan_of(&[("app", "")]);

    let refused = machine.run(&plan, &["--yes", "--lock", &lock]);

    assert_eq!(refused.code, Some(1), "{refused}");
    let message = failure(&refused);
    let found = digest("lib-a");
    assert!(
        message.contains(&format!(
            "lib-a 1.0 (all) has the sha256 {found}, and the lock holds {another}"
        )),
        "{message}"
    );
    assert!(message.contains("so nothing was installed"), "{message}");
    assert!(
        !message.contains("app 1.0") && !message.contains("lib-shared 1.0"),
        "only the file that differs is named: {message}"
    );
    let started = started(&refused);
    assert!(
        started
            .iter()
            .any(|operation| operation.contains("Compare")),
        "the comparison ran: {refused}"
    );
    assert!(
        !started
            .iter()
            .any(|operation| operation.contains("Install")),
        "no install operation started: {refused}"
    );
    assert_eq!(machine.installed(), Vec::<String>::new(), "{refused}");
}

/// What a locked install pulls in is held to the lock too, and what is
/// installed is the files that were compared. The archive holds a later
/// `lib-a` than the lock, which apt would pick: the install brings the
/// lock's. Each package the install pulled in is marked as apt marks
/// one, automatically installed, and the package the plan names is not.
/// The files are gone from the worker's cache once they are installed.
#[test]
fn a_locked_install_pulls_in_each_package_at_the_lock_s_version_from_the_files_it_compared() {
    let machine = ScratchApt::new();
    machine.publish("lib-a", "2.0");
    let lock = machine.lock(&[("app", "1.0"), ("lib-a", "1.0"), ("lib-shared", "1.0")]);
    let plan = plan_of(&[("app", "")]);

    let installed = machine.run(&plan, &["--yes", "--lock", &lock]);

    assert_eq!(installed.code, Some(0), "{installed}");
    assert_eq!(machine.version("lib-a"), "1.0", "{installed}");
    assert_eq!(machine.installed(), ["app", "lib-a", "lib-shared"]);
    assert_eq!(machine.auto(), ["lib-a", "lib-shared"], "{installed}");
    let started = started(&installed);
    let places = |word: &str| {
        let found = started
            .iter()
            .position(|operation| operation.contains(word));
        found.unwrap_or_else(|| panic!("the run started {word}: {installed}"))
    };
    assert!(
        places("Download") < places("Compare") && places("Compare") < places("InstallCompared"),
        "a download, a comparison and an install, in that order: {installed}"
    );
    assert!(
        !machine.cached().iter().any(|file| file.ends_with(".deb")),
        "the files are removed once they are installed: {:?}",
        machine.cached()
    );
}

/// A source with no snapshot service keeps a version only until its
/// vendor drops it. Here the lock holds `lib-a` at a version the archive
/// does not hold: the run fails by the package's name and that version,
/// with nothing installed. So does one whose lock holds a package the
/// install would pull in at such a version.
#[test]
fn a_version_its_source_no_longer_holds_fails_the_run_by_the_package_s_name_and_version() {
    let machine = ScratchApt::new();
    let plan = plan_of(&[("lib-a", "")]);
    let lock = machine.lock(&[("lib-a", "0.9")]);

    let failed = machine.run(&plan, &["--yes", "--lock", &lock]);

    assert_eq!(failed.code, Some(1), "{failed}");
    let message = failure(&failed);
    assert!(
        message.contains(
            "apt's sources no longer hold 1 package(s) at the version the machine's lock holds: \
             lib-a at 0.9."
        ),
        "{message}"
    );
    assert_eq!(machine.installed(), Vec::<String>::new(), "{failed}");

    // The package the install would pull in is the one that is gone.
    let machine = ScratchApt::new();
    let lock = machine.lock(&[("app", "1.0"), ("lib-a", "0.9"), ("lib-shared", "1.0")]);
    let failed = machine.run(&plan_of(&[("app", "")]), &["--yes", "--lock", &lock]);
    assert_eq!(failed.code, Some(1), "{failed}");
    let message = failure(&failed);
    assert!(message.contains("lib-a at 0.9."), "{message}");
    assert_eq!(machine.installed(), Vec::<String>::new(), "{failed}");
}

/// A package an install would pull in that the lock does not hold
/// refuses the install by the package's name, with nothing installed.
#[test]
fn a_package_an_install_would_pull_in_that_the_lock_does_not_hold_refuses_it_by_name() {
    let machine = ScratchApt::new();
    let lock = machine.lock(&[("app", "1.0"), ("lib-a", "1.0")]);

    let refused = machine.run(&plan_of(&[("app", "")]), &["--yes", "--lock", &lock]);

    assert_eq!(refused.code, Some(1), "{refused}");
    let message = failure(&refused);
    assert!(
        message.contains(
            "the install would add 1 package(s) that the machine's lock does not hold: \
             lib-shared (all) at 1.0."
        ),
        "{message}"
    );
    assert_eq!(machine.installed(), Vec::<String>::new(), "{refused}");
}

/// The lock a preview that writes one sent, as its file's text, with
/// the event that holds it.
fn lock_written(run: &Run) -> (toml::Value, &Value) {
    let sent = run.events_named("LockWritten");
    assert_eq!(sent.len(), 1, "the preview sends one lock: {run}");
    let text = sent[0]["lock"].as_str().expect("the lock's text");
    let lock = toml::from_str(text).unwrap_or_else(|error| panic!("the lock is TOML: {error}"));
    (lock, sent[0])
}

/// A preview told to write the lock sends a lock of every package the
/// machine would have: each installed package at the version an upgrade
/// brings it to, and each package the plan's install would add, with the
/// SHA-256 of the file the archive holds. It holds the machine's one
/// source, which its entry pins to no instant, and names it as such. It
/// probes nothing and sends no change set. The root differs after only
/// under apt's own lists: the package apt would install is not
/// installed, and apt keeps no cache of what it read.
#[test]
fn a_preview_that_writes_the_lock_sends_every_package_the_machine_would_have_with_its_sha256_and_the_root_differs_only_under_apt_s_lists()
 {
    let machine = ScratchApt::new();
    let installed = machine.run(&plan_of(&[("other", "")]), &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    // The archive gains a later version of an installed package, which
    // the machine's lists do not hold until the fetch.
    machine.publish("lib-shared", "2.0");
    let plan = plan_of(&[("other", ""), ("app", "")]);
    let before = machine.files();

    let wrote = machine.run(&plan, &["--preview", "--write-lock"]);

    assert_eq!(wrote.code, Some(0), "{wrote}");
    assert_eq!(wrote.events_named("ChangeSet").len(), 0, "{wrote}");
    let probed = wrote.events_named("ResourceStatesNodeStart");
    assert_eq!(probed.len(), 0, "it probes no atom: {wrote}");
    let (lock, sent) = lock_written(&wrote);
    let held: Vec<(String, String, String, String)> = lock["package"]
        .as_array()
        .expect("the lock's packages")
        .iter()
        .map(|package| {
            let field = |name: &str| package[name].as_str().expect("a field").to_owned();
            (
                field("name"),
                field("version"),
                field("arch"),
                field("sha256"),
            )
        })
        .collect();
    let of = |name: &str, version: &str| {
        let digest = machine.digest(name, version).expect("the archive's file");
        (
            name.to_owned(),
            version.to_owned(),
            "all".to_owned(),
            digest,
        )
    };
    assert_eq!(
        held,
        [
            of("app", "1.0"),
            of("lib-a", "1.0"),
            of("lib-shared", "2.0"),
            of("other", "1.0"),
        ],
        "{wrote}"
    );
    let archive = machine.scratch.dir.path().join("archive");
    let source = format!("file://{} ./", archive.display());
    assert_eq!(sent["no_instant"], json!([source]), "{wrote}");
    assert_eq!(sent["in_no_index"], json!([]), "{wrote}");
    let sources = lock["source"].as_array().expect("the lock's sources");
    assert_eq!(sources.len(), 1, "{wrote}");
    assert_eq!(sources[0].get("snapshot"), None, "{wrote}");

    // Nothing a plan manages changed, and nothing was installed.
    assert_eq!(machine.installed(), ["lib-shared", "other"], "{wrote}");
    assert_eq!(machine.version("lib-shared"), "1.0", "{wrote}");
    let lists = machine.root().join("var/lib/apt/lists");
    let outside = |files: BTreeMap<PathBuf, Vec<u8>>| -> BTreeMap<PathBuf, Vec<u8>> {
        let kept = files.into_iter();
        kept.filter(|(path, _)| !path.starts_with(&lists)).collect()
    };
    let after = machine.files();
    assert_ne!(after, before, "the fetch wrote apt's lists: {wrote}");
    assert_eq!(
        outside(after),
        outside(before),
        "the root differs only under apt's own lists: {wrote}"
    );

    // The lock it wrote is one a locked run of the same plan takes.
    let path = machine.scratch.dir.path().join("written.lock");
    fs::write(&path, sent["lock"].as_str().expect("the lock's text")).expect("write the lock");
    let locked = machine.run(&plan, &["--yes", "--lock", &path.to_string_lossy()]);
    assert_eq!(locked.code, Some(0), "{locked}");
    assert_eq!(machine.version("lib-shared"), "2.0", "{locked}");
    assert_eq!(
        machine.installed(),
        ["app", "lib-a", "lib-shared", "other"],
        "{locked}"
    );
}

/// A package the plan names that no source of the machine holds ends
/// the preview that writes a lock as failed, by apt's own words, with no
/// lock sent.
#[test]
fn a_preview_that_writes_the_lock_fails_by_name_where_the_plan_names_a_package_no_source_holds() {
    let machine = ScratchApt::new();

    let wrote = machine.run(&plan_of(&[("nowhere", "")]), &["--preview", "--write-lock"]);

    assert_eq!(wrote.code, Some(2), "{wrote}");
    assert_eq!(wrote.events_named("LockWritten").len(), 0, "{wrote}");
    let said = failure(&wrote);
    assert!(said.contains("no lock was written"), "{said}");
    assert!(said.contains("nowhere"), "{said}");
}

/// The version lists the newest record under `dir` holds, each as its
/// event holds it, in the record's order.
pub(crate) fn version_lists(dir: &Path) -> Vec<Value> {
    let (_, record) = records(dir).pop().expect("a run left a record");
    record
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a line of a record is JSON"))
        .filter_map(|line| line["event"].get("VersionList").cloned())
        .collect()
}

/// The names of a run's events, in order.
fn names_of(run: &Run) -> Vec<&str> {
    let events = run.events.iter().filter_map(Value::as_object);
    let names = events.filter_map(|event| event.keys().next());
    names.map(String::as_str).collect()
}

/// An apply that installs `app`, on a machine that holds `other`, leaves
/// two version lists of dpkg's in its record, as data: one from before
/// its first operation of apt's, and one from after its last, just ahead
/// of the final event. They differ in the packages the install added,
/// `app` and `lib-a`, and in no other. An apply that then finds each
/// package installed starts no operation of apt's, and takes no list.
#[test]
fn an_apply_that_installs_a_package_leaves_a_version_list_before_and_one_after_in_its_record_which_differ_in_the_packages_the_install_added_and_in_no_other()
 {
    let machine = ScratchApt::new();
    let dir = machine.scratch.dir.path();
    let first = machine.run(&plan_of(&[("other", "")]), &["--yes"]);
    assert_eq!(first.code, Some(0), "{first}");
    // The root held no package, so the list before holds none.
    let none = json!({ "manager": "Apt", "taken": "Before", "packages": {} });
    let held = json!({ "lib-shared:all": "1.0", "other:all": "1.0" });
    let after = json!({ "manager": "Apt", "taken": "After", "packages": held });
    assert_eq!(version_lists(dir), [none, after], "{first}");

    let both = plan_of(&[("app", ""), ("other", "")]);
    let installed = machine.run(&both, &["--yes"]);

    assert_eq!(installed.code, Some(0), "{installed}");
    let before = json!({ "manager": "Apt", "taken": "Before", "packages": held });
    let after = json!({ "manager": "Apt", "taken": "After", "packages": {
        "app:all": "1.0",
        "lib-a:all": "1.0",
        "lib-shared:all": "1.0",
        "other:all": "1.0",
    } });
    assert_eq!(version_lists(dir), [before, after], "{installed}");
    // The record's lists are the stream's, and stand where they were
    // taken: one ahead of the first operation's start, and one behind
    // the last operation's end, with the final event alone after it.
    let names = names_of(&installed);
    let lists: Vec<usize> = (0..names.len())
        .filter(|at| names[*at] == "VersionList")
        .collect();
    let first_start = names.iter().position(|name| *name == "OperationApplyStart");
    let last_end = names
        .iter()
        .rposition(|name| *name == "OperationApplyComplete");
    let [before_at, after_at] = lists[..] else {
        panic!("two lists: {installed}");
    };
    assert_eq!(Some(before_at + 1), first_start, "{installed}");
    assert!(last_end < Some(after_at), "{installed}");
    assert_eq!(names[after_at + 1..], ["RunEnded"], "{installed}");

    let again = machine.run(&both, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    assert_eq!(version_lists(dir), [] as [Value; 0], "{again}");
}

/// A preview changes nothing, so its record holds no version list,
/// whatever its change set would install.
#[test]
fn a_preview_s_record_holds_no_version_list() {
    let machine = ScratchApt::new();

    let preview = machine.run(&plan_of(&[("app", "")]), &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let changes = change_set(&preview)["answers"].as_array().expect("answers");
    assert!(
        changes
            .iter()
            .any(|answer| answer["answer"].get("Change").is_some()),
        "the preview would install: {preview}"
    );
    let lists = version_lists(machine.scratch.dir.path());
    assert_eq!(lists, [] as [Value; 0], "{preview}");
    assert_eq!(preview.events_named("VersionList").len(), 0, "{preview}");
}

/// A run that fails after a package changed leaves both lists in its
/// record: the list after is taken however the run ends. Here the
/// install of `app` succeeds, and a later epoch's file is wanted in a
/// directory that is not there.
#[test]
fn a_run_that_fails_after_a_package_changed_leaves_the_version_list_from_before_and_the_one_from_after_in_its_record()
 {
    let machine = ScratchApt::new();
    let dir = machine.scratch.dir.path();
    let refused = dir.join("not-there").join("refused");
    let plan = format!(
        "{}  - module: \"@resource/file\"\n    id: \"refused\"\n    requires: [\"app\"]\n    params:\n      state: \"present\"\n      path: \"{}\"\n",
        plan_of(&[("app", "")]),
        refused.display()
    );

    let failed = machine.run(&plan, &["--yes"]);

    assert_eq!(failed.code, Some(1), "{failed}");
    let ended = failed.events.last().expect("a final event");
    assert_eq!(
        ended["RunEnded"]["Failed"]["error"]["kind"], "Operation",
        "{failed}"
    );
    assert_eq!(
        machine.installed(),
        ["app", "lib-a", "lib-shared"],
        "{failed}"
    );
    let none = json!({ "manager": "Apt", "taken": "Before", "packages": {} });
    let after = json!({ "manager": "Apt", "taken": "After", "packages": {
        "app:all": "1.0",
        "lib-a:all": "1.0",
        "lib-shared:all": "1.0",
    } });
    assert_eq!(version_lists(dir), [none, after], "{failed}");
    let names = names_of(&failed);
    assert_eq!(names[names.len() - 2..], ["VersionList", "RunEnded"]);
}

/// A run whose list before cannot be read starts no operation of apt's:
/// it ends as failed by dpkg's name, with nothing installed and no list
/// in its record. A run whose list after cannot be read, and that had
/// succeeded, ends as failed too: the package is installed, and the
/// record holds the list from before alone.
#[test]
fn a_version_list_that_cannot_be_read_fails_the_run_by_name_before_the_first_operation_of_its_manager_s_and_after_the_last()
 {
    let plan = plan_of(&[("lib-a", "")]);
    let message = |run: &Run| {
        let ended = run.events.last().expect("a final event");
        let error = &ended["RunEnded"]["Failed"]["error"];
        assert_eq!(error["kind"], "Environment", "{run}");
        error["message"].as_str().expect("a message").to_owned()
    };
    let names = "dpkg's list of installed packages could not be read: command failed: dpkg-query";

    let mut machine = ScratchApt::new();
    machine.list_fails_from(1);
    let refused = machine.run(&plan, &["--yes"]);

    assert_eq!(refused.code, Some(2), "{refused}");
    let said = message(&refused);
    assert!(said.starts_with(names), "{refused}");
    assert!(said.contains("dpkg database is locked"), "{refused}");
    assert!(
        said.ends_with("no operation of apt's was started, since the run's record would hold no versions from before it"),
        "{refused}"
    );
    assert_eq!(refused.events_named("OperationApplyStart").len(), 0);
    assert_eq!(machine.installed(), [] as [&str; 0], "{refused}");
    let dir = machine.scratch.dir.path();
    assert_eq!(version_lists(dir), [] as [Value; 0], "{refused}");

    let mut machine = ScratchApt::new();
    machine.list_fails_from(2);
    let failed = machine.run(&plan, &["--yes"]);

    assert_eq!(failed.code, Some(2), "{failed}");
    let said = message(&failed);
    assert!(said.starts_with(names), "{failed}");
    assert!(
        said.ends_with("its record holds apt's versions from before its first package change and none from after its last"),
        "{failed}"
    );
    assert_eq!(machine.installed(), ["lib-a"], "{failed}");
    let none = json!({ "manager": "Apt", "taken": "Before", "packages": {} });
    let dir = machine.scratch.dir.path();
    assert_eq!(version_lists(dir), [none], "{failed}");
}

/// A cancel that is written while the list before is read stops the run
/// before the operation that list stands ahead of: the driver looks for
/// a cancel once the list is read, and starts nothing after that look
/// but the operation. The run ends as aborted with nothing installed,
/// and its record holds both lists, which are equal.
#[test]
fn a_cancel_written_while_the_version_list_before_is_read_stops_the_run_before_the_operation() {
    let mut machine = ScratchApt::new();
    machine.list_cancels_the_run();

    let canceled = machine.run(&plan_of(&[("lib-a", "")]), &["--yes"]);

    assert_eq!(canceled.code, Some(130), "{canceled}");
    let ended = canceled.events.last().expect("a final event");
    assert_eq!(ended["RunEnded"]["Aborted"]["by"], "Cancel", "{canceled}");
    assert_eq!(
        canceled.events_named("OperationApplyStart").len(),
        0,
        "{canceled}"
    );
    assert_eq!(machine.installed(), [] as [&str; 0], "{canceled}");
    let none = |taken: &str| json!({ "manager": "Apt", "taken": taken, "packages": {} });
    let dir = machine.scratch.dir.path();
    assert_eq!(
        version_lists(dir),
        [none("Before"), none("After")],
        "{canceled}"
    );
}

/// A run told it is offline takes both lists as a live one does: the
/// reading is `dpkg-query`'s own read of the database of the root the
/// worker was started inside, which needs no machine that is booted.
#[test]
fn a_run_told_it_is_offline_takes_a_version_list_before_and_one_after_as_a_live_run_does() {
    let machine = ScratchApt::new();

    let built = machine.run(&plan_of(&[("lib-a", "")]), &["--offline", "--yes"]);

    assert_eq!(built.code, Some(0), "{built}");
    assert_eq!(machine.installed(), ["lib-a"], "{built}");
    let none = json!({ "manager": "Apt", "taken": "Before", "packages": {} });
    let after = json!({
        "manager": "Apt",
        "taken": "After",
        "packages": { "lib-a:all": "1.0" },
    });
    let dir = machine.scratch.dir.path();
    assert_eq!(version_lists(dir), [none, after], "{built}");
}

/// Whether `files`, a root's, hold a list apt read from the archive's
/// index: a file apt names for the index it holds, and not the
/// directories every scratch root is made with.
fn holds_a_list(files: &BTreeMap<PathBuf, Vec<u8>>) -> bool {
    files.iter().any(|(path, holds)| {
        let name = path.file_name().map(|name| name.to_string_lossy());
        name.is_some_and(|name| name.ends_with("_Packages")) && !holds.is_empty()
    })
}

/// The item that upgrades every package apt holds, as a plan's lines,
/// under the id `upgrade`.
const UPGRADE_ITEM: &str = "  - module: \"@resource/apt-upgrade\"\n    id: \"upgrade\"\n";

/// The key of the upgrade item's one atom.
const UPGRADE_KEY: &str = "apt-upgrade:packages";

/// [`plan_of`], with the upgrade item after its apt items.
fn plan_with_the_upgrade(packages: &[(&str, &str)]) -> String {
    format!("{}{UPGRADE_ITEM}", plan_of(packages))
}

/// The upgrade's change, as a change set holds one that names each of
/// `packages`: a name with its architecture, the version installed, and
/// the version the upgrade installs.
fn upgrade_of(packages: &[(&str, Option<&str>, &str)]) -> Value {
    let packages: Vec<Value> = packages
        .iter()
        .map(|(package, from, to)| json!({ "package": package, "from": from, "to": to }))
        .collect();
    json!({ "AptUpgrade": { "Upgrade": { "packages": packages } } })
}

/// A machine that holds `app` and `other`, with what each needs, each
/// at 1.0, and whose apt's lists hold `lib-a` at 2.0 too: one installed
/// package waits for an upgrade.
fn machine_one_behind() -> ScratchApt {
    let machine = ScratchApt::new();
    let installed = machine.run(&plan_of(&[("app", ""), ("other", "")]), &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    machine.publish("lib-a", "2.0");
    machine.refresh();
    machine
}

/// Over a scratch archive that holds a newer version of one installed
/// package, a preview of a plan with the upgrade item names that package
/// with its old version and its new, as the one change of the item's
/// atom, and names no other. The scratch root is byte for byte as it
/// was: the probe reads dpkg's list and a simulation, and writes
/// nothing.
#[test]
fn a_preview_of_the_upgrade_item_names_the_package_that_waits_with_its_old_version_and_its_new_and_leaves_the_root_byte_for_byte_as_it_was()
 {
    let machine = machine_one_behind();
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);
    let before = machine.files();

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(machine.files(), before, "the preview wrote nothing");
    let answer = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(answer["answer"]["Change"]["kind"], "Modified", "{preview}");
    assert_eq!(
        answer["answer"]["Change"]["change"],
        upgrade_of(&[("lib-a:all", Some("1.0"), "2.0")]),
        "{preview}"
    );
    for key in ["apt:app", "apt:other"] {
        let answer = answer_of(change_set(&preview), key);
        assert_eq!(answer["answer"], json!({ "NoChange": {} }), "{preview}");
    }
    assert_eq!(machine.version("lib-a"), "1.0", "{preview}");
}

/// An apply held to that preview's change set installs the version the
/// change named, and the run's record holds dpkg's version list from
/// before the upgrade and the one from after, which differ in that
/// package alone. The upgrade is one operation, with no update ahead of
/// it.
#[test]
fn an_apply_of_the_upgrade_s_change_set_installs_that_version_and_its_record_holds_a_version_list_before_and_one_after_that_differ_in_that_package_alone()
 {
    let machine = machine_one_behind();
    let dir = machine.scratch.dir.path();
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);
    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let approved = dir.join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");

    let applied = machine.run(&plan, &["--change-set", &approved.to_string_lossy()]);

    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(machine.version("lib-a"), "2.0", "{applied}");
    let started = started(&applied);
    assert_eq!(started.len(), 1, "one operation: {applied}");
    assert!(started[0].contains("\"Upgrade\""), "{applied}");
    let held = |lib_a: &str| {
        json!({
            "app:all": "1.0",
            "lib-a:all": lib_a,
            "lib-shared:all": "1.0",
            "other:all": "1.0",
        })
    };
    let before = json!({ "manager": "Apt", "taken": "Before", "packages": held("1.0") });
    let after = json!({ "manager": "Apt", "taken": "After", "packages": held("2.0") });
    assert_eq!(version_lists(dir), [before, after], "{applied}");
    let entry = machine.entry(UPGRADE_KEY).expect("the set holds the atom");
    assert_eq!(entry["first"], json!({ "thing": "changed" }), "{applied}");
    assert_eq!(entry.get("added"), None, "{applied}");
}

/// Once the upgrade is applied, a second apply changes nothing, starts
/// no operation and takes no version list, and its preview says that the
/// item's atom would not change.
#[test]
fn a_second_apply_of_the_upgrade_item_changes_nothing_and_its_preview_says_so() {
    let machine = machine_one_behind();
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);
    let first = machine.run(&plan, &["--yes"]);
    assert_eq!(first.code, Some(0), "{first}");
    assert_eq!(machine.version("lib-a"), "2.0", "{first}");

    let second = machine.run(&plan, &["--yes"]);

    assert_eq!(second.code, Some(0), "{second}");
    assert_eq!(
        second.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": false } } })),
        "{second}"
    );
    assert_eq!(second.events_named("OperationApplyStart").len(), 0);
    let dir = machine.scratch.dir.path();
    assert_eq!(version_lists(dir), [] as [Value; 0], "{second}");

    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let answer = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(answer["answer"], json!({ "NoChange": {} }), "{preview}");
}

/// What a run leaves of the upgrade item's atom where the upgrade leaves
/// each of `packages` where it is, as a change set and an event hold
/// it: a name with its architecture, the version it stays at, and the
/// version that waits.
fn left_of(packages: &[(&str, &str, &str)]) -> Value {
    let packages: Vec<Value> = packages
        .iter()
        .map(|(package, at, waits)| json!({ "package": package, "at": at, "waits": waits }))
        .collect();
    json!({ "Packages": packages })
}

/// A machine that holds `app` and `other`, with what each needs, each
/// at 1.0, and whose apt's lists hold 2.0 of `other` and of
/// `lib-shared`. The newer `lib-shared` conflicts with `lib-a`, which
/// is installed and which `app` needs: its install would remove both,
/// so apt keeps `lib-shared` back.
fn machine_whose_upgrade_leaves_one() -> ScratchApt {
    let machine = ScratchApt::new();
    let installed = machine.run(&plan_of(&[("app", ""), ("other", "")]), &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    machine.publish_with("other", "2.0", "Depends: lib-shared", None);
    machine.publish_with("lib-shared", "2.0", "Conflicts: lib-a", None);
    machine.refresh();
    machine
}

/// An upgrade that would have to remove a package leaves it, and the
/// preview and the run each name it with the version it stays at and
/// the version that waits. The change names `other` alone, whose own
/// newer version waits, and `lib-shared` is beside it as left, in the
/// preview's change set and in an event of the preview and of the
/// apply. The apply leaves `lib-shared` at its version, and removes
/// nothing. The preview's reading of each package's candidate writes
/// nothing either.
#[test]
fn an_upgrade_that_would_have_to_remove_a_package_leaves_it_and_the_preview_and_the_run_each_name_it_with_the_version_it_stays_at_and_the_version_that_waits()
 {
    let machine = machine_whose_upgrade_leaves_one();
    let all = ["app", "lib-a", "lib-shared", "other"];
    assert_eq!(machine.installed(), all);
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);
    let left = left_of(&[("lib-shared:all", "1.0", "2.0")]);
    let names_what_is_left = json!({ "atom": UPGRADE_KEY, "left": left });
    let before = machine.files();

    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    assert_eq!(machine.files(), before, "the preview wrote nothing");
    let answer = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(
        answer["answer"]["Change"]["change"],
        upgrade_of(&[("other:all", Some("1.0"), "2.0")]),
        "{preview}"
    );
    assert_eq!(answer["left_offline"], left, "{preview}");
    assert_eq!(
        preview.events_named("ResourceLeftOffline"),
        [&names_what_is_left],
        "{preview}"
    );

    let applied = machine.run(&plan, &["--yes"]);

    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(
        applied.events_named("ResourceLeftOffline"),
        [&names_what_is_left],
        "{applied}"
    );
    assert_eq!(machine.installed(), all, "{applied}");
    assert_eq!(machine.version("other"), "2.0", "{applied}");
    for package in ["app", "lib-a", "lib-shared"] {
        assert_eq!(machine.version(package), "1.0", "{package}: {applied}");
    }
}

/// A preview of an upgrade item that changes nothing and leaves a
/// package says so: its atom would not change, and is not as wanted
/// either, since the package it leaves is beside that answer, in the
/// change set and in an event. An apply there starts nothing, and names
/// the package too.
#[test]
fn a_preview_of_an_upgrade_item_that_changes_nothing_and_leaves_a_package_names_the_package_beside_no_change()
 {
    let machine = machine_whose_upgrade_leaves_one();
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);
    let upgraded = machine.run(&plan, &["--yes"]);
    assert_eq!(upgraded.code, Some(0), "{upgraded}");
    let left = left_of(&[("lib-shared:all", "1.0", "2.0")]);
    let names_what_is_left = json!({ "atom": UPGRADE_KEY, "left": left });

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let answer = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(answer["answer"], json!({ "NoChange": {} }), "{preview}");
    assert_eq!(answer["left_offline"], left, "{preview}");
    assert_eq!(
        preview.events_named("ResourceLeftOffline"),
        [&names_what_is_left],
        "{preview}"
    );
    // An atom that is as wanted has nothing beside its answer.
    let as_wanted = answer_of(change_set(&preview), "apt:app");
    assert_eq!(as_wanted["left_offline"], Value::Null, "{preview}");

    let applied = machine.run(&plan, &["--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert!(started(&applied).is_empty(), "{applied}");
    assert_eq!(
        applied.events_named("ResourceLeftOffline"),
        [&names_what_is_left],
        "{applied}"
    );
}

impl ScratchApt {
    /// Put `package` on hold, as `apt-mark hold` does: no upgrade of
    /// apt's then moves it.
    fn holds(&self, package: &str) {
        let (_, apt_mark) = self
            .programs
            .iter()
            .find(|(name, _)| *name == "apt-mark")
            .expect("the stand-in");
        ran(Command::new("/bin/sh").args(["-c", apt_mark, "apt-mark", "hold", package]));
    }
}

/// A package apt keeps back for another reason is named too, though no
/// simulation of apt's gives it a line. Here someone holds `lib-a`,
/// whose newer version waits: a preview names it as left, beside no
/// change, and nothing is upgraded. And a newer `lib-shared` that
/// conflicts with `lib-a` is kept back with it, where a larger upgrade
/// would remove `lib-a` and name it nowhere: both are named.
#[test]
fn a_package_apt_keeps_back_that_no_simulation_names_as_one_on_hold_is_named_as_left_with_both_versions()
 {
    let machine = machine_one_behind();
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);
    machine.holds("lib-a");

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let answer = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(answer["answer"], json!({ "NoChange": {} }), "{preview}");
    assert_eq!(
        answer["left_offline"],
        left_of(&[("lib-a:all", "1.0", "2.0")]),
        "{preview}"
    );

    let machine = machine_one_behind();
    machine.publish_with("lib-shared", "2.0", "Conflicts: lib-a", None);
    machine.refresh();
    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let answer = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(answer["answer"], json!({ "NoChange": {} }), "{preview}");
    assert_eq!(
        answer["left_offline"],
        left_of(&[
            ("lib-a:all", "1.0", "2.0"),
            ("lib-shared:all", "1.0", "2.0")
        ]),
        "{preview}"
    );
    let applied = machine.run(&plan, &["--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert!(started(&applied).is_empty(), "{applied}");
    for package in ["lib-a", "lib-shared"] {
        assert_eq!(machine.version(package), "1.0", "{package}: {applied}");
    }
}

/// The packages an upgrade leaves are in the change set, so an apply
/// is held to them too. Here the preview found one package waiting and
/// none left. A newer `lib-shared` then comes into apt's lists, which
/// conflicts with `other`, so apt keeps it back. The upgrade the apply
/// finds is the approved one, and the apply stops all the same: it
/// would leave a package the preview did not name. The stop names that
/// package, with the version it stays at and the version that waits,
/// and nothing is upgraded.
#[test]
fn an_apply_held_to_an_upgrade_s_change_set_stops_where_a_package_has_come_to_be_left_since_and_names_it()
 {
    let machine = machine_one_behind();
    let dir = machine.scratch.dir.path();
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);
    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let answer = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(answer["left_offline"], Value::Null, "{preview}");
    let approved = dir.join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");
    machine.publish_with("lib-shared", "2.0", "Conflicts: other", None);
    machine.refresh();
    let before = machine.files();

    let applied = machine.run(&plan, &["--change-set", &approved.to_string_lossy()]);

    assert_eq!(applied.code, Some(3), "{applied}");
    let ended = applied.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "NotAsApproved", "{applied}");
    let found = &applied.events_named("ResourceChangesNode")[2]["change"];
    assert_eq!(
        *found,
        upgrade_of(&[("lib-a:all", Some("1.0"), "2.0")]),
        "the upgrade found is the approved one: {applied}"
    );
    assert_eq!(
        error["differences"],
        json!([{
            "atom": UPGRADE_KEY,
            "difference": { "OtherUpgrade": { "predicted": false, "packages": [{
                "package": "lib-shared:all",
                "approved": null,
                "found": { "from": "1.0", "to": "2.0", "left": true },
            }] } },
        }]),
        "{applied}"
    );
    let failure = failure(&applied);
    assert!(
        failure.contains(
            "apt-upgrade:packages would upgrade other than was approved: lib-shared:all stays \
             at 1.0, where 2.0 waits (not approved)."
        ),
        "{failure}"
    );
    assert!(started(&applied).is_empty(), "{applied}");
    assert_eq!(machine.files(), before, "the apply wrote nothing");
    for package in ["app", "lib-a", "lib-shared", "other"] {
        assert_eq!(machine.version(package), "1.0", "{package}: {applied}");
    }

    // A second preview names the package, and its apply upgrades.
    let again = machine.run(&plan, &["--preview"]);
    assert_eq!(again.code, Some(0), "{again}");
    fs::write(&approved, change_set(&again).to_string()).expect("write the change set");
    let applied = machine.run(&plan, &["--change-set", &approved.to_string_lossy()]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(machine.version("lib-a"), "2.0", "{applied}");
    assert_eq!(machine.version("lib-shared"), "1.0", "{applied}");
}

/// A configuration file someone changed is as it was after its
/// package's upgrade, though the new version ships another: the upgrade
/// answers no prompt, and dpkg keeps the changed file and puts the
/// package's beside it.
#[test]
fn a_configuration_file_someone_changed_is_as_it_was_after_its_package_s_upgrade() {
    let machine = ScratchApt::new();
    let installed = machine.run(&plan_of(&[("app", "")]), &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    let conf = machine.root().join("etc/app.conf");
    fs::write(&conf, "changed by hand\n").expect("change the configuration file");
    machine.publish_with(
        "app",
        "2.0",
        "Depends: lib-a, lib-shared",
        Some("as shipped in 2.0\n"),
    );
    machine.refresh();

    let applied = machine.run(&plan_with_the_upgrade(&[("app", "")]), &["--yes"]);

    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(machine.version("app"), "2.0", "{applied}");
    assert_eq!(
        fs::read_to_string(&conf).expect("read it"),
        "changed by hand\n",
        "{applied}"
    );
    let shipped = machine.root().join("etc/app.conf.dpkg-dist");
    assert_eq!(
        fs::read_to_string(&shipped).expect("read the package's own"),
        "as shipped in 2.0\n",
        "{applied}"
    );
}

/// A newer version in the archive, whose lists apt has not read, is no
/// change: the probe refreshes nothing. The preview leaves the root byte
/// for byte as it was, apt's lists among them.
#[test]
fn a_newer_version_whose_lists_apt_has_not_read_is_no_change_and_the_preview_leaves_apt_s_lists_as_they_were()
 {
    let machine = ScratchApt::new();
    let plan = plan_with_the_upgrade(&[("app", "")]);
    let installed = machine.run(&plan, &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    // The archive gains a version the machine's lists do not hold.
    machine.publish("lib-a", "2.0");
    let before = machine.files();
    assert!(holds_a_list(&before), "the root holds apt's lists");

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let answer = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(answer["answer"], json!({ "NoChange": {} }), "{preview}");
    assert_eq!(
        machine.files(),
        before,
        "the preview read apt's lists as they were, and wrote nothing"
    );
}

/// The operation installs the versions its change named, or nothing.
/// Here the plan holds an apt install beside the upgrade item, and the
/// archive gains a still newer version after the preview: the install's
/// `apt-get update` brings it into apt's lists ahead of the upgrade, in
/// the apply held to the preview's change set. The upgrade's own check
/// then finds that apt would install another version than was approved,
/// and runs nothing: the package is at its old version, and the run ends
/// as failed by that package's name, before the install.
#[test]
fn an_upgrade_runs_nothing_where_apt_would_now_install_another_version_than_its_change_named_as_after_the_refresh_of_an_apt_install_in_the_same_plan()
 {
    let machine = ScratchApt::new();
    let first = machine.run(&plan_of(&[("lib-a", "")]), &["--yes"]);
    assert_eq!(first.code, Some(0), "{first}");
    machine.publish("lib-a", "2.0");
    machine.refresh();
    let dir = machine.scratch.dir.path();
    let plan = plan_with_the_upgrade(&[("lib-a", ""), ("lib-shared", "")]);
    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let answer = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(
        answer["answer"]["Change"]["change"],
        upgrade_of(&[("lib-a:all", Some("1.0"), "2.0")]),
        "{preview}"
    );
    let approved = dir.join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");
    // Nobody approved this one, and apt's lists do not hold it yet.
    machine.publish("lib-a", "3.0");

    let applied = machine.run(&plan, &["--change-set", &approved.to_string_lossy()]);

    assert_eq!(applied.code, Some(1), "{applied}");
    let said = failure(&applied);
    assert!(
        said.contains(
            "apt would now install lib-a:all at 3.0, where 2.0 was approved, so nothing was \
             upgraded"
        ),
        "{said}"
    );
    let started = started(&applied);
    assert_eq!(started.len(), 2, "an update, then the upgrade: {applied}");
    assert!(started[0].contains("Update"), "{applied}");
    assert!(started[1].contains("\"Upgrade\""), "{applied}");
    assert_eq!(machine.version("lib-a"), "1.0", "{applied}");
    assert_eq!(machine.installed(), ["lib-a"], "{applied}");
}

/// A yes held to its versions. With a newer version put into apt's lists
/// between the preview and the apply, the apply held to the preview's
/// change set stops before the upgrade, as not as approved: it starts
/// no operation and installs nothing. The final event names each package
/// that is not as approved, with the versions approved and the versions
/// found: the one whose newer version came, and one that waits now and
/// was in no approved upgrade. The worker's message, which the plain
/// log's final line holds, names both too.
#[test]
fn an_apply_held_to_an_upgrade_s_change_set_stops_where_a_newer_version_has_come_since_installs_nothing_and_names_the_package_with_the_version_approved_and_the_version_found()
 {
    let machine = machine_one_behind();
    let dir = machine.scratch.dir.path();
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);
    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let approved = dir.join("change-set.json");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");
    // Nobody approved either of these.
    machine.publish("lib-a", "3.0");
    machine.publish_with("other", "2.0", "Depends: lib-shared", None);
    machine.refresh();
    let before = machine.files();

    let applied = machine.run(&plan, &["--change-set", &approved.to_string_lossy()]);

    assert_eq!(applied.code, Some(3), "{applied}");
    let ended = applied.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "NotAsApproved", "{applied}");
    assert_eq!(error["resource_epoch"], 0, "{applied}");
    assert_eq!(
        error["differences"],
        json!([{
            "atom": UPGRADE_KEY,
            "difference": { "OtherUpgrade": { "predicted": false, "packages": [
                {
                    "package": "lib-a:all",
                    "approved": { "from": "1.0", "to": "2.0", "left": false },
                    "found": { "from": "1.0", "to": "3.0", "left": false },
                },
                {
                    "package": "other:all",
                    "approved": null,
                    "found": { "from": "1.0", "to": "2.0", "left": false },
                },
            ] } },
        }]),
        "{applied}"
    );
    // The plain log's final line holds this message whole: its test in
    // `lusid/src/tui/plain.rs` reads the same text.
    assert_eq!(
        failure(&applied),
        "resource epoch 1 of 1 is not as its change set approved: apt-upgrade:packages would \
         upgrade other than was approved: lib-a:all 1.0 -> 3.0 (approved: 1.0 -> 2.0), other:all \
         1.0 -> 2.0 (not approved). Where a difference is of no prediction, nothing the run did \
         before it probed that atom can have caused it, so the machine or the plan has changed \
         since the preview. No operation of that epoch was run; no earlier epochs ran. Preview \
         again, and apply that change set.",
        "{applied}"
    );
    assert!(started(&applied).is_empty(), "{applied}");
    assert_eq!(machine.files(), before, "the apply wrote nothing");
    for package in ["app", "lib-a", "lib-shared", "other"] {
        assert_eq!(machine.version(package), "1.0", "{package}: {applied}");
    }
}

/// An apply that asks before its epoch holds an upgrade to the versions
/// the ask's probe read, by the operation's own check. Here a newer
/// version comes into apt's lists once the run has asked and before its
/// yes: the upgrade then finds that apt would install another version
/// than its change named, and runs nothing. The package is at its old
/// version, and the run ends as failed by the package's name.
#[test]
fn an_apply_that_asks_before_its_epoch_runs_no_upgrade_where_a_newer_version_came_into_apt_s_lists_after_the_ask_s_probe()
 {
    let machine = machine_one_behind();
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);
    let newer_comes = machine.publishes_later("lib-a", "3.0");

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
            "summary": "AptUpgrade::Upgrade(lib-a:all 1.0 -> 2.0)",
        }]),
        "what the ask showed: {applied}"
    );
    let said = failure(&applied);
    assert!(
        said.contains(
            "apt would now install lib-a:all at 3.0, where 2.0 was approved, so nothing was \
             upgraded"
        ),
        "{said}"
    );
    let started = started(&applied);
    assert_eq!(started.len(), 1, "the upgrade alone: {applied}");
    assert!(started[0].contains("\"Upgrade\""), "{applied}");
    assert_eq!(machine.version("lib-a"), "1.0", "{applied}");
    let all = ["app", "lib-a", "lib-shared", "other"];
    assert_eq!(machine.installed(), all, "{applied}");
}

/// The item's `on_change` fires where a package was upgraded, and not
/// where nothing waited: the checks a machine's owner runs after an
/// update hang there.
#[test]
fn the_upgrade_item_s_on_change_fires_where_a_package_was_upgraded_and_not_where_nothing_waited() {
    let machine = ScratchApt::new();
    let installed = machine.run(&plan_of(&[("lib-a", "")]), &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    let fired = machine.scratch.target().join("fired");
    let plan = format!(
        "{}{UPGRADE_ITEM}    on_change:\n      - module: \"@operation/command\"\n        params:\n          command: \"touch {}\"\n",
        plan_of(&[("lib-a", "")]),
        fired.display()
    );

    let nothing_waited = machine.run(&plan, &["--yes"]);

    assert_eq!(nothing_waited.code, Some(0), "{nothing_waited}");
    assert!(!fired.exists(), "{nothing_waited}");

    machine.publish("lib-a", "2.0");
    machine.refresh();
    let upgraded = machine.run(&plan, &["--yes"]);

    assert_eq!(upgraded.code, Some(0), "{upgraded}");
    assert_eq!(machine.version("lib-a"), "2.0", "{upgraded}");
    assert!(fired.exists(), "{upgraded}");
}

/// A plan with no upgrade item upgrades nothing. Here apt's lists hold a
/// newer version of an installed package, and an apply of a plan of apt
/// items that are each installed already starts no operation: every
/// version is as it was.
#[test]
fn an_apply_of_a_plan_of_apt_items_that_holds_no_upgrade_item_upgrades_nothing_though_apt_s_lists_hold_a_newer_version()
 {
    let machine = machine_one_behind();

    let applied = machine.run(&plan_of(&[("app", ""), ("other", "")]), &["--yes"]);

    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(
        applied.events.last(),
        Some(&json!({ "RunEnded": { "Succeeded": { "had_changes": false } } })),
        "{applied}"
    );
    assert_eq!(applied.events_named("OperationApplyStart").len(), 0);
    for package in ["app", "lib-a", "lib-shared", "other"] {
        assert_eq!(machine.version(package), "1.0", "{package}: {applied}");
    }
}

/// The set a machine's update entry keeps, beside the set of its other
/// entry.
const UPDATE_SET: &str = "lusid-test-update";

/// One machine has two entries, each with a plan file and a set of its
/// own: one of apt items, and one of the upgrade item. Applied one after
/// the other, and then each once more, no run is refused, none stops
/// naming a thing its set holds, and none writes the other's set. The
/// plan of apt items upgrades nothing, and the plan with the upgrade item
/// upgrades the package that waits.
///
/// The sets are what keep the two apart: under the set of the apt items
/// the update plan reads as that description with every package dropped,
/// and is refused.
#[test]
fn two_plans_of_one_machine_each_under_its_own_set_apply_one_after_the_other_with_neither_refused_and_nothing_dropped_and_only_the_one_with_the_upgrade_item_upgrades()
 {
    let machine = machine_one_behind();
    let packages = plan_of(&[("app", ""), ("other", "")]);
    let update = plan_with_the_upgrade(&[]);
    let sets = sets_dir(machine.scratch.dir.path());
    let set =
        |name: &str| fs::read_to_string(sets.join(format!("{name}.json"))).expect("read the set");
    let drops_nothing = |run: &Run| {
        assert!(run.events_named(UNNAMED).is_empty(), "{run}");
    };
    let assert_went_on = |run: &Run| {
        assert_eq!(run.code, Some(0), "{run}");
        assert_eq!(machine.installed(), ["app", "lib-a", "lib-shared", "other"]);
    };

    let one_set = machine.run(&update, &["--yes"]);
    let refused = failure(&one_set);
    assert!(
        refused.contains("every thing lusid made is refused"),
        "{refused}"
    );
    assert_eq!(machine.version("lib-a"), "1.0", "{one_set}");

    let of_packages = machine.run(&packages, &["--yes"]);

    assert_went_on(&of_packages);
    drops_nothing(&of_packages);
    assert_eq!(started(&of_packages), [] as [&str; 0], "{of_packages}");
    assert_eq!(machine.version("lib-a"), "1.0", "{of_packages}");

    let packages_set = set(SET);
    let of_update = machine.run_update_entry(&update, &["--yes"]);

    assert_went_on(&of_update);
    // The update entry's first run finds no set of its own, and says so.
    // No other run has anything to say.
    let unnamed = of_update.events_named(UNNAMED);
    assert_eq!(unnamed.len(), 1, "{of_update}");
    assert_eq!(unnamed[0]["no_set"], true, "{of_update}");
    let operations = started(&of_update);
    assert_eq!(operations.len(), 1, "one operation: {of_update}");
    assert!(operations[0].contains("\"Upgrade\""), "{of_update}");
    assert_eq!(machine.version("lib-a"), "2.0", "{of_update}");
    assert_eq!(set(SET), packages_set, "{of_update}");

    let update_set = set(UPDATE_SET);
    assert!(update_set.contains(UPGRADE_KEY), "{update_set}");
    let packages_again = machine.run(&packages, &["--yes"]);

    assert_went_on(&packages_again);
    drops_nothing(&packages_again);
    assert_eq!(
        started(&packages_again),
        [] as [&str; 0],
        "{packages_again}"
    );
    assert_eq!(set(UPDATE_SET), update_set, "{packages_again}");

    let update_again = machine.run_update_entry(&update, &["--yes"]);

    assert_went_on(&update_again);
    drops_nothing(&update_again);
    assert_eq!(started(&update_again), [] as [&str; 0], "{update_again}");
    assert_eq!(set(SET), packages_set, "{update_again}");
}

/// On a locked machine a plan with the upgrade item is refused by the
/// item's name, an apply and a preview alike, before any probe: an
/// update there is a new lock. The root is byte for byte as it was. A
/// run that names the rest of the plan is refused nothing.
#[test]
fn a_plan_with_the_upgrade_item_is_refused_by_name_on_a_locked_machine_before_any_probe() {
    let machine = machine_one_behind();
    let lock = machine.lock(&[
        ("app", "1.0"),
        ("lib-a", "1.0"),
        ("lib-shared", "1.0"),
        ("other", "1.0"),
    ]);
    let plan = plan_with_the_upgrade(&[("app", ""), ("other", "")]);

    for mode in ["--yes", "--preview"] {
        let before = machine.files();
        let refused = machine.run(&plan, &[mode, "--lock", &lock]);

        assert_eq!(refused.code, Some(1), "{refused}");
        let ended = refused.events.last().expect("a final event");
        assert_eq!(
            ended["RunEnded"]["Failed"]["error"]["kind"], "Plan",
            "{refused}"
        );
        let said = failure(&refused);
        assert!(
            said.contains(
                "upgrade in plan.lusid (apt-upgrade:packages): an upgrade takes each package to \
                 the newest version apt's lists hold"
            ),
            "{said}"
        );
        assert!(
            said.contains("an update of a locked machine is a new lock"),
            "{said}"
        );
        assert!(said.contains("Nothing was probed"), "{said}");
        for event in ["ResourceStatesNodeStart", "OperationApplyStart"] {
            assert!(refused.events_named(event).is_empty(), "{event}: {refused}");
        }
        assert_eq!(machine.files(), before, "{refused}");
    }

    let rest = machine.run(
        &plan,
        &[
            "--preview",
            "--lock",
            &lock,
            "--select",
            "app",
            "--select",
            "other",
        ],
    );
    assert_eq!(rest.code, Some(0), "{rest}");
}

/// The item that refreshes apt's lists, as a plan's lines, under the id
/// `refresh`.
const REFRESH_ITEM: &str = "  - module: \"@resource/apt-refresh\"\n    id: \"refresh\"\n";

/// The key of the refresh item's one atom.
const REFRESH_KEY: &str = "apt-refresh:lists";

/// The one operation a refresh starts, as the stream holds it.
const REFRESH: &str = r#"{"Apt":"Refresh"}"#;

/// The refresh's change, as a change set holds it.
fn refresh() -> Value {
    json!({ "AptRefresh": "Refresh" })
}

/// [`plan_of`], with the refresh item after its apt items, and then the
/// upgrade item, which requires the refresh: so an apply probes the
/// upgrade once apt's lists are read again.
fn plan_with_the_refresh_then_the_upgrade(packages: &[(&str, &str)]) -> String {
    format!(
        "{}{REFRESH_ITEM}{UPGRADE_ITEM}    requires: [\"refresh\"]\n",
        plan_of(packages)
    )
}

/// A refresh is a change that a preview shows and does not make. Here
/// the archive holds a newer version than apt's lists do, and a preview
/// of a plan with the refresh item answers that the item's atom would
/// change, as on every run: nothing says what a refresh would bring
/// without refreshing. The root is byte for byte as it was, apt's lists
/// among them.
#[test]
fn a_preview_of_a_plan_with_the_refresh_item_shows_the_refresh_as_a_change_and_leaves_apt_s_lists_byte_for_byte_as_they_were()
 {
    let machine = ScratchApt::new();
    let apt_items = [("lib-a", "")];
    let installed = machine.run(&plan_of(&apt_items), &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    machine.publish("lib-a", "2.0");
    let before = machine.files();
    assert!(holds_a_list(&before), "the root holds apt's lists");
    let plan = format!("{}{REFRESH_ITEM}", plan_of(&apt_items));

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let answer = answer_of(change_set(&preview), REFRESH_KEY);
    assert_eq!(answer["answer"]["Change"]["kind"], "Modified", "{preview}");
    assert_eq!(answer["answer"]["Change"]["change"], refresh(), "{preview}");
    assert_eq!(
        machine.files(),
        before,
        "the preview refreshed nothing, and wrote nothing"
    );
}

/// An apply of the refresh item reads the archive's index again, with
/// one update of apt's and no other operation. A version published
/// since apt last read the index is then in apt's lists: a preview of
/// the upgrade item names it. The refresh installs and upgrades no
/// package: the two version lists of the run's record are equal. A
/// second apply refreshes again, since the item is a change on every
/// run.
#[test]
fn an_apply_of_the_refresh_item_reads_the_archive_s_index_again_so_that_a_version_published_since_is_in_apt_s_lists_and_installs_and_upgrades_no_package()
 {
    let machine = ScratchApt::new();
    let apt_items = [("app", ""), ("other", "")];
    let installed = machine.run(&plan_of(&apt_items), &["--yes"]);
    assert_eq!(installed.code, Some(0), "{installed}");
    machine.publish("lib-a", "2.0");
    let upgrade_plan = plan_with_the_upgrade(&apt_items);
    let stale = machine.run(&upgrade_plan, &["--preview"]);
    assert_eq!(
        answer_of(change_set(&stale), UPGRADE_KEY)["answer"],
        json!({ "NoChange": {} }),
        "apt's lists do not hold the newer version yet: {stale}"
    );
    let plan = format!("{}{REFRESH_ITEM}", plan_of(&apt_items));

    let applied = machine.run(&plan, &["--yes"]);

    assert_eq!(applied.code, Some(0), "{applied}");
    let ran = started(&applied);
    assert_eq!(ran, [REFRESH], "{applied}");
    let all = ["app", "lib-a", "lib-shared", "other"];
    assert_eq!(machine.installed(), all, "{applied}");
    for package in all {
        assert_eq!(machine.version(package), "1.0", "{package}: {applied}");
    }
    let held = json!({
        "app:all": "1.0",
        "lib-a:all": "1.0",
        "lib-shared:all": "1.0",
        "other:all": "1.0",
    });
    let before = json!({ "manager": "Apt", "taken": "Before", "packages": held });
    let after = json!({ "manager": "Apt", "taken": "After", "packages": held });
    let dir = machine.scratch.dir.path();
    assert_eq!(version_lists(dir), [before, after], "{applied}");
    let entry = machine.entry(REFRESH_KEY).expect("the set holds the atom");
    assert_eq!(entry["first"], json!({ "thing": "changed" }), "{applied}");

    let fresh = machine.run(&upgrade_plan, &["--preview"]);
    assert_eq!(
        answer_of(change_set(&fresh), UPGRADE_KEY)["answer"]["Change"]["change"],
        upgrade_of(&[("lib-a:all", Some("1.0"), "2.0")]),
        "apt's lists hold the newer version now: {fresh}"
    );

    let again = machine.run(&plan, &["--yes"]);
    assert_eq!(again.code, Some(0), "{again}");
    assert_eq!(started(&again), [REFRESH], "{again}");
}

/// A machine one package behind by apt's lists, whose archive has since
/// gained a still newer version of that package, which apt's lists do
/// not hold: what a refresh would bring.
fn machine_whose_refresh_brings_a_newer_version() -> ScratchApt {
    let machine = machine_one_behind();
    machine.publish("lib-a", "3.0");
    machine
}

/// What the upgrade item answers in a preview, behind a refresh that has
/// not run: the upgrade apt's lists hold as they are, as any atom behind
/// a change answers, marked as a prediction that follows a change. It is
/// not unknown for the refresh: its probe can be made. Here the lists
/// hold 2.0 of a package and the archive 3.0, and the preview names 2.0.
/// It refreshes nothing: the root is byte for byte as it was.
#[test]
fn a_preview_of_the_upgrade_item_behind_a_refresh_that_has_not_run_names_the_versions_apt_s_lists_hold_as_they_are_as_a_prediction_that_follows_a_change()
 {
    let machine = machine_whose_refresh_brings_a_newer_version();
    let plan = plan_with_the_refresh_then_the_upgrade(&[("app", ""), ("other", "")]);
    let before = machine.files();

    let preview = machine.run(&plan, &["--preview"]);

    assert_eq!(preview.code, Some(0), "{preview}");
    let refreshed = answer_of(change_set(&preview), REFRESH_KEY);
    assert_eq!(
        refreshed["answer"]["Change"]["change"],
        refresh(),
        "{preview}"
    );
    assert_eq!(refreshed["follows_a_change"], false, "{preview}");
    let upgrade = answer_of(change_set(&preview), UPGRADE_KEY);
    assert_eq!(
        upgrade["answer"]["Change"]["change"],
        upgrade_of(&[("lib-a:all", Some("1.0"), "2.0")]),
        "{preview}"
    );
    assert_eq!(upgrade["follows_a_change"], true, "{preview}");
    assert_eq!(machine.files(), before, "the preview wrote nothing");
}

/// An apply held to that preview's change set refreshes, as approved,
/// and then probes the upgrade again. Where the refresh brought a newer
/// version than the change set names, the run stops there as not as
/// approved: it starts no upgrade and installs no version nobody
/// approved, and names the package with the version approved and the
/// version found, as a prediction's difference. A second preview then
/// names the newer version, and the apply held to it refreshes again,
/// which brings nothing more, and upgrades to the version approved.
#[test]
fn an_apply_held_to_a_change_set_stops_after_its_refresh_where_the_refresh_brought_a_newer_version_than_was_approved_installs_none_and_a_second_preview_s_apply_upgrades()
 {
    let machine = machine_whose_refresh_brings_a_newer_version();
    let dir = machine.scratch.dir.path();
    let plan = plan_with_the_refresh_then_the_upgrade(&[("app", ""), ("other", "")]);
    let approved = dir.join("change-set.json");
    let preview = machine.run(&plan, &["--preview"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    fs::write(&approved, change_set(&preview).to_string()).expect("write the change set");

    let stopped = machine.run(&plan, &["--change-set", &approved.to_string_lossy()]);

    assert_eq!(stopped.code, Some(3), "{stopped}");
    let ended = stopped.events.last().expect("a final event");
    let error = &ended["RunEnded"]["Failed"]["error"];
    assert_eq!(error["kind"], "NotAsApproved", "{stopped}");
    assert_eq!(error["resource_epoch"], 1, "{stopped}");
    assert_eq!(
        error["differences"],
        json!([{
            "atom": UPGRADE_KEY,
            "difference": { "OtherUpgrade": { "predicted": true, "packages": [{
                "package": "lib-a:all",
                "approved": { "from": "1.0", "to": "2.0", "left": false },
                "found": { "from": "1.0", "to": "3.0", "left": false },
            }] } },
        }]),
        "{stopped}"
    );
    assert_eq!(started(&stopped), [REFRESH], "{stopped}");
    for package in ["app", "lib-a", "lib-shared", "other"] {
        assert_eq!(machine.version(package), "1.0", "{package}: {stopped}");
    }

    let second = machine.run(&plan, &["--preview"]);
    assert_eq!(second.code, Some(0), "{second}");
    assert_eq!(
        answer_of(change_set(&second), UPGRADE_KEY)["answer"]["Change"]["change"],
        upgrade_of(&[("lib-a:all", Some("1.0"), "3.0")]),
        "{second}"
    );
    fs::write(&approved, change_set(&second).to_string()).expect("write the change set");

    let applied = machine.run(&plan, &["--change-set", &approved.to_string_lossy()]);

    assert_eq!(applied.code, Some(0), "{applied}");
    let ran = started(&applied);
    assert_eq!(ran.len(), 2, "a refresh, then the upgrade: {applied}");
    assert_eq!(ran[0], REFRESH, "{applied}");
    assert!(ran[1].contains("\"Upgrade\""), "{applied}");
    assert_eq!(machine.version("lib-a"), "3.0", "{applied}");
}

/// The plan's author orders the two items. An upgrade item that requires
/// the refresh is probed once the refresh has run, so an apply under
/// `--yes` upgrades to what the refresh brought. One that requires
/// nothing is probed beside the refresh, from apt's lists as they were.
/// Where those held nothing waiting, that apply refreshes and upgrades
/// nothing. Where they held an older version than the refresh brings,
/// the upgrade's own check runs nothing, and the run fails by the
/// package's name.
#[test]
fn an_upgrade_item_that_requires_the_refresh_upgrades_under_yes_to_what_the_refresh_brought_and_one_that_requires_nothing_reads_the_lists_as_they_were()
 {
    let apt_items = [("lib-a", "")];
    let behind = || {
        let machine = ScratchApt::new();
        let installed = machine.run(&plan_of(&apt_items), &["--yes"]);
        assert_eq!(installed.code, Some(0), "{installed}");
        machine.publish("lib-a", "2.0");
        machine
    };

    let machine = behind();
    let unordered = format!("{}{REFRESH_ITEM}{UPGRADE_ITEM}", plan_of(&apt_items));
    let applied = machine.run(&unordered, &["--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    assert_eq!(started(&applied), [REFRESH], "{applied}");
    assert_eq!(machine.version("lib-a"), "1.0", "{applied}");

    let machine = behind();
    machine.refresh();
    machine.publish("lib-a", "3.0");
    let failed = machine.run(&unordered, &["--yes"]);
    assert_eq!(failed.code, Some(1), "{failed}");
    let said = failure(&failed);
    assert!(
        said.contains("apt would now install lib-a:all at 3.0, where 2.0 was approved"),
        "{said}"
    );
    assert_eq!(machine.version("lib-a"), "1.0", "{failed}");

    let machine = behind();
    let ordered = plan_with_the_refresh_then_the_upgrade(&apt_items);
    let applied = machine.run(&ordered, &["--yes"]);
    assert_eq!(applied.code, Some(0), "{applied}");
    let ran = started(&applied);
    assert_eq!(ran.len(), 2, "a refresh, then the upgrade: {applied}");
    assert_eq!(ran[0], REFRESH, "{applied}");
    assert!(ran[1].contains("\"Upgrade\""), "{applied}");
    assert_eq!(machine.version("lib-a"), "2.0", "{applied}");
}

/// A refresh beside an apt item that installs a package, in one epoch,
/// is one update of apt's ahead of the install: the item's and the
/// install's own are one command, the refresh's.
#[test]
fn a_refresh_beside_an_apt_install_of_the_same_epoch_is_one_update_ahead_of_the_install() {
    let machine = ScratchApt::new();
    let plan = format!("{}{REFRESH_ITEM}", plan_of(&[("lib-a", "")]));

    let applied = machine.run(&plan, &["--yes"]);

    assert_eq!(applied.code, Some(0), "{applied}");
    let ran = started(&applied);
    assert_eq!(ran.len(), 2, "one update, then the install: {applied}");
    assert_eq!(ran[0], REFRESH, "{applied}");
    assert!(ran[1].contains("\"Install\""), "{applied}");
    assert_eq!(machine.installed(), ["lib-a"], "{applied}");
}

/// A refresh that could not read a source fails, and the upgrade behind
/// it does not start: it never reads as refreshed from lists that are
/// as they were. Here the machine has a second source, which refuses the
/// connection. An apt install's own update takes such a source as apt
/// does, with a warning, and the install goes on. The refresh item's
/// fails the run, by apt's own exit, and no package is upgraded.
#[test]
fn a_refresh_that_could_not_read_a_source_fails_the_run_and_starts_no_upgrade_where_an_install_s_own_update_goes_on()
 {
    let machine = ScratchApt::new();
    machine.has_a_source_that_refuses();
    let apt_items = [("lib-a", "")];
    let installed = machine.run(&plan_of(&apt_items), &["--yes"]);
    assert_eq!(
        installed.code,
        Some(0),
        "an install's own update: {installed}"
    );
    assert_eq!(machine.installed(), ["lib-a"], "{installed}");
    machine.publish("lib-a", "2.0");

    let failed = machine.run(
        &plan_with_the_refresh_then_the_upgrade(&apt_items),
        &["--yes"],
    );

    assert_eq!(failed.code, Some(1), "{failed}");
    let ended = failed.events.last().expect("a final event");
    assert_eq!(
        ended["RunEnded"]["Failed"]["error"]["kind"], "Operation",
        "{failed}"
    );
    let said = failure(&failed);
    assert!(
        said.contains("apt-get update '--error-on=any' (exit status: 100)"),
        "{said}"
    );
    assert_eq!(started(&failed), [REFRESH], "{failed}");
    assert_eq!(machine.version("lib-a"), "1.0", "{failed}");
}

/// On a locked machine a plan with the refresh item is refused by the
/// item's name, an apply and a preview alike, before any probe: a
/// locked install reads apt's lists again itself, and what a refresh
/// brings is held to no lock. The root is byte for byte as it was.
#[test]
fn a_plan_with_the_refresh_item_is_refused_by_name_on_a_locked_machine_before_any_probe() {
    let machine = ScratchApt::new();
    let lock = machine.lock(&[("lib-a", "1.0")]);
    let plan = format!("{}{REFRESH_ITEM}", plan_of(&[("lib-a", "")]));

    for mode in ["--yes", "--preview"] {
        let before = machine.files();
        let refused = machine.run(&plan, &[mode, "--lock", &lock]);

        assert_eq!(refused.code, Some(1), "{refused}");
        let ended = refused.events.last().expect("a final event");
        assert_eq!(
            ended["RunEnded"]["Failed"]["error"]["kind"], "Plan",
            "{refused}"
        );
        let said = failure(&refused);
        assert!(
            said.contains(
                "refresh in plan.lusid (apt-refresh:lists): a refresh brings apt's lists to \
                 what its sources hold now, which no lock holds"
            ),
            "{said}"
        );
        assert!(said.contains("Nothing was probed"), "{said}");
        for event in ["ResourceStatesNodeStart", "OperationApplyStart"] {
            assert!(refused.events_named(event).is_empty(), "{event}: {refused}");
        }
        assert_eq!(machine.files(), before, "{refused}");
    }

    let rest = machine.run(&plan, &["--preview", "--lock", &lock, "--select", "lib-a"]);
    assert_eq!(rest.code, Some(0), "{rest}");
}
