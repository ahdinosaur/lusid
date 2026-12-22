//! What a build of `lusid` holds, by the system it was built for.
//!
//! Every build holds the local mode: a run on the machine `lusid` runs on.
//! A build for Linux holds each other way in too ([`OtherWay`]): a machine
//! reached over SSH, a dev VM, and a root that is not booted. A build for
//! macOS or for Windows holds none of them, and links neither `lusid-ssh`
//! nor `lusid-vm`.
//!
//! A run is a worker's, which `lusid` starts on the machine it runs on,
//! and so is every read of a run's record. A build for Windows starts no
//! worker yet ([`starts_a_worker`]), so of the local mode it holds what
//! starts none. `docs/reference/cli.md`, "A build for Windows", lists
//! what it does with each command.
//!
//! Each choice here is a plain function of the system, built on every
//! system and tested for each, and [`OsKind::BUILT_FOR`] is the one a
//! build takes. What the build's target does beside it is leave code out:
//! the items that name `lusid-ssh`, `lusid-vm` or what Linux alone has are
//! under `cfg(target_os = "linux")`, the condition `lusid/Cargo.toml`
//! puts the two crates under. An item under it is reached only past
//! [`refuses`], so a build that leaves it out has refused by then.
//!
//! A build lists every command and every flag whatever it holds, so the
//! command line is read one way on every system and what a build does not
//! hold is never read as something else. Asked for, it is refused by name,
//! and `--help`, of `lusid` and of each of its commands, says in its last
//! lines what the build does not hold ([`command_line`]).

use clap::CommandFactory as _;

use lusid_system::{NoWindowsCase, OsKind};

use crate::Cli;
use crate::config::{ConfigError, OtherWay};

/// The ways in a build for `os` holds beside the local one, which every
/// build holds.
pub(crate) const fn other_ways(os: OsKind) -> &'static [OtherWay] {
    match os {
        OsKind::Linux => &[OtherWay::Remote, OtherWay::DevVm, OtherWay::Root],
        OsKind::Macos | OsKind::Windows => &[],
    }
}

/// Each command and each flag of `lusid` that takes another way than the
/// local one and does nothing else, as a person types it, with the ways
/// it takes. A build holds it where it holds one of those ways. An entry's
/// `remote` takes another way too, and is no word of the command line: a
/// build that holds no remote mode refuses the entry where its way is
/// picked.
const BY_ANOTHER_WAY: &[(&str, &[OtherWay])] = &[
    ("ssh", &[OtherWay::Remote, OtherWay::DevVm]),
    ("--dev", &[OtherWay::DevVm]),
    ("--root", &[OtherWay::Root]),
];

/// Each command of `lusid` that starts a worker whatever else it is
/// given, as a person types it. A build that starts no worker holds none
/// of them. `mcp` is not among them: its server starts, and each of its
/// tools that reaches a machine is refused as these commands are.
const BY_A_WORKER: &[&str] = &["preview", "apply", "runs"];

/// Whether a build for `os` holds `way`.
fn holds(os: OsKind, way: OtherWay) -> bool {
    other_ways(os).contains(&way)
}

/// Whether a build for `os` starts a worker on the machine it runs on,
/// which every run there and every read of a run's record is made by. A
/// build for Windows starts none until its slices build what a worker
/// rests on, and refuses by that piece's name.
pub(crate) fn starts_a_worker(os: OsKind) -> Result<(), NoWindowsCase> {
    match os {
        OsKind::Linux | OsKind::Macos => Ok(()),
        OsKind::Windows => Err(NoWindowsCase {
            piece: "a worker started on the machine lusid runs on",
        }),
    }
}

/// Refuse the local way for the machine `machine_id` names where a build
/// for `os` starts no worker, before anything is started. Called where
/// the way is picked, as [`refuses`] is: `way_in`, for every command and
/// every MCP tool that names a machine.
pub(crate) fn refuses_the_local_way(os: OsKind, machine_id: &str) -> Result<(), ConfigError> {
    starts_a_worker(os).map_err(|refused| ConfigError::NoWorkerInThisBuild {
        machine_id: machine_id.to_owned(),
        refused,
    })
}

/// The commands and the flags of `lusid` that take another way than the
/// local one and that a build for `os` does not hold, each as a person
/// types it.
fn not_held_for_its_way(os: OsKind) -> Vec<&'static str> {
    BY_ANOTHER_WAY
        .iter()
        .filter(|(_, ways)| !ways.iter().any(|way| holds(os, *way)))
        .map(|(named, _)| *named)
        .collect()
}

/// How a machine is reached by `way`, for a refusal to say.
pub(crate) fn reached(way: OtherWay) -> &'static str {
    match way {
        OtherWay::DevVm => "in its dev VM",
        OtherWay::Root => "as a root that is not booted",
        OtherWay::Remote => "over SSH, as an entry with a `remote` is",
    }
}

/// The system `os`, as prose names it.
fn named(os: OsKind) -> &'static str {
    match os {
        OsKind::Linux => "Linux",
        OsKind::Macos => "macOS",
        OsKind::Windows => "Windows",
    }
}

/// What a build for `os` that holds no other way says of itself, where
/// it refuses one.
pub(crate) fn holds_the_local_mode_alone(os: OsKind) -> String {
    let os = named(os);
    format!(
        "it was built for {os}, and a build for {os} holds the local mode alone, a run on the \
         machine lusid runs on, under an entry with no `remote`. A build for Linux reaches a \
         machine every way"
    )
}

/// Refuse `way` for the machine `machine_id` names where a build for `os`
/// does not hold it, before the way is taken. Called where each way is
/// picked: `way_in` for every command and every MCP tool that names a
/// machine, the read of a root, and the MCP tool that rehearses, which
/// picks the dev VM's way by no `way_in`.
pub(crate) fn refuses(os: OsKind, machine_id: &str, way: OtherWay) -> Result<(), ConfigError> {
    match holds(os, way) {
        true => Ok(()),
        false => Err(ConfigError::NotInThisBuild {
            machine_id: machine_id.to_owned(),
            way,
            os,
        }),
    }
}

/// A command of `lusid` that a build does not hold was given.
#[derive(thiserror::Error, Debug, Clone, PartialEq, Eq)]
#[error(
    "`lusid {command}` is not in this build of lusid: {}",
    holds_the_local_mode_alone(*os)
)]
pub struct CommandNotHeld {
    pub command: &'static str,
    pub os: OsKind,
}

/// Refuse `command`, one that takes another way and does nothing else,
/// where a build for `os` does not hold it: before its machine is looked
/// up, so that it is refused as itself whatever the entry holds.
pub(crate) fn refuses_command(os: OsKind, command: &'static str) -> Result<(), CommandNotHeld> {
    match not_held_for_its_way(os).contains(&command) {
        true => Err(CommandNotHeld { command, os }),
        false => Ok(()),
    }
}

/// The command line of a build for `os`: the one every build reads, and
/// for a build that does not hold all of it, the last lines of `--help`
/// that say what it refuses, on `lusid` and on each of its commands.
pub(crate) fn command_line(os: OsKind) -> clap::Command {
    let command = Cli::command();
    let last: Vec<String> = [
        says_of_its_ways(os),
        says_of_its_worker(os),
        says_of_secrets_edit(os),
    ]
    .into_iter()
    .flatten()
    .collect();
    if last.is_empty() {
        return command;
    }
    closing_with(command, &last.join(" "))
}

/// `named`, each in backticks, as a list in a sentence.
fn in_backticks(named: &[&str]) -> String {
    let listed: Vec<_> = named.iter().map(|named| format!("`{named}`")).collect();
    listed.join(", ")
}

/// What the help of a build for `os` says of the ways in it does not
/// hold, and `None` for a build that holds each.
fn says_of_its_ways(os: OsKind) -> Option<String> {
    let not_held = not_held_for_its_way(os);
    if not_held.is_empty() {
        return None;
    }
    Some(format!(
        "This build of lusid does not hold {}, nor a machine whose entry has a `remote`, and \
         refuses each by name: {}.",
        in_backticks(&not_held),
        holds_the_local_mode_alone(os)
    ))
}

/// What the help of a build for `os` says of the commands that start a
/// worker, and `None` for a build that starts one.
fn says_of_its_worker(os: OsKind) -> Option<String> {
    let refused = starts_a_worker(os).err()?;
    Some(format!(
        "This build of lusid starts no worker yet, so it refuses {} and each tool of `mcp` that \
         reaches a machine, by name: {refused}. `check` reads a plan with no worker.",
        in_backticks(BY_A_WORKER)
    ))
}

/// What the help of a build for `os` says of `secrets edit`, and `None`
/// for a build that holds it. The command opens the plaintext in a file
/// only its user reads, which `lusid-secrets` has no Windows case of, and
/// refuses there in these words.
fn says_of_secrets_edit(os: OsKind) -> Option<String> {
    match os {
        OsKind::Linux | OsKind::Macos => None,
        OsKind::Windows => Some(format!(
            "It refuses `secrets edit` by name too: {}.",
            lusid_secrets::cli::CliError::NoPrivateTmpfileOnWindows
        )),
    }
}

/// `command` and each command under it, with `last` as the last lines of
/// its help. clap hands a command's own last lines to none under it.
fn closing_with(command: clap::Command, last: &str) -> clap::Command {
    let under: Vec<String> = command
        .get_subcommands()
        .map(|sub| sub.get_name().to_owned())
        .collect();
    under
        .into_iter()
        .fold(command.after_help(last.to_owned()), |command, name| {
            command.mut_subcommand(name, |sub| closing_with(sub, last))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every command and every flag `command` lists, each as a person
    /// types it, its subcommands' among them.
    fn listed(command: &clap::Command, found: &mut Vec<String>) {
        for flag in command.get_arguments().filter_map(|arg| arg.get_long()) {
            found.push(format!("--{flag}"));
        }
        for sub in command.get_subcommands() {
            found.push(sub.get_name().to_owned());
            listed(sub, found);
        }
    }

    /// Holds `command` and each command under it to `last` as the last
    /// lines of its help.
    fn each_closes_with(command: &clap::Command, last: &str) {
        let own = command.get_after_help().map(ToString::to_string);
        assert_eq!(own.as_deref(), Some(last), "{}", command.get_name());
        for sub in command.get_subcommands() {
            each_closes_with(sub, last);
        }
    }

    /// The commands and the flags of `lusid` a build for `os` does not
    /// hold whatever they are given, each as a person types it: those of
    /// a way it does not hold, then those that start a worker where it
    /// starts none.
    fn not_held(os: OsKind) -> Vec<&'static str> {
        let mut not_held = not_held_for_its_way(os);
        if starts_a_worker(os).is_err() {
            not_held.extend(BY_A_WORKER);
        }
        not_held
    }

    /// The commands and the flags a build for `os` holds: all its command
    /// line lists, less what it does not hold.
    fn held(os: OsKind) -> Vec<String> {
        let mut found = Vec::new();
        listed(&command_line(os), &mut found);
        found.sort();
        found.dedup();
        let not_held = not_held(os);
        found.retain(|named| !not_held.contains(&named.as_str()));
        found
    }

    #[test]
    fn a_build_for_linux_holds_every_command_and_flag_and_a_build_for_macos_refuses_by_name_each_it_does_not_hold()
     {
        // Linux: every way in, so nothing of the command line is left out
        // and nothing is refused.
        assert_eq!(
            other_ways(OsKind::Linux),
            [OtherWay::Remote, OtherWay::DevVm, OtherWay::Root]
        );
        assert_eq!(not_held(OsKind::Linux), Vec::<&str>::new());
        let linux = held(OsKind::Linux);
        for named in ["ssh", "--dev", "--root", "apply", "preview", "check", "mcp"] {
            assert!(linux.contains(&named.to_owned()), "{named}: {linux:?}");
        }
        for way in [OtherWay::Remote, OtherWay::DevVm, OtherWay::Root] {
            assert!(refuses(OsKind::Linux, "web", way).is_ok(), "{way:?}");
        }
        assert_eq!(refuses_command(OsKind::Linux, "ssh"), Ok(()));
        assert_eq!(command_line(OsKind::Linux).get_after_help(), None);

        // macOS: the local mode alone. What it does not hold is still
        // read, and is refused by name.
        assert_eq!(other_ways(OsKind::Macos), []);
        assert_eq!(not_held(OsKind::Macos), ["ssh", "--dev", "--root"]);
        let mac = held(OsKind::Macos);
        let less: Vec<_> = linux.iter().filter(|named| !mac.contains(named)).collect();
        assert_eq!(less, ["--dev", "--root", "ssh"]);
        for (way, by) in [
            (OtherWay::Remote, "over SSH, as an entry with a `remote` is"),
            (OtherWay::DevVm, "in its dev VM"),
            (OtherWay::Root, "as a root that is not booted"),
        ] {
            let refused = refuses(OsKind::Macos, "web", way).unwrap_err();
            assert!(
                matches!(&refused, ConfigError::NotInThisBuild { machine_id, way: named, os }
                    if machine_id == "web" && *named == way && *os == OsKind::Macos),
                "{refused:?}"
            );
            let said = refused.to_string();
            let start = format!(
                "machine \"web\" would be reached {by}, which this build of lusid does not \
                 hold: it was built for macOS, and a build for macOS holds the local mode alone"
            );
            assert!(said.starts_with(&start), "{said}");
        }
        let refused = refuses_command(OsKind::Macos, "ssh").unwrap_err();
        assert!(
            refused
                .to_string()
                .starts_with("`lusid ssh` is not in this build of lusid: it was built for macOS"),
            "{refused}"
        );
        // A command the build holds is not refused as one it does not.
        assert_eq!(refuses_command(OsKind::Macos, "apply"), Ok(()));

        // The command line reads the same words on both, so nothing a
        // Mac's build does not hold is read as something else, and its
        // help says what it refuses.
        let (mut on_linux, mut on_mac) = (Vec::new(), Vec::new());
        listed(&command_line(OsKind::Linux), &mut on_linux);
        listed(&command_line(OsKind::Macos), &mut on_mac);
        assert_eq!(on_linux, on_mac);
        let last = command_line(OsKind::Macos)
            .get_after_help()
            .expect("a Mac's help says what it does not hold")
            .to_string();
        assert!(
            last.starts_with(
                "This build of lusid does not hold `ssh`, `--dev`, `--root`, nor a machine \
                 whose entry has a `remote`, and refuses each by name: it was built for macOS"
            ),
            "{last}"
        );
        // The help of each command says it too, the ones under a command
        // among them: clap hands those words down to none.
        each_closes_with(&command_line(OsKind::Macos), &last);
    }

    /// A build for Windows holds no other way in, as a Mac's, and says
    /// so in its own name. It starts no worker yet either, so of the
    /// local mode it holds what starts none, and its help says both.
    #[test]
    fn a_build_for_windows_holds_no_other_way_in_and_starts_no_worker_and_refuses_by_name_each_command_it_does_not_hold()
     {
        let windows = OsKind::Windows;
        assert_eq!(other_ways(windows), []);
        assert_eq!(
            not_held(windows),
            ["ssh", "--dev", "--root", "preview", "apply", "runs"]
        );
        // What it holds is what a Mac's build holds, less each command
        // that starts a worker.
        let less: Vec<String> = held(OsKind::Macos)
            .into_iter()
            .filter(|named| !held(windows).contains(named))
            .collect();
        assert_eq!(less, ["apply", "preview", "runs"]);
        for named in ["check", "machines", "secrets", "mcp"] {
            assert!(held(windows).contains(&named.to_owned()), "{named}");
        }

        // A worker is refused by its piece's name where the local way is
        // picked, and a build for Linux or macOS starts one.
        for os in [OsKind::Linux, OsKind::Macos] {
            assert_eq!(starts_a_worker(os), Ok(()), "{os}");
            assert!(refuses_the_local_way(os, "desk").is_ok(), "{os}");
            assert_eq!(says_of_its_worker(os), None, "{os}");
        }
        let no_worker = "lusid has no Windows case of a worker started on the machine lusid runs \
                         on yet";
        assert_eq!(starts_a_worker(windows).unwrap_err().to_string(), no_worker);
        let refused = refuses_the_local_way(windows, "desk").unwrap_err();
        assert!(
            matches!(&refused, ConfigError::NoWorkerInThisBuild { machine_id, .. }
                if machine_id == "desk"),
            "{refused:?}"
        );
        assert!(refused.to_string().contains(no_worker), "{refused}");

        for (way, by) in [
            (OtherWay::Remote, "over SSH, as an entry with a `remote` is"),
            (OtherWay::DevVm, "in its dev VM"),
            (OtherWay::Root, "as a root that is not booted"),
        ] {
            assert!(!holds(windows, way), "{way:?}");
            let refused = refuses(windows, "desk", way).unwrap_err();
            assert!(
                matches!(&refused, ConfigError::NotInThisBuild { machine_id, way: named, os }
                    if machine_id == "desk" && *named == way && *os == windows),
                "{refused:?}"
            );
            let said = refused.to_string();
            let start = format!(
                "machine \"desk\" would be reached {by}, which this build of lusid does not \
                 hold: it was built for Windows, and a build for Windows holds the local mode \
                 alone"
            );
            assert!(said.starts_with(&start), "{said}");
        }
        let refused = refuses_command(windows, "ssh").unwrap_err();
        assert!(
            refused
                .to_string()
                .starts_with("`lusid ssh` is not in this build of lusid: it was built for Windows"),
            "{refused}"
        );
        assert_eq!(refuses_command(windows, "apply"), Ok(()));

        // Its command line reads the words every build reads, and its
        // help says what it refuses.
        let (mut on_linux, mut on_windows) = (Vec::new(), Vec::new());
        listed(&command_line(OsKind::Linux), &mut on_linux);
        listed(&command_line(windows), &mut on_windows);
        assert_eq!(on_linux, on_windows);
        let last = command_line(windows)
            .get_after_help()
            .expect("its help says what it does not hold")
            .to_string();
        assert!(
            last.starts_with(
                "This build of lusid does not hold `ssh`, `--dev`, `--root`, nor a machine \
                 whose entry has a `remote`, and refuses each by name: it was built for Windows"
            ),
            "{last}"
        );
        let of_its_worker = format!(
            "This build of lusid starts no worker yet, so it refuses `preview`, `apply`, `runs` \
             and each tool of `mcp` that reaches a machine, by name: {no_worker}. `check` reads \
             a plan with no worker."
        );
        assert!(last.contains(&of_its_worker), "{last}");
        assert!(
            last.ends_with(
                "It refuses `secrets edit` by name too: lusid has no Windows case of a \
                 temporary file that its user alone reads yet."
            ),
            "{last}"
        );
        for os in [OsKind::Linux, OsKind::Macos] {
            assert_eq!(says_of_secrets_edit(os), None, "{os}");
        }
        // A build that starts a worker says nothing of one.
        let mac_s = command_line(OsKind::Macos)
            .get_after_help()
            .unwrap()
            .to_string();
        assert!(!mac_s.contains("worker"), "{mac_s}");
        // The help of each command says it too.
        each_closes_with(&command_line(windows), &last);
    }

    #[test]
    fn what_a_build_for_macos_holds_names_no_command_and_no_flag_of_the_remote_mode_the_dev_vm_or_a_root()
     {
        let mac = held(OsKind::Macos);
        // Each word of the command line that takes another way, read off
        // the command line itself: the command that opens a shell over
        // SSH, and each flag that names a dev VM or a root.
        let mut every = Vec::new();
        listed(&command_line(OsKind::Linux), &mut every);
        let of_another_way: Vec<_> = every
            .iter()
            .filter(|named| ["ssh", "--dev", "--root"].contains(&named.as_str()))
            .collect();
        assert_eq!(
            of_another_way.len(),
            // `ssh` once, `--dev` on the four commands that name a
            // machine, `--root` on the two that run a plan.
            1 + 4 + 2,
            "{of_another_way:?}"
        );
        for named in of_another_way {
            assert!(!mac.contains(named), "{named} is held: {mac:?}");
        }
        // No way but the local one is the build's, so no entry's
        // `remote` is either.
        for way in [OtherWay::Remote, OtherWay::DevVm, OtherWay::Root] {
            assert!(!holds(OsKind::Macos, way), "{way:?}");
        }
        // What is left is the local mode's: the commands that run a plan
        // on this machine or read the project.
        for named in [
            "apply", "preview", "runs", "check", "machines", "secrets", "mcp",
        ] {
            assert!(mac.contains(&named.to_owned()), "{named}: {mac:?}");
        }
    }
}
