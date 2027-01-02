//! The worker's binary, run over a scratch plan file.
//!
//! Built on every system. A build for Windows leaves out some modules that
//! use this, and tests of others (`main.rs`), and with them the helpers
//! only they call, each under a mark of its own.

use std::{
    env::VarError,
    fmt, fs,
    io::{PipeWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Output, Stdio},
    sync::{Arc, Condvar, Mutex, OnceLock, mpsc},
    thread,
    time::Duration,
};

#[cfg(unix)]
use std::{io::PipeReader, os::fd::AsFd};

#[cfg(unix)]
use nix::{
    errno::Errno,
    poll::{PollFd, PollFlags, PollTimeout, poll},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    runtime,
    time::timeout,
};

use lusid_apply_stdio::STREAM_VERSION;
use lusid_ctx::Paths;
use lusid_system::{Os, OsKind};

/// How long the worker may take before the test ends it and fails. A run
/// here takes under a second, so only a run that hangs meets it.
const RUN_BUDGET: Duration = Duration::from_secs(300);

/// How a run of the worker ended and what it wrote. Its `Display` is the
/// whole of it, for an assertion's message.
pub(crate) struct Run {
    pub(crate) code: Option<i32>,
    /// The events on stdout in order, each without the envelope that
    /// numbers it and says when it was written. The first is the version.
    pub(crate) events: Vec<Value>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

impl fmt::Display for Run {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "lusid-apply exited with {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

impl Run {
    /// The events of `name`, each as its payload.
    pub(crate) fn events_named(&self, name: &str) -> Vec<&Value> {
        self.events
            .iter()
            .filter_map(|event| event.get(name))
            .collect()
    }
}

/// What a front end under test says at one ask of the worker it started.
/// A real one reads the ask and copies its token into the answer, and so
/// does this, but for [`Say::Line`], which is written as it is.
#[derive(Debug, Clone)]
pub(crate) enum Say {
    /// A yes that holds the token of the ask it is said at.
    Yes,

    /// A no that holds that token.
    No,

    /// A yes that holds the token of an earlier ask of the run: its
    /// `nth`, counted from 0.
    YesToAsk(usize),

    /// A yes that holds that token, written once this `sh` script has
    /// run to its end: what happens on the machine between an ask and
    /// its answer.
    // Used by tests that rest on Linux alone.
    #[cfg(target_os = "linux")]
    YesOnceRan(String),

    /// This line as it stands, whatever the ask's token is.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    Line(String),

    /// This text, with each [`TOKEN`] in it replaced by the token of the
    /// ask it is said at: one line or several, as a front end that read
    /// the ask could write them.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    Holding(String),
}

/// What [`Say::Holding`] replaces with the token of the ask it is said
/// at.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) const TOKEN: &str = "<token>";

/// The line that gives `password` to the ask whose token is `token`, as a
/// front end writes one.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn password_line(token: &str, password: &str) -> String {
    format!(
        "{}\n",
        json!({ "token": token, "action": "password", "password": password })
    )
}

/// What a front end says to give `password` to the password's ask it is
/// said at.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn password(password: &str) -> Say {
    Say::Holding(password_line(TOKEN, password))
}

/// One answer as a front end writes it: the line that holds `token`, as
/// an ask's `EpochReady` gave it, and `action`, `apply` or `abort`.
pub(crate) fn answer_line(token: &Value, action: &str) -> String {
    format!("{}\n", json!({ "token": token, "action": action }))
}

/// A yes that is whole and holds a token its writer made up: one that no
/// ask holds, since a run takes each of its own from the system's
/// randomness.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn guessed_yes() -> String {
    answer_line(&json!("00000000000000000000000000000000"), "apply")
}

/// A scratch directory, with the directory a plan manages things under:
/// `target`, there and empty.
pub(crate) struct Scratch {
    pub(crate) dir: TempDir,
}

impl Scratch {
    pub(crate) fn new() -> Self {
        Self::in_dir(TempDir::new().expect("create the temp dir"))
    }

    /// As [`new`](Self::new), in cargo's own temp dir for these tests,
    /// which a program can be run from where the system's is mounted
    /// `noexec`. For a plan that writes a program and then runs it.
    pub(crate) fn where_a_program_runs() -> Self {
        let dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("create the temp dir");
        Self::in_dir(dir)
    }

    fn in_dir(dir: TempDir) -> Self {
        fs::create_dir(dir.path().join("target")).expect("create the scratch target");
        Self { dir }
    }

    pub(crate) fn target(&self) -> PathBuf {
        self.dir.path().join("target")
    }

    /// The name of everything in the target, in order.
    pub(crate) fn target_holds(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.target())
            .expect("read the scratch target")
            .map(|entry| {
                let entry = entry.expect("read an entry of the scratch target");
                entry.file_name().to_string_lossy().into_owned()
            })
            .collect();
        names.sort();
        names
    }

    /// Run the worker over `plan`, with its stdin closed.
    pub(crate) fn run(&self, plan: &str, args: &[&str]) -> Run {
        run_worker(self.dir.path(), plan, args, &[])
    }

    /// Run the worker over `plan`, answered as its starter would answer
    /// it: each of `answers` is written to its stdin as the worker asks,
    /// one an ask, and the stdin is closed after the last.
    pub(crate) fn run_answering(&self, plan: &str, args: &[&str], answers: &[Say]) -> Run {
        run_worker(self.dir.path(), plan, args, answers)
    }

    /// Preview `plan`, and return the run. Panics unless it succeeded.
    pub(crate) fn preview(&self, plan: &str) -> Run {
        let run = self.run(plan, &["--preview"]);
        assert_eq!(run.code, Some(0), "{run}");
        run
    }

    /// Run the worker over `plan` as [`run`](Self::run) does, under the
    /// umask `umask`. A test of what a write leaves on disk gives one, so
    /// that the machine's own umask decides nothing.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn run_under_umask(&self, plan: &str, args: &[&str], umask: &str) -> Run {
        let dir = self.dir.path();
        let root = dir.join("project");
        fs::create_dir_all(&root).expect("create the scratch project");
        let plan_path = root.join("plan.lusid");
        fs::write(&plan_path, plan).expect("write the plan file");
        let mut command = worker_under(dir, Stdio::piped(), Some(umask));
        command
            .arg("--root")
            .arg(&root)
            .arg("--plan")
            .arg(&plan_path)
            .args(["--system", &declared(), "--set", SET])
            .arg("--sets")
            .arg(sets_dir(dir))
            .args(args);
        read_run(wait_on(command, &[]))
    }

    /// Apply `plan` with every epoch approved. Panics unless it succeeded.
    pub(crate) fn apply(&self, plan: &str) {
        let run = self.run(plan, &["--yes"]);
        assert_eq!(run.code, Some(0), "{run}");
    }
}

/// `path` as a plan's source writes a string: in quotes, with each `\`
/// and each `"` behind a `\`. A scratch path on Windows holds a `\`
/// between its parts, which a plan's string reads as the start of an
/// escape.
pub(crate) fn in_a_plan(path: &Path) -> String {
    text_in_a_plan(path.to_str().expect("a scratch path is UTF-8"))
}

/// `text` as a plan's source writes a string, as [`in_a_plan`] has a
/// path: for one that holds a path, as an atom's key does.
pub(crate) fn text_in_a_plan(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', r"\\").replace('"', "\\\""))
}

/// The key of the `kind`, `file` or `directory`, at `path`: the path as
/// the machine spells it, which is how the plan's string reads once its
/// escapes are taken.
pub(crate) fn key_of(kind: &str, path: &Path) -> String {
    format!("{kind}:{}", path.display())
}

/// The directory the records of the runs in `dir` are kept in: under the
/// state directory of a run there, which is inside `dir`.
pub(crate) fn records_dir(dir: &Path) -> PathBuf {
    state_dir(dir).join("runs")
}

/// The state directory of a run in `dir`, as the worker reads it from
/// what [`in_scratch`] hands it.
pub(crate) fn state_dir(dir: &Path) -> PathBuf {
    paths_in(dir).state_dir().to_owned()
}

/// The directories of a worker in `dir`, as the build for this system
/// reads them from what [`in_scratch`] hands it: Linux's from the XDG
/// variables, a Mac's from `HOME` alone, and Windows's from
/// `LOCALAPPDATA` alone.
fn paths_in(dir: &Path) -> Paths {
    let variables = scratch_variables(dir);
    let var = |name: &str| {
        let (_, value) = variables
            .iter()
            .find(|(named, _)| *named == name)
            .ok_or(VarError::NotPresent)?;
        Ok(value.to_string_lossy().into_owned())
    };
    let paths = match OsKind::BUILT_FOR {
        OsKind::Macos => Paths::macos(var, uid()),
        OsKind::Linux => Paths::linux(var, uid()),
        OsKind::Windows => Paths::windows(var),
    };
    paths.expect("the scratch directories are absolute paths")
}

/// The uid of this process, which Linux's and a Mac's directories are
/// read with.
#[cfg(unix)]
fn uid() -> u32 {
    nix::unistd::getuid().as_raw()
}

/// Windows's case: never asked, since Windows's directories are read
/// with no uid.
#[cfg(windows)]
fn uid() -> u32 {
    unreachable!("Windows's directories are read with no uid")
}

/// The records of the runs in `dir`, oldest first: each run's name, and
/// the text of its record.
pub(crate) fn records(dir: &Path) -> Vec<(String, String)> {
    let mut records: Vec<(String, String)> = fs::read_dir(records_dir(dir))
        .expect("read the records' directory")
        .map(|entry| {
            entry
                .expect("read an entry of the records' directory")
                .path()
        })
        // The lock a run begins under is no record, and neither is the
        // road an apply in flight is answered on.
        .filter(|path| path.file_name().is_none_or(|name| name != "begin.lock"))
        .filter(|path| path.extension().is_none_or(|ends| ends != "answers"))
        .map(|path| {
            let name = path.file_name().expect("a record's file has a name");
            let name = name.to_string_lossy();
            let name = name
                .strip_suffix(".jsonl")
                .expect("a record is a .jsonl file");
            let text = fs::read_to_string(&path).expect("read a record");
            (name.to_owned(), text)
        })
        .collect();
    records.sort();
    records
}

/// Run the built worker over `plan` in `dir`, with `args` after the root
/// and the plan, to its end. `answers` is written to its stdin, one at
/// each ask ([`wait_on`]), and everything the worker writes stays inside
/// `dir`, the run's record among it. One `dir` takes any number of runs.
fn worker_output(dir: &Path, plan: &str, args: &[&str], answers: &[Say]) -> Output {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join("plan.lusid");
    fs::write(&plan_path, plan).expect("write the plan file");
    worker_output_at(dir, &root, &plan_path, args, answers)
}

/// Run the built worker with `root` as its `--root` and `plan_path` as its
/// `--plan`, then `args`, to its end. `answers` is written to its stdin,
/// one at each ask ([`wait_on`]), and everything the worker writes stays
/// inside `dir`.
fn worker_output_at(
    dir: &Path,
    root: &Path,
    plan_path: &Path,
    args: &[&str],
    answers: &[Say],
) -> Output {
    let command = worker_command(dir, root, plan_path, args, Stdio::piped());
    wait_on(command, answers)
}

/// Run the built worker over `plan` in `dir`, as [`run_worker`] does, with
/// a stdout that is a pipe nobody reads, from before its first line. Its
/// exit code and what it wrote to stderr.
pub(crate) fn run_with_stdout_unread(
    dir: &Path,
    plan: &str,
    args: &[&str],
) -> (Option<i32>, String) {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join("plan.lusid");
    fs::write(&plan_path, plan).expect("write the plan file");
    let (reader, writer) = std::io::pipe().expect("make a pipe");
    drop(reader);

    let command = worker_command(dir, &root, &plan_path, args, writer.into());
    let output = wait_on(command, &[]);
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// Whose rights the harness starts a run with. Only a worker built for
/// Windows reads its rights, which say the side its run applies, so only
/// there does this change a command line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RunsAs {
    /// A standard user, by the worker's door, unless the test's own
    /// arguments hand the worker its rights: what every run here is
    /// started as. So a test runs the same in a session that holds an
    /// administrator's rights as in a standard user's.
    AStandardUser,

    /// Whoever the suite's session is: the harness hands the worker no
    /// rights, and the worker reads its own.
    TheSession,
}

/// What the harness puts on the command line of a run for `os` ahead of
/// `args`, its test's own: `--rights standard` for a worker for Windows
/// that runs as a standard user and whose test hands it no rights, and
/// nothing for any other. A worker takes `--rights` once, and one for
/// Linux or for a Mac is refused it.
///
/// The four places that build the command line of a run every system
/// starts call this: [`worker_command_as`], [`worker_over`],
/// [`worker_keeping_sets_in`] and [`worker_handed`]. A read of the
/// records is refused the flag and gets none ([`worker_in`]), and
/// neither does [`Machine::worker_at`]. What builds a command line for
/// Unix alone has no call for it.
fn rights_handed(os: OsKind, runs_as: RunsAs, args: &[&str]) -> &'static [&'static str] {
    match (os, runs_as) {
        (OsKind::Windows, RunsAs::AStandardUser) if !args.contains(&"--rights") => {
            &["--rights", "standard"]
        }
        (OsKind::Windows | OsKind::Linux | OsKind::Macos, _) => &[],
    }
}

/// What [`worker_command_as`] puts on a run's command line for its set:
/// [`SET`], and nothing where `args`, the test's own, holds a `--set`. A
/// worker takes that flag once.
fn set_handed(args: &[&str]) -> &'static [&'static str] {
    match args.contains(&"--set") {
        true => &[],
        false => &["--set", SET],
    }
}

/// The built worker with `root` as its `--root` and `plan_path` as its
/// `--plan`, then `args`, with `stdout` as its stdout, and everything it
/// writes kept inside `dir`. A run, so it is handed its rights
/// ([`RunsAs::AStandardUser`]).
fn worker_command(
    dir: &Path,
    root: &Path,
    plan_path: &Path,
    args: &[&str],
    stdout: Stdio,
) -> Command {
    worker_command_as(dir, root, plan_path, RunsAs::AStandardUser, args, stdout)
}

/// [`worker_command`], for a run that is started as `runs_as`.
fn worker_command_as(
    dir: &Path,
    root: &Path,
    plan_path: &Path,
    runs_as: RunsAs,
    args: &[&str],
    stdout: Stdio,
) -> Command {
    let mut command = worker_in(dir, stdout);
    command
        .arg("--root")
        .arg(root)
        .arg("--plan")
        .arg(plan_path)
        .args(["--system", &declared()])
        .args(set_handed(args))
        .arg("--sets")
        .arg(sets_dir(dir))
        .args(rights_handed(OsKind::BUILT_FOR, runs_as, args))
        .args(args);
    command
}

/// Run the built worker over `plan` in `dir` as [`run_worker`] does, with
/// its stdin closed, handed no rights: the worker reads the ones of the
/// session the suite runs in.
// Used by a test that rests on Windows alone.
#[cfg(windows)]
pub(crate) fn run_with_the_session_s_rights(dir: &Path, plan: &str, args: &[&str]) -> Run {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join("plan.lusid");
    fs::write(&plan_path, plan).expect("write the plan file");
    let runs_as = RunsAs::TheSession;
    let command = worker_command_as(dir, &root, &plan_path, runs_as, args, Stdio::piped());
    read_run(wait_on(command, &[]))
}

/// The directory every run in `dir` is handed for its sets, as `--sets`,
/// unless its test hands it another: inside `dir`, so no run here reads
/// or writes the machine's own `/var/lib/lusid/sets`. The worker makes
/// it. It is the machine's sets on every system: a user's own directory
/// handed here would be read as the machine's, and every key in it as
/// another set's. [`sets_of_a_run`] says where a run keeps its own set.
pub(crate) fn sets_dir(dir: &Path) -> PathBuf {
    dir.join("sets")
}

/// The directory a user's run in `dir` keeps its set in, on every
/// system: `sets` under the worker's state directory there.
pub(crate) fn users_sets(dir: &Path) -> PathBuf {
    state_dir(dir).join("sets")
}

/// The directory a run in `dir` keeps its set in, where its test handed
/// it no side and no rights. On Linux and on a Mac such a run is of both
/// sides, and keeps its set among the machine's, which are
/// [`sets_dir`]. On Windows the harness starts it as a standard user
/// ([`RunsAs::AStandardUser`]), so it is the user's own run and keeps
/// its set in [`users_sets`].
pub(crate) fn sets_of_a_run(dir: &Path) -> PathBuf {
    match OsKind::BUILT_FOR {
        OsKind::Linux | OsKind::Macos => sets_dir(dir),
        OsKind::Windows => users_sets(dir),
    }
}

/// The name of everything in the sets' directory `sets`, in order. On
/// Windows it leaves out the file a writer holds its lock on, which it
/// makes beside the sets and leaves. On Linux and on a Mac a writer
/// locks the directory and makes no such file, so one there is named.
pub(crate) fn sets_in(sets: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(sets)
        .expect("read the sets' directory")
        .map(|entry| entry.expect("read an entry").file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| OsKind::BUILT_FOR != OsKind::Windows || name != "write.lock")
        .collect();
    names.sort();
    names
}

/// Run the built worker over the plan file `name` of the project in
/// `dir`, which holds `plan`, as [`run_worker`] does, handed `sets` for
/// its sets in place of [`sets_dir`].
pub(crate) fn run_keeping_sets_in(
    dir: &Path,
    sets: &Path,
    name: &str,
    plan: &str,
    args: &[&str],
) -> Run {
    read_run(wait_on(
        worker_keeping_sets_in(dir, sets, name, plan, args),
        &[],
    ))
}

/// The worker [`run_keeping_sets_in`] runs, not yet started.
fn worker_keeping_sets_in(
    dir: &Path,
    sets: &Path,
    name: &str,
    plan: &str,
    args: &[&str],
) -> Command {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join(name);
    fs::write(&plan_path, plan).expect("write the plan file");
    let mut command = worker_in(dir, Stdio::piped());
    command
        .arg("--root")
        .arg(&root)
        .arg("--plan")
        .arg(&plan_path)
        .args(["--system", &declared(), "--set", SET])
        .arg("--sets")
        .arg(sets)
        .args(rights_handed(
            OsKind::BUILT_FOR,
            RunsAs::AStandardUser,
            args,
        ))
        .args(args);
    command
}

/// What starts a program as root in a user namespace and a mount
/// namespace of its own (`unshare(1)`, util-linux): the test's own user is
/// [`NOT_ROOT`] there, and root is the first of the user's range of other
/// ids. So a file root writes there is no file of the user's, as on a
/// machine.
// Rests on a user namespace and a mount namespace (`unshare`), which
// Linux alone has.
#[cfg(target_os = "linux")]
const IN_A_NAMESPACE: [&str; 11] = [
    "unshare",
    "--user",
    "--map-user=1000",
    "--map-group=1000",
    "--map-auto",
    "--setuid",
    "0",
    "--setgid",
    "0",
    "--mount",
    "--",
];

/// The user and the group a worker that is not root runs as in
/// [`IN_A_NAMESPACE`]: the test's own, by another number.
// Rests on a user namespace and a mount namespace (`unshare`), which
// Linux alone has.
#[cfg(target_os = "linux")]
const NOT_ROOT: &str = "1000";

/// What becomes the user [`NOT_ROOT`] and then the program after it
/// (`setpriv(1)`, util-linux), started as root in [`IN_A_NAMESPACE`]. The
/// program keeps two capabilities, to change its user and its group, and
/// hands them to what it starts: they are all a `sudo` that is a script
/// needs to grant root ([`grants_root`]), where the machine's own is a
/// program that is root's and set-user-ID. Neither lets the worker write
/// a file that is root's as the user it is. With them it could make
/// itself root, which nothing in the worker does: no test here would
/// catch a worker that did.
// Rests on `setpriv` of util-linux in a user namespace, which Linux
// alone has.
#[cfg(target_os = "linux")]
const AS_NOT_ROOT: [&str; 11] = [
    "setpriv",
    "--reuid",
    NOT_ROOT,
    "--regid",
    NOT_ROOT,
    "--clear-groups",
    "--inh-caps",
    "+setuid,+setgid",
    "--ambient-caps",
    "+setuid,+setgid",
    "--",
];

/// The built worker, as cargo names it to this test's run.
pub(crate) fn built_worker() -> std::ffi::OsString {
    std::env::var_os("CARGO_BIN_EXE_lusid-apply")
        .expect("CARGO_BIN_EXE_lusid-apply is set: cargo and nextest name the worker to a test")
}

/// The last line of a `sudo` that is a script and grants root: the
/// command, run as root.
///
/// `env` stands between `setpriv` and the command: a program gains
/// root's capabilities as it is started as root, so `env` has them, and
/// `setpriv` itself does not. The system asks for one of them of whoever
/// starts a program by the link to a running process of another user's,
/// as the worker names its own binary. The command is handed the
/// script's own environment whole, as `sudo` hands it where the machine's
/// sudoers keeps it.
// Rests on `setpriv` of util-linux in a user namespace, which Linux
// alone has.
#[cfg(target_os = "linux")]
pub(crate) const RUNS_AS_ROOT: &str =
    "exec setpriv --reuid 0 --regid 0 --clear-groups -- env -- \"$@\"";

/// A `sudo` that grants root and wants no password, for a worker a
/// [`ScratchVarLib`] started as one that is not root: it drops its `-A`
/// and runs the command as root, whose exit is then its own, and runs no
/// helper ([`RUNS_AS_ROOT`]). A first argument that is not `-A` is no
/// call of the worker's.
// Rests on `setpriv` of util-linux in a user namespace, which Linux
// alone has.
#[cfg(target_os = "linux")]
pub(crate) fn grants_root() -> String {
    format!(
        "#!/bin/sh
[ \"$1\" = -A ] || {{ echo \"the stub sudo was not called with -A: $*\" >&2; exit 97; }}
shift
{RUNS_AS_ROOT}
"
    )
}

/// Who a worker on a [`ScratchVarLib`] runs as.
// Rests on a user namespace and a mount namespace (`unshare`), which
// Linux alone has.
#[cfg(target_os = "linux")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Who {
    /// Root, which writes the machine's sets itself.
    Root,

    /// A user that is not root, whose `sudo` is a script of the test's.
    NotRoot,
}

/// A machine whose `/var/lib` is a scratch directory, for a worker handed
/// no `--sets`: it keeps its set in the machine's own
/// `/var/lib/lusid/sets`, which is here a directory of the test's, so no
/// test reads or writes this machine's. Each worker runs in a user
/// namespace and a mount namespace of its own ([`IN_A_NAMESPACE`]), as
/// root or as a user that is not, with the scratch directory mounted at
/// `/var/lib`. So two workers here share one `/var/lib`, as two users of
/// one machine do. Each runs under a umask that leaves nothing to
/// another user, so what a set's mode comes to is the worker's doing.
///
/// Panics, by name, on a machine that gives the test no such namespace.
// Rests on a user namespace and a mount namespace (`unshare`), which
// Linux alone has.
#[cfg(target_os = "linux")]
pub(crate) struct ScratchVarLib {
    /// Holds `var-lib`, and each directory a worker here keeps its own
    /// things in. A program can be run from it.
    dir: TempDir,
}

// Rests on a user namespace and a mount namespace (`unshare`), which
// Linux alone has.
#[cfg(target_os = "linux")]
impl ScratchVarLib {
    pub(crate) fn new() -> Self {
        assert_a_namespace_with_root_and_a_user();
        let dir = TempDir::new_in(env!("CARGO_TARGET_TMPDIR")).expect("create the temp dir");
        fs::create_dir(dir.path().join("var-lib")).expect("create the scratch /var/lib");
        Self { dir }
    }

    /// The directory the worker named `name` keeps everything of its own
    /// in, with the directory its plan manages things under: `target`.
    pub(crate) fn dir_of(&self, name: &str) -> PathBuf {
        let dir = self.dir.path().join(name);
        fs::create_dir_all(dir.join("target")).expect("create the worker's directory");
        dir
    }

    /// The words that start `program` in a namespace of this machine, as
    /// root, with the scratch directory at `/var/lib`.
    fn in_the_namespace(&self, program: &[&str]) -> std::process::Command {
        const ENTER: &str = "mount --bind \"$0\" /var/lib && umask 077 && exec \"$@\"";
        let mut command = std::process::Command::new(IN_A_NAMESPACE[0]);
        command
            .args(&IN_A_NAMESPACE[1..])
            .args(["/bin/sh", "-c", ENTER])
            .arg(self.dir.path().join("var-lib"))
            .args(program);
        command
    }

    /// The built worker over `plan` as the worker named `name`, run as
    /// `who`, with `args` after the root, the plan, the facts and the
    /// set's name, and handed no `--sets`. Its `sudo` is the `sh` script
    /// `sudo`, first on its `PATH`: no worker here reaches this machine's.
    fn worker(&self, name: &str, who: Who, plan: &str, args: &[&str], sudo: &str) -> Command {
        self.worker_of_set(SET, name, who, plan, args, sudo)
    }

    /// [`worker`](Self::worker), told `set` as the name of its set.
    fn worker_of_set(
        &self,
        set: &str,
        name: &str,
        who: Who,
        plan: &str,
        args: &[&str],
        sudo: &str,
    ) -> Command {
        self.worker_with_programs(set, name, who, plan, args, &[("sudo", sudo)])
    }

    /// [`worker_of_set`](Self::worker_of_set), on a machine that holds
    /// each of `programs`, a name and the `sh` script of that name,
    /// first on the worker's `PATH`: its `sudo` is one of them.
    fn worker_with_programs(
        &self,
        set: &str,
        name: &str,
        who: Who,
        plan: &str,
        args: &[&str],
        programs: &[(&str, &str)],
    ) -> Command {
        let dir = self.dir_of(name);
        let root = dir.join("project");
        fs::create_dir_all(&root).expect("create the scratch project");
        let plan_path = root.join("plan.lusid");
        fs::write(&plan_path, plan).expect("write the plan file");
        let as_who: &[&str] = match who {
            Who::Root => &[],
            Who::NotRoot => &AS_NOT_ROOT,
        };
        let mut command = Command::from(self.in_the_namespace(as_who));
        command
            .arg(built_worker())
            .arg("--root")
            .arg(&root)
            .arg("--plan")
            .arg(&plan_path)
            .args(["--system", &declared(), "--set", set])
            .args(args);
        in_scratch(&mut command, &dir, Stdio::piped());
        command.env("PATH", path_with_programs(&dir, programs));
        command
    }

    /// Run the worker named `name` over `plan` as `who`, to its end, on
    /// a machine that holds each of `programs`, its `sudo` among them,
    /// answered with `answers` as [`run_worker`] is: for a machine with
    /// a stand-in for a program that writes under `/var/lib`.
    pub(crate) fn run_with_programs(
        &self,
        name: &str,
        who: Who,
        plan: &str,
        args: &[&str],
        programs: &[(&str, &str)],
        answers: &[Say],
    ) -> Run {
        let worker = self.worker_with_programs(SET, name, who, plan, args, programs);
        read_run(wait_on(worker, answers))
    }

    /// Run the worker named `name` over `plan` as `who`, to its end,
    /// answered with `answers` as [`run_worker`] is: see
    /// [`worker`](Self::worker).
    pub(crate) fn run(
        &self,
        name: &str,
        who: Who,
        plan: &str,
        args: &[&str],
        sudo: &str,
        answers: &[Say],
    ) -> Run {
        read_run(wait_on(self.worker(name, who, plan, args, sudo), answers))
    }

    /// Apply `plan` as root, as the worker named `name`, with every
    /// epoch approved, under `set` as the name of its set: another
    /// description of this machine's. Panics unless it succeeded.
    pub(crate) fn apply_of_set(&self, set: &str, name: &str, plan: &str) {
        let worker = self.worker_of_set(set, name, Who::Root, plan, &["--yes"], "exit 1");
        let run = read_run(wait_on(worker, &[]));
        assert_eq!(run.code, Some(0), "{run}");
    }

    /// Start the worker named `name` over `plan` as `who`, with `env`
    /// added to its environment, and do not wait on it: see
    /// [`worker`](Self::worker).
    pub(crate) fn start(
        &self,
        name: &str,
        who: Who,
        plan: &str,
        args: &[&str],
        sudo: &str,
        env: &[(&str, String)],
    ) -> Worker {
        let mut command = self.worker(name, who, plan, args, sudo).into_std();
        command.envs(env.iter().map(|(name, value)| (name, value)));
        Worker::start(command)
    }

    /// What stands under this machine's `/var/lib`, as root there sees
    /// it: a line for each path, the path under `/var/lib`, its user and
    /// group by number and its permission bits, as `lusid/sets 0:0 755`.
    pub(crate) fn var_lib_holds(&self) -> Vec<String> {
        let mut find = self.in_the_namespace(&[
            "find",
            "/var/lib",
            "-mindepth",
            "1",
            "-printf",
            "%P %U:%G %m\\n",
        ]);
        let output = within_budget("the listing of the scratch /var/lib", move || {
            find.stdin(Stdio::null()).output()
        })
        .expect("start find in the namespace");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_owned)
            .collect();
        lines.sort();
        lines
    }

    /// Put `to` in place of each `from` in the file at `path` under this
    /// machine's `/var/lib`, as root there, and keep the file's mode.
    /// `from` is read as a pattern of `sed`, and neither text holds a
    /// `|`.
    pub(crate) fn replace_in(&self, path: &str, from: &str, to: &str) {
        let (script, path) = (format!("s|{from}|{to}|g"), format!("/var/lib/{path}"));
        let mut sed = self.in_the_namespace(&["sed", "-i", &script, &path]);
        let output = within_budget("the edit under the scratch /var/lib", move || {
            sed.stdin(Stdio::null()).output()
        })
        .expect("start sed in the namespace");
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    /// What the file at `path` under this machine's `/var/lib` holds.
    pub(crate) fn read(&self, path: &str) -> String {
        fs::read_to_string(self.dir.path().join("var-lib").join(path))
            .expect("read the file under the scratch /var/lib")
    }
}

// Rests on a user namespace and a mount namespace (`unshare`), which
// Linux alone has.
#[cfg(target_os = "linux")]
impl Drop for ScratchVarLib {
    /// Give everything root wrote here back to the test's user, which
    /// could not remove it otherwise.
    fn drop(&mut self) {
        let owner = format!("{NOT_ROOT}:{NOT_ROOT}");
        let mut chown = self.in_the_namespace(&["chown", "--recursive", &owner]);
        chown.arg(self.dir.path()).stdin(Stdio::null());
        let given_back = within_budget("chown in the namespace", move || chown.output());
        // A test that failed is already unwinding, and a second panic
        // would lose its message.
        if !thread::panicking() {
            let output = given_back.expect("start chown in the namespace");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
    }
}

/// A machine whose `/etc` a test may write: each worker runs as root in a
/// user namespace and a mount namespace of its own, with an overlay over
/// this machine's `/etc` whose writes land in a scratch directory. So a
/// test puts a list at `/etc/lusid/list.toml`, the one file the worker
/// reads its list from, with nothing of this machine's written, and the
/// worker under test is handed no word of where the list lies.
///
/// A list this machine holds itself is hidden by one the test writes, and
/// is read by a test that writes none.
///
/// Panics, by name, on a machine that gives the test no such namespace.
// Rests on a user namespace and a mount namespace with an overlay over
// `/etc` (`unshare`), which Linux alone has.
#[cfg(target_os = "linux")]
pub(crate) struct Listed {
    /// The scratch directory and the target a plan manages things under.
    pub(crate) scratch: Scratch,
}

/// What starts a program as root in a user namespace and a mount
/// namespace of its own, with the overlay's upper directory as `$0` and
/// its work directory as `$1` mounted over `/etc`.
// Rests on a user namespace and a mount namespace with an overlay over
// `/etc` (`unshare`), which Linux alone has.
#[cfg(target_os = "linux")]
const OVER_ETC: [&str; 8] = [
    "unshare",
    "--user",
    "--map-root-user",
    "--mount",
    "--",
    "/bin/sh",
    "-c",
    "mount -t overlay overlay -o \"lowerdir=/etc,upperdir=$0,workdir=$1\" /etc && shift && exec \"$@\"",
];

// Rests on a user namespace and a mount namespace with an overlay over
// `/etc` (`unshare`), which Linux alone has.
#[cfg(target_os = "linux")]
impl Listed {
    /// A machine with no list of the test's own.
    pub(crate) fn new() -> Self {
        // In cargo's own temp dir: an overlay's upper directory may not
        // lie on every file system a machine keeps its temp dir on.
        let scratch = Scratch::where_a_program_runs();
        for name in ["etc-upper", "etc-work"] {
            fs::create_dir(scratch.dir.path().join(name)).expect("create the overlay's directory");
        }
        let listed = Self { scratch };
        listed.assert_an_overlay_over_etc();
        listed
    }

    /// A machine whose list holds `text`.
    pub(crate) fn with_list(text: &str) -> Self {
        let listed = Self::new();
        listed.write_list(text);
        listed
    }

    /// Put `text` in place as this machine's list, over any it holds.
    pub(crate) fn write_list(&self, text: &str) {
        let dir = self.scratch.dir.path().join("etc-upper").join("lusid");
        fs::create_dir_all(&dir).expect("create the scratch /etc/lusid");
        fs::write(dir.join("list.toml"), text).expect("write the list");
    }

    /// A machine whose list is a directory, which no worker can read as
    /// a file.
    pub(crate) fn with_a_list_that_cannot_be_read() -> Self {
        let listed = Self::new();
        let upper = listed.scratch.dir.path().join("etc-upper");
        fs::create_dir_all(upper.join("lusid").join("list.toml")).expect("create the directory");
        listed
    }

    pub(crate) fn target(&self) -> PathBuf {
        self.scratch.target()
    }

    /// What starts a program behind the overlay: the program and its
    /// arguments are added after.
    fn over_etc(&self) -> Command {
        let dir = self.scratch.dir.path();
        let mut command = Command::new(OVER_ETC[0]);
        command
            .args(&OVER_ETC[1..])
            .arg(dir.join("etc-upper"))
            .arg(dir.join("etc-work"));
        command
    }

    /// Run the worker over `plan` on this machine, with `args` after the
    /// root, the plan, the facts and its set, `env` added to its
    /// environment, and `answers` written to its stdin, one at each ask.
    pub(crate) fn run_with(
        &self,
        plan: &str,
        args: &[&str],
        env: &[(&str, &str)],
        answers: &[Say],
    ) -> Run {
        read_run(self.output_with(plan, args, env, answers))
    }

    /// Run the worker over `plan` on this machine with `args` it refuses
    /// before it writes an event: its exit code and its stdout.
    pub(crate) fn run_refused(&self, plan: &str, args: &[&str]) -> (Option<i32>, String) {
        let output = self.output_with(plan, args, &[], &[]);
        let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
        (output.status.code(), stdout)
    }

    fn output_with(
        &self,
        plan: &str,
        args: &[&str],
        env: &[(&str, &str)],
        answers: &[Say],
    ) -> Output {
        let dir = self.scratch.dir.path();
        let root = dir.join("project");
        fs::create_dir_all(&root).expect("create the scratch project");
        let plan_path = root.join("plan.lusid");
        fs::write(&plan_path, plan).expect("write the plan file");
        let mut command = self.over_etc();
        command
            .arg(built_worker())
            .arg("--root")
            .arg(&root)
            .arg("--plan")
            .arg(&plan_path)
            .args(["--system", &declared(), "--set", SET])
            .arg("--sets")
            .arg(sets_dir(dir))
            .args(args);
        in_scratch(&mut command, dir, Stdio::piped());
        command.envs(env.iter().copied());
        wait_on(command, answers)
    }

    /// Run the worker over `plan` on this machine, with its stdin closed.
    pub(crate) fn run(&self, plan: &str, args: &[&str]) -> Run {
        self.run_with(plan, args, &[], &[])
    }

    /// Open a session on this machine, as [`session`] does: the worker
    /// behind the overlay, started with `--session`, sent `opening`.
    pub(crate) fn session(&self, opening: &[u8]) -> Session {
        let dir = self.scratch.dir.path();
        let mut command = self.over_etc();
        command.arg(built_worker());
        as_a_session(&mut command, dir);
        Session::sent(Worker::start(command.into_std()), opening)
    }

    /// Panics, by name, unless this machine lets the test mount an
    /// overlay over `/etc` in a user namespace.
    fn assert_an_overlay_over_etc(&self) {
        let mut probe = self.over_etc().into_std();
        probe.arg("true").stdin(Stdio::null());
        let given = within_budget("the probe of an overlay over /etc", move || probe.output());
        let why = match given {
            Ok(output) if output.status.success() => return,
            Ok(output) => String::from_utf8_lossy(&output.stderr).trim().to_owned(),
            Err(error) => error.to_string(),
        };
        panic!(
            "this machine gives the test no mount space of its own with an overlay over /etc, \
             which a test of a worker on a listed machine needs to put a list at \
             /etc/lusid/list.toml: `{} <upper> <work> true` failed ({why}). It takes a kernel \
             that lets a user make a user namespace and mount an overlay in it, 5.11 or later",
            OVER_ETC.join(" ")
        );
    }
}

/// Panics, by name, unless this machine gives the test a user namespace
/// with root and a user that is not root in it: what a
/// [`ScratchVarLib`] runs each worker in.
// Rests on a user namespace and a mount namespace (`unshare`), which
// Linux alone has.
#[cfg(target_os = "linux")]
fn assert_a_namespace_with_root_and_a_user() {
    // A mount there too, as each worker is started behind one. With its
    // submounts, since a namespace of a user may not bind `/var/lib`
    // without them: a container that runs on the machine mounts under it.
    const PROBE: &str = "mount --rbind /var/lib /var/lib && exec \"$0\" \"$@\"";
    static GIVEN: OnceLock<Result<(), String>> = OnceLock::new();
    let given = GIVEN.get_or_init(|| {
        let mut probe = std::process::Command::new(IN_A_NAMESPACE[0]);
        probe
            .args(&IN_A_NAMESPACE[1..])
            .args(["/bin/sh", "-c", PROBE])
            .args(AS_NOT_ROOT)
            .arg("true")
            .stdin(Stdio::null());
        match within_budget("the probe of a user namespace", move || probe.output()) {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => Err(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
            Err(error) => Err(error.to_string()),
        }
    });
    if let Err(why) = given {
        panic!(
            "this machine gives the test no user namespace with root and a user that is not \
             root, which a test of a worker that is not root and keeps its set as root needs: \
             `{}` failed ({why}). Give the user a range in /etc/subuid and /etc/subgid on a \
             kernel that lets a user make a user namespace, with util-linux 2.39 or later",
            [
                &IN_A_NAMESPACE[..],
                &["/bin/sh", "-c", &format!("'{PROBE}'")],
                &AS_NOT_ROOT[..],
                &["true"]
            ]
            .concat()
            .join(" ")
        );
    }
}

/// This machine's OS, as a `--system` writes one: what a run that probes
/// has to be handed, since it is refused any other.
pub(crate) fn this_os() -> Value {
    static THIS_OS: OnceLock<Value> = OnceLock::new();
    THIS_OS
        .get_or_init(|| {
            // On a thread of its own: the read needs a runtime with more
            // than one thread, and a test may call this inside another.
            let read = || {
                runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .build()
                    .expect("build a runtime")
                    .block_on(Os::get())
                    .expect("read this machine's OS")
            };
            let os = thread::scope(|scope| scope.spawn(read).join());
            serde_json::to_value(os.expect("read this machine's OS")).expect("an OS is JSON")
        })
        .clone()
}

/// The name of the managed set every run here is handed as `--set`
/// unless its test hands it another.
pub(crate) const SET: &str = "lusid-test";

/// What every worker here is handed as `--system` unless its test hands
/// it another: a hostname and a user that are not the test machine's,
/// and the test machine's OS.
pub(crate) fn declared() -> String {
    json!({
        "hostname": "lusid-test-declared",
        "arch": "x86-64",
        "os": this_os(),
        "user": declared_user(OsKind::BUILT_FOR),
    })
    .to_string()
}

/// The user every worker here is handed, as an entry for a machine of
/// `os` declares one: a Windows entry's holds a home written the Windows
/// way, and no primary group.
fn declared_user(os: OsKind) -> Value {
    match os {
        OsKind::Linux | OsKind::Macos => json!({
            "name": "lusid-test-user",
            "home": "/home/lusid-test-user",
            "primary_group": "lusid-test-group",
        }),
        OsKind::Windows => json!({
            "name": "lusid-test-user",
            "home": r"C:\Users\lusid-test-user",
        }),
    }
}

/// Run the built worker over `plan` in `dir` as [`run_worker`] does,
/// handed `system` as its `--system` and `set` as its `--set`, and neither
/// argument where it is given none, with `args` after them. Its exit code,
/// its stdout and its stderr: a worker a test hands no facts, or no set,
/// writes no stream.
pub(crate) fn run_handed(
    dir: &Path,
    plan: &str,
    system: Option<&Value>,
    set: Option<&str>,
    args: &[&str],
) -> (Option<i32>, String, String) {
    let output = wait_on(worker_handed(dir, plan, system, set, args), &[]);
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// The worker [`run_handed`] runs, not yet started.
fn worker_handed(
    dir: &Path,
    plan: &str,
    system: Option<&Value>,
    set: Option<&str>,
    args: &[&str],
) -> Command {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join("plan.lusid");
    fs::write(&plan_path, plan).expect("write the plan file");
    let mut command = worker_in(dir, Stdio::piped());
    command
        .arg("--root")
        .arg(&root)
        .arg("--plan")
        .arg(&plan_path);
    if let Some(system) = system {
        command.arg("--system").arg(system.to_string());
    }
    if let Some(set) = set {
        command
            .args(["--set", set])
            .arg("--sets")
            .arg(sets_dir(dir));
    }
    command
        .args(rights_handed(
            OsKind::BUILT_FOR,
            RunsAs::AStandardUser,
            args,
        ))
        .args(args);
    command
}

/// The built worker with no argument yet and `stdout` as its stdout, with
/// everything it reads and writes of its own kept inside `dir`: the state
/// directory its records are in among them.
fn worker_in(dir: &Path, stdout: Stdio) -> Command {
    worker_under(dir, stdout, None)
}

/// [`worker_in`], under the umask `umask` where one is given, as `022`.
/// `sh` sets it and then becomes the worker, since a umask cannot be given
/// to a process any other way without `unsafe`.
fn worker_under(dir: &Path, stdout: Stdio, umask: Option<&str>) -> Command {
    let worker = built_worker();
    let mut command = match umask {
        None => Command::new(&worker),
        Some(umask) => {
            let mut command = Command::new("/bin/sh");
            command
                .arg("-c")
                .arg(format!("umask {umask} && exec \"$0\" \"$@\""))
                .arg(worker);
            command
        }
    };
    in_scratch(&mut command, dir, stdout);
    command
}

/// Run the built worker over `plan` in `dir`, with `args` after the root
/// and the plan, on a terminal, to its end: its exit code, and what it
/// wrote to the terminal, its stdout and its stderr both.
///
/// The program `script` gives it the terminal, a pseudo-terminal of its
/// own, in a session the worker leads: so the worker leads its process
/// group and has a terminal, as one a shell starts as a job does. No test
/// can give a process a terminal without `script` or `unsafe`.
// Rests on `script --quiet --return --command` of util-linux, which a
// Mac's `script` does not take.
#[cfg(target_os = "linux")]
pub(crate) fn run_on_a_terminal(dir: &Path, plan: &str, args: &[&str]) -> (Option<i32>, String) {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join("plan.lusid");
    fs::write(&plan_path, plan).expect("write the plan file");
    let worker = [
        env!("CARGO_BIN_EXE_lusid-apply"),
        "--root",
        &root.to_string_lossy(),
        "--plan",
        &plan_path.to_string_lossy(),
        "--system",
        &declared(),
        "--set",
        SET,
        "--sets",
        &sets_dir(dir).to_string_lossy(),
    ]
    .into_iter()
    .chain(args.iter().copied())
    .map(quoted)
    .collect::<Vec<_>>()
    .join(" ");

    let mut command = Command::new("script");
    // Quiet, with the worker's exit code as its own, and no file of what
    // the terminal showed. The shell becomes the worker.
    command
        .args(["--quiet", "--return", "--command"])
        .arg(format!("exec {worker}"))
        .arg("/dev/null");
    in_scratch(&mut command, dir, Stdio::piped());
    let output = wait_on(command, &[]);
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// Run the built worker over `plan` in `dir`, with `args` after the root
/// and the plan, as the leader of a session of its own with no terminal,
/// to its end.
///
/// The program `setsid` makes the session and then becomes the worker, so
/// the worker leads its session and its process group and has no
/// terminal, as one an SSH session's shell starts may. No test can make a
/// process lead a session with no terminal without `setsid` or `unsafe`.
// Rests on `setsid` of util-linux, which a Mac does not have.
#[cfg(target_os = "linux")]
pub(crate) fn run_leading_a_session(dir: &Path, plan: &str, args: &[&str]) -> Run {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join("plan.lusid");
    fs::write(&plan_path, plan).expect("write the plan file");
    let worker = worker_command(dir, &root, &plan_path, args, Stdio::piped());
    let worker = worker.as_std();
    let mut command = Command::new("setsid");
    // The exit code is the worker's, where `setsid` had to start it as a
    // child of its own.
    command
        .arg("--wait")
        .arg(worker.get_program())
        .args(worker.get_args());
    in_scratch(&mut command, dir, Stdio::piped());
    read_run(wait_on(command, &[]))
}

/// `word` as one word of a shell's command line, whatever it holds.
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''"))
}

/// Give `command` the environment of a worker in `dir`, which keeps
/// everything it reads and writes of its own inside `dir`, and `stdout` as
/// its stdout.
fn in_scratch(command: &mut Command, dir: &Path, stdout: Stdio) {
    command.env_clear();
    for (name, value) in scratch_variables(dir) {
        fs::create_dir_all(&value).expect("create a scratch directory");
        command.env(name, value);
    }
    command
        .stdin(Stdio::piped())
        .stdout(stdout)
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    // `SystemRoot` is Windows's own directory, which a program a worker
    // starts there may not start without: read on Windows 11, a `winget`
    // with none ended with its 0x8A150001 and printed nothing.
    for name in ["PATH", "USER", "SystemRoot"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
}

/// The variables [`in_scratch`] hands a worker in `dir`, each a scratch
/// directory inside `dir`, which a worker built for this system reads
/// its own directories from, and on Windows the one a program it starts
/// writes its temporary files in. So no worker of a test writes under
/// the directories of the user who runs the suite. A program of the
/// machine's own that a worker starts may still write there, as winget
/// writes its log.
//
// Note(cc): a run that holds a password makes its socket under the
// runtime directory, `<dir>/runtime/lusid/<16 letters>/s`, and a socket's
// address holds 107 bytes on Linux. Under cargo's own temp dir that
// leaves a checkout's path 52: in a deeper one such a test fails, and the
// run's error names the path. Trigger: a checkout that deep runs the
// suite.
pub(crate) fn scratch_variables(dir: &Path) -> Vec<(&'static str, PathBuf)> {
    match OsKind::BUILT_FOR {
        OsKind::Linux | OsKind::Macos => vec![
            ("HOME", dir.join("home")),
            ("XDG_CACHE_HOME", dir.join("cache")),
            ("XDG_DATA_HOME", dir.join("data")),
            ("XDG_RUNTIME_DIR", dir.join("runtime")),
            ("XDG_STATE_HOME", dir.join("state")),
        ],
        // `TEMP` is where a program a worker starts writes its
        // temporary files: read on Windows 11, a `winget` with no such
        // directory ended with the system's 0x80070005. The worker
        // itself reads `LOCALAPPDATA` alone.
        OsKind::Windows => vec![
            ("LOCALAPPDATA", dir.join("local-app-data")),
            ("TEMP", dir.join("temp")),
        ],
    }
}

/// A machine a way in staged a run on, as one user: the built worker as a
/// file of its own in a scratch directory, with the stage beside it, and
/// in the stage that user's own part. The worker knows its stage by where
/// its own file is, so a test of what a run was staged starts the worker
/// from here.
pub(crate) struct Machine {
    /// The scratch directory, which a worker here keeps everything of its
    /// own inside.
    dir: PathBuf,

    /// Who stages here: the name of this user's part of the stage.
    user: String,
}

impl Machine {
    /// The machine in `dir`, a directory a program can be run from
    /// ([`Scratch::where_a_program_runs`]).
    pub(crate) fn in_dir(dir: &Path) -> Self {
        let built = built_worker();
        let worker = Self::worker_file(dir);
        // A link where the two are on one file system, and else a copy.
        if fs::hard_link(&built, &worker).is_err() {
            fs::copy(&built, &worker).expect("copy the built worker");
        }
        let machine = Self {
            dir: dir.to_owned(),
            user: "deploy".to_owned(),
        };
        fs::create_dir_all(machine.runs()).expect("make the stage");
        machine
    }

    /// The worker's own file on the machine in `dir`, under the name a
    /// program has on this system.
    fn worker_file(dir: &Path) -> PathBuf {
        dir.join(format!("lusid-apply{}", std::env::consts::EXE_SUFFIX))
    }

    /// This machine as `user` stages on it: the one worker, and that
    /// user's own part of the stage.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn staged_on_by(&self, user: &str) -> Self {
        let machine = Self {
            dir: self.dir.clone(),
            user: user.to_owned(),
        };
        fs::create_dir_all(machine.runs()).expect("make the user's stage");
        machine
    }

    /// The directory of this user's stage that holds one directory for
    /// each run.
    pub(crate) fn runs(&self) -> PathBuf {
        self.dir.join("stage").join(&self.user).join("runs")
    }

    /// Stage a run under the name `start`, as a way in does: `plan` as the
    /// plan file of a project in the run's own directory, and a secret
    /// beside the project. Returns the run's directory.
    pub(crate) fn stage(&self, start: &str, plan: &str) -> PathBuf {
        let staged = self.runs().join(start);
        fs::create_dir_all(staged.join("project")).expect("stage the project");
        fs::write(staged.join("project").join("plan.lusid"), plan).expect("stage the plan file");
        fs::create_dir_all(staged.join("secrets")).expect("stage the secrets");
        fs::write(staged.join("secrets").join("api_token.age"), "sealed").expect("stage a secret");
        staged
    }

    /// The worker of this machine, over the project staged for the run
    /// `start` and told that the directory `told` names was staged for it,
    /// then `args`.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn worker_told(&self, start: &str, told: &str, args: &[&str]) -> Command {
        let mut command = self.worker_over(start);
        command
            .args(["--stage-of", &self.user])
            .arg("--staged")
            .arg(told)
            .args(args);
        command
    }

    /// The worker of this machine over the project staged for the run
    /// `start`, told nothing yet of what was staged.
    fn worker_over(&self, start: &str) -> Command {
        self.worker_at(&self.runs().join(start).join("project"))
    }

    /// The worker of this machine over the project at `project`, whose
    /// plan file is `plan.lusid`, told nothing of what was staged. It is
    /// handed no rights ([`rights_handed`]): each caller tells it of a
    /// staged directory, which a worker built for Windows refuses
    /// whatever its rights.
    fn worker_at(&self, project: &Path) -> Command {
        let mut command = Command::new(Self::worker_file(&self.dir));
        in_scratch(&mut command, &self.dir, Stdio::piped());
        command
            .arg("--root")
            .arg(project)
            .arg("--plan")
            .arg(project.join("plan.lusid"))
            .args(["--system", &declared(), "--set", SET])
            .arg("--sets")
            .arg(sets_dir(&self.dir));
        command
    }

    /// Stage a run under the name `start`, as the dev way does for a VM
    /// that mounts the project: a secret and a change set's file in the
    /// run's own directory, and nothing of a project. Returns the run's
    /// directory.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn stage_beside_a_mount(&self, start: &str) -> PathBuf {
        let staged = self.runs().join(start);
        fs::create_dir_all(staged.join("secrets")).expect("stage the secrets");
        fs::write(staged.join("secrets").join("api_token.age"), "sealed").expect("stage a secret");
        fs::write(staged.join("change-set.json"), "{}").expect("stage a change set's file");
        staged
    }

    /// Run the worker as the dev way starts it in a VM that mounts the
    /// project: over the project at `mount`, where it stands, and told
    /// that the run's directory is the one `start` names, then `args`. To
    /// its end, with its stdin closed. Panics as [`run_worker`] does.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn run_over_a_mount(&self, start: &str, mount: &Path, args: &[&str]) -> Run {
        let mut command = self.worker_at(mount);
        command
            .args(["--stage-of", &self.user, "--staged", start])
            .args(args);
        read_run(wait_on(command, &[]))
    }

    /// The worker of this machine, over the project staged for the run
    /// `start` and told that run's directory was staged for it, by its
    /// name, then `args`.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn worker_of(&self, start: &str, args: &[&str]) -> Command {
        self.worker_told(start, start, args)
    }

    /// Run the worker over what was staged for the run `start`, with
    /// `args` after it and its stdin closed, to its end. Panics as
    /// [`run_worker`] does.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn run(&self, start: &str, args: &[&str]) -> Run {
        read_run(wait_on(self.worker_of(start, args), &[]))
    }

    /// Start the worker as [`run`](Self::run) does, with `env` added to
    /// its environment, and do not wait on it.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn start(&self, start: &str, args: &[&str], env: &[(&str, String)]) -> Worker {
        let mut command = self.worker_of(start, args).into_std();
        command.envs(env.iter().map(|(name, value)| (name, value)));
        Worker::start(command)
    }

    /// Run this machine's worker over the plan file of the run `start`,
    /// told that the directory `told` names was staged for it, a name it
    /// refuses: its exit code and what it wrote to stdout and to stderr.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn run_told(&self, start: &str, told: &str) -> (Option<i32>, String, String) {
        let output = wait_on(self.worker_told(start, told, &["--yes"]), &[]);
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// Run this machine's worker over the plan file of the run `start`,
    /// with `--yes` and told the user's stage `user` and no directory in
    /// it, a command line it refuses: its exit code and what it wrote to
    /// stdout and to stderr.
    pub(crate) fn run_of_stage_alone(
        &self,
        start: &str,
        user: &str,
    ) -> (Option<i32>, String, String) {
        let mut command = self.worker_over(start);
        command.args(["--yes", "--stage-of", user]);
        let output = wait_on(command, &[]);
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }

    /// This machine's worker as what holds a run's directory for a start,
    /// told the name `start`.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    fn holder_of(&self, start: &str) -> Command {
        let mut command = Command::new(Self::worker_file(&self.dir));
        in_scratch(&mut command, &self.dir, Stdio::piped());
        command
            .args(["--stage-of", &self.user])
            .arg("--hold-staged")
            .arg(start);
        command
    }

    /// Have the directory of the run `start` made and held for its start,
    /// as a way in does through its session: this returns once the holder
    /// has said that the directory is made. A test then stages into it
    /// ([`stage`](Self::stage)).
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn hold(&self, start: &str) -> StartHold {
        let holder = Worker::start(self.holder_of(start).into_std());
        let stdout = holder.stdout();
        let said = within_budget("a run's directory to be held for its start", move || {
            let mut said = String::new();
            let _ = std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut said);
            said
        });
        assert_eq!(
            said,
            format!("{}\n", json!({ "held": start })),
            "the holder says the directory is made"
        );
        StartHold { holder }
    }

    /// Run this machine's worker as what holds the directory `told` names,
    /// a name it refuses, with its stdin closed: its exit code and what it
    /// wrote to stdout and to stderr.
    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn hold_refused(&self, told: &str) -> (Option<i32>, String, String) {
        let output = wait_on(self.holder_of(told), &[]);
        (
            output.status.code(),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    }
}

/// What holds a run's directory for a start, on a [`Machine`]: the worker
/// in its holding mode, whose stdin the test holds as a start's session
/// does. Dropping it ends that stdin.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) struct StartHold {
    holder: Worker,
}

#[cfg(unix)]
impl StartHold {
    /// End the holder's stdin, as a start that lets go does and as a
    /// session that closes does, and wait for the holder's end: its exit
    /// code.
    pub(crate) fn let_go(mut self) -> Option<i32> {
        drop(self.holder.stdin.take());
        let mut holder = self.holder;
        within_budget("what held a run's directory to end", move || {
            holder.wait().expect("wait on the holder")
        })
        .code()
    }

    /// Kill the holder outright, where it stands, and wait for its end.
    pub(crate) fn kill(mut self) {
        self.holder.kill().expect("kill the holder");
        let mut holder = self.holder;
        within_budget("the killed holder to end", move || {
            holder.wait().expect("wait on the holder")
        });
    }
}

/// A gate a held run waits at: a FIFO in a scratch directory. A worker
/// started with [`Gate::hold_at`] in its environment stops once it has
/// written its first event of that name, and writes no line after it,
/// until the test lets it go.
#[cfg(unix)]
pub(crate) struct Gate {
    path: PathBuf,
}

/// A run that is held at its gate. Dropping it lets the run go.
#[cfg(unix)]
pub(crate) struct Held {
    /// The gate's end the test holds, until the run is let go.
    gate: Option<fs::File>,
}

/// What a test writes into a gate to let go whoever waits there: one
/// line. A held run reads one byte of it, and a plan's command reads the
/// line ([`Gate::wait_command`]). The gate's end alone is not sure to let
/// anyone go: `lusid-apply/README.md`, "The hold", says why.
#[cfg(unix)]
const LET_GO: &[u8] = b"\n";

#[cfg(unix)]
impl Held {
    /// Let the run go and keep the gate's end open, for the test that a
    /// run let go waits for no end of its gate. The run is let go by the
    /// byte alone, for as long as what this returns is kept.
    pub(crate) fn let_go_and_keep_the_gate_open(mut self) -> fs::File {
        let mut gate = self.gate.take().expect("a held run's gate is open");
        gate.write_all(LET_GO).expect("write into the gate");
        gate
    }
}

#[cfg(unix)]
impl Drop for Held {
    fn drop(&mut self) {
        if let Some(mut gate) = self.gate.take() {
            // A run that has gone reads nothing, and the write then
            // fails: there is nobody to let go.
            let _ = gate.write_all(LET_GO);
        }
    }
}

#[cfg(unix)]
impl Gate {
    /// A gate in `dir`, which is there.
    pub(crate) fn new(dir: &Path) -> Self {
        let path = dir.join("gate");
        let made = std::process::Command::new("mkfifo")
            .arg(&path)
            .status()
            .expect("start mkfifo");
        assert!(made.success(), "mkfifo made the gate at {path:?}");
        Self { path }
    }

    /// The worker's environment variable that asks for a hold, and its
    /// value for a hold at the first event named `event`.
    pub(crate) fn hold_at(&self, event: &str) -> (&'static str, String) {
        (
            lusid_apply::Hold::VARIABLE,
            format!("{event}={}", self.path.display()),
        )
    }

    /// A shell command that waits at this gate until the test has it
    /// [`held`](Self::held) and lets it go, for a plan's command or a
    /// handler's: it reads the one line a test writes to let go. It
    /// fails where the gate has gone, and at a gate's end with no line.
    pub(crate) fn wait_command(&self) -> String {
        format!("read -r let_go < {}", self.path.display())
    }

    /// Wait until the run of `worker` is held at this gate, with no wait
    /// on a clock: the open returns once the run has opened the gate's
    /// other end. A worker that ends before it gets there closes its
    /// stdout, which fails the test at once with how the worker ended and
    /// what it wrote. One that does neither within [`RUN_BUDGET`] fails
    /// the test with what it has written so far, and so does one whose
    /// end is not known within the budget once its stdout is closed.
    pub(crate) fn held(&self, worker: &Worker) -> Held {
        let (said, heard) = mpsc::channel();
        let path = self.path.clone();
        let opened = said.clone();
        // Where the run never opens its end, this open returns once the
        // gate is dropped, which opens the other end itself.
        thread::spawn(move || {
            let gate = fs::OpenOptions::new().write(true).open(path);
            let _ = opened.send(Some(gate));
        });
        let stdout = worker.stdout.clone();
        thread::spawn(move || {
            stdout.wait_to_end();
            let _ = said.send(None);
        });
        match heard.recv_timeout(RUN_BUDGET) {
            Ok(Some(gate)) => Held {
                gate: Some(gate.expect("open the gate")),
            },
            Ok(None) => panic!(
                "the run ended before it was held at its gate: {}",
                worker.ended()
            ),
            Err(_) => panic!(
                "waited for a run to be held at its gate for {RUN_BUDGET:?}, and its stdout is still open\n--- stdout so far ---\n{}\n--- stderr so far ---\n{}",
                worker.stdout.so_far(),
                worker.stderr.so_far()
            ),
        }
    }
}

#[cfg(unix)]
impl Drop for Gate {
    /// Leave no run waiting at the gate, whatever became of the test: one
    /// that waits is let go, and one that comes later finds no gate, and
    /// ends there as failed.
    fn drop(&mut self) {
        // A FIFO opened to read and write waits for nobody, and counts as
        // the other end for a run that waits to open its own.
        let other_end = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.path);
        let _ = fs::remove_file(&self.path);
        // The run that waits is let go as a held one is, by a byte. With
        // nobody there to read it, it goes with the gate.
        if let Ok(mut other_end) = other_end {
            let _ = other_end.write_all(LET_GO);
        }
    }
}

/// Windows's case of a gate: a named pipe, which stands where Windows has
/// no FIFO. The test holds the pipe's server end and the run opens its
/// other end to read. The server's connect returns once the run has
/// opened it, so the run is held, and closing the server ends the run's
/// read, so the run is let go.
#[cfg(windows)]
pub(crate) struct Gate {
    /// The pipe's name, as `\\.\pipe\lusid-test-gate-<scratch>`, which
    /// Windows reads as an absolute path.
    name: String,

    /// The server end, until a run is held at it. Dropped with the gate,
    /// it leaves no run waiting: one that waits reads its end, and one
    /// that comes later finds no pipe, and ends there as failed.
    server: Mutex<Option<std::os::windows::io::OwnedHandle>>,
}

/// A run that is held at its gate. Dropping it lets the run go.
#[cfg(windows)]
pub(crate) struct Held {
    _gate: std::os::windows::io::OwnedHandle,
}

#[cfg(windows)]
impl Gate {
    /// A gate named for `dir`, a scratch directory of this test's alone.
    pub(crate) fn new(dir: &Path) -> Self {
        use std::os::windows::{
            ffi::OsStrExt,
            io::{FromRawHandle, OwnedHandle},
        };

        use windows_sys::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_OUTBOUND},
            System::Pipes::{CreateNamedPipeW, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE},
        };

        let scratch = dir.file_name().expect("a scratch directory has a name");
        let name = format!(r"\\.\pipe\lusid-test-gate-{}", scratch.to_string_lossy());
        let wide: Vec<u16> = std::ffi::OsStr::new(&name)
            .encode_wide()
            .chain([0])
            .collect();
        // SAFETY: `wide` is the name as 16-bit units with a zero at its
        // end, and lives through the call. The pipe takes the default
        // security, which a null pointer asks for.
        let server = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                0,
                0,
                0,
                std::ptr::null(),
            )
        };
        assert_ne!(
            server,
            INVALID_HANDLE_VALUE,
            "make the gate's pipe {name}: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: the call succeeded, so `server` is an open handle that
        // nothing else owns.
        let server = unsafe { OwnedHandle::from_raw_handle(server) };
        Self {
            name,
            server: Mutex::new(Some(server)),
        }
    }

    /// The worker's environment variable that asks for a hold, and its
    /// value for a hold at the first event named `event`.
    pub(crate) fn hold_at(&self, event: &str) -> (&'static str, String) {
        (
            lusid_apply::Hold::VARIABLE,
            format!("{event}={}", self.name),
        )
    }

    /// Wait until the run of `worker` is held at this gate, as Unix's
    /// case does, with no wait on a clock: the connect returns once the
    /// run has opened the pipe's other end. One gate holds one run.
    pub(crate) fn held(&self, worker: &Worker) -> Held {
        use std::os::windows::io::AsRawHandle;

        use windows_sys::Win32::{
            Foundation::{ERROR_PIPE_CONNECTED, GetLastError},
            System::Pipes::ConnectNamedPipe,
        };

        let (said, heard) = mpsc::channel();
        let server = self.server.lock().expect("lock the gate").take();
        let server = server.expect("a gate on Windows holds one run");
        let opened = said.clone();
        // Where the run never opens its end, this thread waits to the
        // end of the test's process.
        thread::spawn(move || {
            // SAFETY: the handle is open, and this thread owns it. With
            // no overlapped structure the call waits for the other end.
            let connected =
                unsafe { ConnectNamedPipe(server.as_raw_handle(), std::ptr::null_mut()) } != 0;
            // A run that opened its end before this call is connected
            // already, which the call says as a failure of this code.
            // SAFETY: the call reads this thread's last error.
            let connected = connected || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
            let _ = opened.send(Some(connected.then_some(server)));
        });
        let stdout = worker.stdout.clone();
        thread::spawn(move || {
            stdout.wait_to_end();
            let _ = said.send(None);
        });
        match heard.recv_timeout(RUN_BUDGET) {
            Ok(Some(gate)) => Held {
                _gate: gate.expect("wait for the run at the gate"),
            },
            Ok(None) => panic!(
                "the run ended before it was held at its gate: {}",
                worker.ended()
            ),
            Err(_) => panic!(
                "waited for a run to be held at its gate for {RUN_BUDGET:?}, and its stdout is still open\n--- stdout so far ---\n{}\n--- stderr so far ---\n{}",
                worker.stdout.so_far(),
                worker.stderr.so_far()
            ),
        }
    }
}

/// The lines of a record, each as its event with no envelope.
pub(crate) fn events_of(record: &str) -> Vec<Value> {
    record
        .lines()
        .map(|line| {
            let mut line: Value =
                serde_json::from_str(line).expect("a record's line is one JSON value");
            line["event"].take()
        })
        .collect()
}

/// The runs the worker in `scratch` lists, newest first. Panics unless
/// the listing exits 0 with one JSON value.
pub(crate) fn listed(scratch: &Scratch) -> Vec<Value> {
    let (code, stdout, stderr) = read_with(scratch.dir.path(), &["--list-runs"]);
    assert_eq!(code, Some(0), "{stderr}");
    let listing: Value = serde_json::from_str(&stdout).expect("the listing is one JSON value");
    listing["runs"].as_array().expect("a list of runs").clone()
}

/// The next `count` lines a follow writes, with the rest of the follow.
pub(crate) fn next_lines(
    mut followed: std::io::BufReader<Reading>,
    count: usize,
) -> (std::io::BufReader<Reading>, Vec<String>) {
    within_budget("a follow to write its lines", move || {
        let lines = (0..count)
            .map(|_| {
                let mut line = String::new();
                let read = std::io::BufRead::read_line(&mut followed, &mut line);
                assert_ne!(
                    read.expect("read the follow"),
                    0,
                    "the follow ended before its line {count}"
                );
                line
            })
            .collect();
        (followed, lines)
    })
}

/// Everything a follow writes from here to its end.
pub(crate) fn the_rest(mut followed: std::io::BufReader<Reading>) -> String {
    within_budget("a follow to end", move || {
        let mut rest = String::new();
        followed.read_to_string(&mut rest).expect("read the follow");
        rest
    })
}

/// What `wait` returns, which blocks on something a run does. Panics where
/// it has not returned within [`RUN_BUDGET`], which only a run that hangs
/// meets: the budget bounds a test that broke, and no test waits it out.
pub(crate) fn within_budget<T: Send + 'static>(
    what: &str,
    wait: impl FnOnce() -> T + Send + 'static,
) -> T {
    let (done, waited) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done.send(wait());
    });
    waited
        .recv_timeout(RUN_BUDGET)
        .unwrap_or_else(|_| panic!("waited for {what} for {RUN_BUDGET:?}"))
}

/// Wait until the run whose record is at `record` is over, with no wait on
/// a clock: a worker holds the lock on its record to the end of its
/// process, so a lock on the record is given once the worker has gone.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn wait_until_over(record: &Path) {
    let record = fs::File::open(record).expect("open the run's record");
    within_budget("a run to be over", move || {
        record.lock_shared().expect("lock the run's record");
    });
}

/// What a started process has written on one of its streams so far, and
/// whether the stream is over: the process closed it, or the test stopped
/// reading it ([`Worker::leave`]).
#[derive(Clone, Default)]
struct Written(Arc<(Mutex<Stream>, Condvar)>);

#[derive(Default)]
struct Stream {
    bytes: Vec<u8>,
    over: bool,
}

impl Written {
    /// Read `stream` on a thread of its own, to its end or until the other
    /// end of `staying` closes, whichever comes first. The stream is
    /// dropped as the thread ends.
    #[cfg(unix)]
    fn read(
        &self,
        mut stream: impl Read + AsFd + Send + 'static,
        staying: PipeReader,
    ) -> thread::JoinHandle<()> {
        let written = self.clone();
        thread::spawn(move || {
            let mut chunk = [0; 8192];
            let read = loop {
                let told = {
                    let mut waited = [
                        PollFd::new(stream.as_fd(), PollFlags::POLLIN),
                        PollFd::new(staying.as_fd(), PollFlags::POLLIN),
                    ];
                    match poll(&mut waited, PollTimeout::NONE) {
                        Err(Errno::EINTR) => continue,
                        Err(error) => break Err(error.into()),
                        // Nothing is ever written to `staying`: anything
                        // at all there is its other end's closing.
                        Ok(_) => waited[1].revents() != Some(PollFlags::empty()),
                    }
                };
                if told {
                    break Ok(());
                }
                match stream.read(&mut chunk) {
                    Ok(0) => break Ok(()),
                    Ok(read) => written.with(|stream| stream.bytes.extend(&chunk[..read])),
                    Err(error) => break Err(error),
                }
            };
            drop(stream);
            // Said before the thread fails, so that nothing waits on a
            // stream no thread reads.
            written.with(|stream| stream.over = true);
            read.expect("read a started process's stream");
        })
    }

    /// Windows's case: read `stream` on a thread of its own, to its end.
    /// Windows has no wait on two pipes at once, so nothing ends the
    /// reading sooner: [`Worker::leave`] is Unix's.
    #[cfg(windows)]
    fn read(&self, mut stream: impl Read + Send + 'static) {
        let written = self.clone();
        thread::spawn(move || {
            let mut chunk = [0; 8192];
            let read = loop {
                match stream.read(&mut chunk) {
                    Ok(0) => break Ok(()),
                    Ok(read) => written.with(|stream| stream.bytes.extend(&chunk[..read])),
                    Err(error) => break Err(error),
                }
            };
            drop(stream);
            written.with(|stream| stream.over = true);
            read.expect("read a started process's stream");
        });
    }

    /// Change what is held, and wake everything that waits on it.
    fn with(&self, change: impl FnOnce(&mut Stream)) {
        let (stream, changed) = &*self.0;
        change(&mut stream.lock().expect("lock a stream"));
        changed.notify_all();
    }

    /// Wait until `ready` holds of the stream, and return what `take`
    /// makes of it then.
    fn once<T>(&self, ready: impl Fn(&Stream) -> bool, take: impl FnOnce(&Stream) -> T) -> T {
        let (stream, changed) = &*self.0;
        let stream = changed
            .wait_while(stream.lock().expect("lock a stream"), |stream| {
                !ready(stream)
            })
            .expect("lock a stream");
        take(&stream)
    }

    /// Wait until the stream is over.
    fn wait_to_end(&self) {
        self.once(|stream| stream.over, |_| ());
    }

    /// Everything written, once the stream is over.
    fn to_end(&self) -> String {
        self.once(
            |stream| stream.over,
            |stream| String::from_utf8_lossy(&stream.bytes).into_owned(),
        )
    }

    /// Everything written so far.
    fn so_far(&self) -> String {
        let stream = self.0.0.lock().expect("lock a stream");
        String::from_utf8_lossy(&stream.bytes).into_owned()
    }
}

/// A read of one stream of a [`Worker`] from its start, as the process
/// writes it: a read waits for the next of it, and returns 0 once the
/// stream is over and all of it is read.
pub(crate) struct Reading {
    written: Written,
    at: usize,
}

impl Read for Reading {
    fn read(&mut self, into: &mut [u8]) -> std::io::Result<usize> {
        let at = self.at;
        let read = self.written.once(
            |stream| stream.over || stream.bytes.len() > at,
            |stream| {
                let rest = &stream.bytes[at..];
                let read = rest.len().min(into.len());
                into[..read].copy_from_slice(&rest[..read]);
                read
            },
        );
        self.at += read;
        Ok(read)
    }
}

/// A process a test started and does not wait on at once: the worker over
/// a plan, or as a read of the records. The test holds its stdin.
///
/// Its stdout and its stderr are read from its start, each by a thread of
/// its own, so that the process never waits on a pipe that is full while
/// the test waits on the process. A pipe can hold less than a run writes
/// before its hold: Linux makes one smaller than its usual 65536 bytes
/// for a user whose pipes together have reached
/// `fs.pipe-user-pages-soft` (pipe(7)), as on a machine that runs many
/// tests at once. Measured on Linux 6.12, such a pipe holds 8192 bytes.
pub(crate) struct Worker {
    /// Shared and behind a lock so that [`Gate::held`] can wait, on a
    /// thread it bounds, for the end of a worker it only borrows.
    child: Arc<Mutex<std::process::Child>>,
    id: u32,
    pub(crate) stdin: Option<std::process::ChildStdin>,
    stdout: Written,
    stderr: Written,
    /// The two reading threads stay for as long as this is open.
    // Used by `leave`, which is Unix's.
    #[cfg(unix)]
    staying: Option<PipeWriter>,
    // Used by `leave`, which is Unix's.
    #[cfg(unix)]
    readers: Vec<thread::JoinHandle<()>>,
}

impl Worker {
    /// Start `command`, whose three streams are pipes.
    fn start(mut command: std::process::Command) -> Self {
        let mut child = command.spawn().expect("start the lusid-apply binary");
        let stdin = child.stdin.take();
        let out = child.stdout.take().expect("the stdout is a pipe");
        let err = child.stderr.take().expect("the stderr is a pipe");
        let stdout = Written::default();
        let stderr = Written::default();
        #[cfg(unix)]
        let (staying, readers) = {
            let (left, staying) = std::io::pipe().expect("make a pipe");
            let for_stdout = left.try_clone().expect("clone a pipe's end");
            let readers = vec![stdout.read(out, for_stdout), stderr.read(err, left)];
            (Some(staying), readers)
        };
        #[cfg(windows)]
        {
            stdout.read(out);
            stderr.read(err);
        }
        Self {
            id: child.id(),
            child: Arc::new(Mutex::new(child)),
            stdin,
            stdout,
            stderr,
            #[cfg(unix)]
            staying,
            #[cfg(unix)]
            readers,
        }
    }

    fn child(&mut self) -> std::sync::MutexGuard<'_, std::process::Child> {
        self.child.lock().expect("lock the process")
    }

    pub(crate) fn id(&self) -> u32 {
        self.id
    }

    pub(crate) fn kill(&mut self) -> std::io::Result<()> {
        self.child().kill()
    }

    pub(crate) fn wait(&mut self) -> std::io::Result<std::process::ExitStatus> {
        self.child().wait()
    }

    // Used by tests that rest on Unix alone.
    #[cfg(unix)]
    pub(crate) fn try_wait(&mut self) -> std::io::Result<Option<std::process::ExitStatus>> {
        self.child().try_wait()
    }

    /// What the process writes to its stdout, from its start.
    pub(crate) fn stdout(&self) -> Reading {
        Reading {
            written: self.stdout.clone(),
            at: 0,
        }
    }

    /// Stop reading the process's stdout and its stderr, as a watcher that
    /// goes does: this returns once both pipes are closed at this end, so
    /// nobody reads what the process writes from here on.
    // Rests on a wait on two pipes at once, which ends a read of a
    // stream before the stream's end: Unix's `poll`.
    #[cfg(unix)]
    pub(crate) fn leave(&mut self) {
        drop(self.staying.take());
        let readers = std::mem::take(&mut self.readers);
        within_budget("a process's streams to be closed", move || {
            for reader in readers {
                reader.join().expect("a stream's reader ended");
            }
        });
    }

    /// How the process ended and everything it wrote, for a process whose
    /// stdout is over. Panics where it has not ended, or its stderr is
    /// still open, within [`RUN_BUDGET`].
    fn ended(&self) -> String {
        let (child, stdout, stderr) =
            (self.child.clone(), self.stdout.clone(), self.stderr.clone());
        within_budget("a process whose stdout is closed to end", move || {
            let mut child = child.lock().expect("lock the process");
            let status = child.wait().expect("wait on the lusid-apply binary");
            format!(
                "lusid-apply exited with {:?}\n--- stdout ---\n{}\n--- stderr ---\n{}",
                status.code(),
                stdout.to_end(),
                stderr.to_end()
            )
        })
    }
}

/// A worker started over `plan` in `dir`, with `args` after the root and
/// the plan and `env` added to its environment, and not waited on.
pub(crate) fn start_worker(
    dir: &Path,
    plan: &str,
    args: &[&str],
    env: &[(&str, String)],
) -> Worker {
    start_worker_under(dir, plan, args, env, None)
}

/// [`start_worker`], under the umask `umask` where one is given, as `000`.
pub(crate) fn start_worker_under(
    dir: &Path,
    plan: &str,
    args: &[&str],
    env: &[(&str, String)],
    umask: Option<&str>,
) -> Worker {
    Worker::start(worker_over(dir, plan, args, env, umask))
}

/// A worker started as [`start_worker`] starts one, which leads a session
/// it did not make itself, as the command an SSH session's shell becomes
/// does.
///
/// The program `setsid` makes the session and then becomes the worker,
/// as for [`run_leading_a_session`]: it is no leader of a process group
/// as the test starts it, so it makes no process of its own to do so
/// (`setsid(1)`).
// Rests on `setsid` of util-linux, which a Mac does not have.
#[cfg(target_os = "linux")]
pub(crate) fn start_worker_leading_a_session(
    dir: &Path,
    plan: &str,
    args: &[&str],
    env: &[(&str, String)],
) -> Worker {
    let worker = worker_over(dir, plan, args, env, None);
    let mut command = Command::new("setsid");
    command.arg(worker.get_program()).args(worker.get_args());
    in_scratch(&mut command, dir, Stdio::piped());
    let mut command = command.into_std();
    command.envs(env.iter().map(|(name, value)| (name, value)));
    Worker::start(command)
}

/// A worker started as [`start_worker`] starts one, with `stdout` and
/// `stderr` as its two streams out, each a pipe's end the test made.
// Used by a test that rests on Windows alone.
#[cfg(windows)]
pub(crate) fn start_worker_writing_to(
    dir: &Path,
    plan: &str,
    args: &[&str],
    stdout: std::os::windows::io::OwnedHandle,
    stderr: std::os::windows::io::OwnedHandle,
) -> std::process::Child {
    let mut command = worker_over(dir, plan, args, &[], None);
    command.stdout(stdout).stderr(stderr);
    command.spawn().expect("start the lusid-apply binary")
}

/// The built worker over `plan` in `dir`, with `args` after the root and
/// the plan and `env` added to its environment, its three streams pipes,
/// not yet started.
fn worker_over(
    dir: &Path,
    plan: &str,
    args: &[&str],
    env: &[(&str, String)],
    umask: Option<&str>,
) -> std::process::Command {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join("plan.lusid");
    fs::write(&plan_path, plan).expect("write the plan file");
    let mut command = worker_under(dir, Stdio::piped(), umask);
    command
        .arg("--root")
        .arg(&root)
        .arg("--plan")
        .arg(&plan_path)
        .args(["--system", &declared(), "--set", SET])
        .arg("--sets")
        .arg(sets_dir(dir))
        .args(rights_handed(
            OsKind::BUILT_FOR,
            RunsAs::AStandardUser,
            args,
        ))
        .args(args);
    let mut command = command.into_std();
    command.envs(env.iter().map(|(name, value)| (name, value)));
    command
}

/// How many of a stream's last lines a wait for a worker's end says where
/// it gives up ([`wait_for`]): the events a run wrote just before it
/// stood still.
const LINES_SAID: usize = 8;

/// Wait on a process that was started and not waited on, to its end, and
/// return its exit code and everything it wrote to stdout and to stderr.
/// Its stdin is closed first.
///
/// Where the process has not ended within [`RUN_BUDGET`], or a stream of
/// its is still open then, the panic ends with the last [`LINES_SAID`]
/// lines it has written so far on each stream: a run that stands still
/// ends on the last event it wrote, and the test's scratch directory, its
/// record with it, goes as the test fails.
pub(crate) fn wait_for(worker: Worker) -> (Option<i32>, String, String) {
    wait_for_within(RUN_BUDGET, worker)
}

/// As [`wait_for`], with `budget` in place of [`RUN_BUDGET`]: for the
/// test of what a wait that gives up says, which no test could wait
/// [`RUN_BUDGET`] for.
pub(crate) fn wait_for_within(
    budget: Duration,
    mut worker: Worker,
) -> (Option<i32>, String, String) {
    drop(worker.stdin.take());
    let (stdout, stderr) = (worker.stdout.clone(), worker.stderr.clone());
    let (done, waited) = mpsc::channel();
    thread::spawn(move || {
        let status = worker.wait().expect("wait on the lusid-apply binary");
        let _ = done.send((
            status.code(),
            worker.stdout.to_end(),
            worker.stderr.to_end(),
        ));
    });
    waited.recv_timeout(budget).unwrap_or_else(|_| {
        panic!(
            "waited for a worker to end for {budget:?}\n--- its stdout so far ends ---\n{}\n--- its stderr so far ends ---\n{}",
            last_lines(&stdout.so_far()),
            last_lines(&stderr.so_far())
        )
    })
}

/// The last [`LINES_SAID`] lines of `text`.
fn last_lines(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(LINES_SAID)..].join("\n")
}

/// Run the built worker in `dir` with `args` alone, with no `--root` and no
/// `--plan`, as a read of the records is started: its exit code and what it
/// wrote to stdout and to stderr.
pub(crate) fn read_with(dir: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let mut command = worker_in(dir, Stdio::piped());
    command.args(args);
    let output = wait_on(command, &[]);
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// A worker started in `dir` with `args` alone, as a read of the records is
/// started, and not waited on.
pub(crate) fn start_read(dir: &Path, args: &[&str]) -> Worker {
    let mut command = worker_in(dir, Stdio::piped()).into_std();
    command.args(args);
    Worker::start(command)
}

/// A worker started in `dir` with `args` alone, as a read of the records is
/// started, with `stdout` as its stdout and not waited on. The test holds
/// the pipe's other end, so the test says when the worker's reader goes.
pub(crate) fn start_read_writing_to(
    dir: &Path,
    args: &[&str],
    stdout: PipeWriter,
) -> std::process::Child {
    let mut command = worker_in(dir, stdout.into()).into_std();
    command.args(args);
    command.spawn().expect("start the lusid-apply binary")
}

/// Start `command` and wait on it to its end, answering it as a front end
/// that started it would: it reads each ask the worker writes, an
/// `EpochReady` or a `SudoAsks`, and then writes the next of `answers` to the worker's
/// stdin, with that ask's token where the answer is one that holds it.
/// The stdin is closed once the last is written. With no answer it is
/// closed at once.
///
/// An answer names its ask by a token that only the ask holds, so nothing
/// written before the worker has asked can answer it.
fn wait_on(mut command: Command, answers: &[Say]) -> Output {
    runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a runtime to wait on the worker")
        .block_on(async {
            let mut child = command.spawn().expect("start the lusid-apply binary");
            let mut stdin = child.stdin.take();
            let mut answers = answers.iter().peekable();
            if answers.peek().is_none() {
                stdin = None;
            }
            let stdout = child.stdout.take();
            let mut stderr = child.stderr.take().expect("the worker's stderr is a pipe");
            let answering = async {
                let mut written = Vec::new();
                // The token of each ask the worker has written, in order.
                let mut tokens: Vec<Value> = Vec::new();
                // A worker whose stdout is no pipe of this test's writes
                // its asks where the test cannot see them, and is answered
                // nothing.
                let Some(stdout) = stdout else {
                    return written;
                };
                let mut lines = BufReader::new(stdout);
                let mut line = Vec::new();
                loop {
                    line.clear();
                    let read = lines.read_until(b'\n', &mut line).await;
                    if !matches!(read, Ok(read) if read > 0) {
                        return written;
                    }
                    written.extend_from_slice(&line);
                    let ask = serde_json::from_slice::<Value>(&line)
                        .ok()
                        .and_then(|line| {
                            let event = &line["event"];
                            event.get("EpochReady").or(event.get("SudoAsks")).cloned()
                        });
                    let Some(ask) = ask else {
                        continue;
                    };
                    tokens.push(ask["token"].clone());
                    if let (Some(say), Some(to)) = (answers.next(), stdin.as_mut()) {
                        let asked = tokens.last().expect("the ask just read");
                        let answer = match say {
                            Say::Yes => answer_line(asked, "apply"),
                            Say::No => answer_line(asked, "abort"),
                            Say::YesToAsk(nth) => answer_line(&tokens[*nth], "apply"),
                            #[cfg(target_os = "linux")]
                            Say::YesOnceRan(script) => {
                                let ran = Command::new("/bin/sh").args(["-c", script]).output();
                                let ran = ran.await.expect("start the script");
                                assert!(
                                    ran.status.success(),
                                    "`{script}` failed: {}",
                                    String::from_utf8_lossy(&ran.stderr)
                                );
                                answer_line(asked, "apply")
                            }
                            #[cfg(unix)]
                            Say::Line(line) => line.clone(),
                            #[cfg(unix)]
                            Say::Holding(text) => {
                                text.replace(TOKEN, asked.as_str().expect("a token is a string"))
                            }
                        };
                        // A worker that reads no answer may have ended by
                        // now, and a write to a pipe nobody reads is no
                        // failure of the test.
                        let _ = to.write_all(answer.as_bytes()).await;
                        let _ = to.flush().await;
                    }
                    if answers.peek().is_none() {
                        stdin = None;
                    }
                }
            };
            let logging = async {
                let mut logged = Vec::new();
                let _ = stderr.read_to_end(&mut logged).await;
                logged
            };
            let ended = async {
                let (stdout, stderr) = tokio::join!(answering, logging);
                let status = child.wait().await?;
                Ok::<_, std::io::Error>(Output {
                    status,
                    stdout,
                    stderr,
                })
            };
            timeout(RUN_BUDGET, ended).await
        })
        .unwrap_or_else(|_| panic!("`lusid-apply` had not ended after {RUN_BUDGET:?}"))
        .expect("wait on the lusid-apply binary")
}

/// Run the worker as [`run_worker`] does, with a command line it refuses,
/// and return its exit code and what it wrote to stdout.
pub(crate) fn run_refused(dir: &Path, plan: &str, args: &[&str]) -> (Option<i32>, String) {
    let output = worker_output(dir, plan, args, &[]);
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
    )
}

/// Run the built worker over `plan` in `dir`, with `args` after the root
/// and the plan, answered with `answers`, one at each ask, to its end.
///
/// Panics unless stdout is a stream as every run writes it: each line an
/// event in its envelope, the first the version, and the sequence numbers
/// counting the lines from 0. So each test here holds that for its ending.
pub(crate) fn run_worker(dir: &Path, plan: &str, args: &[&str], answers: &[Say]) -> Run {
    read_run(worker_output(dir, plan, args, answers))
}

/// Run the built worker as [`run_worker`] does, on a machine whose `podman`
/// is the `sh` script `podman`, and its stdin closed, to its end. As
/// [`run_worker_with_programs`].
// Used by tests that rest on Linux alone.
#[cfg(target_os = "linux")]
pub(crate) fn run_worker_with_podman(dir: &Path, plan: &str, args: &[&str], podman: &str) -> Run {
    run_worker_with_programs(dir, plan, args, &[("podman", podman)])
}

/// Run the built worker as [`run_worker`] does, on a machine that holds
/// each of `programs`, a name and the `sh` script of that name, and its
/// stdin closed, to its end. The scripts stand first on the worker's
/// `PATH`, in a directory of their own inside `dir`, so `dir` must be one a
/// program can be run from. Panics as [`run_worker`] does.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn run_worker_with_programs(
    dir: &Path,
    plan: &str,
    args: &[&str],
    programs: &[(&str, &str)],
) -> Run {
    run_worker_with_programs_answering(dir, plan, args, programs, &[])
}

/// As [`run_worker_with_programs`], answered with `answers`, one at each
/// ask, as [`run_worker`] is. With none its stdin is closed at once.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn run_worker_with_programs_answering(
    dir: &Path,
    plan: &str,
    args: &[&str],
    programs: &[(&str, &str)],
    answers: &[Say],
) -> Run {
    run_plan_file_with_programs(dir, "plan.lusid", plan, args, programs, answers)
}

/// As [`run_worker_with_programs_answering`], over the plan file `name`
/// of the project in `dir`, which holds `plan`: for a run of another entry
/// of the machine, whose test hands it a `--set` of its own too.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn run_plan_file_with_programs(
    dir: &Path,
    name: &str,
    plan: &str,
    args: &[&str],
    programs: &[(&str, &str)],
    answers: &[Say],
) -> Run {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join(name);
    fs::write(&plan_path, plan).expect("write the plan file");
    let mut command = worker_command(dir, &root, &plan_path, args, Stdio::piped());
    command.env("PATH", path_with_programs(dir, programs));
    read_run(wait_on(command, answers))
}

/// Put each of `programs` in a directory of their own inside `dir`, and
/// return the `PATH` of a worker that finds them first, ahead of this
/// machine's own.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn path_with_programs(dir: &Path, programs: &[(&str, &str)]) -> std::ffi::OsString {
    let bin = dir.join("bin");
    fs::create_dir_all(&bin).expect("create the stubs' directory");
    for (name, script) in programs {
        // A shell writes the script, so this process never holds it open
        // for writing: a child that another test forks meanwhile would
        // inherit that, and the worker's start of the script would fail as
        // "text file busy".
        let written = std::process::Command::new("/bin/sh")
            .arg("-c")
            .arg("printf '%s' \"$1\" > \"$0\" && chmod 755 \"$0\"")
            .arg(bin.join(name))
            .arg(script)
            .status()
            .expect("start the shell that writes the stub");
        assert!(written.success(), "the stub {name} was written");
    }
    let mut path = bin.into_os_string();
    if let Some(rest) = std::env::var_os("PATH") {
        path.push(":");
        path.push(rest);
    }
    path
}

/// Read the stream `worker` writes on its stdout as far as its first event
/// named `event`: the rest of the stream, what was read, and that event.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn read_as_far_as(
    worker: &Worker,
    event: &'static str,
) -> (std::io::BufReader<Reading>, String, Value) {
    use std::io::BufRead as _;

    let stream = std::io::BufReader::new(worker.stdout());
    within_budget("the run to write the event", move || {
        let mut stream = stream;
        let mut read = String::new();
        loop {
            let mut line = String::new();
            let got = stream.read_line(&mut line).expect("read the stream");
            assert_ne!(got, 0, "the run ended before it wrote {event}: {read}");
            read.push_str(&line);
            let line: Value = serde_json::from_str(&line).expect("a line is one JSON value");
            if let Some(found) = line["event"].get(event) {
                return (stream, read, found.clone());
            }
        }
    })
}

/// Run the built worker as [`run_worker`] does, on a machine with no CA
/// certificates, and its stdin closed, to its end. The TLS stack reads its
/// certificates from the file `SSL_CERT_FILE` names where it is set, and
/// that is an empty file here. Panics as [`run_worker`] does.
// Used by a test that rests on Linux alone.
#[cfg(target_os = "linux")]
pub(crate) fn run_worker_with_no_ca_certificates(dir: &Path, plan: &str, args: &[&str]) -> Run {
    let root = dir.join("project");
    fs::create_dir_all(&root).expect("create the scratch project");
    let plan_path = root.join("plan.lusid");
    fs::write(&plan_path, plan).expect("write the plan file");
    let certificates = dir.join("no-ca-certificates.pem");
    fs::write(&certificates, "").expect("write the empty certificates file");
    let mut command = worker_command(dir, &root, &plan_path, args, Stdio::piped());
    command.env("SSL_CERT_FILE", &certificates);
    read_run(wait_on(command, &[]))
}

/// Run the built worker over the plan file at `plan_path` in the project
/// at `root`, each as its command line names it, with `args` after them
/// and its stdin closed, to its end. Panics as [`run_worker`] does.
pub(crate) fn run_worker_at(dir: &Path, root: &Path, plan_path: &Path, args: &[&str]) -> Run {
    read_run(worker_output_at(dir, root, plan_path, args, &[]))
}

/// As [`run_worker_at`], with a command line the worker refuses: its exit
/// code and what it wrote to stdout and to stderr.
pub(crate) fn run_refused_at(
    dir: &Path,
    root: &Path,
    plan_path: &Path,
    args: &[&str],
) -> (Option<i32>, String, String) {
    let output = worker_output_at(dir, root, plan_path, args, &[]);
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

/// What a worker that ended with `output` wrote, as a [`Run`]. Panics
/// unless its stdout is a stream as every run writes it.
fn read_run(output: Output) -> Run {
    Run::of(
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

impl Run {
    /// The run of a worker that exited with `code` and wrote `stdout` and
    /// `stderr`, as [`wait_for`] returns them. Panics unless its stdout is
    /// a stream as every run writes it.
    pub(crate) fn of(code: Option<i32>, stdout: String, stderr: String) -> Self {
        let events: Vec<Value> = stdout
            .lines()
            .enumerate()
            .map(|(number, line)| {
                let mut line: Value =
                    serde_json::from_str(line).expect("each line of stdout is one JSON value");
                assert_eq!(
                    line["seq"],
                    json!(number),
                    "line {number} carries its number:\n{stdout}"
                );
                assert!(
                    line["at"].is_string(),
                    "line {number} says when it was written:\n{stdout}"
                );
                line["event"].take()
            })
            .collect();
        assert_eq!(
            events.first(),
            Some(&json!({ "StreamVersion": { "version": STREAM_VERSION } })),
            "the stream opens with the version:\n{stdout}\n{stderr}"
        );
        Self {
            code,
            events,
            stdout,
            stderr,
        }
    }
}

/// A session's opening, as a sender writes it on the stdin of a worker
/// started with `--session`: the version, the request, each file behind
/// its header, and the line that begins.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) struct Opening(Vec<u8>);

#[cfg(unix)]
impl Opening {
    /// An opening that says its sender speaks `version` of the stream.
    pub(crate) fn of_version(version: u32) -> Self {
        Self(format!("{{\"version\":{version}}}\n").into_bytes())
    }

    /// An opening of this worker's own version, with `request` as its
    /// first file.
    pub(crate) fn asking(request: &Value) -> Self {
        Self::of_version(STREAM_VERSION).file(
            "request.json",
            "0600",
            request.to_string().as_bytes(),
        )
    }

    /// The opening with the file `name` after it, of the mode `mode`.
    pub(crate) fn file(mut self, name: &str, mode: &str, content: &[u8]) -> Self {
        let header = json!({ "put": name, "mode": mode, "bytes": content.len() });
        self.0.extend(format!("{header}\n").into_bytes());
        self.0.extend(content);
        self
    }

    /// The opening with the plan file `plan.lusid` of the project after
    /// it, which holds `plan`.
    pub(crate) fn plan(self, plan: &str) -> Self {
        self.file("project/plan.lusid", "0644", plan.as_bytes())
    }

    /// The whole opening: the line that begins is its last.
    pub(crate) fn begins(mut self) -> Vec<u8> {
        self.0.extend(b"{\"begin\":true}\n");
        self.0
    }

    /// The opening as far as it goes, with no line that begins.
    pub(crate) fn cut(self) -> Vec<u8> {
        self.0
    }
}

/// A request for a run of the plan file `plan.lusid`, with the facts and
/// the set every worker here is handed: `request` is what the run is, and
/// `more` each key beside those.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn asks_for(request: &str, more: Value) -> Value {
    let system: Value = serde_json::from_str(&declared()).expect("the declared facts are JSON");
    let mut asked = json!({
        "request": request,
        "plan": "plan.lusid",
        "system": system,
        "set": SET,
    });
    for (key, value) in more.as_object().expect("the keys are an object") {
        asked[key] = value.clone();
    }
    asked
}

/// The directory a session in `dir` is handed for its files, in place of
/// `/run/lusid`: inside `dir`.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn sessions_dir(dir: &Path) -> PathBuf {
    dir.join("run-lusid")
}

/// The directory of each session in `dir` that is there now, by its path.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn sessions_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(sessions_dir(dir).join("sessions")) else {
        return Vec::new();
    };
    entries
        .map(|entry| entry.expect("read a session's entry").path())
        .collect()
}

/// Give `command`, which names the worker, what a box's forced command
/// gives it: `--session`, with the sets and the sessions' directory of a
/// worker in `dir`, each a test's door. The sessions' directory is made
/// as the worker's own alone where it is missing, as a box's image makes
/// it.
// Rests on a sessions' directory made with a mode, which Unix alone has.
#[cfg(unix)]
fn as_a_session(command: &mut Command, dir: &Path) {
    use std::os::unix::fs::DirBuilderExt;

    let sessions = sessions_dir(dir);
    if !sessions.exists() {
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&sessions)
            .expect("make the sessions' directory");
    }
    command.arg("--session").arg("--sets").arg(sets_dir(dir));
    in_scratch(command, dir, Stdio::piped());
    command.env(lusid_apply::SESSIONS_VARIABLE, sessions);
}

/// A worker started in `dir` as a box starts its own, with `--session`
/// and nothing of a sender's on its command line, with `env` added to its
/// environment, and not waited on. The test holds its stdin, which is the
/// session's.
// Rests on a sessions' directory made with a mode, which Unix alone has.
#[cfg(unix)]
pub(crate) fn start_session(dir: &Path, env: &[(&str, String)]) -> Worker {
    let mut command = Command::new(built_worker());
    as_a_session(&mut command, dir);
    let mut command = command.into_std();
    command.envs(env.iter().map(|(name, value)| (name, value)));
    Worker::start(command)
}

/// Write `bytes` on the stdin of `worker`, which stays open. A worker
/// that has ended takes none, which is no failure of the test: a session
/// that is refused reads nothing after what it refused.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn send(worker: &mut Worker, bytes: &[u8]) {
    let stdin = worker.stdin.as_mut().expect("the stdin is a pipe");
    match stdin.write_all(bytes).and_then(|()| stdin.flush()) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => {}
        Err(error) => panic!("write on the session's stdin: {error}"),
    }
}

/// How a session ended and what its worker wrote.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) struct Session {
    pub(crate) code: Option<i32>,
    /// Stdout after its first line, which is the worker's version: what
    /// the start writes with no session.
    pub(crate) stdout: String,
    pub(crate) stderr: String,
}

#[cfg(unix)]
impl fmt::Display for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "lusid-apply --session exited with {:?}\n--- stdout after its version ---\n{}\n--- stderr ---\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

#[cfg(unix)]
impl Session {
    /// Send `opening` to `worker`, close the session's stdin and wait for
    /// the worker's end.
    pub(crate) fn sent(mut worker: Worker, opening: &[u8]) -> Self {
        send(&mut worker, opening);
        Self::ended(worker)
    }

    /// Close the stdin of `worker` and wait for its end. Panics unless
    /// its stdout opens with the worker's own version of the stream, as
    /// the first line of a stream says it.
    pub(crate) fn ended(worker: Worker) -> Self {
        let (code, stdout, stderr) = wait_for(worker);
        let (first, rest) = stdout.split_once('\n').unwrap_or((&stdout, ""));
        let first: Value = serde_json::from_str(first).unwrap_or_else(|_| {
            panic!("a session's stdout opens with one JSON line:\n{stdout}\n{stderr}")
        });
        assert_eq!(
            (&first["seq"], &first["event"]),
            (
                &json!(0),
                &json!({ "StreamVersion": { "version": STREAM_VERSION } })
            ),
            "a session's stdout opens with the worker's version:\n{stdout}\n{stderr}"
        );
        Self {
            code,
            stdout: rest.to_owned(),
            stderr,
        }
    }

    /// The stream the session's stdout holds after its first line, as a
    /// [`Run`]: a run's as far as the line that names it, or the whole of
    /// a refused session's.
    pub(crate) fn stream(&self) -> Run {
        Run::of(self.code, self.stdout.clone(), self.stderr.clone())
    }

    /// The error of a session that was refused in its opening: the
    /// worker exited 2, and its stdout holds the stream of a run that
    /// never began, the version and a final event of the kind `Session`.
    pub(crate) fn refused(&self) -> Value {
        assert_eq!(self.code, Some(2), "{self}");
        let stream = self.stream();
        assert_eq!(
            stream.events.len(),
            2,
            "a version and a final event: {self}"
        );
        let error = stream.events[1]["RunEnded"]["Failed"]["error"].clone();
        assert_eq!(error["kind"], "Session", "{self}");
        error
    }
}

/// Open a session in `dir`: start the worker as a box starts its own,
/// send it `opening`, close its stdin and wait for its end.
// Rests on a sessions' directory made with a mode, which Unix alone has.
#[cfg(unix)]
pub(crate) fn session(dir: &Path, opening: &[u8]) -> Session {
    Session::sent(start_session(dir, &[]), opening)
}

/// The one run `dir` keeps a record of, once its worker has ended with
/// `code`: its whole stream, as its record holds it.
// Used by tests that rest on Unix alone.
#[cfg(unix)]
pub(crate) fn recorded(dir: &Path, code: Option<i32>) -> Run {
    let kept = records(dir);
    assert_eq!(kept.len(), 1, "one record: {kept:?}");
    Run::of(code, kept[0].1.clone(), String::new())
}

/// The event a run asks with. A run held there has written its ask, and
/// has not yet looked who is there to answer it.
pub(crate) const AT_THE_ASK: &str = "EpochReady";

/// A front end attached to the run `run` through the worker's reading
/// mode, with `flags` after `--show-run <run> --follow`, which has read the
/// run as far as its ask: so it is attached, where it attaches at all. It
/// stands in for the terminal UI, which no test has a terminal for. With
/// it comes the token of the ask it read, which its answer holds.
pub(crate) fn attached_at_the_ask(
    scratch: &Scratch,
    run: &str,
    flags: &[&str],
) -> (Worker, std::io::BufReader<Reading>, Value) {
    let (front_end, followed, ask) = attached_as_far_as(scratch, run, flags, AT_THE_ASK);
    (front_end, followed, ask["token"].clone())
}

/// As [`attached_at_the_ask`], for a front end that has read the run as
/// far as its first event named `event`, which comes with it.
pub(crate) fn attached_as_far_as(
    scratch: &Scratch,
    run: &str,
    flags: &[&str],
    event: &'static str,
) -> (Worker, std::io::BufReader<Reading>, Value) {
    let args = [&["--show-run", run, "--follow"], flags].concat();
    let front_end = start_read(scratch.dir.path(), &args);
    let followed = std::io::BufReader::new(front_end.stdout());
    let (followed, read) = within_budget("a front end to read the event", move || {
        let mut followed = followed;
        loop {
            let mut line = String::new();
            let read =
                std::io::BufRead::read_line(&mut followed, &mut line).expect("read the follow");
            assert_ne!(read, 0, "the follow ended before it wrote {event}");
            if let Some(read) = events_of(&line)[0].get(event) {
                return (followed, read.clone());
            }
        }
    });
    (front_end, followed, read)
}

/// Write `answer` on the stdin of `front_end`, as the terminal UI writes
/// its answer on the stdin of the worker it started.
pub(crate) fn answer(front_end: &mut Worker, answer: &str) {
    let stdin = front_end
        .stdin
        .as_mut()
        .expect("the front end's stdin is a pipe");
    stdin
        .write_all(answer.as_bytes())
        .expect("write the answer");
    stdin.flush().expect("flush the answer");
}

/// The name of the one run `scratch` keeps a record of.
pub(crate) fn only_run(scratch: &Scratch) -> String {
    let kept = records(scratch.dir.path());
    assert_eq!(kept.len(), 1, "one record: {kept:?}");
    kept[0].0.clone()
}

/// A plan that holds no item, for the harness's own tests.
const NO_ITEM: &str = "name: \"scratch\"\nversion: \"0.1.0\"\n\nsetup: (params, system) => []\n";

/// Each `--rights` the command line of `command` holds, by its value.
fn rights_on(command: &std::process::Command) -> Vec<String> {
    let args: Vec<String> = command
        .get_args()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    args.windows(2)
        .filter(|pair| pair[0] == "--rights")
        .map(|pair| pair[1].clone())
        .collect()
}

/// The rule for each system, and then, on this one, the four places
/// that build the command line of a run every system starts.
#[test]
fn a_run_s_command_line_holds_a_standard_user_s_rights_on_windows_where_its_test_hands_none_the_test_s_own_alone_where_it_hands_one_and_none_where_it_asks_for_the_session_s_and_on_linux_and_on_a_mac_the_harness_adds_none()
 {
    let none: [&str; 0] = [];
    let hands_none = ["--yes"];
    let hands_its_own = ["--rights", "administrator", "--preview"];

    let handed = |os, runs_as, args: &[&str]| rights_handed(os, runs_as, args).to_vec();
    let (windows, standard, sessions) =
        (OsKind::Windows, RunsAs::AStandardUser, RunsAs::TheSession);
    assert_eq!(
        handed(windows, standard, &hands_none),
        ["--rights", "standard"]
    );
    assert_eq!(handed(windows, standard, &hands_its_own), none);
    assert_eq!(handed(windows, sessions, &hands_none), none);
    assert_eq!(handed(windows, sessions, &hands_its_own), none);
    for os in [OsKind::Linux, OsKind::Macos] {
        for runs_as in [standard, sessions] {
            assert_eq!(handed(os, runs_as, &hands_none), none, "{os:?} {runs_as:?}");
            assert_eq!(
                handed(os, runs_as, &hands_its_own),
                none,
                "{os:?} {runs_as:?}"
            );
        }
    }

    // The command lines themselves, as this system's build makes them.
    let scratch = Scratch::new();
    let dir = scratch.dir.path();
    let (root, plan_path) = (dir.join("project"), dir.join("project").join("plan.lusid"));
    let plan = NO_ITEM;
    let run_of = |runs_as, args: &[&str]| -> Vec<std::process::Command> {
        let piped = Stdio::piped;
        let run = worker_command_as(dir, &root, &plan_path, runs_as, args, piped()).into_std();
        if runs_as == RunsAs::TheSession {
            return vec![run];
        }
        vec![
            run,
            worker_command(dir, &root, &plan_path, args, piped()).into_std(),
            worker_over(dir, plan, args, &[], None),
            worker_keeping_sets_in(dir, &sets_dir(dir), "plan.lusid", plan, args).into_std(),
            worker_handed(dir, plan, None, Some(SET), args).into_std(),
        ]
    };
    let added: &[&str] = match OsKind::BUILT_FOR {
        OsKind::Windows => &["standard"],
        OsKind::Linux | OsKind::Macos => &[],
    };
    for command in run_of(standard, &hands_none) {
        assert_eq!(rights_on(&command), added, "{command:?}");
    }
    for command in run_of(standard, &hands_its_own) {
        assert_eq!(rights_on(&command), ["administrator"], "{command:?}");
    }
    for command in run_of(sessions, &hands_none) {
        assert_eq!(rights_on(&command), none, "{command:?}");
    }
}

/// [`sets_of_a_run`] says where such a run keeps its set, and
/// [`sets_in`] lists it: an apply of a plan with no item, started as
/// every test here starts one, writes its set there, and makes neither
/// of the two sets' directories but that one.
#[test]
fn an_apply_whose_test_hands_it_no_side_and_no_rights_keeps_its_set_where_the_harness_says_on_this_system_and_makes_no_other_sets_directory()
 {
    let scratch = Scratch::new();
    let dir = scratch.dir.path();

    scratch.apply(NO_ITEM);

    let kept = sets_of_a_run(dir);
    assert_eq!(sets_in(&kept), [format!("{SET}.json")]);
    let made: Vec<PathBuf> = [sets_dir(dir), users_sets(dir)]
        .into_iter()
        .filter(|sets| sets.exists())
        .collect();
    assert_eq!(made, [kept]);
}

#[test]
fn the_last_lines_of_a_text_are_its_last_eight_and_all_of_a_shorter_one() {
    let ten: Vec<String> = (0..10).map(|line| line.to_string()).collect();

    assert_eq!(last_lines(&ten.join("\n")), ten[2..].join("\n"));
    assert_eq!(last_lines("one\ntwo\n"), "one\ntwo");
    assert_eq!(last_lines(""), "");
}
