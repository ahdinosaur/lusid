//! The way into a root: a directory that holds a root file system no
//! machine is booted from, which `--root <DIR>` names. The worker runs
//! inside it, as root, and is told it is offline.
//!
//! [`Entered`] is the root entered: a holder process in mount, process
//! and host-name spaces of its own, which mounts what a worker needs over
//! the root and holds the spaces open until `lusid` lets it go. Every
//! mount is in those spaces alone, so each is gone with them, and so is
//! every process started inside. [`RootWay`] stages the worker and the
//! plan there, under the root's own `/run`, which is a file system in
//! memory for the run: nothing it stages is written to the root's disk.
//!
//! Entering takes root's privileges, which `lusid` does not raise:
//! [`Root::checked`] refuses a run that has none, before anything is
//! staged.
//!
//! After a build the root holds what the plan's operations made and
//! nothing `lusid` brought. The worker's state directory, where it keeps
//! the run's record, is a directory of this machine's, bound onto the
//! run's `/run` ([`builds_state_dir`]), and its cache is on that `/run`
//! too. The holder takes out what it made to bind over, and each of three
//! files a machine has to have of its own where the run made it
//! ([`HOLDER`]).

use std::{
    borrow::Cow,
    collections::VecDeque,
    ffi::OsString,
    path::{Component, Path, PathBuf},
    process::Stdio,
};

use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, BufReader};
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout};

use lusid_apply::RecordError;
use lusid_cmd::Command;
use lusid_ctx::{Paths, PathsError};
use lusid_ssh::SshVolume;

use crate::config::{Config, MachineConfig};
use crate::reach::{
    CHANGE_SET_FILE, Job, Mode, Ran, Session, Way, Worker, WorkerCommand, run_worker,
};
use crate::tui::{PassedTo, Screen};
use crate::worker::WorkerEnd;
use crate::{AppError, Renderer, TuiError, check, embedded, stage};

/// Why a root is not entered, or what went wrong inside one.
#[derive(Error, Debug)]
pub enum RootError {
    /// `--root` names no directory that can be read.
    #[error("--root names {}, which is no directory lusid can read: {source}", root.display())]
    NotADirectory {
        root: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// `--root` names the root of the machine `lusid` runs on.
    #[error(
        "--root names /, the root this machine is booted from: a root that is entered is one \
         no machine is booted from. Apply to this machine without --root"
    )]
    Booted,

    /// A directory the run mounts over is not one in the root.
    #[error(
        "the root {} holds no directory {place}, which a run inside it mounts over: it is no \
         root file system lusid can enter",
        root.display()
    )]
    NoMountPoint { root: PathBuf, place: &'static str },

    /// `lusid` is not root, so it can make no mount and enter no root.
    #[error(
        "entering the root {} takes root's privileges, and lusid runs as the user id {uid}: \
         nothing was staged. Run lusid as root, as under `sudo`, or as root in a user \
         namespace, as under `unshare --user --map-root-user --map-auto`, with \
         XDG_STATE_HOME set to a directory of yours, where the build's record is kept",
        root.display()
    )]
    NotRoot { root: PathBuf, uid: u32 },

    /// Where `lusid` keeps its state on this machine cannot be read from
    /// the environment, so a build's record has no place.
    #[error("the record of a build of {machine} has no place on this machine: {source}")]
    NoStateDir {
        machine: String,
        #[source]
        source: PathsError,
    },

    /// The directory of this machine that the record of a build is kept
    /// in cannot be made, or is not the user's alone. Root's is under
    /// `/var/lib/lusid`, which a user who is root only in a user
    /// namespace cannot write.
    #[error(
        "the record of a build of {machine} cannot be kept on this machine, so nothing was \
         staged: {source}. A build's record is kept under lusid's state directory, which is \
         /var/lib/lusid for root: where lusid is root in a user namespace, set XDG_STATE_HOME \
         to a directory of yours"
    )]
    BuildRecord {
        machine: String,
        #[source]
        source: RecordError,
    },

    /// The root's user database could not be read.
    #[error("the user database of the root, {}, could not be read: {source}", path.display())]
    ReadUsers {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// The root's user database gives root no home, so the worker would
    /// have none.
    #[error(
        "the user database of the root, {}, holds no user with the id 0 and a home that is \
         an absolute path, so the worker has no HOME there",
        path.display()
    )]
    NoHomeOfRoot { path: PathBuf },

    /// A file the run brings would land under a directory the run mounts
    /// this machine's own file system over.
    #[error(
        "{path} in the root {} leads to {}, under a directory a run mounts this machine's \
         own file system over: lusid writes nothing there",
        root.display(),
        place.display()
    )]
    UnderAMount {
        root: PathBuf,
        path: &'static str,
        place: PathBuf,
    },

    /// A path in the root leads through more symlinks than a path may.
    #[error("{path} in the root {} leads through too many symlinks", root.display())]
    TooManyLinks { root: PathBuf, path: String },

    /// The holder could not be started, or did not enter the root.
    #[error("the root {} was not entered: {why}", root.display())]
    Enter { root: PathBuf, why: String },

    /// A file could not be staged in the root.
    #[error("{} could not be staged in the root: {source}", place.display())]
    Stage {
        place: PathBuf,
        #[source]
        source: std::io::Error,
    },

    /// A command could not be started inside the root.
    #[error("no command could be started inside the root {}: {source}", root.display())]
    Start {
        root: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

/// The directories of a root that a run mounts over.
const MOUNT_POINTS: [&str; 4] = ["run", "proc", "sys", "dev"];

/// How many symlinks a path in a root may lead through, as Linux has it
/// for a path of its own (`path_resolution(7)`).
const LINKS_AT_MOST: usize = 40;

/// The `PATH` a worker inside a root is given: Debian's for root
/// (`/etc/login.defs`, `ENV_SUPATH`), and never the builder's own.
const PATH_IN_A_ROOT: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Lusid's own directory inside an entered root, on the `/run` of the
/// run: the worker, the plan and the change set are staged here, and it
/// is gone with the run's spaces.
const BROUGHT: &str = "/run/lusid";

/// The state home the worker inside a root is handed, as
/// `XDG_STATE_HOME`: under [`BROUGHT`]. The worker's own directory in it,
/// `lusid`, is this machine's directory for the entry's builds
/// ([`builds_state_dir`]), which the holder binds there. So the run's
/// record is written on this machine's disk, and never in the root.
const STATE_HOME: &str = "/run/lusid/state";

/// The cache home the worker inside a root is handed, as
/// `XDG_CACHE_HOME`: under [`BROUGHT`], so what an operation stages there
/// is in memory, and gone with the run.
const CACHE_HOME: &str = "/run/lusid/cache";

/// The directory of this machine that the worker of a build of the entry
/// `machine` keeps its state in, made and checked: `builds/<machine>/lusid`
/// under the state directory of the user `lusid` runs as, where `lusid`
/// is the worker's own name in a state home. The run's record is in
/// `runs` there, which the worker makes.
///
/// Each of the three directories is made for this user alone, and one
/// that was there and is not a directory of this user's alone is refused,
/// as the worker refuses its records' directory.
fn builds_state_dir(machine: &str) -> Result<PathBuf, RootError> {
    let paths = Paths::create().map_err(|source| RootError::NoStateDir {
        machine: machine.to_owned(),
        source,
    })?;
    builds_state_dir_in(paths.state_dir(), machine)
}

/// As [`builds_state_dir`], under the state directory `state`.
fn builds_state_dir_in(state: &Path, machine: &str) -> Result<PathBuf, RootError> {
    let builds = state.join("builds");
    let entry = builds.join(machine);
    let dir = entry.join("lusid");
    for made in [&builds, &entry, &dir] {
        lusid_apply::make_private_dir(made).map_err(|source| RootError::BuildRecord {
            machine: machine.to_owned(),
            source,
        })?;
    }
    Ok(dir)
}

/// A root that can be entered: what `lusid` read of it before it staged
/// anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Root {
    /// The root's directory on this machine, with no symlink in it.
    dir: PathBuf,

    /// Root's home, as the root's own user database gives it.
    home: String,

    /// Where the root's `/etc/resolv.conf` reads a resolver file, as a
    /// path inside the root.
    resolver: PathBuf,

    /// Where a package's script looks for `policy-rc.d`, as a path inside
    /// the root.
    policy: PathBuf,
}

impl Root {
    /// The root `--root` named as `named`, read as far as entering needs.
    /// Refuses, in this order: a path that is no directory, the root this
    /// machine is booted from, a run that is not root, a root with no
    /// directory to mount over, and a user database that gives root no
    /// home. Nothing is written.
    pub fn checked(named: &Path) -> Result<Self, RootError> {
        let uid = nix::unistd::geteuid().as_raw();
        Self::checked_as(named, uid)
    }

    /// As [`checked`](Self::checked), for a `lusid` whose effective user
    /// id is `uid`.
    fn checked_as(named: &Path, uid: u32) -> Result<Self, RootError> {
        let not_a_directory = |source| RootError::NotADirectory {
            root: named.to_path_buf(),
            source,
        };
        let dir = named.canonicalize().map_err(not_a_directory)?;
        // Read as a directory, so that a file is refused with the
        // system's own word for it.
        std::fs::read_dir(&dir).map_err(not_a_directory)?;
        if dir == Path::new("/") {
            return Err(RootError::Booted);
        }
        if uid != 0 {
            return Err(RootError::NotRoot { root: dir, uid });
        }
        for place in MOUNT_POINTS {
            // A symlink is no mount point: a mount over one lands
            // wherever it leads, on this machine.
            let found = std::fs::symlink_metadata(dir.join(place));
            if !found.is_ok_and(|found| found.is_dir()) {
                return Err(RootError::NoMountPoint { root: dir, place });
            }
        }
        let home = home_of_root(&dir)?;
        let resolver = brought_place(&dir, "/etc/resolv.conf")?;
        let policy = brought_place(&dir, "/usr/sbin/policy-rc.d")?;
        Ok(Self {
            dir,
            home,
            resolver,
            policy,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// Where `path` leads inside `root`, as a process whose root directory is
/// `root` would follow it: each symlink on the way is read, an absolute
/// one starts again at `root`, and no `..` leads above `root`. What is
/// not there is taken as it is named, and so is everything under `/run`,
/// where the process finds the run's own and not the root's disk.
///
/// Note(cc): `openat2` with `RESOLVE_IN_ROOT` follows a path this way in
/// the kernel, for a path that is there. This answers for one that is
/// not, and for a `/run` that is not mounted yet. Trigger: a step that
/// opens a file of a root which is there. The answer is a path inside the
/// root, and never one of this machine.
fn place_in(root: &Path, path: &str) -> Result<PathBuf, RootError> {
    let mut left: VecDeque<OsString> = parts(Path::new(path)).collect();
    let mut at = PathBuf::from("/");
    let mut links = 0;
    while let Some(part) = left.pop_front() {
        if part == ".." {
            at.pop();
            continue;
        }
        let next = at.join(&part);
        // The run's own `/run` hides what the root's disk holds there,
        // and holds no link.
        if next.starts_with("/run") {
            at = next;
            continue;
        }
        let on_disk = root.join(
            next.strip_prefix("/")
                .expect("a place in a root is absolute"),
        );
        let Ok(target) = std::fs::read_link(&on_disk) else {
            at = next;
            continue;
        };
        links += 1;
        if links > LINKS_AT_MOST {
            return Err(RootError::TooManyLinks {
                root: root.to_path_buf(),
                path: path.to_owned(),
            });
        }
        if target.is_absolute() {
            at = PathBuf::from("/");
        }
        for part in parts(&target).rev() {
            left.push_front(part);
        }
    }
    Ok(at)
}

/// Where a file the run brings goes: where `path` leads inside `root`
/// ([`place_in`]). A place under `/proc`, `/sys` or `/dev` is refused:
/// once the run has mounted over those, a path there is walked through
/// this machine's own file systems, and `/proc/self/root` leads to its
/// root. A place under `/run` is on the run's own, which holds nothing.
fn brought_place(root: &Path, path: &'static str) -> Result<PathBuf, RootError> {
    let place = place_in(root, path)?;
    let under_a_mount = ["/proc", "/sys", "/dev"]
        .iter()
        .any(|mount| place.starts_with(mount));
    if under_a_mount {
        return Err(RootError::UnderAMount {
            root: root.to_path_buf(),
            path,
            place,
        });
    }
    Ok(place)
}

/// The names of `path` and each `..` in it, in order: its root and each
/// `.` say nothing of where it leads.
fn parts(path: &Path) -> impl DoubleEndedIterator<Item = OsString> + '_ {
    path.components().filter_map(|part| match part {
        Component::Normal(name) => Some(name.to_owned()),
        Component::ParentDir => Some(OsString::from("..")),
        Component::RootDir | Component::CurDir | Component::Prefix(_) => None,
    })
}

/// The file of `root` that `place` names, a path inside the root, as this
/// machine names it.
fn on_this_machine(root: &Path, place: &Path) -> PathBuf {
    root.join(place.strip_prefix("/").unwrap_or(place))
}

/// Root's home in the root at `root`: the home of the first user with the
/// id 0 in its `/etc/passwd` (`passwd(5)`).
fn home_of_root(root: &Path) -> Result<String, RootError> {
    let path = on_this_machine(root, &place_in(root, "/etc/passwd")?);
    let users = std::fs::read_to_string(&path).map_err(|source| RootError::ReadUsers {
        path: path.clone(),
        source,
    })?;
    users
        .lines()
        .map(|line| line.split(':').collect::<Vec<_>>())
        .find(|fields| fields.get(2) == Some(&"0"))
        .and_then(|fields| fields.get(5).map(|home| (*home).to_owned()))
        .filter(|home| home.starts_with('/'))
        .ok_or(RootError::NoHomeOfRoot { path })
}

/// What the holder says on its stdout once the root is entered.
const ENTERED: &str = "entered";

/// The holder: `sh` runs it as the first process of the run's process
/// space, with four arguments: the root's directory, the resolver's
/// place and the place of `policy-rc.d`, each place a path inside the
/// root that leads through no symlink ([`place_in`]), and this machine's
/// directory for the entry's builds ([`builds_state_dir`]).
///
/// It mounts a `/run` of the run's own, a `/proc` of the process space,
/// and this machine's `/sys` and `/dev`. It brings a `policy-rc.d` that
/// answers 101, "action forbidden by policy" (init-system-helpers,
/// `README.policy-rc.d`), and
/// binds it over the root's place for one. It brings this machine's
/// resolver file to where the root reads one: a place under `/run` is
/// written on the run's own `/run`, and any other is bound over. A place
/// that held no file is given an empty one to bind over, which is taken
/// out again as the holder leaves, so the root's disk is as it was.
///
/// It makes the worker's two directories under `/run/lusid`: `cache`, and
/// `state/lusid`, which it binds its fourth argument onto.
///
/// It notes which of three files the root does not hold, by a path with
/// no link on the way:
/// `/etc/machine-id`, `/var/lib/systemd/random-seed` and
/// `/var/lib/systemd/credential.secret`, which have to differ on every
/// machine made from the root (`machine-id(5)`,
/// `systemd-random-seed.service(8)`, `systemd-creds(1)`). As it leaves it
/// takes out each of those that is there then: a script of the run made
/// it. One the root held stays, whatever the run did to it.
///
/// Then it says [`ENTERED`] and holds the spaces until its stdin ends,
/// which it reads with no other process. It ignores the signals a
/// terminal and a `kill` send, so the end of its stdin ends it, and it
/// leaves by `leave`, unless it is killed: `SIGKILL` from outside the
/// space ends the first process of one (`pid_namespaces(7)`), and a
/// holder that is killed leaves in the root each empty file it made, and
/// each of the three files the run made.
///
/// `leave` runs after the plan's operations ran as root in the root, so
/// it follows no link of the root: it holds open, from before the worker
/// starts, the directory of each file it bound over, and reaches it
/// through a `/proc` of its own that is mounted outside the root. The run
/// reaches that `/proc` too, through the root of the space's first
/// process, and may mount over it or over a place in it, which would
/// steer the holder's descriptors and hide a process. So the holder first
/// ends every other process of the space, which its first process can
/// (`kill(2)`, of the pid -1), and waits until its own `/proc` shows none
/// that runs. Then it trusts that `/proc` only where it is the one the
/// holder mounted, by device and inode, before and after that wait, and
/// the mounts on and under it are as they were before the worker started
/// (`proc_pid_mountinfo(5)`). A file the run made is in a directory the
/// run may have made too, which nothing could hold open: it is taken out
/// only where, further, no directory on the way to it is a link and the
/// mounts on the way to any of the three are as they were, since a link
/// and a mount may each lead out of the root. No other mount is compared,
/// since none changes where those paths lead, and this machine may take
/// one of its own out of the space while the run goes on, as a Docker
/// container's overlay mount can (`mount_namespaces(7)`). Where the holder
/// cannot take a file out, it says which place may hold one still, and
/// ends as failed.
const HOLDER: &str = r#"set -eu
trap '' HUP INT TERM
root=$1
resolver=$2
policy=$3
state=$4
brought=$root/run/lusid
made_policy=
made_resolver=
untrusted=
own_proc=
proc_mounts=
way_mounts=

# Whether no directory on the way to $1, a path inside the root, is a
# link: one may lead out of the root.
through_no_link() {
  at=$root
  rest=${1%/*}
  while [ -n "$rest" ]; do
    at=$at/${rest%%/*}
    [ ! -L "$at" ] || return 1
    case $rest in
      */*) rest=${rest#*/} ;;
      *) rest= ;;
    esac
  done
}

# The files a machine has to have of its own, but each the root holds. One
# behind a link is not looked at, and counts as one the root may not hold.
of_one_machine='etc/machine-id var/lib/systemd/random-seed var/lib/systemd/credential.secret'
not_held=
for file in $of_one_machine; do
  if through_no_link "$file"; then
    [ -e "$root/$file" ] || [ -L "$root/$file" ] || not_held="$not_held $file"
  else
    not_held="$not_held $file"
  fi
done

nl='
'
tab=$(printf '\t')

# $1 as /proc/self/mountinfo spells a mount's place: a space, a tab, a
# newline and a backslash each as its octal escape.
spelled() {
  rest=$1
  out=
  while [ -n "$rest" ]; do
    char=${rest%"${rest#?}"}
    rest=${rest#?}
    case $char in
      ' ') char='\040' ;;
      "$tab") char='\011' ;;
      "$nl") char='\012' ;;
      '\') char='\134' ;;
    esac
    out=$out$char
  done
  printf '%s' "$out"
}

# Where a mount would change what the path of one of the three files
# leads to: / and each directory on the way to the file, and the file.
# Each is as /proc/self/mountinfo spells it, one to a line.
ways=$nl$(spelled /)$nl
for file in $of_one_machine; do
  at=
  rest=${root#/}/$file
  while [ -n "$rest" ]; do
    at=$at/${rest%%/*}
    ways=$ways$(spelled "$at")$nl
    case $rest in
      */*) rest=${rest#*/} ;;
      *) rest= ;;
    esac
  done
done

# The space's mounts on and under the holder's own /proc, which `alone` and
# `take_out` read, where $1 is `proc`, or on a place of $ways, where it is
# `ways`: a line of mountinfo each, whose fifth field is its place
# (`proc_pid_mountinfo(5)`).
mounts_on() {
  while IFS= read -r line; do
    point=${line#* * * * }
    point=${point%% *}
    case $1 in
      proc)
        case $point in
          /proc | /proc/*) printf '%s\n' "$line" ;;
        esac
        ;;
      ways)
        case $ways in
          *"$nl$point$nl"*) printf '%s\n' "$line" ;;
        esac
        ;;
      *) return 1 ;;
    esac
  done </proc/self/mountinfo
}

# Whether /proc is still the one the holder mounted, by its device and
# inode: a file system the run put over it could say anything of the space.
proc_is_own() {
  [ "$(stat -c %d:%i /proc 2>/dev/null)" = "$own_proc" ]
}

# Take the empty file $2 lusid made out of the directory held open as
# descriptor $1, and the bind over it. The directory is reached by the
# descriptor, through the holder's own /proc, and never by a path of the
# root, which a run may have changed. Only once that /proc is trusted
# (`leave`).
take_out() {
  (
    cd "/proc/self/fd/$1"
    umount -l "./$2" 2>/dev/null || :
    rm -f "./$2"
  )
}

# End every other process of the space, and wait until none runs: one
# that has ended and is not waited on has no program its `exe` leads to.
# Only as the space's first process, which reads a /proc of the space:
# anywhere else, -1 and /proc are this machine's own.
alone() {
  [ -n "$own_proc" ] && [ "$$" -eq 1 ] || return 1
  kill -KILL -1 2>/dev/null || :
  tries=0
  while [ "$tries" -lt 100000 ]; do
    runs=
    for process in /proc/[0-9]*; do
      [ "$process" = /proc/1 ] || [ ! -e "$process/exe" ] || {
        runs=1
        break
      }
    done
    [ -n "$runs" ] || return 0
    tries=$((tries + 1))
  done
  return 1
}

leave() {
  left=
  # The holder trusts its own /proc only where no other process of the
  # space runs, and that /proc and the mounts on and under it are as they
  # were before the worker started: the run may have put a file system of
  # its own over it, or a mount over a place in it.
  if [ -n "$own_proc" ] && [ -n "$made_policy$made_resolver$not_held" ]; then
    { proc_is_own && alone && proc_is_own && [ "$(mounts_on proc 2>/dev/null)" = "$proc_mounts" ]; } || untrusted=1
  fi
  # A bind over a file the root held goes with the space, and leaves the
  # file as it was.
  [ -z "$made_policy" ] || { [ -z "$untrusted" ] && take_out 3 "${policy##*/}"; } ||
    left=" $policy"
  [ -z "$made_resolver" ] || { [ -z "$untrusted" ] && take_out 4 "${resolver##*/}"; } ||
    left="$left $resolver"
  # Nothing ran in a root the holder mounted no /proc for. Else the files
  # taken out by a path alone: a mount the run left on the way may lead out
  # of the root, as a link may, so those have to be as they were too.
  if [ -n "$own_proc" ] && [ -n "$not_held" ]; then
    moved=
    [ "$(mounts_on ways 2>/dev/null)" = "$way_mounts" ] || moved=1
    for file in $not_held; do
      { [ -z "$untrusted$moved" ] && through_no_link "$file" && rm -f "$root/$file" 2>/dev/null; } ||
        left="$left /$file"
    done
  fi
  [ -z "$left" ] || {
    echo "lusid: a build takes a file out of each of these places in the root, and one may be there still:$left" >&2
    exit 1
  }
}
trap leave EXIT

# The holder's own, outside the root. A process inside the root reaches
# it only through the root of the space's first process, and `leave` trusts
# it only where none has changed it.
mount -t proc proc /proc
own_proc=$(stat -c %d:%i /proc)
mount -t tmpfs -o mode=755,nosuid,nodev tmpfs "$root/run"
mount -t proc proc "$root/proc"
mount --rbind /sys "$root/sys"
mount --rbind /dev "$root/dev"
mkdir "$brought"

# The worker's own: a cache that is gone with the run, and a state
# directory that is this machine's, so the run's record is never in the root.
mkdir -m 700 "$brought/cache" "$brought/state" "$brought/state/lusid"
mount --bind "$state" "$brought/state/lusid"

# The space's mounts the holder compares, before the worker starts.
proc_mounts=$(mounts_on proc)
way_mounts=$(mounts_on ways)

printf '#!/bin/sh\nexit 101\n' >"$brought/policy-rc.d"
chmod 755 "$brought/policy-rc.d"
exec 3<"$root${policy%/*}"
if [ ! -e "$root$policy" ]; then
  made_policy=1
  : >"$root$policy"
fi
mount --bind "$brought/policy-rc.d" "$root$policy"

cat /etc/resolv.conf >"$brought/resolv.conf"
case $resolver in
  /run/*)
    mkdir -p "$(dirname "$root$resolver")"
    cp "$brought/resolv.conf" "$root$resolver"
    ;;
  *)
    exec 4<"$root${resolver%/*}"
    if [ ! -e "$root$resolver" ]; then
      made_resolver=1
      : >"$root$resolver"
    fi
    mount --bind "$brought/resolv.conf" "$root$resolver"
    ;;
esac

echo entered
while read -r _; do :; done
"#;

/// A root that is entered: the [`Session`] of the way into a root. Its
/// holder keeps the run's spaces open, and each step is taken inside
/// them.
pub(crate) struct Entered {
    root: Root,

    /// The holder's parent, a process of this machine that is in the
    /// run's mount and host-name spaces: `/proc/<its id>` leads into
    /// them.
    holder: Child,

    /// The holder's stdin, whose end lets it go.
    stdin: Option<ChildStdin>,

    stderr: ChildStderr,

    /// `nsenter` on this machine, found on this process's own `PATH`: a
    /// command with an environment of its own is looked up on that
    /// environment's, which is the root's.
    nsenter: PathBuf,
}

/// The program `name` on this process's `PATH`.
fn on_the_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|program| program.is_file())
}

impl Entered {
    /// Enter `root`: start the holder, and return once it says the root
    /// is entered. `state` is this machine's directory for the state of
    /// the worker there ([`builds_state_dir`]). A holder that ends before
    /// that says why on its stderr, which the refusal holds.
    pub async fn enter(root: Root, state: &Path) -> Result<Self, RootError> {
        let refused = |why: String| RootError::Enter {
            root: root.dir.clone(),
            why,
        };
        let nsenter = on_the_path("nsenter")
            .ok_or_else(|| refused("`nsenter` is not on this machine's PATH".to_owned()))?;
        let mut holder = tokio::process::Command::new("unshare");
        holder
            // No `--kill-child`: a holder that is killed takes out
            // nothing it made in the root. It outlives a `unshare` that a
            // signal ended, and ends when its stdin does.
            .args(["--mount", "--uts", "--pid", "--fork", "--"])
            .args(["sh", "-c", HOLDER, "lusid-root"])
            .arg(&root.dir)
            .arg(&root.resolver)
            .arg(&root.policy)
            .arg(state)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Not killed where this is dropped: the end of its stdin lets
            // it go, and it takes out what it made in the root first.
            .stderr(Stdio::piped());
        let mut holder = holder
            .spawn()
            .map_err(|error| refused(format!("`unshare` could not be started: {error}")))?;
        let stdin = holder.stdin.take();
        let stdout: ChildStdout = holder.stdout.take().expect("the holder's stdout is piped");
        let mut stderr = holder.stderr.take().expect("the holder's stderr is piped");

        let mut said = String::new();
        let read = BufReader::new(stdout).read_line(&mut said).await;
        if read.is_ok() && said.trim_end() == ENTERED {
            return Ok(Self {
                root,
                holder,
                stdin,
                stderr,
                nsenter,
            });
        }
        drop(stdin);
        let mut why = String::new();
        let _ = stderr.read_to_string(&mut why).await;
        let _ = holder.wait().await;
        Err(refused(why.trim_end().to_owned()))
    }

    /// The root's directory as the holder's own spaces show it, with
    /// every mount of the run: a path of this machine that leads there.
    fn inside(&self) -> PathBuf {
        let holder = self.holder.id().expect("the holder has not been waited on");
        let root = self.root.dir.strip_prefix("/").expect("a root is absolute");
        Path::new("/proc")
            .join(holder.to_string())
            .join("root")
            .join(root)
    }

    /// The command `words` inside the root, not yet started: in the
    /// run's spaces, with the root as its root directory, and with an
    /// environment that holds a `PATH` and root's `HOME` and nothing of
    /// this process's.
    fn inside_command<'a>(&self, words: impl Iterator<Item = &'a std::ffi::OsStr>) -> Command {
        let holder = self.holder.id().expect("the holder has not been waited on");
        let space = |name: &str| format!("/proc/{holder}/ns/{name}");
        let inside = self.inside();
        let flag = |flag: &str, value: &Path| {
            let mut word = OsString::from(flag);
            word.push(value);
            word
        };
        let mut command = Command::new(&self.nsenter);
        command
            .arg(format!("--mount={}", space("mnt")))
            .arg(format!("--uts={}", space("uts")))
            // The holder's parent is outside the process space, which its
            // children are in.
            .arg(format!("--pid={}", space("pid_for_children")))
            // Named through the holder's spaces: a root named by its path
            // here is opened before the spaces are entered, and shows
            // none of the run's mounts.
            .arg(flag("--root=", &inside))
            .arg(flag("--wd=", &inside))
            .arg("--")
            .args(words)
            .env_clear()
            .env("PATH", PATH_IN_A_ROOT)
            .env("HOME", &self.root.home);
        command
    }

    /// Start `command` inside the root.
    async fn start_inside(&self, mut command: Command) -> Result<Worker, AppError> {
        let output = command.output().await.map_err(|error| match error {
            lusid_cmd::CommandError::Spawn { error, .. } => AppError::Root(RootError::Start {
                root: self.root.dir.clone(),
                source: error,
            }),
            other => AppError::Command(other),
        })?;
        let status = output.status;
        Ok(Worker {
            stdin: Box::pin(output.stdin),
            stdout: Box::pin(output.stdout),
            stderr: Box::pin(output.stderr),
            ended: Box::pin(async move { Ok::<_, TuiError>(WorkerEnd::Status(status.await?)) }),
            process: output.id,
        })
    }
}

/// Write `volume` under `inside`, an entered root, at the place the
/// volume names. A directory is copied as an upload copies one: read
/// through a symlink where it is named, with each symlink inside it left
/// out.
fn put_inside(inside: &Path, volume: SshVolume) -> Result<(), RootError> {
    use std::os::unix::fs::PermissionsExt;

    let place_of = |remote: &str| inside.join(remote.trim_start_matches('/'));
    let staged = |place: &Path| {
        let place = place.to_path_buf();
        move |source| RootError::Stage { place, source }
    };
    let make_parent = |place: &Path| match place.parent() {
        Some(parent) => std::fs::create_dir_all(parent).map_err(staged(parent)),
        None => Ok(()),
    };
    match volume {
        SshVolume::DirPath { local, remote } => {
            let place = place_of(&remote);
            copy_dir(&local, &place).map_err(staged(&place))
        }
        SshVolume::FilePath { local, remote } => {
            let place = place_of(&remote);
            make_parent(&place)?;
            std::fs::copy(&local, &place)
                .map(|_| ())
                .map_err(staged(&place))
        }
        SshVolume::FileBytes {
            local,
            permissions,
            remote,
        } => {
            let place = place_of(&remote);
            make_parent(&place)?;
            std::fs::write(&place, &local).map_err(staged(&place))?;
            match permissions {
                Some(mode) => std::fs::set_permissions(&place, PermissionsExt::from_mode(mode))
                    .map_err(staged(&place)),
                None => Ok(()),
            }
        }
    }
}

/// Copy the directory `from` to `to`, with every directory above `to`
/// made, and each symlink inside `from` left out.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let to = to.join(entry.file_name());
        if kind.is_dir() {
            copy_dir(&entry.path(), &to)?;
        } else if kind.is_file() {
            std::fs::copy(entry.path(), to)?;
        }
    }
    Ok(())
}

impl Session for Entered {
    /// Through the root's own `sh`.
    async fn run(&mut self, command: &str) -> Result<Ran, AppError> {
        let words = ["/bin/sh", "-c", command].map(std::ffi::OsStr::new);
        let outcome = self.inside_command(words.into_iter()).outcome().await?;
        Ok((
            outcome
                .status
                .code()
                .and_then(|code| u32::try_from(code).ok()),
            String::from_utf8_lossy(&outcome.stdout).into_owned(),
            String::from_utf8_lossy(&outcome.stderr).into_owned(),
        ))
    }

    /// Written from this machine, through the holder's spaces.
    async fn put(&mut self, volume: SshVolume) -> Result<(), AppError> {
        let inside = self.inside();
        tokio::task::spawn_blocking(move || put_inside(&inside, volume))
            .await
            .expect("staging in a root does not panic")?;
        Ok(())
    }

    /// By no shell: a root need hold none for a worker to start in it.
    /// The worker is handed its state and its cache directory, each on
    /// the run's own `/run`. Told it is offline, it hands neither on to a
    /// command of the plan.
    async fn start(&mut self, command: &WorkerCommand) -> Result<Worker, AppError> {
        let mut worker = self.inside_command(command.words());
        worker
            .env("XDG_STATE_HOME", STATE_HOME)
            .env("XDG_CACHE_HOME", CACHE_HOME);
        self.start_inside(worker).await
    }

    /// Started as the worker is. The way into a root holds no directory:
    /// what it stages is the one run's, on a `/run` no other run has.
    async fn hold(&mut self, command: &WorkerCommand) -> Result<Worker, AppError> {
        self.start(command).await
    }

    /// Let the holder go, and wait for it: it takes out what it made in
    /// the root, and its end ends every process of the run and every
    /// mount.
    async fn close(&mut self) {
        drop(self.stdin.take());
        let mut said = String::new();
        // Read while it is waited on: a holder that says more than a pipe
        // holds would never end.
        let (ended, _) = tokio::join!(self.holder.wait(), self.stderr.read_to_string(&mut said));
        if !ended.as_ref().is_ok_and(|status| status.success()) {
            // An error, so that it shows at the default log level: an
            // image closed over such a root holds what a build takes out.
            tracing::error!(
                ?ended,
                said = said.trim_end(),
                root = %self.root.dir.display(),
                "what holds the root's spaces did not end cleanly: the root may hold a file \
                 it would have taken out, a `policy-rc.d` or a resolver file of lusid's, or \
                 a machine's own file that the run made"
            );
        }
    }
}

/// The way into a root, from the point where the root is entered. It
/// stages under [`BROUGHT`] the worker, the plan's directory and what the
/// plan reads of the project beside it, each at its place in a project
/// directory there ([`Job::staged`]), and the change set of an apply held
/// to one. It forwards no secret: a secret is decrypted with the target's
/// own host key, which a root has none of, and the worker refuses a plan
/// that holds one.
///
/// The worker is told it is offline. The run is `lusid`'s, and not the
/// worker's as on every other way in: the worker is not told to carry
/// on, and a `lusid` that goes takes the run's spaces with it, and so
/// the worker. It gives back the session, whose close is what takes
/// everything of lusid's out of the root.
pub(crate) struct RootWay<'a, S> {
    pub session: S,

    pub job: Job<'a>,

    /// The worker built for the entry's architecture.
    pub worker: &'static [u8],
}

impl<S: Session> Way for RootWay<'_, S> {
    async fn start(&mut self) -> Result<Worker, AppError> {
        let worker = format!("{BROUGHT}/lusid-apply");
        let project = format!("{BROUGHT}/project");
        self.session
            .put(SshVolume::FileBytes {
                local: Cow::Borrowed(self.worker),
                permissions: Some(0o755),
                remote: worker.clone(),
            })
            .await?;
        for volume in self.job.staged(&project) {
            self.session.put(volume).await?;
        }
        let mut change_set = None;
        if let Some(bytes) = self.job.change_set_file()? {
            let staged = change_set.insert(format!("{BROUGHT}/{CHANGE_SET_FILE}"));
            self.session
                .put(SshVolume::FileBytes {
                    local: Cow::Owned(bytes),
                    permissions: Some(0o600),
                    remote: staged.clone(),
                })
                .await?;
        }
        // No directory is staged for the worker to remove: all of it
        // goes with the run's `/run`.
        let command = self
            .job
            .command(&worker, &project, Vec::new(), change_set.as_deref(), None)?
            .told_offline();
        self.session.start(&command).await
    }

    async fn give_back(&mut self) {
        self.session.close().await;
    }
}

/// The run of a machine's plan inside the root `named`: read the root
/// ([`Root::checked`]), which refuses a run with no privilege to enter
/// before anything is staged, make this machine's directory for the
/// build's record ([`builds_state_dir`]), enter the root, and run the
/// worker there by the [`RootWay`]. The entry's `remote` and its
/// `hostname` are not read: the root stands for the machine, whichever
/// it is.
pub(crate) async fn run_root<Out>(
    named: &Path,
    config: Config,
    machine_id: String,
    secrets_dir: PathBuf,
    mode: Mode,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    Out: PassedTo,
{
    let entry = config.get_machine(&machine_id)?;
    let root = Root::checked(named)?;
    let secrets_place = stage::secrets_place(config.root(), &secrets_dir, &mode)?;
    let beside = stage::read_beside(config.root(), &entry, &secrets_dir, &mode).await?;
    let MachineConfig {
        plan,
        machine,
        set,
        side: _,
        lock,
        list,
        params,
    } = entry;
    let worker = embedded::embedded_lusid_apply(machine.arch)?;
    let job = Job {
        root: config.root(),
        plan,
        beside,
        secrets_place,
        log: &config.log,
        system: check::declared_system(&machine),
        set,
        lock: crate::reach::held_lock(config.root(), lock, &mode)?,
        list,
        params: params.as_ref(),
        mode,
    };
    let label = format!(
        "{} --root {}",
        job.label(&machine_id, false),
        root.dir().display()
    );
    // The terminal UI says what leaving it does to the run.
    let mut own = Screen::new();
    let renderer = match renderer {
        Renderer::Tui(screen) => {
            let screen = screen.unwrap_or(&mut own);
            screen.of_a_run_that_ends_with_lusid();
            Renderer::Tui(Some(screen))
        }
        other => other,
    };
    // Made once the run is known to have the privilege, and before the
    // root is entered: a build whose record cannot be kept is refused
    // with the root untouched.
    let state = builds_state_dir(&machine_id)?;
    let session = Entered::enter(root, &state).await?;
    let way = RootWay {
        session,
        job,
        worker,
    };
    run_worker(way, &label, renderer, None).await
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use tempfile::TempDir;

    use lusid_plan::PlanId;

    use super::*;
    use crate::reach::Approval;
    use crate::reach::stand_in::StandIn;

    /// A root in a temp dir that can be entered: the four directories a
    /// run mounts over, and a user database that gives root `home`.
    fn root_with_home(home: &str) -> TempDir {
        let root = TempDir::new().expect("create the root's temp dir");
        for place in MOUNT_POINTS.iter().chain(&["etc"]) {
            std::fs::create_dir(root.path().join(place)).expect("create a directory of the root");
        }
        let users =
            format!("daemon:x:1:1:daemon:/usr/sbin:/bin/sh\nroot:x:0:0:root:{home}:/bin/sh\n");
        std::fs::write(root.path().join("etc/passwd"), users).expect("write the user database");
        root
    }

    fn place(root: &TempDir, path: &str) -> String {
        place_in(root.path(), path)
            .expect("the path leads somewhere")
            .to_string_lossy()
            .into_owned()
    }

    #[test]
    fn a_root_is_read_as_root_would_enter_it_with_root_s_home_from_its_own_user_database() {
        let root = root_with_home("/var/root-home");
        symlink(
            "../run/systemd/resolve/stub-resolv.conf",
            root.path().join("etc/resolv.conf"),
        )
        .expect("link the resolver file");

        let read = Root::checked_as(root.path(), 0).expect("the root can be entered");

        assert_eq!(read.dir(), root.path().canonicalize().unwrap());
        assert_eq!(read.home, "/var/root-home");
        assert_eq!(
            read.resolver,
            Path::new("/run/systemd/resolve/stub-resolv.conf")
        );
        assert_eq!(read.policy, Path::new("/usr/sbin/policy-rc.d"));
    }

    #[test]
    fn a_run_that_is_not_root_is_refused_by_name_and_so_is_a_root_that_is_none() {
        let root = root_with_home("/root");

        let not_root = Root::checked_as(root.path(), 1000).unwrap_err();
        assert!(
            matches!(not_root, RootError::NotRoot { uid: 1000, .. }),
            "{not_root:?}"
        );
        let said = not_root.to_string();
        assert!(said.contains("takes root's privileges"), "{said}");
        assert!(said.contains("nothing was staged"), "{said}");

        let booted = Root::checked_as(Path::new("/"), 0).unwrap_err();
        assert!(matches!(booted, RootError::Booted), "{booted:?}");

        let file = root.path().join("etc/passwd");
        let no_directory = Root::checked_as(&file, 0).unwrap_err();
        assert!(
            matches!(no_directory, RootError::NotADirectory { .. }),
            "{no_directory:?}"
        );

        // A mount over a symlink would land on this machine.
        std::fs::remove_dir(root.path().join("run")).unwrap();
        symlink("/run", root.path().join("run")).unwrap();
        let no_run = Root::checked_as(root.path(), 0).unwrap_err();
        assert!(
            matches!(no_run, RootError::NoMountPoint { place: "run", .. }),
            "{no_run:?}"
        );
    }

    #[test]
    fn a_root_whose_policy_or_resolver_place_leads_under_a_mount_of_this_machine_s_is_refused() {
        // Once `/proc` is mounted, `/proc/self/root` is this machine's
        // root, and `/dev/shm` this machine's own.
        for (link, at) in [
            ("/proc/self/root/usr/sbin", "usr/sbin"),
            ("/dev/shm/resolv.conf", "etc/resolv.conf"),
            ("../sys/kernel/resolv.conf", "etc/resolv.conf"),
        ] {
            let root = root_with_home("/root");
            std::fs::create_dir(root.path().join("usr")).unwrap();
            symlink(link, root.path().join(at)).unwrap();

            let refused = Root::checked_as(root.path(), 0).unwrap_err();

            assert!(
                matches!(refused, RootError::UnderAMount { .. }),
                "{link}: {refused:?}"
            );
            assert!(refused.to_string().contains("lusid writes nothing there"));
        }
    }

    #[test]
    fn a_user_database_that_gives_root_no_home_is_refused_by_name() {
        let root = root_with_home("");

        let refused = Root::checked_as(root.path(), 0).unwrap_err();

        assert!(
            matches!(refused, RootError::NoHomeOfRoot { .. }),
            "{refused:?}"
        );
    }

    #[test]
    fn a_path_in_a_root_is_followed_inside_the_root_and_never_onto_this_machine() {
        let root = root_with_home("/root");
        let link = |target: &str, at: &str| {
            symlink(target, root.path().join(at)).expect("make a symlink in the root");
        };
        std::fs::create_dir_all(root.path().join("var/lib")).unwrap();
        // As Debian has them: `/var/run` leads to `/run`.
        link("/run", "var/run");
        link("/var/run/resolver", "etc/absolute");
        link("../../../../etc/above", "var/lib/above");
        link("loop", "etc/loop");

        // What is not there is taken as it is named.
        assert_eq!(place(&root, "/etc/resolv.conf"), "/etc/resolv.conf");
        // An absolute link starts again at the root, through each link
        // on its way.
        assert_eq!(place(&root, "/etc/absolute"), "/run/resolver");
        // No `..` leads above the root.
        assert_eq!(place(&root, "/var/lib/above"), "/etc/above");
        // A link the root's disk holds under `/run` is not there in a
        // run, which has a `/run` of its own.
        link("/etc/elsewhere", "run/resolver");
        assert_eq!(place(&root, "/etc/absolute"), "/run/resolver");
        let looped = place_in(root.path(), "/etc/loop").unwrap_err();
        assert!(
            matches!(looped, RootError::TooManyLinks { .. }),
            "{looped:?}"
        );
    }

    #[test]
    fn the_directory_of_an_entry_s_builds_is_made_for_this_user_alone_and_one_that_is_not_is_refused()
     {
        use std::os::unix::fs::PermissionsExt;

        let state = TempDir::new().expect("create a state directory");

        let dir = builds_state_dir_in(state.path(), "web").expect("the directory is made");

        assert_eq!(dir, state.path().join("builds/web/lusid"));
        for made in ["builds", "builds/web", "builds/web/lusid"] {
            let mode = std::fs::metadata(state.path().join(made)).unwrap();
            assert_eq!(mode.permissions().mode() & 0o777, 0o700, "{made}");
        }
        // One that is there is taken as it is.
        assert_eq!(builds_state_dir_in(state.path(), "web").unwrap(), dir);

        // A link where an entry's directory would be leads where another
        // user may write, and a directory a group may read is no place
        // for a record.
        symlink(
            state.path().join("builds/web"),
            state.path().join("builds/db"),
        )
        .unwrap();
        let shared = state.path().join("builds/app");
        std::fs::create_dir(&shared).unwrap();
        std::fs::set_permissions(&shared, PermissionsExt::from_mode(0o750)).unwrap();
        for machine in ["db", "app"] {
            let refused = builds_state_dir_in(state.path(), machine).unwrap_err();
            assert!(
                matches!(refused, RootError::BuildRecord { .. }),
                "{machine}: {refused:?}"
            );
            let said = refused.to_string();
            assert!(said.contains("nothing was staged"), "{said}");
            assert!(said.contains("XDG_STATE_HOME"), "{said}");
        }
    }

    /// An apply of the machine `web`, whose plan no stand-in reads.
    fn job(mode: Mode) -> Job<'static> {
        let entry: lusid_machine::Machine = toml::from_str(
            r#"
hostname = "web-a"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
"#,
        )
        .expect("the test's entry is one");
        Job {
            root: Path::new("/project"),
            plan: PlanId::Path(PathBuf::from("plans/web.lusid")),
            beside: Vec::new(),
            secrets_place: None,
            log: "info",
            system: check::declared_system(&entry),
            set: "web".parse().expect("the test's set is a name"),
            lock: None,
            list: lusid_apply::EntryList::default(),
            params: None,
            mode,
        }
    }

    /// The steps the way into a root takes over a stand-in session, for a
    /// run in `mode`.
    async fn steps_of(mode: Mode) -> Vec<String> {
        let session = StandIn::new(
            &crate::test_stream::clean_stream(),
            WorkerEnd::Status(Default::default()),
        );
        let steps = session.steps();
        let way = RootWay {
            session,
            job: job(mode),
            worker: b"worker",
        };
        let renderer = Renderer::<tokio::io::Stdout>::Plain;
        run_worker(way, "apply web --root /mnt/root", renderer, None)
            .await
            .expect("the stand-in run succeeded");
        steps.taken()
    }

    #[tokio::test]
    async fn the_way_into_a_root_stages_the_worker_and_the_plan_under_run_and_closes_the_root_after()
     {
        let approval = Approval::Yes {
            selection: Vec::new(),
            answers: false,
        };
        let steps = steps_of(Mode::Apply { approval }).await;

        let system = r#"{"hostname":"web-a","arch":"x86-64","os":{"type":"linux","linux":"debian","debian":13}}"#;
        let system = shell_words::quote(system);
        assert_eq!(
            steps,
            [
                // Everything it stages is on the run's own `/run`.
                "put \"worker\" at /run/lusid/lusid-apply, mode 755".to_owned(),
                "put the directory /project/plans at /run/lusid/project/plans".to_owned(),
                // The worker is told the project by `--root`, which is
                // never the root it is started in, the entry's declared
                // facts, and that it is offline. It is not told to carry
                // on, and is handed no secrets.
                format!(
                    "start /run/lusid/lusid-apply --root /run/lusid/project --plan \
                     /run/lusid/project/plans/web.lusid --log info --system {system} --set web --yes \
                     --offline"
                ),
                "the worker ended".to_owned(),
                // The close is what takes lusid's own out of the root.
                "close".to_owned(),
            ]
        );
    }

    /// The way into a root stages a locked machine's lock at its place
    /// in the staged project, on the run's own `/run`, and its worker's
    /// line names the file there.
    #[tokio::test]
    async fn the_way_into_a_root_stages_the_lock_and_tells_its_worker_where() {
        let session = StandIn::new(
            &crate::test_stream::clean_stream(),
            WorkerEnd::Status(Default::default()),
        );
        let steps = session.steps();
        let preview = Mode::Preview {
            selection: Vec::new(),
            answers: false,
        };
        let way = RootWay {
            session,
            job: Job {
                lock: Some(PathBuf::from("locks/web.lock")),
                ..job(preview)
            },
            worker: b"worker",
        };
        let renderer = Renderer::<tokio::io::Stdout>::Plain;
        run_worker(way, "preview web --root /mnt/root", renderer, None)
            .await
            .expect("the stand-in run succeeded");
        let steps = steps.taken();

        let put = "put the file /project/locks/web.lock at /run/lusid/project/locks/web.lock";
        assert!(steps.iter().any(|step| step == put), "{steps:?}");
        let start = steps
            .iter()
            .find(|step| step.starts_with("start "))
            .expect("the worker was started");
        assert!(
            start.contains(" --lock /run/lusid/project/locks/web.lock "),
            "{start}"
        );
    }

    /// The way into a root hands its worker what the entry says of the
    /// machine's list, as every way in does, beside the word that it is
    /// offline: such a worker reads neither, which a test over the
    /// worker's binary holds.
    #[tokio::test]
    async fn the_way_into_a_root_hands_its_worker_what_the_entry_says_of_the_list_and_that_it_is_offline()
     {
        let session = StandIn::new(
            &crate::test_stream::clean_stream(),
            WorkerEnd::Status(Default::default()),
        );
        let steps = session.steps();
        let approval = Approval::Yes {
            selection: Vec::new(),
            answers: false,
        };
        let kinds = r#"[{"key":"apt:caddy","change":"added"}]"#;
        let way = RootWay {
            session,
            job: Job {
                list: lusid_apply::EntryList::told(true, Some(kinds)).expect("the kinds read"),
                ..job(Mode::Apply { approval })
            },
            worker: b"worker",
        };
        let renderer = Renderer::<tokio::io::Stdout>::Plain;
        run_worker(way, "apply web --root /mnt/root", renderer, None)
            .await
            .expect("the stand-in run succeeded");
        let steps = steps.taken();

        let start = steps
            .iter()
            .find(|step| step.starts_with("start "))
            .expect("the worker was started");
        let said = format!(" --listed --kinds {} ", shell_words::quote(kinds));
        assert!(start.contains(&said), "{start}");
        assert!(start.ends_with(" --offline"), "{start}");
    }

    #[tokio::test]
    async fn a_preview_into_a_root_is_told_it_is_offline_too() {
        let steps = steps_of(Mode::Preview {
            selection: Vec::new(),
            answers: false,
        })
        .await;

        let start = steps
            .iter()
            .find(|step| step.starts_with("start "))
            .expect("the worker was started");
        assert!(start.ends_with("--preview --offline"), "{start}");
    }
}
