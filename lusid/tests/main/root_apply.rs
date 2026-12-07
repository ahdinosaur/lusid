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
    program_then_command_plan, wait_for, within_budget,
};

/// The file the plan of [`file_plan`] makes, as a path inside the root.
/// Nothing is at that path on the test's machine.
const MADE: &str = "/var/lib/made-by-the-plan";

/// The record of a run, the lock a run begins under, and the directories
/// made to hold them: what a build leaves in a root of lusid's own until
/// a build takes its record out too.
const RECORD: &str = "/var/lib/lusid";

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

/// The places `changed` holds that are not the run's record or what
/// holds it: what a run changed in a root beside its record.
fn beside_the_record(changed: Vec<String>) -> Vec<String> {
    let held_by = ["added: /var/lib/lusid", "added: /var/lib/lusid/runs"];
    changed
        .into_iter()
        .filter(|line| {
            !held_by.contains(&line.as_str())
                && !line.starts_with(&format!("added: {RECORD}/runs/"))
        })
        .collect()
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
        "lusid-apply\npolicy-rc.d\nproject\nresolv.conf\n"
    );
    let mounts = observed(&root, "mounts");
    for mount in ["tmpfs /run ", "proc /proc ", " /sys ", " /dev "] {
        assert!(mounts.contains(mount), "{mount:?} was mounted: {mounts}");
    }

    // After it, the root holds what the plan made and the run's record,
    // and nothing else: no worker, no plan, and nothing under a mount
    // point.
    let made: Vec<String> = beside_the_record(root.changed_since(&before))
        .into_iter()
        .filter(|line| !line.starts_with(&format!("added: {OBSERVED}")))
        .collect();
    assert_eq!(made, [] as [String; 0]);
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
            // The worker's own, for a machine that is not booted.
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
    // inside a root, is one tree.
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
    assert_eq!(
        beside_the_record(root.changed_since(&before)),
        [] as [String; 0]
    );
}

#[test]
fn an_apply_into_a_root_of_a_plan_that_holds_a_secret_is_a_plan_error_that_names_the_item() {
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
    // No part of the plan was applied.
    assert_eq!(
        beside_the_record(root.changed_since(&before)),
        [] as [String; 0]
    );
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
        // that no signal of a terminal ends, with a FIFO open to write: the
        // FIFO reads to its end once the run's process space is gone.
        project.write_plan(&observing_plan().replace(
            "(sleep 100000 > /dev/null 2>&1 &)",
            "echo started > /started && (trap '' HUP INT; exec sleep 100000) > /ended",
        ));
        let before = root.listing();
        let args = ["--no-tui", "apply", MACHINE, "--root", &root.arg(), "-y"];
        let lusid = project.start_as_root(&args);
        within_budget("the operation to start", move || fs::read(started)).expect("read the FIFO");
        // The root has no `policy-rc.d` of its own, so lusid made a file
        // to bind its own over.
        assert!(root.at("usr/sbin/policy-rc.d").exists(), "{signal}");
        let ended = within_budget("the process the operation leaves", move || {
            fs::File::open(ended).expect("open the FIFO")
        });

        // As a terminal sends it: to the whole group `lusid` leads.
        let group = format!("-{}", lusid.id());
        let sent = std::process::Command::new("kill")
            .args([signal, "--", &group])
            .status()
            .expect("start kill");
        assert!(sent.success(), "{signal} was sent");
        let run = wait_for(lusid);
        assert_ne!(run.code, Some(0), "{signal}: {run}");

        // What holds the run's spaces ends after `lusid`. It takes out
        // what it made, and its end is the end of every process inside.
        within_budget("the run's process space to end", move || {
            use std::io::Read;

            let mut ended = ended;
            ended.read_to_end(&mut Vec::new()).expect("read the FIFO")
        });
        assert!(!root.at("usr/sbin/policy-rc.d").exists(), "{signal}");
        let left: Vec<String> = beside_the_record(root.changed_since(&before))
            .into_iter()
            .filter(|line| !line.starts_with(&format!("added: {OBSERVED}")))
            .collect();
        assert_eq!(left, [] as [String; 0], "{signal}");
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
        .filter(|answer| matches!(answer.answer, Answer::Unknown {}))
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
