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

use lusid_cmd::Command;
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
         namespace, as under `unshare --user --map-root-user --map-auto`",
        root.display()
    )]
    NotRoot { root: PathBuf, uid: u32 },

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
/// space, with the root's directory, the resolver's place and the place
/// of `policy-rc.d` as its arguments, each place a path inside the root
/// that leads through no symlink ([`place_in`]).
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
/// Then it says [`ENTERED`] and holds the spaces until its stdin ends,
/// which it reads with no other process. It ignores the signals a
/// terminal and a `kill` send, so the end of its stdin ends it, and it
/// leaves by `leave`, unless it is killed: `SIGKILL` from outside the
/// space ends the first process of one (`pid_namespaces(7)`), and a
/// holder that is killed leaves in the root each empty file it made.
///
/// `leave` runs after the plan's operations ran as root in the root, so
/// it follows no path of the root: it holds open, from before the worker
/// starts, the directory of each file it bound over, and reaches it
/// through a `/proc` of its own that is mounted outside the root. Where
/// it cannot, it says which place may hold a file of lusid's still, and
/// ends as failed.
const HOLDER: &str = r#"set -eu
trap '' HUP INT TERM
root=$1
resolver=$2
policy=$3
brought=$root/run/lusid
held_policy=
held_resolver=
made_policy=
made_resolver=

# Take lusid's own out of the directory held open as descriptor $1: the
# bind over the file $2 there, and the file where $3 says it was made. The
# directory is reached by the descriptor, through the holder's own /proc,
# and never by a path of the root, which a run may have changed.
take_out() {
  (
    cd "/proc/self/fd/$1"
    umount -l "./$2" 2>/dev/null || :
    [ -z "$3" ] || rm -f "./$2"
  )
}

leave() {
  left=
  [ -z "$held_policy" ] || take_out 3 "${policy##*/}" "$made_policy" || left=$policy
  [ -z "$held_resolver" ] || take_out 4 "${resolver##*/}" "$made_resolver" || left=$resolver
  [ -z "$left" ] || {
    echo "lusid: $left in the root may hold a file of lusid's still" >&2
    exit 1
  }
}
trap leave EXIT

# The holder's own, outside the root: no process inside the root reaches
# it by a path of the root.
mount -t proc proc /proc
mount -t tmpfs -o mode=755,nosuid,nodev tmpfs "$root/run"
mount -t proc proc "$root/proc"
mount --rbind /sys "$root/sys"
mount --rbind /dev "$root/dev"
mkdir "$brought"

printf '#!/bin/sh\nexit 101\n' >"$brought/policy-rc.d"
chmod 755 "$brought/policy-rc.d"
exec 3<"$root${policy%/*}"
held_policy=1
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
    held_resolver=1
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
    /// is entered. A holder that ends before that says why on its
    /// stderr, which the refusal holds.
    pub async fn enter(root: Root) -> Result<Self, RootError> {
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
    async fn start(&mut self, command: &WorkerCommand) -> Result<Worker, AppError> {
        self.start_inside(self.inside_command(command.words()))
            .await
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
            tracing::warn!(
                ?ended,
                said = said.trim_end(),
                root = %self.root.dir.display(),
                "what holds the root's spaces did not end cleanly: a `policy-rc.d` or a \
                 resolver file of lusid's may be left in the root"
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
/// before anything is staged, enter it, and run the worker there by the
/// [`RootWay`]. The entry's `remote` and its `hostname` are not read: the
/// root stands for the machine, whichever it is.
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
    let session = Entered::enter(root).await?;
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
                     /run/lusid/project/plans/web.lusid --log info --system {system} --yes \
                     --offline"
                ),
                "the worker ended".to_owned(),
                // The close is what takes lusid's own out of the root.
                "close".to_owned(),
            ]
        );
    }

    #[tokio::test]
    async fn a_preview_into_a_root_is_told_it_is_offline_too() {
        let steps = steps_of(Mode::Preview {
            selection: Vec::new(),
        })
        .await;

        let start = steps
            .iter()
            .find(|step| step.starts_with("start "))
            .expect("the worker was started");
        assert!(start.ends_with("--preview --offline"), "{start}");
    }
}
