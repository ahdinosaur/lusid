//! `lusid apply <machine> --root <dir>` and `lusid preview <machine> --root
//! <dir>`: a machine's plan run inside a root that no machine is booted
//! from.
//!
//! Each test here but the one of a run with no privilege enters a real
//! root: a [`ScratchRoot`], which `lusid` enters as root. Where the test
//! is no root, `lusid` is root in a user namespace, and a machine that
//! gives the test neither fails each of these by name
//! ([`ScratchProject::lusid_as_root`]).

use std::fs;

use lusid_apply_stdio::{Answer, AppUpdate, RunEnding};
use lusid_system::Hostname;

use crate::harness::{
    MACHINE, PLAN_NAME, Run, ScratchProject, ScratchRoot, ending, events,
    program_then_command_plan, the_holder_s_stderr, wait_for, within_budget,
};

/// The file the plan of [`file_plan`] makes, as a path inside the root.
/// Nothing is at that path on the test's machine.
const MADE: &str = "/var/lib/made-by-the-plan";

/// What an apply into a root leaves there of lusid's own, as
/// [`ScratchRoot::changed_since`] says it: the managed set the scratch
/// entry names, and the two directories above it.
const THE_SET: [&str; 3] = [
    "added: /var/lib/lusid",
    "added: /var/lib/lusid/sets",
    "added: /var/lib/lusid/sets/lusid-test.json",
];

/// What a root gained in an apply that made `made`, each as
/// [`ScratchRoot::changed_since`] says it: those and [`THE_SET`], in a
/// listing's order.
fn with_the_set(made: &[&str]) -> Vec<String> {
    let mut gained: Vec<String> = made
        .iter()
        .chain(&THE_SET)
        .map(|&line| line.to_owned())
        .collect();
    gained.sort();
    gained
}

/// A plan that holds the file at `path` present.
fn file_plan(path: &str) -> String {
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "made"
    params:
      state: "present"
      path: "{path}"
"#
    )
}

/// The directory the plan of [`observing_plan`] writes what it saw into,
/// as a path inside the root.
const OBSERVED: &str = "/observed";

/// A plan whose one operation writes down, from inside the root, what
/// it was started with and what the root holds while it runs, and leaves
/// a process behind it.
fn observing_plan() -> String {
    let script = [
        format!("mkdir {OBSERVED}"),
        format!("env > {OBSERVED}/env"),
        format!("cat /etc/resolv.conf > {OBSERVED}/resolv.conf"),
        format!("cat /usr/sbin/policy-rc.d > {OBSERVED}/policy-rc.d"),
        format!("(test -x /usr/sbin/policy-rc.d; echo $?) > {OBSERVED}/policy-runs"),
        format!("(/usr/sbin/policy-rc.d; echo $?) > {OBSERVED}/policy-answers"),
        format!("ls /run/lusid > {OBSERVED}/brought"),
        format!("cat /proc/mounts > {OBSERVED}/mounts"),
        format!("readlink /proc/self/ns/mnt /proc/self/ns/pid > {OBSERVED}/spaces"),
        "(sleep 100000 > /dev/null 2>&1 &)".to_owned(),
    ]
    .join(" && ");
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "observe"
    params:
      status: "install"
      is_installed: "false"
      install: "{script}"
"#
    )
}

/// An apply of [`MACHINE`]'s plan into `root`, approved unseen.
fn apply_into(project: &ScratchProject, root: &ScratchRoot) -> Run {
    project.lusid_as_root(&["--no-tui", "apply", MACHINE, "--root", &root.arg(), "-y"])
}

/// What an operation of the plan saw from inside `root`, at `name` in
/// [`OBSERVED`].
fn observed(root: &ScratchRoot, name: &str) -> String {
    fs::read_to_string(root.at(OBSERVED).join(name))
        .unwrap_or_else(|error| panic!("the operation wrote down {name}: {error}"))
}

/// A project whose plan is [`observing_plan`], applied into `root`.
fn observe_in(root: &ScratchRoot) -> ScratchProject {
    let project = ScratchProject::new();
    project.write_plan(&observing_plan());
    let run = apply_into(&project, root);
    assert_eq!(run.code, Some(0), "{run}");
    project
}

#[test]
fn an_apply_into_a_root_leaves_the_file_its_plan_names_in_the_root_and_none_on_this_machine() {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));

    let preview = project.lusid_as_root(&["--no-tui", "preview", MACHINE, "--root", &root.arg()]);
    assert_eq!(preview.code, Some(0), "{preview}");
    assert!(
        !root.at(MADE).exists(),
        "a preview made the file: {preview}"
    );

    let first = apply_into(&project, &root);
    assert_eq!(first.code, Some(0), "{first}");
    assert!(root.at(MADE).is_file(), "{first}");
    assert!(
        !std::path::Path::new(MADE).exists(),
        "the file was made on this machine"
    );
    assert!(
        first.stderr.contains("run succeeded: 1 change(s)"),
        "{first}"
    );

    let second = apply_into(&project, &root);
    assert_eq!(second.code, Some(0), "{second}");
    assert!(
        second.stderr.contains("run succeeded: no changes"),
        "{second}"
    );
}

/// A build reads no list: the root's own list, which allows nothing, and
/// one that is no list at all, each leave the build to apply the whole
/// description. The list is read by the worker of a machine that is
/// booted, from that machine's own `/etc`.
#[test]
fn a_build_into_a_root_whose_list_allows_nothing_applies_the_whole_description() {
    for list in ["version = 1\n", "this is no list\n"] {
        let root = ScratchRoot::new();
        fs::create_dir_all(root.at("/etc/lusid")).expect("make the root's /etc/lusid");
        fs::write(root.at("/etc/lusid/list.toml"), list).expect("write the root's list");
        let project = ScratchProject::new();
        project.write_plan(&file_plan(MADE));

        let run = apply_into(&project, &root);

        assert_eq!(run.code, Some(0), "{list:?}: {run}");
        assert!(root.at(MADE).is_file(), "{list:?}: {run}");
        assert!(
            run.stderr.contains("run succeeded: 1 change(s)"),
            "{list:?}: {run}"
        );
        let held = fs::read_to_string(root.at("/etc/lusid/list.toml")).expect("the root's list");
        assert_eq!(held, list, "the build left the list as it was: {run}");
    }
}

#[test]
fn after_a_run_the_root_holds_no_worker_no_staged_plan_and_no_mount_and_no_process_is_left() {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;

    // `O_NONBLOCK` on Linux (`open(2)`): a FIFO opened so is open at
    // once, and a read of it never waits.
    const NONBLOCK: i32 = 0o4000;

    let root = ScratchRoot::new();
    // A FIFO the test reads, which a process the operation leaves behind
    // holds open to write for as long as it lives.
    let left = root.fifo("left");
    let mut left = fs::OpenOptions::new()
        .read(true)
        .custom_flags(NONBLOCK)
        .open(left)
        .expect("open the FIFO");
    let before = root.listing();
    let project = ScratchProject::new();
    project.write_plan(&observing_plan().replace(
        "(sleep 100000 > /dev/null 2>&1 &)",
        "exec 9> /left && echo left >&9 && (sleep 100000 > /dev/null 2>&1 &)",
    ));

    let run = apply_into(&project, &root);
    assert_eq!(run.code, Some(0), "{run}");

    // While it ran, the worker and the plan were in the root, on a `/run`
    // of the run's own, with the root's other mounts.
    assert_eq!(
        observed(&root, "brought"),
        "cache\nlusid-apply\npolicy-rc.d\nproject\nresolv.conf\nstate\n"
    );
    let mounts = observed(&root, "mounts");
    for mount in ["tmpfs /run ", "proc /proc ", " /sys ", " /dev "] {
        assert!(mounts.contains(mount), "{mount:?} was mounted: {mounts}");
    }

    // After it, the root holds what the plan made, the entry's set and
    // nothing else: no worker, no plan, no record of the run, and nothing
    // under a mount point.
    let made: Vec<String> = root
        .changed_since(&before)
        .into_iter()
        .filter(|line| !line.starts_with(&format!("added: {OBSERVED}")))
        .collect();
    assert_eq!(made, with_the_set(&[]));
    for place in ["run", "proc", "sys", "dev"] {
        let held = fs::read_dir(root.at(place)).unwrap().count();
        assert_eq!(held, 0, "/{place} of the root holds nothing");
    }

    // The run had mount and process spaces of its own, so its mounts were
    // never this machine's.
    let spaces = observed(&root, "spaces");
    let spaces: Vec<&str> = spaces.lines().collect();
    assert_eq!(spaces.len(), 2, "a mount and a process space: {spaces:?}");
    for (name, space) in [("mnt", spaces[0]), ("pid", spaces[1])] {
        let own = fs::read_link(format!("/proc/self/ns/{name}")).unwrap();
        assert_ne!(own.to_str(), Some(space), "a space of the run's own");
    }

    // The process the operation left behind wrote to the FIFO, and held
    // it open. The FIFO is at its end, which it is only once nothing
    // holds it open to write: the process ended with the run. A read
    // would else fail as one that would wait.
    let mut wrote = String::new();
    let read = left.read_to_string(&mut wrote);
    assert_eq!(wrote, "left\n", "the process the operation left wrote");
    assert!(read.is_ok(), "a process of the run is left: {read:?}");
}

#[test]
fn the_worker_in_a_root_is_given_a_path_and_root_s_home_and_no_variable_of_the_builder_s() {
    let root = ScratchRoot::new();

    observe_in(&root);

    let env = observed(&root, "env");
    // The shell that ran the operation sets its own working directory.
    let mut held: Vec<&str> = env
        .lines()
        .filter(|line| !line.starts_with("PWD=") && !line.starts_with("OLDPWD="))
        .collect();
    held.sort_unstable();
    assert_eq!(
        held,
        [
            // Root's home as the root's own user database gives it, and
            // never the home `lusid` was run with.
            &format!("HOME={}", ScratchRoot::HOME)[..],
            "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
            // The worker's own, for a machine that is not booted. It
            // hands on neither variable `lusid` gave it its directories
            // by.
            "SYSTEMD_IN_CHROOT=1",
            "SYSTEMD_OFFLINE=1",
        ],
        "{env}"
    );
}

#[test]
fn during_a_run_a_resolver_file_is_where_the_root_reads_one_and_the_root_s_own_is_as_it_was_after()
{
    let this_machines = fs::read_to_string("/etc/resolv.conf").expect("this machine resolves");

    // As in Debian's image: the root's file is a link into `/run`.
    let linked = ScratchRoot::new();
    observe_in(&linked);
    assert_eq!(observed(&linked, "resolv.conf"), this_machines);
    let link = fs::read_link(linked.at("etc/resolv.conf")).unwrap();
    assert_eq!(link.to_str(), Some(ScratchRoot::RESOLVER_LINK));
    assert!(
        !linked.at("run/systemd").exists(),
        "the link leads nowhere again"
    );

    // A root whose file is a file of its own.
    let own = ScratchRoot::new();
    fs::remove_file(own.at("etc/resolv.conf")).unwrap();
    fs::write(own.at("etc/resolv.conf"), "nameserver 192.0.2.53\n").unwrap();
    observe_in(&own);
    assert_eq!(observed(&own, "resolv.conf"), this_machines);
    assert_eq!(
        fs::read_to_string(own.at("etc/resolv.conf")).unwrap(),
        "nameserver 192.0.2.53\n"
    );

    // A root with none.
    let none = ScratchRoot::new();
    fs::remove_file(none.at("etc/resolv.conf")).unwrap();
    observe_in(&none);
    assert_eq!(observed(&none, "resolv.conf"), this_machines);
    assert!(!none.at("etc/resolv.conf").exists(), "none is left");
}

#[test]
fn an_apply_into_a_root_changes_nothing_in_the_root_but_what_its_plan_s_items_made() {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));
    let before = root.listing();

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    let made = format!("added: {MADE}");
    assert_eq!(root.changed_since(&before), with_the_set(&[&made]));
}

/// Fails by name where the privilege to enter a root is missing
/// ([`ScratchProject::lusid_as_root`]).
#[test]
fn after_a_build_the_root_holds_the_set_the_two_directories_above_it_and_nothing_else_of_lusid_s() {
    use std::os::unix::fs::PermissionsExt;

    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));
    let before = root.listing();

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    let made = format!("added: {MADE}");
    assert_eq!(root.changed_since(&before), with_the_set(&[&made]));
    // The set is on the root's own disk, and says the entry's name and
    // the plan file that wrote it.
    let set = fs::read_to_string(root.at("var/lib/lusid/sets/lusid-test.json"));
    let opens = format!(r#"{{"version":7,"name":"lusid-test","plan":"{PLAN_NAME}","entries":["#);
    let set = set.expect("read the set");
    assert!(set.starts_with(&opens), "{set}");
    for (place, mode) in [
        ("var/lib/lusid", 0o755),
        ("var/lib/lusid/sets", 0o755),
        ("var/lib/lusid/sets/lusid-test.json", 0o644),
    ] {
        let found = fs::metadata(root.at(place)).expect("look at the place");
        assert_eq!(found.permissions().mode() & 0o7777, mode, "{place}");
    }
    // The build's worker was handed no directory for its sets: none is
    // on this machine, where a local run's would be.
    assert!(!project.sets_dir().exists(), "{run}");

    // A second build reads the set the first left, and leaves it so.
    let again = apply_into(&project, &root);
    assert_eq!(again.code, Some(0), "{again}");
    assert_eq!(root.changed_since(&before), with_the_set(&[&made]));
}

/// A build records what it applies as a live apply does, in the root's
/// own set, so the image says what lusid made in it. Fails by name where
/// the privilege to enter a root is missing
/// ([`ScratchProject::lusid_as_root`]).
#[test]
fn after_a_build_the_set_in_the_root_holds_an_entry_for_each_atom_of_the_plan() {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    let set = fs::read_to_string(root.at("var/lib/lusid/sets/lusid-test.json"));
    let set: serde_json::Value =
        serde_json::from_str(&set.expect("read the set")).expect("the set is JSON");
    assert_eq!(
        set["entries"],
        serde_json::json!([{
            "key": format!("file:{MADE}"),
            "paths": ["made"],
            "requires": [],
            "sudo": false,
            "first": { "thing": "made" },
            // What lusid wrote: a file with nothing in it.
            "wrote": { "bytes": {
                "sha256": "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855",
                "len": 0,
            } },
        }]),
        "{run}"
    );
}

#[test]
fn a_preview_into_a_root_leaves_the_root_as_it_was() {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));
    let before = root.listing();

    let run = project.lusid_as_root(&["--no-tui", "preview", MACHINE, "--root", &root.arg()]);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(root.changed_since(&before), [] as [String; 0]);
}

#[test]
fn a_build_s_record_is_kept_on_this_machine_under_its_entry_and_the_root_holds_no_runs_directory_and_no_begin_lock()
 {
    use std::os::unix::fs::PermissionsExt;

    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));

    let preview = project.lusid_as_root(&["--no-tui", "preview", MACHINE, "--root", &root.arg()]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let apply = apply_into(&project, &root);
    assert_eq!(apply.code, Some(0), "{apply}");

    // Each build's record is whole, under the entry, in the order the
    // builds began.
    let kept = project.build_records(MACHINE);
    let kinds: Vec<&str> = kept
        .iter()
        .map(|(name, _)| {
            name.rsplit('-')
                .next()
                .expect("a run's name ends in its kind")
        })
        .collect();
    assert_eq!(kinds, ["preview", "apply"], "{kept:?}");
    for (name, record) in &kept {
        let last = record.lines().last().expect("a record holds lines");
        assert!(last.contains("RunEnded"), "{name} ends: {last}");
    }
    // The lock the builds began under is beside them, and each directory
    // made to hold them is the user's alone.
    let builds = project.builds_of(MACHINE);
    assert!(builds.join("lusid/runs/begin.lock").is_file());
    for made in [
        builds
            .parent()
            .expect("an entry's builds are in a directory"),
        &builds,
        &builds.join("lusid"),
        &builds.join("lusid/runs"),
    ] {
        let mode = fs::metadata(made).expect("read a directory").permissions();
        assert_eq!(mode.mode() & 0o777, 0o700, "{}", made.display());
    }
    // A build is no run of this machine's own.
    assert!(
        !project.has_records_dir(),
        "a build is among this machine's runs"
    );

    // Nothing of a record is in the root: of lusid's it holds the
    // entry's set, which the apply left, and nothing else.
    let lusid_s: Vec<String> = root
        .listing()
        .into_keys()
        .filter(|place| {
            place.contains("lusid") || place.ends_with("/runs") || place.contains("begin.lock")
        })
        .map(|place| format!("added: {place}"))
        .collect();
    assert_eq!(lusid_s, with_the_set(&[]));
}

#[test]
fn a_build_whose_record_cannot_be_kept_is_refused_by_name_with_the_root_as_it_was() {
    use std::os::unix::fs::DirBuilderExt;

    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));
    // A file stands where the directory of the entry's builds would.
    let builds = project.builds_of(MACHINE);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(
            builds
                .parent()
                .expect("an entry's builds are in a directory"),
        )
        .unwrap();
    fs::write(&builds, "no directory\n").unwrap();
    let before = root.listing();

    let named = root.arg();
    for verb in [&["preview"][..], &["apply", "-y"][..]] {
        let args = [&["--no-tui"], verb, &[MACHINE, "--root", &named]].concat();
        let run = project.lusid_as_root(&args);

        assert_eq!(run.code, Some(1), "{run}");
        assert!(
            run.stderr.contains("the record of a build"),
            "the refusal names the record: {run}"
        );
        assert!(run.stderr.contains(&builds.display().to_string()), "{run}");
        assert!(run.stderr.contains("XDG_STATE_HOME"), "{run}");
        assert_eq!(root.changed_since(&before), [] as [String; 0]);
    }
}

/// Answer one HTTP request on a port of this machine with `body`, and
/// give the URL to ask. A run inside a root has this machine's network.
fn serve_once(body: &'static str) -> String {
    use std::io::{Read, Write};

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listen on a port");
    let url = format!("http://{}/key.asc", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("take the request");
        let mut request = [0u8; 4096];
        let _ = stream.read(&mut request).expect("read the request");
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream
            .write_all(format!("{head}{body}").as_bytes())
            .expect("answer the request");
    });
    url
}

#[test]
fn an_item_that_stages_a_download_leaves_no_cache_of_lusid_s_in_the_root_nor_a_directory_made_to_hold_one()
 {
    const KEY: &str = "a key, as its publisher serves it\n";

    let root = ScratchRoot::new();
    // The worker's HTTP client is built over the root's CA certificates,
    // and refuses a root with none.
    let certificates = "/etc/ssl/certs/ca-certificates.crt";
    fs::create_dir_all(root.at("etc/ssl/certs")).unwrap();
    fs::copy(certificates, root.at(certificates))
        .expect("this machine holds its CA certificates where Debian keeps them");
    // As in Debian's image, where apt's own package made it.
    fs::create_dir_all(root.at("etc/apt/sources.list.d")).unwrap();
    let project = ScratchProject::new();
    let key_url = serve_once(KEY);
    // An `apt-repo` item downloads its key into the worker's cache, and
    // installs it from there.
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/apt-repo"
    id: "repo"
    params:
      name: "example"
      uris: ["http://deb.example.invalid/debian"]
      suites: ["stable"]
      components: ["main"]
      key_url: "{key_url}"
"#
    ));
    let before = root.listing();

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    let key = root.at("etc/apt/keyrings/example.asc");
    assert_eq!(fs::read_to_string(key).expect("read the key"), KEY, "{run}");
    // The root holds the item's own files and what holds them, and
    // nothing under root's home, where the worker's cache is on a live
    // machine.
    assert_eq!(
        root.changed_since(&before),
        with_the_set(&[
            "added: /etc/apt/keyrings",
            "added: /etc/apt/keyrings/example.asc",
            "added: /etc/apt/sources.list.d/example.sources",
        ]),
        "{run}"
    );
    assert!(!root.at(ScratchRoot::HOME).exists(), "{run}");
}

/// The set holds the digest of the key an apt repository's item
/// downloaded, read as the download ended, and a drop of the item holds
/// the key file to it. With both files as lusid wrote them a preview
/// says the removal of both. With the key file replaced since, an apply
/// leaves both and names the key file.
//
// The apply of the removal itself is not run here: a scratch root holds
// no `rm`.
#[test]
fn a_dropped_apt_repo_is_held_to_the_key_lusid_downloaded_and_left_whole_with_the_key_file_named_where_it_was_replaced()
 {
    use sha2::{Digest, Sha256};

    const KEY: &str = "a key, as its publisher serves it\n";
    const SOURCES: &str = "/etc/apt/sources.list.d/example.sources";
    const KEY_FILE: &str = "/etc/apt/keyrings/example.asc";

    let root = ScratchRoot::new();
    let certificates = "/etc/ssl/certs/ca-certificates.crt";
    fs::create_dir_all(root.at("etc/ssl/certs")).unwrap();
    fs::copy(certificates, root.at(certificates))
        .expect("this machine holds its CA certificates where Debian keeps them");
    fs::create_dir_all(root.at("etc/apt/sources.list.d")).unwrap();
    let project = ScratchProject::new();
    let key_url = serve_once(KEY);
    // The file stays in the plan, so the later runs drop the repository
    // alone and not everything lusid made.
    let kept = file_plan(MADE);
    project.write_plan(&format!(
        r#"{kept}  - module: "@resource/apt-repo"
    id: "repo"
    params:
      name: "example"
      uris: ["http://deb.example.invalid/debian"]
      suites: ["stable"]
      components: ["main"]
      key_url: "{key_url}"
"#
    ));

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    let set = fs::read_to_string(root.at("var/lib/lusid/sets/lusid-test.json"));
    let set: serde_json::Value =
        serde_json::from_str(&set.expect("read the set")).expect("the set is JSON");
    let entries = set["entries"].as_array().expect("the set's entries");
    let repo = entries
        .iter()
        .find(|entry| entry["key"] == "apt-repo:example")
        .expect("the repository's entry");
    let sha256: String = Sha256::digest(KEY.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        repo["key_file"],
        serde_json::json!({ "bytes": { "sha256": sha256, "len": KEY.len() } }),
        "{run}"
    );

    project.write_plan(&kept);
    let preview = project.lusid_as_root(&["--no-tui", "preview", MACHINE, "--root", &root.arg()]);
    assert_eq!(preview.code, Some(0), "{preview}");
    assert!(
        preview.to_string().contains(&format!(
            "AptRepo::Remove(name = example, paths = [{SOURCES}, {KEY_FILE}])"
        )),
        "{preview}"
    );

    fs::write(root.at(KEY_FILE), "another key, a person's\n").unwrap();
    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(
        run.to_string().contains(&format!(
            "since its key file, {KEY_FILE}, is not as lusid last wrote it"
        )),
        "{run}"
    );
    for file in [SOURCES, KEY_FILE] {
        assert!(root.at(file).exists(), "{file}: {run}");
    }
}

/// The three files that have to differ on every machine made from one
/// root, each as a path inside the root.
const OF_ONE_MACHINE: [&str; 3] = [
    "/etc/machine-id",
    "/var/lib/systemd/random-seed",
    "/var/lib/systemd/credential.secret",
];

/// A plan whose one script makes each of [`OF_ONE_MACHINE`] the root
/// does not hold, as a package's script does, and leaves a process behind
/// it, which is there still when the files are taken out.
fn plan_that_makes_the_three_files() -> String {
    let script = OF_ONE_MACHINE
        .map(|file| format!("(test -e {file} || echo made-by-the-run > {file})"))
        .join(" && ");
    format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/command"
    id: "script"
    params:
      status: "install"
      is_installed: "false"
      install: "mkdir -p /var/lib/systemd && {script} && cat {} > /var/lib/seen && (sleep 100000 > /dev/null 2>&1 &)"
"#,
        OF_ONE_MACHINE.join(" ")
    )
}

#[test]
fn each_of_the_three_files_of_one_machine_is_as_lusid_found_it_one_the_run_made_is_gone_and_one_the_root_held_is_unchanged()
 {
    let project = ScratchProject::new();
    project.write_plan(&plan_that_makes_the_three_files());

    // A root that holds none: the script makes each, and each is gone.
    let none = ScratchRoot::new();
    let run = apply_into(&project, &none);
    assert_eq!(run.code, Some(0), "{run}");
    let seen = fs::read_to_string(none.at("var/lib/seen")).expect("the script saw the files");
    assert_eq!(seen, "made-by-the-run\n".repeat(3), "{run}");
    for file in OF_ONE_MACHINE {
        assert!(!none.at(file).exists(), "{file} is left: {run}");
    }
    // The directory the script made is the plan's, and stays.
    assert!(none.at("var/lib/systemd").is_dir(), "{run}");

    // A root that holds each: all three are as they were, to the byte.
    let held = ScratchRoot::new();
    fs::create_dir(held.at("var/lib/systemd")).unwrap();
    for file in OF_ONE_MACHINE {
        fs::write(held.at(file), format!("the base root's {file}\n")).unwrap();
    }
    let before = held.listing();
    let run = apply_into(&project, &held);
    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        held.changed_since(&before),
        with_the_set(&["added: /var/lib/seen"]),
        "{run}"
    );
}

#[test]
fn a_file_of_one_machine_is_not_taken_out_through_a_link_the_run_made_which_leads_onto_this_machine()
 {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    // A directory of the test's machine, with a file where the root's
    // would be if the link to it were followed there.
    let on_this_machine = project.target();
    fs::create_dir(&on_this_machine).unwrap();
    fs::write(on_this_machine.join("random-seed"), "this machine's\n").unwrap();
    project.write_plan(&observing_plan().replace(
        "(sleep 100000 > /dev/null 2>&1 &)",
        &format!("ln -s {} /var/lib/systemd", on_this_machine.display()),
    ));

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        fs::read_to_string(on_this_machine.join("random-seed")).unwrap(),
        "this machine's\n",
        "{run}"
    );
    // The run says which places it left, at the default log level.
    assert!(
        run.stderr.contains(
            "one may be there still: /var/lib/systemd/random-seed \
             /var/lib/systemd/credential.secret"
        ),
        "{run}"
    );
}

#[test]
fn a_file_of_one_machine_is_not_taken_out_through_a_mount_the_run_made_which_leads_onto_this_machine()
 {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    // A directory of the test's machine, with a file where the root's
    // would be if the mount over it were followed there.
    let on_this_machine = project.target();
    fs::create_dir(&on_this_machine).unwrap();
    fs::write(on_this_machine.join("random-seed"), "this machine's\n").unwrap();
    // The operation reaches the directory through the root of the space's
    // first process, which is outside the root, and binds it over the
    // root's own.
    project.write_plan(&observing_plan().replace(
        "(sleep 100000 > /dev/null 2>&1 &)",
        &format!(
            "mkdir -p /var/lib/systemd && mount --bind /proc/1/root{} /var/lib/systemd",
            on_this_machine.display()
        ),
    ));

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        fs::read_to_string(on_this_machine.join("random-seed")).unwrap(),
        "this machine's\n",
        "{run}"
    );
    assert!(
        run.stderr.contains(
            "one may be there still: /etc/machine-id /var/lib/systemd/random-seed \
             /var/lib/systemd/credential.secret"
        ),
        "{run}"
    );
}

#[test]
fn what_lusid_made_and_the_files_of_one_machine_the_run_made_are_left_where_it_left_a_mount_on_the_holder_s_own_proc()
 {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    // The `/proc` of the space's first process is outside the root, and
    // the script reaches it through that process's root. A mount there
    // can hide a process the run left from the holder's look for one, so
    // any mount there is compared. `mount` would otherwise resolve
    // the place to the root's own `/proc/1`.
    project.write_plan(&plan_that_makes_the_three_files().replace(
        "(sleep 100000 > /dev/null 2>&1 &)",
        "mkdir /tmp/empty && mount --no-canonicalize --bind /tmp/empty /proc/1/root/proc/1",
    ));

    let run = apply_into(&project, &root);

    // The holder reaches the `policy-rc.d` it made through that `/proc`
    // too, so it leaves that file as well.
    assert_eq!(run.code, Some(0), "{run}");
    assert!(
        run.stderr.contains(
            "one may be there still: /usr/sbin/policy-rc.d /etc/machine-id \
             /var/lib/systemd/random-seed /var/lib/systemd/credential.secret"
        ),
        "{run}"
    );
    for file in ["/usr/sbin/policy-rc.d"].into_iter().chain(OF_ONE_MACHINE) {
        assert!(root.at(file).exists(), "{file} is gone: {run}");
    }
}

#[test]
fn what_lusid_made_is_left_and_no_file_of_this_machine_s_is_taken_out_where_the_run_covered_the_holder_s_own_proc()
 {
    let root = ScratchRoot::new();
    // A root with no resolver file: lusid makes one to bind over, as it
    // makes a `policy-rc.d`, and holds the directory of each open.
    fs::remove_file(root.at("etc/resolv.conf")).unwrap();
    let project = ScratchProject::new();
    // A directory of the test's machine, with a file of each name lusid
    // takes out of a directory it holds open.
    let on_this_machine = project.target();
    fs::create_dir(&on_this_machine).unwrap();
    for name in ["policy-rc.d", "resolv.conf"] {
        fs::write(on_this_machine.join(name), "this machine's\n").unwrap();
    }
    // The script makes a `/proc` of its own and binds it over the holder's,
    // reached through the root of the space's first process. There `self`
    // leads to a process whose descriptors 3 and 4, where the holder holds
    // those directories, lead to the directory of the test's machine, and
    // whose mounts are the holder's as the script found them. No process
    // shows there, so a look for one finds none.
    let fake = "/tmp/proc";
    let script = [
        format!("mkdir -p {fake}/me/fd"),
        format!("ln -s me {fake}/self"),
        format!("ln -s {} {fake}/me/fd/3", on_this_machine.display()),
        format!("ln -s {} {fake}/me/fd/4", on_this_machine.display()),
        format!("cat /proc/1/mountinfo > {fake}/me/mountinfo"),
        format!("mount --no-canonicalize --bind {fake} /proc/1/root/proc"),
    ]
    .join(" && ");
    project.write_plan(
        &plan_that_makes_the_three_files().replace("(sleep 100000 > /dev/null 2>&1 &)", &script),
    );

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    for name in ["policy-rc.d", "resolv.conf"] {
        assert_eq!(
            fs::read_to_string(on_this_machine.join(name)).unwrap_or_default(),
            "this machine's\n",
            "{name}: {run}"
        );
    }
    assert!(
        run.stderr.contains(
            "one may be there still: /usr/sbin/policy-rc.d /etc/resolv.conf /etc/machine-id \
             /var/lib/systemd/random-seed /var/lib/systemd/credential.secret"
        ),
        "{run}"
    );
    for file in ["/usr/sbin/policy-rc.d", "/etc/resolv.conf"]
        .into_iter()
        .chain(OF_ONE_MACHINE)
    {
        assert!(root.at(file).exists(), "{file} is gone: {run}");
    }
}

#[test]
fn a_policy_rc_d_and_a_resolver_file_the_root_held_are_as_they_were_and_not_named_where_the_run_left_a_mount_on_the_holder_s_own_proc()
 {
    let root = ScratchRoot::new();
    // A root with a file of its own at each place lusid binds over, so it
    // makes none there.
    fs::remove_file(root.at("etc/resolv.conf")).unwrap();
    let own = [
        ("/usr/sbin/policy-rc.d", "#!/bin/sh\nexit 0\n"),
        ("/etc/resolv.conf", "nameserver 192.0.2.1\n"),
    ];
    for (file, text) in own {
        fs::write(root.at(file), text).unwrap();
    }
    let project = ScratchProject::new();
    project.write_plan(&plan_that_makes_the_three_files().replace(
        "(sleep 100000 > /dev/null 2>&1 &)",
        "mkdir /tmp/empty && mount --no-canonicalize --bind /tmp/empty /proc/1/root/proc/1",
    ));

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(
        run.stderr.contains(
            "one may be there still: /etc/machine-id /var/lib/systemd/random-seed \
             /var/lib/systemd/credential.secret"
        ),
        "{run}"
    );
    for (file, text) in own {
        assert_eq!(fs::read_to_string(root.at(file)).unwrap(), text, "{run}");
    }
}

#[test]
fn the_files_of_one_machine_the_run_made_are_taken_out_where_this_machine_took_out_a_mount_of_its_own_meanwhile()
 {
    let root = ScratchRoot::new();
    let (made, go) = (root.fifo("made"), root.fifo("go"));
    let project = ScratchProject::new();
    // A mount of this machine's away from the root, as a container's is.
    let mounted = project.target();
    fs::create_dir(&mounted).unwrap();
    // The script makes the three files, says so, and goes on only once
    // the test has taken the mount out.
    project.write_plan(&plan_that_makes_the_three_files().replace(
        "(sleep 100000 > /dev/null 2>&1 &)",
        "echo made > /made && read gone < /go",
    ));
    let args = ["--no-tui", "apply", MACHINE, "--root", &root.arg(), "-y"];
    let lusid = project.start_as_root_with_a_mount_on(&mounted, &args);
    within_budget("the script to make the files", move || fs::read(made)).expect("read the FIFO");

    // As a container's directory is removed as it ends: the mount on it
    // goes from every space, the run's among them.
    fs::remove_dir(&mounted).expect("remove the mounted directory");
    within_budget("the script to read the FIFO", move || {
        fs::write(go, "gone\n")
    })
    .expect("write the FIFO");
    let run = wait_for(lusid);

    assert_eq!(run.code, Some(0), "{run}");
    assert!(!run.stderr.contains("may be there still"), "{run}");
    for file in OF_ONE_MACHINE {
        assert!(!root.at(file).exists(), "{file} is left: {run}");
    }
}

/// A plan whose one file is named for the hostname and the user it reads
/// as `system`.
const FACTS_PLAN: &str = r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "facts"
    params:
      state: "present"
      path: "/var/lib/" + system.hostname + "." + system.user.name
"#;

/// The tree a preview wrote on stdout as its stream: each node, with the
/// events that open and close the tree.
fn tree(run: &Run) -> Vec<String> {
    events(run)
        .into_iter()
        .filter(|event| {
            matches!(
                event,
                AppUpdate::ResourcesStart {}
                    | AppUpdate::ResourcesNode { .. }
                    | AppUpdate::ResourcesComplete {}
            )
        })
        .map(|event| serde_json::to_string(&event).expect("an event is JSON"))
        .collect()
}

#[test]
fn a_plan_in_a_root_reads_the_entry_s_hostname_and_user_and_gives_the_tree_its_other_way_gives() {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(FACTS_PLAN);
    let user = r#"user = { name = "deploy", home = "/srv/deploy", primary_group = "www-data" }"#;
    project.add_machine("image", "built-box", user);

    let run = project.lusid_as_root(&["--no-tui", "apply", "image", "--root", &root.arg(), "-y"]);

    assert_eq!(run.code, Some(0), "{run}");
    // The host-name space of the run holds this machine's hostname, and
    // the worker is root: the plan read neither.
    assert_ne!(Hostname::get().unwrap().to_string(), "built-box");
    assert!(root.at("var/lib/built-box.deploy").is_file(), "{run}");

    // The entry of this machine, read by the way its entry gives and
    // inside a root, is one tree. Inside a root of its own, which holds
    // no set: the two entries write one set's name, the plan names a
    // file by the entry's hostname, and a run that names nothing the
    // root's set records as made is refused.
    let root = ScratchRoot::new();
    let here = Hostname::get().unwrap().to_string();
    project.add_machine("here", &here, user);
    let local = project.lusid(&["preview", "here", "--json"]);
    assert_eq!(local.code, Some(0), "{local}");
    let in_root = project.lusid_as_root(&["preview", "here", "--root", &root.arg(), "--json"]);
    assert_eq!(in_root.code, Some(0), "{in_root}");
    assert!(!tree(&local).is_empty(), "{local}");
    assert_eq!(tree(&in_root), tree(&local));
}

#[test]
fn the_root_flag_builds_an_entry_with_a_remote_and_one_of_another_machine_with_none_alike() {
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));
    // Neither is reached: the host does not resolve, and the hostname is
    // no machine's here.
    project.add_machine(
        "with-remote",
        "web-a",
        r#"remote = { host = "web-a.invalid" }"#,
    );
    project.add_machine("with-none", "web-b", "");

    let mut ran = Vec::new();
    for machine in ["with-remote", "with-none"] {
        let root = ScratchRoot::new();
        let run =
            project.lusid_as_root(&["--no-tui", "apply", machine, "--root", &root.arg(), "-y"]);
        assert_eq!(run.code, Some(0), "{machine}: {run}");
        assert!(root.at(MADE).is_file(), "{machine}: {run}");
        let said: Vec<String> = run
            .stderr
            .lines()
            .filter(|line| !line.contains("-> begin") && !line.contains(&root.arg()))
            .map(str::to_owned)
            .collect();
        ran.push(said);
    }
    assert_eq!(ran[0], ran[1], "the two runs said the same");

    // Without the flag the entry with none is refused as another machine.
    let refused = project.lusid(&["--no-tui", "preview", "with-none"]);
    assert_eq!(refused.code, Some(1), "{refused}");
    assert!(refused.stderr.contains("is not this machine"), "{refused}");
}

#[test]
fn policy_rc_d_is_in_place_while_an_operation_runs_and_gone_after_and_the_root_s_own_is_as_it_was()
{
    // A root that holds none.
    let none = ScratchRoot::new();
    observe_in(&none);
    assert_eq!(observed(&none, "policy-rc.d"), "#!/bin/sh\nexit 101\n");
    assert_eq!(observed(&none, "policy-runs"), "0\n", "it can be run");
    assert_eq!(observed(&none, "policy-answers"), "101\n", "it forbids");
    assert!(!none.at("usr/sbin/policy-rc.d").exists(), "none is left");

    // A root that holds one of its own, which lets a service start.
    let own = ScratchRoot::new();
    let its_own = own.at("usr/sbin/policy-rc.d");
    fs::write(&its_own, "#!/bin/sh\nexit 0\n").unwrap();
    let before = own.listing();
    observe_in(&own);
    assert_eq!(observed(&own, "policy-answers"), "101\n", "lusid's forbids");
    assert_eq!(fs::read_to_string(&its_own).unwrap(), "#!/bin/sh\nexit 0\n");
    let changed = own.changed_since(&before);
    assert!(
        !changed.iter().any(|line| line.contains("/usr/sbin")),
        "{changed:?}"
    );
}

#[test]
fn a_root_of_another_os_than_the_entry_declares_is_refused_by_name_with_the_root_as_it_was() {
    let root = ScratchRoot::new();
    let another = "ID=arch\nNAME=\"Arch Linux\"\n";
    fs::write(root.at("etc/os-release"), another).unwrap();
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));
    let before = root.listing();

    let run = apply_into(&project, &root);

    // 2 is the worker's code for a machine it cannot run on.
    assert_eq!(run.code, Some(2), "{run}");
    assert!(run.stderr.contains("arch"), "the root's OS is named: {run}");
    assert!(run.stderr.contains("declares"), "{run}");
    assert_eq!(root.changed_since(&before), [] as [String; 0]);
}

#[test]
fn a_build_that_ends_as_a_plan_error_names_the_item_and_leaves_the_root_as_it_was() {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(&format!(
        r#"name: "scratch"
version: "0.1.0"

setup: (params, system) =>
  - module: "@resource/file"
    id: "made"
    params:
      state: "present"
      path: "{MADE}"
  - module: "@resource/secret"
    id: "token"
    params:
      name: "api_token"
      path: "/etc/api-token"
"#
    ));
    let before = root.listing();

    let run = apply_into(&project, &root);

    // 1 is the worker's code for a plan that is wrong.
    assert_eq!(run.code, Some(1), "{run}");
    let named = format!("cannot be applied to one: token in {PLAN_NAME} (file:/etc/api-token)");
    assert!(run.stderr.contains("run failed (plan)"), "{run}");
    assert!(run.stderr.contains(&named), "{run}");
    // No part of the plan was applied, and nothing of lusid's is left.
    assert_eq!(root.changed_since(&before), [] as [String; 0]);
}

#[test]
fn a_run_with_no_privilege_to_enter_a_root_is_refused_by_name_before_anything_is_staged() {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    project.write_plan(&file_plan(MADE));
    let before = root.listing();

    let named = root.arg();
    for verb in [&["preview"][..], &["apply", "-y"][..]] {
        let args = [&["--no-tui"], verb, &[MACHINE, "--root", &named]].concat();
        let run = project.lusid_as_no_root(&args);

        assert_eq!(run.code, Some(1), "{run}");
        assert!(
            run.stderr.contains("takes root's privileges"),
            "the refusal names the privilege: {run}"
        );
        assert!(run.stderr.contains("nothing was staged"), "{run}");
        assert_eq!(root.changed_since(&before), [] as [String; 0]);
        // No worker was written out for it either.
        assert_eq!(fs::read_dir(project.cache()).unwrap().count(), 0, "{run}");
    }
}

#[test]
fn a_lusid_that_a_signal_ends_ends_its_run_in_a_root_and_takes_out_what_it_made_there() {
    for signal in ["-HUP", "-INT"] {
        let root = ScratchRoot::new();
        let (started, ended) = (root.fifo("started"), root.fifo("ended"));
        let project = ScratchProject::new();
        // An operation that says it has started, and then leaves a process
        // that no signal of a terminal ends. The process opens a FIFO only
        // once it ignores those signals, so the open the test waits on
        // below says no signal the test sends can end it.
        project.write_plan(&observing_plan().replace(
            "(sleep 100000 > /dev/null 2>&1 &)",
            "echo started > /started && (trap '' HUP INT; exec sleep 100000 > /ended)",
        ));
        let before = root.listing();
        let args = ["--no-tui", "apply", MACHINE, "--root", &root.arg(), "-y"];
        let lusid = project.start_as_root(&args);
        within_budget("the operation to start", move || fs::read(started)).expect("read the FIFO");
        // The root has no `policy-rc.d` of its own, so lusid made a file
        // to bind its own over.
        assert!(root.at("usr/sbin/policy-rc.d").exists(), "{signal}");
        within_budget("the process the operation leaves", move || {
            fs::File::open(ended).expect("open the FIFO")
        });
        let holder_said = the_holder_s_stderr(&lusid);

        // As a terminal sends it: to the whole group `lusid` leads.
        let group = format!("-{}", lusid.id());
        let sent = std::process::Command::new("kill")
            .args([signal, "--", &group])
            .status()
            .expect("start kill");
        assert!(sent.success(), "{signal} was sent");
        let run = wait_for(lusid);
        assert_ne!(run.code, Some(0), "{signal}: {run}");

        // What holds the run's spaces ends after `lusid`, once it has ended
        // every process inside and taken out what it made.
        let said = within_budget("the holder to end", move || {
            use std::io::Read;

            let mut said = String::new();
            let mut holder_said = holder_said;
            holder_said
                .read_to_string(&mut said)
                .expect("read the holder's stderr");
            said
        });
        assert!(!said.contains("may be there still"), "{signal}: {said}");
        assert!(!root.at("usr/sbin/policy-rc.d").exists(), "{signal}");
        let left: Vec<String> = root
            .changed_since(&before)
            .into_iter()
            .filter(|line| !line.starts_with(&format!("added: {OBSERVED}")))
            .collect();
        // The apply had begun, so the entry's set is there. Its worker
        // was ended with every process of the run, and left nothing
        // beside the set: the writer's lock is on the directory.
        assert_eq!(left, with_the_set(&[]), "{signal}");
    }
}

#[test]
fn what_lusid_made_in_a_root_is_taken_out_where_a_run_turned_its_directory_into_a_link() {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    // A directory of the test's machine, with a file where lusid's would
    // be if the link to it were followed there.
    let on_this_machine = project.target();
    fs::create_dir(&on_this_machine).unwrap();
    fs::write(on_this_machine.join("policy-rc.d"), "this machine's\n").unwrap();
    // The operation moves `/usr/sbin` away and puts a link in its place,
    // which this machine's own path walk follows out of the root.
    project.write_plan(&observing_plan().replace(
        "(sleep 100000 > /dev/null 2>&1 &)",
        &format!(
            "mv /usr/sbin /usr/sbin-moved && ln -s {} /usr/sbin",
            on_this_machine.display()
        ),
    ));

    let run = apply_into(&project, &root);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        fs::read_to_string(on_this_machine.join("policy-rc.d")).unwrap(),
        "this machine's\n",
        "{run}"
    );
    // The file lusid made went with the directory, and is taken out there.
    assert!(root.at("usr/sbin-moved").is_dir(), "{run}");
    assert_eq!(fs::read_dir(root.at("usr/sbin-moved")).unwrap().count(), 0);
}

/// The directory the plan of the test below builds in, as a path inside
/// the root.
const BUILT: &str = "/var/lib/built";

/// A build into a root runs to its end. The plan writes a program into
/// the root and then probes a command through it, so the preview answers
/// unknown for the command. The apply held to that change set finds that
/// the command would change, which nothing approved. On a live machine
/// the run would ask, and with no terminal end as one that needs
/// approval, with exit 4. In a root it asks nobody: it applies the change
/// and the handler it fires, says in its stream that it did so with no
/// approval, and exits 0.
#[test]
fn a_build_into_a_root_held_to_a_change_set_applies_a_change_its_preview_could_not_know_and_exits_0()
 {
    let root = ScratchRoot::new();
    let project = ScratchProject::new();
    // The program exits 0 once the command has run. The root holds no
    // `dirname`, so it names the file by its whole path.
    project.write_source("tool", &format!("#!/bin/sh\ntest -e {BUILT}/installed\n"));
    let plan = program_then_command_plan(BUILT.as_ref(), &format!("{BUILT}/tool"));
    project.write_plan(&format!(
        r#"{plan}    on_change:
      - module: "@operation/command"
        params:
          command: "touch {BUILT}/fired"
"#
    ));

    let root_arg = root.arg();
    let preview = project.lusid_as_root(&["preview", MACHINE, "--root", &root_arg, "--json"]);
    assert_eq!(preview.code, Some(0), "{preview}");
    let unknown: Vec<String> = events(&preview)
        .iter()
        .filter_map(|event| match event {
            AppUpdate::ChangeSet(change_set) => Some(change_set.answers().to_vec()),
            _ => None,
        })
        .flatten()
        .filter(|answer| matches!(answer.answer, Answer::Unknown { .. }))
        .map(|answer| answer.atom.to_string())
        .collect();
    assert_eq!(unknown, ["command:check"], "{preview}");
    assert!(
        !root.at(BUILT).exists(),
        "a preview built in the root: {preview}"
    );
    let change_set = project.keep("preview.jsonl", &preview.stdout);
    let change_set = change_set.display().to_string();

    let args = [
        "apply",
        MACHINE,
        "--root",
        &root_arg,
        "--change-set",
        &change_set,
        "--json",
    ];
    let run = project.lusid_as_root(&args);

    assert_eq!(run.code, Some(0), "{run}");
    assert_eq!(
        ending(&run),
        RunEnding::Succeeded { had_changes: true },
        "{run}"
    );
    let events = events(&run);
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, AppUpdate::EpochReady { .. })),
        "a build asked: {run}"
    );
    let unapproved: Vec<(usize, Vec<String>, Vec<String>)> = events
        .iter()
        .filter_map(|event| match event {
            AppUpdate::UnknownsAppliedOffline {
                resource_epoch,
                summary,
            } => Some((
                *resource_epoch,
                summary
                    .change_labels
                    .iter()
                    .map(|label| label.atom.to_string())
                    .collect(),
                summary
                    .handlers
                    .iter()
                    .map(|handler| handler.item.to_string())
                    .collect(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        unapproved,
        [(
            3,
            vec!["command:check".to_owned()],
            vec!["check".to_owned()]
        )],
        "{run}"
    );
    // The change is applied in the root, with the handler it fires, and
    // nothing of it on this machine.
    assert!(root.at(BUILT).join("installed").is_file(), "{run}");
    assert!(root.at(BUILT).join("fired").is_file(), "{run}");
    assert!(
        !std::path::Path::new(BUILT).exists(),
        "the build wrote on this machine"
    );
}
