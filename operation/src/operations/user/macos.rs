//! The macOS case of a user's operations. A local account is a record of
//! the local directory node, `/Users/<name>` under `.`, and each step
//! below is one start of a tool Apple documents with a manual page:
//!
//! - dscl(1): `create record_path [key [val ...]]` ("Creates a record,
//!   property, or value"), and `delete path [key [val ...]]`. A node name
//!   that begins with a dot "specifies the local domain". "dscl will return
//!   -1 (255) on error."
//! - dseditgroup(8): `-o edit` with `-a <record> -t user <group>` adds a
//!   user to a group, and `-n .` names the local node.
//! - createhomedir(1): `-c` makes home directories for "local home paths
//!   only", and `-u` names one user.
//! - ps(1): `-A` lists every process, and `-o <keyword>=` prints a column
//!   with no header. The keywords are `ruid`, `uid`, `svuid`, `pid` and
//!   `comm`.
//! - launchctl(1): `bootout <domain-target>` takes a domain down, and
//!   `gui/<uid>` and `user/<uid>` are a user's two.
//!
//! The pages read are those of Xcode's set at
//! `https://keith.github.io/xcode-man-pages/`.
//!
//! `sysadminctl` is not used. It is what Apple's DTS names as the best there
//! is for a role account (Apple Developer Forums, thread 850021), with the
//! warning that records written at a lower layer may fail on another
//! macOS. But the same answer says it "doesn't even have a man page" and
//! offers no word on what it does, nix-darwin finds that it "still exits
//! with exit code 0 when there's an error", and nothing says what password
//! an account it makes without one has.
//!
//! Every function here is built on every system. None of the steps that
//! change an account was run on a Mac by an agent: each runs under `sudo`,
//! whose password there is a person's.

use std::{
    io,
    path::{Path, PathBuf},
};

use lusid_fs::LookupError;

use super::{Process, UserApplyError};

/// One start of a program: its name, then its arguments.
pub(super) type Step = Vec<String>;

/// The primary group of an account whose item names none: `staff`, the
/// group of every person's account on a Mac. `dscl` picks none.
pub(super) const DEFAULT_GROUP: &str = "staff";

/// The login shell of an account whose item names none: `dscl` picks none.
const DEFAULT_SHELL: &str = "/bin/zsh";

/// The home of the account `name` whose item names none: `dscl` picks none.
/// It is a path on a Mac, so it is put together as text, and never by the
/// rule of the system this is built for.
fn default_home(name: &str) -> PathBuf {
    PathBuf::from(format!("/Users/{name}"))
}

/// Whether `name` is one lusid writes into a record's path, for an account
/// and for a group: an ASCII letter or `_`, then letters, digits, `_`, `-`
/// and `.`. The rule is lusid's own and narrower than macOS's: a name is a
/// part of `/Users/<name>`, so a `/` in one would name another record.
pub fn is_record_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|char| char.is_ascii_alphanumeric() || matches!(char, '_' | '-' | '.'))
}

fn checked(name: &str) -> Result<&str, UserApplyError> {
    if is_record_name(name) {
        Ok(name)
    } else {
        Err(UserApplyError::NotARecordName {
            name: name.to_string(),
        })
    }
}

/// The record of the account `name` in the local node.
fn record(name: &str) -> Result<String, UserApplyError> {
    Ok(format!("/Users/{}", checked(name)?))
}

fn step(words: &[&str]) -> Step {
    words.iter().map(|word| word.to_string()).collect()
}

/// `dscl . -create <record> <key> <value>`: the property is made, or
/// written over.
fn set(record: &str, key: &str, value: &str) -> Step {
    step(&["dscl", ".", "-create", record, key, value])
}

/// `dseditgroup -o edit -n . -a <name> -t user <group>`: the account
/// joins a group of the local node.
fn join(name: &str, group: &str) -> Result<Step, UserApplyError> {
    Ok(step(&[
        "dseditgroup",
        "-o",
        "edit",
        "-n",
        ".",
        "-a",
        name,
        "-t",
        "user",
        checked(group)?,
    ]))
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// An account to make.
pub(super) struct Add<'a> {
    pub name: &'a str,
    pub uid: Option<u32>,
    /// The primary group's id, looked up from its name.
    pub gid: u32,
    pub append_groups: &'a [String],
    pub comment: Option<&'a str>,
    pub home: Option<&'a Path>,
    pub shell: Option<&'a str>,
    pub create_home: bool,
}

/// The steps that make an account, in order.
///
/// The record's `Password` is `*`, the mark a passwd entry holds where an
/// account has no password. Not verified on a Mac: that nothing signs in
/// to an account made so. It is written second, so that a record a failed
/// step leaves holds it.
// Note(cc): the steps are not one transaction. A step that fails leaves the
// record with what the steps before it wrote, and the next apply finds an
// account there and changes only what its item names: it then makes no home.
// nix-darwin's check of its own rights is a write of `NFSHomeDirectory`, so
// a run macOS has not let administer the computer may well stop at that
// step. The reference says to delete such a record by hand. Trigger: the
// first such account met on a Mac, which says whether the script is to take
// its own record back.
pub(super) fn add_steps(add: &Add<'_>) -> Result<Vec<Step>, UserApplyError> {
    let name = add.name;
    let record = record(name)?;
    let uid = add.uid.ok_or_else(|| UserApplyError::NeedsUid {
        name: name.to_string(),
    })?;
    let home = add
        .home
        .map(text)
        .unwrap_or_else(|| text(&default_home(name)));
    let mut steps = vec![
        step(&["dscl", ".", "-create", &record]),
        set(&record, "Password", "*"),
        set(&record, "UniqueID", &uid.to_string()),
        set(&record, "PrimaryGroupID", &add.gid.to_string()),
        set(&record, "NFSHomeDirectory", &home),
        set(&record, "UserShell", add.shell.unwrap_or(DEFAULT_SHELL)),
    ];
    if let Some(comment) = add.comment {
        steps.push(set(&record, "RealName", comment));
    }
    for group in add.append_groups {
        steps.push(join(name, group)?);
    }
    if add.create_home {
        steps.push(step(&["createhomedir", "-c", "-u", name]));
    }
    Ok(steps)
}

/// What to change of an account that is there.
pub(super) struct Modify<'a> {
    pub name: &'a str,
    pub uid: Option<u32>,
    /// The new primary group's id, looked up from its name.
    pub gid: Option<u32>,
    pub append_groups: &'a [String],
    pub comment: Option<&'a str>,
    pub home: Option<&'a Path>,
    pub shell: Option<&'a str>,
}

/// The steps that change an account. A new uid is refused: `dscl` would
/// write it into the record and leave every file of the account with the
/// old one. A new home is written into the record alone, and nothing is
/// moved, as on Linux.
pub(super) fn modify_steps(modify: &Modify<'_>) -> Result<Vec<Step>, UserApplyError> {
    let name = modify.name;
    let record = record(name)?;
    if let Some(uid) = modify.uid {
        return Err(UserApplyError::UidChangeOnMacos {
            name: name.to_string(),
            uid,
        });
    }
    let mut steps = Vec::new();
    if let Some(gid) = modify.gid {
        steps.push(set(&record, "PrimaryGroupID", &gid.to_string()));
    }
    for group in modify.append_groups {
        steps.push(join(name, group)?);
    }
    if let Some(comment) = modify.comment {
        steps.push(set(&record, "RealName", comment));
    }
    if let Some(home) = modify.home {
        steps.push(set(&record, "NFSHomeDirectory", &text(home)));
    }
    if let Some(shell) = modify.shell {
        steps.push(set(&record, "UserShell", shell));
    }
    Ok(steps)
}

/// The steps that remove an account: its home first, where the item asks,
/// so that a home that could not be removed leaves the account for the
/// next apply to find.
// Note(cc): `dscl . -delete` takes the record alone. The account's name
// stays in the member list of each group it was added to, so an account
// made later under the same name is in those groups. Trigger: a reading of
// which local groups name an account, taken on a Mac, which this would then
// take the name out of with `dseditgroup -d`.
pub(super) fn delete_steps(name: &str, home: Option<&Path>) -> Result<Vec<Step>, UserApplyError> {
    let record = record(name)?;
    let mut steps = Vec::new();
    if let Some(home) = home {
        steps.push(step(&["rm", "-rf", "--", &text(home)]));
    }
    steps.push(step(&["dscl", ".", "-delete", &record]));
    Ok(steps)
}

/// The id of the group `group`, from what a lookup of it said.
pub(super) fn gid_of(
    group: &str,
    lookup: Result<Option<u32>, LookupError>,
) -> Result<u32, UserApplyError> {
    let group = || group.to_string();
    lookup
        .map_err(|source| UserApplyError::LookupGroup {
            group: group(),
            source,
        })?
        .ok_or_else(|| UserApplyError::NoSuchGroup { group: group() })
}

/// The home to remove with the account `name`, from what a lookup of the
/// account said. An account that is gone has none: `dscl` then says so.
///
/// The removal is `rm -rf` as root, so a home is removed only where it is
/// plainly the account's own: one absolute spelling of a path whose last
/// part is the account's name, as `/Users/ada` is. Any other is refused: a
/// home such as `/var/empty` is one many accounts share.
pub(super) fn home_to_remove(
    name: &str,
    lookup: Result<Option<PathBuf>, LookupError>,
) -> Result<Option<PathBuf>, UserApplyError> {
    let Some(home) = lookup.map_err(|source| UserApplyError::LookupUser {
        name: name.to_string(),
        source,
    })?
    else {
        return Ok(None);
    };
    let removable = home
        .to_str()
        .is_some_and(|home| lusid_system::is_one_spelling(lusid_system::OsKind::Macos, home))
        && home.file_name().is_some_and(|last| last == name);
    if !removable {
        return Err(UserApplyError::HomeNotRemoved {
            name: name.to_string(),
            home: text(&home),
        });
    }
    Ok(Some(home))
}

fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// A `sh` script that takes each step in turn and stops at the first that
/// fails, with its exit. One script is one start under `sudo`.
pub(super) fn script_of(steps: &[Step]) -> String {
    let mut script = String::from("set -eu\n");
    for step in steps {
        let words: Vec<String> = step.iter().map(|word| quoted(word)).collect();
        script.push_str(&words.join(" "));
        script.push('\n');
    }
    script
}

/// The columns [`RUNNING`] and [`processes_listed`] ask `ps` for, each with
/// no header: the three uids `userdel` reads on Linux, then the pid.
const UIDS_AND_PID: [&str; 9] = [
    "-A", "-o", "ruid=", "-o", "uid=", "-o", "svuid=", "-o", "pid=",
];

/// The shell function that prints the pid of each process of the uid
/// `$uid`: one whose real, effective or saved uid it is.
pub(super) const RUNNING: &str = r#"
running() {
    listed=$(ps -A -o ruid= -o uid= -o svuid= -o pid=) || return 1
    echo "$listed" | while read -r real effective saved pid; do
        if [ "$real" = "$uid" ] || [ "$effective" = "$uid" ] || [ "$saved" = "$uid" ]; then
            echo "$pid"
        fi
    done
}
"#;

/// Ends what the account of the uid `$2` runs, and gives each step `$3`
/// seconds, as the Linux script does. The account's two launchd domains are
/// taken down first, since launchd starts a job of a domain that stands
/// again. A domain that is not there fails its `bootout`, which is not
/// read: what still runs is.
const END: &str = r#"
# Leaves in $pids what still runs once it is gone or the time is up.
wait_for_the_end() {
    waited=0
    while pids=$(running) || exit 1; [ -n "$pids" ] && [ "$waited" -lt "$within" ]; do
        sleep 1
        waited=$((waited + 1))
    done
}

launchctl bootout "gui/$uid" 2> /dev/null
launchctl bootout "user/$uid" 2> /dev/null

pids=$(running) || exit 1
[ -z "$pids" ] || kill -TERM $pids 2> /dev/null
wait_for_the_end
if [ -n "$pids" ]; then
    kill -KILL $pids 2> /dev/null
    wait_for_the_end
fi
[ -z "$pids" ] || exit 3
"#;

/// The script that ends an account's processes on macOS, with the arguments
/// of the Linux one: the name, the uid and the seconds.
pub(super) fn end_processes_script() -> String {
    format!("\nname=$1\nuid=$2\nwithin=$3\n{RUNNING}{END}")
}

/// The processes of `uid` in what `ps -A -o ruid= -o uid= -o svuid= -o pid=
/// -o comm=` printed: a line is three uids, a pid, then the command, which
/// may hold spaces. A line that does not read so is no process.
pub(super) fn processes_in_listing(listing: &str, uid: u32) -> Vec<Process> {
    let mut processes: Vec<Process> = listing
        .lines()
        .filter_map(|line| {
            let mut rest = line;
            let mut numbers = [0u32; 4];
            for number in &mut numbers {
                let word = rest.trim_start();
                let end = word.find(char::is_whitespace).unwrap_or(word.len());
                *number = word[..end].parse().ok()?;
                rest = &word[end..];
            }
            let [real, effective, saved, pid] = numbers;
            [real, effective, saved].contains(&uid).then(|| Process {
                pid,
                command: rest.trim().to_string(),
            })
        })
        .collect();
    processes.sort_by_key(|process| process.pid);
    processes
}

/// The processes the account of `uid` runs, as `ps` lists them.
pub(super) fn processes_listed(uid: u32) -> io::Result<Vec<Process>> {
    let output = std::process::Command::new("ps")
        .args(UIDS_AND_PID)
        .args(["-o", "comm="])
        .output()?;
    if !output.status.success() {
        return Err(io::Error::other(format!(
            "`ps` failed: {}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(processes_in_listing(
        &String::from_utf8_lossy(&output.stdout),
        uid,
    ))
}

#[cfg(test)]
mod tests {
    // Rests on a lookup's own error, `nix`'s errno, as the tests that use it do.
    #[cfg(unix)]
    use nix::errno::Errno;

    use super::*;

    fn lines(steps: &[Step]) -> Vec<String> {
        steps.iter().map(|step| step.join(" ")).collect()
    }

    fn ada() -> Add<'static> {
        Add {
            name: "ada",
            uid: Some(550),
            gid: 20,
            append_groups: &[],
            comment: None,
            home: None,
            shell: None,
            create_home: true,
        }
    }

    #[test]
    fn an_account_for_macos_is_made_by_dscl_with_no_password_then_joins_its_groups_and_gets_its_home()
     {
        // What the item leaves out is written all the same: dscl picks no
        // home and no shell.
        assert_eq!(
            lines(&add_steps(&ada()).expect("the steps")),
            [
                "dscl . -create /Users/ada",
                "dscl . -create /Users/ada Password *",
                "dscl . -create /Users/ada UniqueID 550",
                "dscl . -create /Users/ada PrimaryGroupID 20",
                "dscl . -create /Users/ada NFSHomeDirectory /Users/ada",
                "dscl . -create /Users/ada UserShell /bin/zsh",
                "createhomedir -c -u ada",
            ]
        );

        // An administrator is an account in the group `admin`.
        let groups = ["admin".to_string(), "_developer".to_string()];
        let whole = Add {
            append_groups: &groups,
            comment: Some("Ada Lovelace"),
            home: Some(Path::new("/Volumes/Data/ada")),
            shell: Some("/bin/bash"),
            create_home: false,
            ..ada()
        };
        let steps = add_steps(&whole).expect("the steps");
        assert_eq!(
            steps[4..],
            [
                step(&[
                    "dscl",
                    ".",
                    "-create",
                    "/Users/ada",
                    "NFSHomeDirectory",
                    "/Volumes/Data/ada"
                ]),
                step(&[
                    "dscl",
                    ".",
                    "-create",
                    "/Users/ada",
                    "UserShell",
                    "/bin/bash"
                ]),
                // One argument, spaces and all.
                step(&[
                    "dscl",
                    ".",
                    "-create",
                    "/Users/ada",
                    "RealName",
                    "Ada Lovelace"
                ]),
                step(&[
                    "dseditgroup",
                    "-o",
                    "edit",
                    "-n",
                    ".",
                    "-a",
                    "ada",
                    "-t",
                    "user",
                    "admin"
                ]),
                step(&[
                    "dseditgroup",
                    "-o",
                    "edit",
                    "-n",
                    ".",
                    "-a",
                    "ada",
                    "-t",
                    "user",
                    "_developer"
                ]),
            ]
        );
    }

    #[test]
    fn an_account_for_macos_with_no_uid_or_a_name_that_is_no_record_s_is_refused_by_name() {
        let refused = add_steps(&Add { uid: None, ..ada() });
        assert!(
            matches!(&refused, Err(UserApplyError::NeedsUid { name }) if name == "ada"),
            "{refused:?}"
        );
        for name in [
            "",
            "../Groups/admin",
            "a/b",
            "-ada",
            ".ada",
            "ada lovelace",
            "ada'",
        ] {
            assert!(!is_record_name(name), "{name}");
            let refused = add_steps(&Add { name, ..ada() });
            assert!(
                matches!(&refused, Err(UserApplyError::NotARecordName { .. })),
                "{name}: {refused:?}"
            );
            let refused = delete_steps(name, None);
            assert!(
                matches!(&refused, Err(UserApplyError::NotARecordName { .. })),
                "{name}: {refused:?}"
            );
        }
        for name in ["ada", "_www", "com.apple.access_ssh", "build-1"] {
            assert!(is_record_name(name), "{name}");
        }
        // A group's name is held to the same rule.
        let groups = ["-o".to_string()];
        let refused = add_steps(&Add {
            append_groups: &groups,
            ..ada()
        });
        assert!(
            matches!(&refused, Err(UserApplyError::NotARecordName { name }) if name == "-o"),
            "{refused:?}"
        );
    }

    #[test]
    fn an_account_for_macos_is_changed_by_dscl_one_property_at_a_time_and_a_new_uid_is_refused() {
        let nothing = Modify {
            name: "ada",
            uid: None,
            gid: None,
            append_groups: &[],
            comment: None,
            home: None,
            shell: None,
        };
        assert_eq!(
            modify_steps(&nothing).expect("the steps"),
            Vec::<Step>::new()
        );

        let groups = ["admin".to_string()];
        let whole = Modify {
            gid: Some(80),
            append_groups: &groups,
            comment: Some("Ada"),
            home: Some(Path::new("/Users/lovelace")),
            shell: Some("/bin/sh"),
            ..nothing
        };
        assert_eq!(
            lines(&modify_steps(&whole).expect("the steps")),
            [
                "dscl . -create /Users/ada PrimaryGroupID 80",
                "dseditgroup -o edit -n . -a ada -t user admin",
                "dscl . -create /Users/ada RealName Ada",
                "dscl . -create /Users/ada NFSHomeDirectory /Users/lovelace",
                "dscl . -create /Users/ada UserShell /bin/sh",
            ]
        );

        let refused = modify_steps(&Modify {
            uid: Some(551),
            ..whole
        });
        assert!(
            matches!(
                &refused,
                Err(UserApplyError::UidChangeOnMacos { name, uid: 551 }) if name == "ada"
            ),
            "{refused:?}"
        );
    }

    #[test]
    fn an_account_for_macos_is_removed_by_dscl_after_its_home_where_the_item_asks() {
        assert_eq!(
            lines(&delete_steps("ada", None).expect("the steps")),
            ["dscl . -delete /Users/ada"]
        );
        assert_eq!(
            lines(&delete_steps("ada", Some(Path::new("/Users/ada"))).expect("the steps")),
            ["rm -rf -- /Users/ada", "dscl . -delete /Users/ada"]
        );
    }

    // Rests on a lookup's own error, `nix`'s errno, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_home_removed_with_an_account_for_macos_is_never_the_root_or_a_path_of_two_spellings() {
        let home = |path: &str| home_to_remove("ada", Ok(Some(PathBuf::from(path))));
        assert_eq!(
            home("/Users/ada").expect("a home"),
            Some(PathBuf::from("/Users/ada"))
        );
        for path in [
            "/",
            "",
            "ada",
            "Users/ada",
            "/Users/../ada",
            "/Users/ada/..",
            "/Users//ada",
            "/Users/ada/",
            // A home that is not named for the account may be shared.
            "/var/empty",
            "/Users",
            "/Users/lovelace",
        ] {
            let refused = home(path);
            assert!(
                matches!(
                    &refused,
                    Err(UserApplyError::HomeNotRemoved { name, home }) if name == "ada" && home == path
                ),
                "{path}: {refused:?}"
            );
        }
        // An account that went since the probe has no home to remove.
        assert_eq!(home_to_remove("ada", Ok(None)).expect("no home"), None);
        let failed = home_to_remove("ada", Err(Errno::EIO));
        assert!(
            matches!(&failed, Err(UserApplyError::LookupUser { .. })),
            "{failed:?}"
        );
    }

    // Rests on a lookup's own error, `nix`'s errno, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_primary_group_of_an_account_for_macos_is_looked_up_and_one_that_is_not_there_is_refused()
    {
        assert_eq!(gid_of("staff", Ok(Some(20))).expect("a gid"), 20);
        let gone = gid_of("crew", Ok(None));
        assert!(
            matches!(&gone, Err(UserApplyError::NoSuchGroup { group }) if group == "crew"),
            "{gone:?}"
        );
        let failed = gid_of("crew", Err(Errno::EIO));
        assert!(
            matches!(&failed, Err(UserApplyError::LookupGroup { .. })),
            "{failed:?}"
        );
    }

    /// The script, run by this machine's `sh` over programs every system
    /// has: each word reaches its program as one argument, and nothing runs
    /// after the step that fails.
    // Rests on `sh`, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_script_of_the_steps_for_macos_hands_each_word_on_whole_and_stops_at_the_first_failure() {
        let steps = [
            step(&["printf", "%s\n", "it's a 'word'", "$HOME; *"]),
            step(&["sh", "-c", "exit 7"]),
            step(&["printf", "never"]),
        ];
        let output = std::process::Command::new("sh")
            .args(["-c", &script_of(&steps)])
            .output()
            .expect("sh starts");
        assert_eq!(
            String::from_utf8_lossy(&output.stdout),
            "it's a 'word'\n$HOME; *\n"
        );
        assert_eq!(output.status.code(), Some(7));
    }

    /// A listing written by form from ps(1): three uids, a pid and the
    /// command's path, which may hold spaces. `MAC_LISTING` is lines a
    /// Mac printed.
    const LISTING: &str = "    0     0     0     1 /sbin/launchd
  501   501   501   345 /System/Library/CoreServices/Finder.app/Contents/MacOS/Finder
  501   501   501   212 /Applications/Google Chrome.app/Contents/MacOS/Google Chrome
    0   502     0   400 /usr/bin/sudo
  503   503   502   401 /bin/sleep
  502     0     0   402 /usr/bin/login
";

    /// Lines of the listing as `ps` printed it on a Mac, macOS 26.6.2: the
    /// columns are right-aligned, and `ps` itself runs as root for a user.
    const MAC_LISTING: &str = "    0     0     0     1 /sbin/launchd
    0    88     0   167 /System/Library/PrivateFrameworks/SkyLight.framework/Resources/WindowServer
    0   501     0   169 /System/Library/CoreServices/loginwindow.app/Contents/MacOS/loginwindow
  200   200   200   373 /System/Library/CoreServices/Software Update.app/Contents/Resources/softwareupdated
  501     0     0 38838 ps
";

    #[test]
    fn the_processes_of_an_account_in_a_listing_a_mac_printed_are_read_with_their_commands() {
        let names = |uid| {
            processes_in_listing(MAC_LISTING, uid)
                .iter()
                .map(Process::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(501),
            [
                "169 (/System/Library/CoreServices/loginwindow.app/Contents/MacOS/loginwindow)",
                "38838 (ps)",
            ]
        );
        assert_eq!(
            names(200),
            [
                "373 (/System/Library/CoreServices/Software Update.app/Contents/Resources/softwareupdated)"
            ]
        );
        assert_eq!(names(88).len(), 1);
    }

    #[test]
    fn the_processes_of_an_account_in_a_ps_listing_are_those_of_its_real_effective_or_saved_uid() {
        let names = |uid| {
            processes_in_listing(LISTING, uid)
                .iter()
                .map(Process::to_string)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            names(501),
            [
                "212 (/Applications/Google Chrome.app/Contents/MacOS/Google Chrome)",
                "345 (/System/Library/CoreServices/Finder.app/Contents/MacOS/Finder)",
            ]
        );
        assert_eq!(
            names(502),
            [
                "400 (/usr/bin/sudo)",
                "401 (/bin/sleep)",
                "402 (/usr/bin/login)"
            ]
        );
        // A pid is no uid, and a line that is no process is passed over.
        assert_eq!(names(345), Vec::<String>::new());
        assert_eq!(processes_in_listing("UID PID COMM\n\n", 0), []);
    }

    /// The listing the probe and the operation read on macOS, made for
    /// real: this machine's `ps` takes the same words, and lists the test's
    /// own process under its own uid.
    // Rests on `ps` and a uid, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn this_machine_s_ps_lists_the_test_s_own_process() {
        let found = processes_listed(nix::unistd::getuid().as_raw()).expect("ps runs");
        assert!(
            found
                .iter()
                .any(|process| process.pid == std::process::id()),
            "{found:?}"
        );
    }

    /// The shell function the ending script counts with, run for real: it
    /// prints the pid of the shell that runs it, which is this user's.
    // Rests on `sh` and a uid, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_shell_function_that_lists_an_account_s_processes_prints_its_own_shell_s_pid() {
        let script = format!("uid=$1\n{RUNNING}\necho \"shell $$\"\nrunning\n");
        let uid = nix::unistd::getuid().as_raw().to_string();
        let output = std::process::Command::new("sh")
            .args(["-c", &script, "sh", &uid])
            .output()
            .expect("sh starts");
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8_lossy(&output.stdout);
        let mut lines = stdout.lines();
        let shell = lines
            .next()
            .and_then(|line| line.strip_prefix("shell "))
            .expect("the shell's pid");
        assert!(lines.any(|pid| pid == shell), "{stdout}");
    }

    // Rests on `sh`, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_script_that_ends_an_account_s_processes_on_macos_takes_its_launchd_domains_down_first() {
        let script = end_processes_script();
        let bootout = script.find("launchctl bootout \"gui/$uid\"").expect("gui");
        let user = script
            .find("launchctl bootout \"user/$uid\"")
            .expect("user");
        let kill = script.find("kill -TERM").expect("the kill");
        assert!(bootout < user && user < kill, "{script}");
        assert!(script.contains(&format!("|| exit {}\n", super::super::OUTLIVED)));
        // The function and the probe's listing ask `ps` for the same columns.
        assert!(RUNNING.contains(&format!("ps {}", UIDS_AND_PID.join(" "))));
        // `sh -n` reads the script and runs nothing of it.
        let read = std::process::Command::new("sh")
            .args(["-n", "-c", &script])
            .output()
            .expect("sh starts");
        assert!(read.status.success(), "{read:?}");
    }
}
