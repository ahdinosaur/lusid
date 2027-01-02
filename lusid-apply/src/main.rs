//! `lusid-apply` CLI entry point. Tracing goes to stderr so stdout stays
//! clean for the [`AppUpdate`](lusid_apply_stdio::AppUpdate) JSON stream,
//! whose final event says how the run ended. The error of a failed run is
//! in that event, and logged here after it, as the message that event
//! holds: the run's secrets are redacted in both. The rest of the log is
//! not redacted, and holds a command's text as the plan wrote it.
//!
//! Exit codes:
//! - `0` on a clean run (apply, `--preview` or `--parse-only`). A preview
//!   exits `0` whether or not its change set holds a change. `--notices`
//!   exits `0` once it has printed, and `2` where stdout took no more.
//! - `1` on plan / validation / cycle / secrets / host-path errors - the
//!   plan or its declared targets are wrong.
//!   Under `--offline`, a run that covers an item that cannot be applied
//!   to a machine that is not booted is such a plan error, before any
//!   probe.
//! - `2` on IO / context / system / JSON-parameter errors - the operator's
//!   environment is wrong - a run's record that cannot be kept among them,
//!   and on a `--select` name that names no atom of
//!   the plan, as on a command line that does not read. A `--plan` that
//!   lies outside the project at `--root` is such a command line, and
//!   writes no stream. So is a run with no `--system`: the worker reads
//!   no fact off its machine in its place. So is a run with no `--set`, or
//!   one whose `--set` is no set's name. A run whose managed set cannot
//!   be read, or an apply that cannot keep it, exits `2` by its final
//!   event, before any probe: a set that is not root's own, one of
//!   another version or another name, one another run writes, and an
//!   apply by a worker that is not root and was not granted root under
//!   `sudo` to keep it. A run whose
//!   `--system` declares another OS than the machine's exits `2` too, by
//!   its final event, before any probe. So does a run with a step under
//!   `sudo` that `sudo` did not grant root as it began, as where the
//!   password it was given is wrong.
//! - `3` where the change set of `--change-set` was not applied in full:
//!   it was refused before any probe, or the run stopped at an epoch that
//!   is not as it approved: the machine or the plan has changed since the
//!   preview, or an earlier change of the run did other than the preview
//!   predicted. A fresh preview gives a change set that fits.
//! - `4` where a run needs approval: it asked, and nobody was there to
//!   answer. Nothing failed. Under `--change-set` the ask is about an atom
//!   the preview could not probe that turns out to change: a fresh preview
//!   can probe that atom, and its change set holds the change. An apply
//!   or a preview that has a step under `sudo` ends so too where `sudo`
//!   asks for a password and nobody gave it in the ten minutes the run
//!   waits for a person to attach, before any probe.
//! - `5` where the machine holds a list of the kinds of change it takes,
//!   and the run holds what the list does not allow. A fresh preview
//!   mends nothing: the description or the list is changed.
//! - `5` too where `--show-run` or `--cancel-run` names a run this
//!   machine keeps no record of: a mode that runs no plan.
//! - `7` where `--cancel-run` names a run that is over.
//! - `130` where a run was aborted: a front end said no to an ask, or the
//!   run was canceled, by `--cancel-run` or by `SIGTERM` or `SIGINT` to
//!   its process (mirrors the SIGINT convention so shells / CI can
//!   distinguish "the run was stopped" from "something broke").
//!
//! The worker never exits `6`: that is `lusid`'s own, for a run it left in
//! flight.
//!
//! An apply and a preview take `SIGTERM` and `SIGINT` as a cancel: the run
//! stops before the next thing it would start, and ends as aborted with
//! its final event. A run that only parses takes neither, and a worker
//! killed outright writes no final event.
//!
//! The code of a run is read off the ending its final event says, by
//! [`RunEnding::exit_code`](lusid_apply_stdio::RunEnding::exit_code): the
//! one table that gives a run's code to its worker and to every reader of
//! its record. A run that succeeded whose final event could not be written,
//! or could not be synced to the disk in its record, exits as the error of
//! that write ends a run, with `2`.
//!
//! A run started with `--carry-on` has a session of its own, with no
//! terminal, which the worker makes as it starts. A worker that leads a
//! process group and has a terminal cannot, and exits `2` with no stream,
//! as on a command line that does not read. Stdout is then the stream as
//! far as the line that names the run, its second, and the record alone
//! holds the rest: whoever started the run follows it there, with
//! `--show-run`. No write to stdout or to the log waits where that is a
//! pipe or a socket, so a starter that does not read holds no run, and a
//! line of the log that is not taken is lost. A run whose record could not
//! be begun names no run, and all of its stream is on stdout.
//!
//! A run started with `--staged` was staged a directory of its own, which
//! it removes at its end, however it ended: a way in that stages for a run
//! may be gone by then. The directory is one of the stage beside this
//! worker's own file, in the part of it that is one user's alone:
//! `--staged` takes the directory's one name, and `--stage-of` that user's.
//! A name that is not one part of a path, or that no directory stands
//! under, exits `2` with no stream, and removes nothing. So does a
//! `--stage-of` with neither `--staged` nor `--hold-staged` beside it.
//!
//! `--hold-staged` runs no plan: it makes such a directory and holds it for
//! the start that will stage into it, until its stdin ends. Stdout is one
//! line of JSON, `{"held":"<name>"}`, once the directory is made. It exits
//! `0` once it has let the directory go, and `2`, with nothing on stdout,
//! where it could not make it.
//!
//! `--keep-set` runs no plan: it keeps the machine's managed set, as root,
//! for a worker that is not root, which starts it under `sudo`, until its
//! stdin ends. Stdout is one line of JSON, `{"kept":"<name>"}`, once the
//! set is written. It exits `0` once it has let the set go, and `2`, with
//! nothing on stdout and the refusal on stderr, where it could not keep it.
//!
//! `--list-runs` and `--show-run` read the records of this machine's runs
//! and run no plan: stdout is then the listing, or the record's lines, and
//! no stream of the start's own. `--show-run` takes `--from`, the line to
//! start at, `--within`, which writes a part of the record and no more,
//! and `--follow`, which goes on with a run in flight to its end. A follow from the run's start takes `--answers`: whoever started
//! it answers that run's asks on this start's stdin. Each exits `0` once
//! it has written what it read, whatever became of the runs it read of,
//! `5` as above, and `2` where the records cannot be read, or where a
//! follow is to start past the end of a run that has ended.
//!
//! `--cancel-run` asks a run in flight to stop, and runs no plan either.
//! It exits `0` once the cancel is written to the run, and does not wait
//! for the run's end.
//!
//! `--session` is how a box that takes sessions alone starts its own
//! worker, under sshd's forced command: the start is told nothing on its
//! command line, and reads which start it is from its stdin, the
//! session's opening. Stdout opens with one line, this worker's version of
//! the stream, and after it holds what the start writes with no session:
//! a run's stream as far as the line that names the run, since such a run
//! always carries on, the listing, or a record's lines. Each exits as it
//! does with no session. A session refused in its opening exits `2`, and
//! its stdout holds the stream of a run that never began: the version and
//! a final event of the kind `Session`. See the crate README, "A
//! session".

use clap::{ArgGroup, Parser};
use lusid_plan::SelectionName;
use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};
use tracing::{debug, error, warn};
use tracing_subscriber::{EnvFilter, fmt};

use lusid_apply::{
    ApplyOptions, Approval, Hold, Holder, Landed, Mode, OwnSessionError, Project, Read, ReadError,
    Request, Rights, RunNotSucceeded, RunRequest, SESSIONS_DIR, SESSIONS_VARIABLE, SetName, Side,
    Staged, apply, keep_until_let_go, never_wait_on, own_session, plan_in_project, read_records,
    read_rest, read_version, refuse_session, say_secrets_wrote, session_version_line,
    starts_as_root_for_a_worker,
};
use lusid_apply_stdio::{RunName, SessionPart};
use lusid_ctx::{Paths, PathsError};
use lusid_system::System;

/// Every argument that says something of a plan or of a run of one, which
/// a read of the records takes none of. `stage_of` is not here, since what
/// holds a run's directory takes it and none of these: it names what it
/// conflicts with itself.
const OF_A_RUN: [&str; 25] = [
    "root_path",
    "plan_path",
    "system",
    "set",
    "sets",
    "rights",
    "side",
    "lock",
    "listed",
    "kinds",
    "offline",
    "params_json",
    "identity_path",
    "secrets_dir",
    "project_secrets_dir",
    "guest_mode",
    "parse_only",
    "preview",
    "write_lock",
    "yes",
    "change_set",
    "change_set_name",
    "select",
    "carry_on",
    "staged",
];

/// Every argument a worker started with `--session` takes none of: all
/// but `--sets`, a test's door, and `--log`. What each of them says comes
/// in the session's request, or is the box's own to say.
const NOT_OF_A_SESSION: [&str; 37] = [
    "root_path",
    "plan_path",
    "system",
    "set",
    "rights",
    "side",
    "lock",
    "listed",
    "kinds",
    "offline",
    "params_json",
    "identity_path",
    "secrets_dir",
    "project_secrets_dir",
    "guest_mode",
    "parse_only",
    "preview",
    "write_lock",
    "yes",
    "change_set",
    "change_set_name",
    "select",
    "carry_on",
    "staged",
    "stage_of",
    "hold_staged",
    "keep_set",
    "of_plan",
    "secrets_of",
    "list_runs",
    "cancel_run",
    "show_run",
    "follow",
    "from",
    "within",
    "answers",
    "notices",
];

/// What `--notices` prints: the file `notices.sh` at the root writes, and
/// `just licenses` holds to the lock.
const NOTICES: &[u8] = include_bytes!("../notices.txt");

#[derive(Parser, Debug)]
#[command(name = "lusid-apply", about = "Apply a Lusid plan.", version)]
#[command(group = ArgGroup::new("a_staged_directory").args(["staged", "hold_staged"]).multiple(true))]
struct Cli {
    /// Absolute or relative path to the project's directory on this
    /// machine: the one that holds `lusid.toml`, or where its plan files
    /// were staged. Every run takes it, and a read of the records does not.
    #[arg(long = "root", required_unless_present_any = ["list_runs", "show_run", "cancel_run", "hold_staged", "keep_set", "secrets_of", "session"])]
    root_path: Option<PathBuf>,

    /// Absolute or relative path to the .lusid plan file, which lies in
    /// the root. Its location relative to the root is its name, which is
    /// what an error and the stream call it. A nested plan is named the
    /// same way, by its `module` string resolved against the name of the
    /// file that calls it. Every run takes it, and a read of the records
    /// does not.
    #[arg(long = "plan", required_unless_present_any = ["list_runs", "show_run", "cancel_run", "hold_staged", "keep_set", "secrets_of", "session"])]
    plan_path: Option<PathBuf>,

    /// What the plan reads as `system`, as JSON: what the machine's entry
    /// in `lusid.toml` declares, its `hostname`, `arch` and `os`, and its
    /// `user` where it declares one, as
    /// `{"hostname":"web","arch":"x86-64","os":{"type":"linux","linux":"debian","debian":13}}`.
    /// With no `user` the plan is given no `system.user`, and a read of it
    /// is a mistake at the read.
    ///
    /// Every run takes it, and a read of the records does not. A run with
    /// none is refused: no fact is read off this machine in its place. A
    /// run that probes is refused where `os` is not this machine's. The
    /// hostname is held against nothing, and the user is only read: an
    /// operation runs as the user this worker runs as.
    #[arg(long = "system", value_name = "JSON", value_parser = parse_system)]
    system: Option<System>,

    /// The name of the managed set the run keeps on this machine: the
    /// `set` of the machine's entry in `lusid.toml`, as `wormfarm`. Every
    /// way in hands it on. Every run takes it, and one with none is
    /// refused, as is one with a name that is not one or more of the
    /// letters `a` to `z`, digits and `-`, the first a letter or a digit.
    /// A read of the records, a cancel and `--hold-staged` take none.
    #[arg(long = "set", value_name = "NAME")]
    set: Option<SetName>,

    /// A test's door, which no way in passes: DIR holds the machine's
    /// sets, in place of the machine's own directory, which is
    /// `/var/lib/lusid/sets` on Linux. The worker reads and writes DIR
    /// as itself, makes it where it is missing, and holds it and each
    /// set in it to being its own user's, in place of root's. Every run
    /// takes it, and a run that only parses reads none.
    #[arg(long = "sets", value_name = "DIR")]
    sets: Option<PathBuf>,

    /// A test's door, which no way in passes but `lusid`'s local way in
    /// a test of its own: the rights this worker is to read itself as
    /// holding, `standard` or `administrator`, in place of what its own
    /// process holds. Only a worker built for
    /// Windows reads its rights, which say the side its run applies: a
    /// standard user's apply the user's side, and an administrator's the
    /// machine's. A worker for Linux or for a Mac is refused it by name.
    /// A run that only parses reads none.
    #[arg(long = "rights", value_name = "RIGHTS")]
    rights: Option<Rights>,

    /// The side of the description the run applies, where it is not
    /// both: `machine` or `user`, the `side` of the machine's entry in
    /// `lusid.toml`, which the local way hands on. A run of a side
    /// leaves each atom of the other, with no probe and no operation,
    /// and says so before its first probe. An atom is the machine's
    /// where it is probed or changed under `sudo`, and the user's where
    /// it is neither. The machine's side keeps its set among the
    /// machine's sets, as a run told no side does. A user's run keeps
    /// its set under the worker's own state directory, in
    /// `sets/<NAME>.json`, starts no `sudo`, and is refused each thing
    /// it was asked for that needs root, before any probe. It reads the
    /// machine's sets and writes none. `user` is refused of a worker
    /// that is root, and either side beside `--offline`. Not taken
    /// beside `--write-lock`, which reads the whole description. A
    /// worker built for Windows takes its side from the rights it was
    /// started with, and refuses a SIDE that is not theirs.
    #[arg(long = "side", value_name = "SIDE", conflicts_with = "write_lock")]
    side: Option<Side>,

    /// The machine is locked: FILE is its lock, which its entry in
    /// `lusid.toml` names as `lock`. Every package the lock holds is
    /// held to its version there: one installed behind it is a change,
    /// and one ahead of it refuses the run. A file that is not there,
    /// or is no lock, refuses the run by its name. With no `--lock` the
    /// machine floats. A read of the records, a cancel and
    /// `--hold-staged` take none.
    #[arg(long = "lock", value_name = "FILE")]
    lock: Option<PathBuf>,

    /// The machine's entry in `lusid.toml` says the machine is listed,
    /// as `listed = true`: a run that finds no list on the machine, at
    /// `/etc/lusid/list.toml`, is refused by name before anything of
    /// the plan is read. It keeps no list unread and names no other
    /// file. Not read under `--offline`, as the list is not. A read of
    /// the records, a cancel and `--hold-staged` take none.
    #[arg(long = "listed")]
    listed: bool,

    /// The kinds of change the machine's entry in `lusid.toml` takes,
    /// its `kinds`, as a JSON array of a `key` and a `change` each. They
    /// narrow the machine's list: the run is held to the kinds both
    /// hold, and a kind given here that the machine's list does not
    /// hold is not allowed. On a machine with no list the run is held
    /// to these. Kinds that do not read refuse the run. Not read under
    /// `--offline`, as the list is not. A read of the records, a cancel
    /// and `--hold-staged` take none.
    #[arg(long = "kinds", value_name = "JSON")]
    kinds: Option<String>,

    /// This machine is not booted: the worker was started inside a root,
    /// a directory that holds a root file system, as root. The worker is
    /// told so here and detects nothing.
    ///
    /// A run that covers an item that cannot be applied to such a machine
    /// ends as a plan error that names the item, before any probe: a
    /// podman, flatpak, flatpak-remote, pacman, pacman-upgrade, aur,
    /// brew, brew-refresh, brew-upgrade, defaults, launchd, registry,
    /// scheduled-task, windows-service, winget or winget-upgrade item, a
    /// secret, and an item whose
    /// `on_change` holds an `@operation/podman`. An item that `--select`
    /// leaves out raises none. Every command the worker
    /// starts has `SYSTEMD_OFFLINE=1` and `SYSTEMD_IN_CHROOT=1` in its
    /// environment, and none is wrapped in `sudo`, an item's `sudo: true`
    /// among them. None has `XDG_STATE_HOME` or `XDG_CACHE_HOME`: the
    /// worker reads its own directories from them and then takes both out
    /// of its environment. Refused beside `--parse-only`, which reads
    /// nothing of a machine.
    #[arg(long = "offline", conflicts_with = "parse_only")]
    offline: bool,

    /// Parameters as a JSON string (top-level object).
    ///
    /// SECURITY: this string lands in the process's `argv[]` and is
    /// visible to any UID on the host via `/proc/<pid>/cmdline` (and
    /// `ps`). Do NOT pass secret values here. For sensitive material,
    /// use the `@resource/secret` resource - it resolves plaintext from
    /// the decrypted bundle on `Context`, which never crosses an
    /// argv boundary.
    #[arg(long = "params")]
    params_json: Option<String>,

    /// Path to the SSH private key used to decrypt project secrets. Omit
    /// to run without secrets (plans referencing `@resource/secret` will
    /// fail at apply time).
    #[arg(long = "identity")]
    identity_path: Option<PathBuf>,

    /// Directory containing `lusid-secrets.toml` and `*.age` ciphertexts.
    /// Defaults to `<root>/secrets`.
    #[arg(long = "secrets-dir")]
    secrets_dir: Option<PathBuf>,

    /// The project's secrets directory on this machine, where that is not
    /// `--secrets-dir`: a file sourced from under it is marked as a
    /// secret, and nothing is read from it. A way that stages the secrets
    /// beside the staged project passes it, since `--secrets-dir` is then
    /// no directory of the project. Defaults to `--secrets-dir`.
    #[arg(long = "project-secrets-dir")]
    project_secrets_dir: Option<PathBuf>,

    /// Decrypt every `*.age` under `--secrets-dir` with `--identity`,
    /// ignoring `lusid-secrets.toml`. Used on targets reached over SSH or
    /// in a dev VM, where the host has already filtered the ciphertext set
    /// to exactly what this guest should decrypt. Requires `--identity`.
    #[arg(long = "guest-mode")]
    guest_mode: bool,

    /// Parse and validate the plan without probing target state or running
    /// any operation. Emits the resource-params and atoms tree to stdout,
    /// runs `compute_epochs` to catch cyclic dependencies, then exits.
    #[arg(long = "parse-only")]
    parse_only: bool,

    /// Probe every atom of the plan and change nothing: no confirm is
    /// asked and no operation is run. Emits what the whole plan would
    /// change as one `ChangeSet` event, with its digest, before the final
    /// event. A probe is a read, but for a `@resource/command` item, whose
    /// probe runs the plan's own `is_installed`, and a
    /// `@resource/pacman-upgrade` item, whose probe fetches pacman's
    /// databases into a directory of lusid's own.
    ///
    /// One thing a preview may ask: where it covers an atom that is probed
    /// under `sudo`, and `sudo` wants a password, it asks for that, before
    /// its first probe (`--answers`).
    #[arg(long = "preview", conflicts_with_all = ["parse_only", "yes"])]
    preview: bool,

    /// With `--preview`: read the machine's lock off the machine and
    /// send it as one `LockWritten` event, in place of a preview's
    /// probes and its change set. The lock holds every source of apt's
    /// the machine has, and every package it would have once each
    /// installed package is brought to what those sources hold and what
    /// the plan names is added, each with its version, its architecture
    /// and the SHA-256 of its file.
    ///
    /// It fetches apt's lists, with `apt-get update` under `sudo`, and
    /// changes nothing else. The worker writes no file: whoever started
    /// it writes the lock into the project. It covers the whole plan,
    /// and is handed no lock to be held to.
    #[arg(long = "write-lock", requires = "preview", conflicts_with_all = ["lock", "select"])]
    write_lock: bool,

    /// Answer every ask about a change yes, unseen: the apply still emits
    /// `EpochReady` before each epoch that has something to do, and reads
    /// no answer to it. Without this flag, and with no change set, it goes
    /// on once a front end that is attached as one that answers says yes.
    /// Where none is attached, the run ends there as one that needs
    /// approval, with exit code 4.
    ///
    /// A yes is no password: where `sudo` asks the run for one, this flag
    /// answers nothing, and the run asks whoever is attached as one that
    /// answers (`--answers`).
    #[arg(long = "yes", short = 'y')]
    yes: bool,

    /// Apply exactly the change set in this file, which a `--preview` of
    /// the same plan gave: the value of its `ChangeSet` event, as JSON.
    /// The change set is the approval, so no confirm is asked about an
    /// epoch that is as it holds it. The run stops before the first
    /// operation of an epoch that is not. Refused beside `--yes`, which
    /// would approve what the change set does not hold.
    #[arg(long = "change-set", conflicts_with_all = ["parse_only", "preview", "yes"])]
    change_set: Option<PathBuf>,

    /// Whoever started this worker is a front end that answers: it reads
    /// what this start writes from the first line, can show an ask, and
    /// writes its answer on this start's stdin, one line of JSON for an
    /// ask, which holds the `token` that ask's `EpochReady` gave, as
    /// `{"token":"9f86d081884c7d659a2feaa0c55ad015","action":"apply"}` or
    /// `"abort"`. It is there until that stdin closes.
    ///
    /// On an apply or a preview, the answers are to this run's asks: an
    /// apply's asks about a change, which `--yes` answers in their place,
    /// and the ask every such run may make, for the password `sudo`
    /// wants, `SudoAsks`, which comes again, with a token of its own,
    /// where `sudo` asks again after a wrong password. That one is
    /// answered by a line that holds its `token` and the password, as
    /// `{"token":"9f86d081884c7d659a2feaa0c55ad015","action":"password","password":"<the password>"}`,
    /// and refused by an `"abort"`. So beside `--preview` and beside
    /// `--yes` this flag means one thing: whoever started the worker
    /// answers the password's ask. With `--show-run` and `--follow` the
    /// answers are to the asks of the run that is followed, which this
    /// start passes on to it. Refused beside `--from`: a front end that
    /// has not read a run from its start has not seen what a yes would
    /// approve.
    ///
    /// A run asks whoever is attached so when it asks. Where nobody is, or
    /// each who was has left with no answer, the run ends there as one
    /// that needs approval, with exit code 4. So it does ten minutes after
    /// it asked, whoever is attached and has not answered. At the ask for
    /// the password `sudo` wants it waits those ten minutes for someone to
    /// attach. A no ends it as aborted.
    ///
    /// SECURITY: no line read here is logged, at any level, and a password
    /// is in no event and no record.
    #[arg(long = "answers", conflicts_with_all = ["parse_only", "list_runs", "from"])]
    answers: bool,

    /// What whoever handed the change set over calls it: the file a person
    /// gave `lusid`, which the file at `--change-set` is a copy of, or
    /// what `lusid` showed the person where no file holds it. Takes
    /// `--change-set`. A change set that is refused is named by it, since
    /// the copy may be gone once the run has ended. Without it the change
    /// set is named by the file at `--change-set`.
    // `main` refuses it without `--change-set`. A `requires` here would
    // not: clap drops a requirement where a flag that conflicts with the
    // required one is given, as each flag `--change-set` is refused
    // beside does (clap_builder 4.6.0, `src/parser/validator.rs`,
    // `is_missing_required_ok`).
    #[arg(long = "change-set-name", value_name = "NAME")]
    change_set_name: Option<String>,

    /// Cover only the atoms this name selects and every atom they require.
    /// May be given more than once.
    ///
    /// NAME is an atom's key, as `apt:curl`, or a path, as `web/nginx`. A
    /// path names the atoms of the item at it, or every atom under the
    /// plan call at it. An atom that is left out is neither probed nor
    /// changed, what depends on a selected atom among them. A name that
    /// names no atom fails the run before any probe. Refused beside
    /// `--change-set`, which holds the selection of its own preview.
    #[arg(long = "select", value_name = "NAME", conflicts_with_all = ["parse_only", "change_set"])]
    select: Vec<SelectionName>,

    /// The run is the worker's own. Make a session of its own as it
    /// starts, with no terminal, so no signal a terminal sends reaches the
    /// run, and a command in it that reads the terminal fails. A worker
    /// that leads a process group and has a terminal, as a shell's job
    /// does, cannot, and is refused. And write the stream on stdout only
    /// as far as the line that names the run, its second: every line
    /// after it goes to the run's record alone, where whoever started the
    /// run follows it. No write to stdout or to the log waits on a pipe
    /// or a socket whose reader does not read. Without this flag the run
    /// stays in the session it was started in, writes every line on
    /// stdout, and ends at the first line stdout does not take.
    #[arg(long = "carry-on")]
    carry_on: bool,

    /// The name of the directory that was staged for this run alone, on
    /// this machine: what the run reads of the project, its secrets and its
    /// change set. The run removes it at its end, however it ended, since
    /// whoever staged it may be gone by then. As the run begins it also
    /// removes each directory of the stage that nobody holds: a killed
    /// run's, and one of a start that was ended.
    ///
    /// NAME is one name, and the directory is `stage/<USER>/runs/<NAME>`
    /// beside this worker's own file, for the USER of `--stage-of`. A
    /// path, a `..` or a name with a `/` in it is refused, and so is a name
    /// no directory stands under, before anything is removed: the worker
    /// may run as root, and no path on its command line says what it
    /// removes.
    #[arg(long = "staged", value_name = "NAME", requires = "stage_of")]
    staged: Option<String>,

    /// Whose part of the stage the directory of `--staged` or of
    /// `--hold-staged` is in: the user that staged the run, who reached
    /// this machine to start it. `stage/<USER>` beside this worker's own
    /// file is that user's alone, so two users of one machine each stage
    /// where the other writes nothing. USER is one name, as NAME is.
    /// Refused with neither of the two beside it.
    #[arg(long = "stage-of", value_name = "USER", requires = "a_staged_directory", conflicts_with_all = ["list_runs", "show_run", "cancel_run"])]
    stage_of: Option<String>,

    /// Make the directory `stage/<USER>/runs/<NAME>` beside this worker's
    /// own file, for the USER of `--stage-of`, who should be who this is
    /// run as, and for the user this is run as alone. Hold it for the start that stages a run into it,
    /// and run no plan. Refused where the name is taken.
    ///
    /// Stdout is one line of JSON, `{"held":"<NAME>"}`, once the directory
    /// is made. It is held until this start's stdin ends: whoever started
    /// this has let go, or has gone. The directory is then removed, with
    /// all that was staged in it, unless the run's worker has taken it by
    /// then, which removes it at the run's end. Takes `--stage-of` and
    /// `--log`, and no other argument.
    #[arg(long = "hold-staged", value_name = "NAME", requires = "stage_of", conflicts_with_all = OF_A_RUN, conflicts_with_all = ["list_runs", "show_run", "cancel_run", "answers", "follow", "from"])]
    hold_staged: Option<String>,

    /// Keep the machine's managed set NAME, as root, for a worker that is
    /// not root, and run no plan: that worker starts this under `sudo`.
    /// The set is made and written as an apply by root writes it, with
    /// PLAN of `--of-plan` as the plan file that wrote it, and held, as
    /// the one writer of the machine's sets, until this start's stdin
    /// ends: the worker has let go, or has gone.
    ///
    /// Stdout is one line of JSON, `{"kept":"<NAME>"}`, once the set is
    /// written. Where it cannot be kept, stdout is empty, stderr holds
    /// the refusal as one line, and the exit code is 2. Takes `--of-plan`
    /// and no other argument, and writes no log.
    #[arg(long = "keep-set", value_name = "NAME", requires = "of_plan", conflicts_with_all = OF_A_RUN, conflicts_with_all = ["list_runs", "show_run", "cancel_run", "hold_staged", "stage_of", "answers", "follow", "from", "within", "log"])]
    keep_set: Option<SetName>,

    /// The plan file that writes the set of `--keep-set`, by its name in
    /// the project, which the set holds.
    #[arg(long = "of-plan", value_name = "PLAN", requires = "keep_set")]
    of_plan: Option<String>,

    /// Say what lusid wrote of each secret's file of the machine's
    /// managed set NAME, as root, for a worker that is not root, and run
    /// no plan: that worker starts this under `sudo`, to hold a secret's
    /// file its plan stopped naming against it.
    ///
    /// Stdout is one line of JSON, an object that holds the digest and
    /// the count of each file's bytes by the file's key, read from the
    /// file beside the set that only root reads. Where that cannot be
    /// read, stdout is empty, stderr holds the refusal as one line, and
    /// the exit code is 2. Takes no other argument, and writes no log.
    #[arg(long = "secrets-of", value_name = "NAME", conflicts_with_all = OF_A_RUN, conflicts_with_all = ["list_runs", "show_run", "cancel_run", "hold_staged", "stage_of", "answers", "follow", "from", "within", "log", "keep_set", "of_plan"])]
    secrets_of: Option<SetName>,

    /// List the runs this machine keeps a record of, as the user this is
    /// run as, newest first, and run no plan. Stdout is one JSON document
    /// on one line: for each record the run's name, when it began, what it
    /// said of itself as it began and how it ended. A record with no final
    /// event is a run that has not ended: one in flight, or one that was
    /// killed, which `Held::in_flight` tells apart. This is no run, and keeps no
    /// record. Takes `--log` and no other argument.
    #[arg(long = "list-runs", conflicts_with_all = OF_A_RUN, conflicts_with_all = ["show_run", "cancel_run"])]
    list_runs: bool,

    /// Ask the run RUN to stop, and run no plan. Nothing is written on
    /// stdout.
    ///
    /// The run takes the cancel wherever it stands and cuts nothing in the
    /// middle: the probes or the operation that is out run to their end,
    /// nothing more is started, and the run ends as aborted, with its
    /// final event and exit code 130. This start returns once the cancel
    /// is written, and does not wait for the run to end.
    ///
    /// RUN is a run's name, as `--show-run` takes one. A run this machine
    /// keeps no record of is refused by its name, with exit code 5, and a
    /// run that is over with exit code 7: nothing is changed. Who may
    /// cancel is who may answer: the user the run is as, and root. Takes
    /// `--log` and no other argument.
    #[arg(long = "cancel-run", value_name = "RUN", conflicts_with_all = OF_A_RUN)]
    cancel_run: Option<RunName>,

    /// Write the record of the run RUN on stdout, as its lines were
    /// written, as far as its last whole line, and run no plan.
    ///
    /// RUN is a run's name as the worker gives one, as
    /// `20261206-023643-123-apply`, and no other text: one that holds a
    /// `/` or a `..` is refused before any path is built from it. A run
    /// this machine keeps no record of is refused by its name, with exit
    /// code 5. This is no run, and keeps no record. Takes `--log`, `--from`,
    /// `--within`, `--follow` and `--answers`, and no other argument.
    #[arg(long = "show-run", value_name = "RUN", conflicts_with_all = OF_A_RUN, conflicts_with = "cancel_run")]
    show_run: Option<RunName>,

    /// With `--show-run`, go on once the record's lines are written, and
    /// write each line the run writes after them as it comes, until the
    /// run is over: its final event is written, or its worker has gone.
    /// For a run that is over this changes nothing. A run that is over
    /// with no final event did not end: it was killed, its machine went down
    /// while it ran, or it could not write its record to the end.
    // `main` refuses it without `--show-run`, as it does
    // `--change-set-name` without `--change-set`: clap drops a `requires`
    // where `--list-runs` is given, which conflicts with the required flag.
    #[arg(long = "follow")]
    follow: bool,

    /// With `--show-run`, write the record from the line whose sequence
    /// number is SEQ, for a reader that has the lines before it. The
    /// record's first line, the version, is written ahead of it, so the
    /// reader is given the version of what it reads. With `--follow`, a
    /// SEQ past the final event of a run that has ended is refused.
    // `main` refuses it without `--show-run`, as it does `--follow`.
    #[arg(long = "from", value_name = "SEQ")]
    from: Option<u64>,

    /// With `--show-run`, write a part of the record and no more: the
    /// version, then of the lines from `--from` the first, and each after
    /// it for as long as they are no more than BYTES together. Of every
    /// other line, only one that says how the run ended or what it leaves
    /// owed, and the record's last line. So the lines written carry rising
    /// numbers, with lines missing between them. Refused beside
    /// `--follow`: a part has an end.
    // `main` refuses it without `--show-run`, as it does `--follow`.
    #[arg(long = "within", value_name = "BYTES", conflicts_with_all = ["follow", "answers"])]
    within: Option<u64>,

    /// Take this start whole on stdin, as a box that takes sessions alone
    /// starts its own worker under sshd's forced command: a run, a read
    /// of the records or a cancel, which the session's request says. No
    /// word of whoever opened the session is on this command line, which
    /// is the box's own.
    ///
    /// Stdin opens with the sender's version of the stream, as
    /// `{"version":<number>}`, then the request, then each file, each behind a
    /// header that holds its name, its mode and its count of bytes, then
    /// `{"begin":true}`. After that line stdin is where answers are
    /// written. A sender of another version than this worker's is
    /// refused by both numbers, before anything else is read.
    ///
    /// The files land in a directory of the session's own under
    /// `/run/lusid`, which is this worker's user's alone and is removed
    /// at the session's end. A run started so carries on always, and is
    /// never told it is offline. Takes `--sets` and `--log`, where the
    /// request gives no level, and no other argument.
    #[arg(long = "session", conflicts_with_all = NOT_OF_A_SESSION)]
    session: bool,

    /// Print what this worker is built from and under which licenses, and
    /// exit: lusid's own license and where its source is, each package
    /// the worker is made from with the license it declares, and the
    /// license files of those packages. Whoever hands the worker on can
    /// hand these on with it. Takes no other argument, and reads nothing.
    #[arg(long = "notices", exclusive = true)]
    notices: bool,

    /// Log level (e.g., trace, debug, info, warn, error). Default: info.
    #[arg(long = "log", default_value = "info")]
    log: String,
}

/// The environment every command of a worker that is told it is offline
/// is started with. With either set, `systemctl` does not talk to PID 1,
/// and `start` and its like are no-ops (systemd 257.13,
/// `docs/ENVIRONMENT.md`, "All tools").
const OFFLINE_ENVIRONMENT: [(&str, &str); 2] =
    [("SYSTEMD_OFFLINE", "1"), ("SYSTEMD_IN_CHROOT", "1")];

/// The variables a way into a root hands the worker its state and its
/// cache directory by. A worker that is told it is offline takes each out
/// of its environment once it has read its directories, so no command of
/// the plan is started with one: a tool that reads it would keep its
/// state where the worker's is, and not where it does on a live machine.
const OWN_DIRECTORIES: [&str; 2] = ["XDG_STATE_HOME", "XDG_CACHE_HOME"];

fn main() {
    // Before a single argument is read: where `sudo` started this as its
    // helper, its one argument is a prompt and no flag.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // What keeps a set, and what says a set's secrets, is started under
    // `sudo` too, and is no helper, whatever `sudo` handed on of the
    // worker's environment.
    if !starts_as_root_for_a_worker(&args) {
        let mark = std::env::var_os(lusid_cmd::ASKPASS_MARK);
        if let Some(code) = lusid_apply::askpass::asked_by_sudo(mark, &args) {
            std::process::exit(code);
        }
    }
    let cli = Cli::parse();
    // The notices are no run: they need no runtime and no directory. A
    // stdout that takes none is the operator's environment, as exit 2 is.
    if cli.notices {
        std::process::exit(lusid_apply::notices::say(NOTICES, 2));
    }
    // What keeps a set for a worker that is not root is no run: it needs
    // no runtime, and writes its one line of stderr itself.
    if let (Some(name), Some(plan)) = (&cli.keep_set, &cli.of_plan) {
        std::process::exit(keep_until_let_go(name, plan));
    }
    // Nor is what says a set's secrets to such a worker.
    if let Some(name) = &cli.secrets_of {
        std::process::exit(say_secrets_wrote(name));
    }
    // Read here, and never in the runtime: what a run reads its
    // directories from is taken out of the environment below.
    let paths = Paths::create();
    if cli.offline {
        // SAFETY: the process has one thread: the runtime, which starts
        // every other, is built below, and nothing above starts one.
        unsafe {
            for name in OWN_DIRECTORIES {
                std::env::remove_var(name);
            }
            for (name, value) in OFFLINE_ENVIRONMENT {
                std::env::set_var(name, value);
            }
        }
        lusid_cmd::told_offline();
    }
    // A session's opening is read here, on the one thread there is: the
    // read waits on whoever opened the session, and on nothing of a run.
    let opened = cli.session.then(open_session);
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("the worker's runtime starts")
        .block_on(start(cli, paths, opened));
}

/// What a session's opening came to: the directory its files landed in
/// with what it asks, or the part of it that was refused with why, and
/// the directory where one was made by then.
type Opened = Result<(Landed, Request), (SessionPart, String, Option<Landed>)>;

/// Open the session this worker was started for: write the worker's own
/// version on stdout, then read the opening from stdin, as far as the
/// line that begins and no further, with each file written into a
/// directory made for the session.
///
/// Stdin is read through a descriptor of its own with no buffer, so
/// nothing after the line that begins is taken from whoever reads the
/// answers there.
fn open_session() -> Opened {
    let mut stdout = std::io::stdout().lock();
    // A sender that does not take the line has gone, and its opening
    // ends with it.
    let _ = stdout
        .write_all(&session_version_line())
        .and_then(|()| stdout.flush());
    drop(stdout);
    let mut stdin = match own_stdin() {
        Ok(stdin) => stdin,
        Err(error) => {
            let message = format!("the session's stdin cannot be read: {error}");
            return Err((SessionPart::Version, message, None));
        }
    };
    read_version(&mut stdin).map_err(|error| (error.part(), error.to_string(), None))?;
    let base = std::env::var_os(SESSIONS_VARIABLE)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(SESSIONS_DIR));
    let landed =
        Landed::make(&base).map_err(|error| (SessionPart::Directory, error.to_string(), None))?;
    match read_rest(&mut stdin, landed.dir()) {
        Ok(request) => Ok((landed, request)),
        Err(error) => Err((error.part(), error.to_string(), Some(landed))),
    }
}

/// This process's stdin, through a descriptor of its own.
#[cfg(unix)]
fn own_stdin() -> std::io::Result<File> {
    use std::os::fd::AsFd as _;

    Ok(File::from(std::io::stdin().as_fd().try_clone_to_owned()?))
}

/// Windows's case: refused, by name.
#[cfg(windows)]
fn own_stdin() -> std::io::Result<File> {
    Err(std::io::Error::from(lusid_system::NoWindowsCase {
        piece: "a session's stdin read through a handle of its own",
    }))
}

/// Do what the session `opened` asks, and return the code the worker
/// exits with. `sets` and `log` are the command line's, which is the
/// box's own: a test's door, and the log's level where the request gives
/// none.
///
/// The session's directory is given back on every way out from here. A
/// read needs nothing of it, and a run reads it to its end.
async fn session(
    opened: Opened,
    sets: Option<PathBuf>,
    log: &str,
    paths: Result<Paths, PathsError>,
) -> i32 {
    let (landed, request) = match opened {
        Ok(opened) => opened,
        Err((part, message, landed)) => {
            install_tracing(log);
            if let Some(landed) = landed {
                landed.clear_left();
                landed.give_back();
            }
            let refused = refuse_session(part, message).await;
            error!("{}", refused.message);
            return refused.ending.exit_code();
        }
    };
    match request {
        Request::Read { read, log: asked } => {
            install_tracing(asked.as_deref().unwrap_or(log));
            landed.clear_left();
            landed.give_back();
            match read_records(read).await {
                Ok(()) => 0,
                Err(err) => {
                    error!("{err}");
                    read_exit_code(&err)
                }
            }
        }
        Request::Run(request) => {
            install_tracing(request.log.as_deref().unwrap_or(log));
            landed.clear_left();
            let code = session_s_run(*request, landed.dir(), sets, paths).await;
            landed.give_back();
            code
        }
    }
}

/// Run the plan a session asks for over its files in `dir`, to the run's
/// end, and return the code the worker exits with. The run carries on,
/// as every run of a session does: whoever opened the session reads its
/// name, and follows it by a session of its own.
async fn session_s_run(
    request: RunRequest,
    dir: &Path,
    sets: Option<PathBuf>,
    paths: Result<Paths, PathsError>,
) -> i32 {
    if let Err(code) = carry_on().said() {
        return code;
    }
    if let Err(err) = lusid_apply::askpass::name_helper() {
        error!("{err}");
        return 2;
    }
    let Ok(hold) = hold_of_a_test() else {
        return 2;
    };
    // A request's plan is a relative place, so it lies in the project.
    // Where the path cannot be built all the same, as with a working
    // directory that cannot be read, the session is refused and no
    // record is begun.
    let options = match request.options(dir, sets, hold, paths) {
        Ok(options) => options,
        Err(err) => {
            let refused = refuse_session(SessionPart::Request, err.to_string()).await;
            error!("{}", refused.message);
            return refused.ending.exit_code();
        }
    };
    ended(options).await
}

/// What making a run its worker's own came to ([`carry_on`]), to say
/// once the log is there to say it in.
struct CarriedOn {
    /// Why the worker has no session of its own, where it has none.
    session: Result<(), OwnSessionError>,

    /// Each stream that could not be told never to wait, with why.
    streams: Vec<(&'static str, String)>,
}

/// Make this worker's run its own, as `--carry-on` asks: a session of the
/// system's of its own, with no terminal, and no write to stdout or to
/// the log that waits on a reader. Nothing is written here: a stream is
/// told never to wait before its first line, and on Windows it cannot be
/// told once it is full of lines nobody has read.
fn carry_on() -> CarriedOn {
    let session = own_session();
    let mut streams = Vec::new();
    if session.is_ok() {
        // Whoever started the run may live and read nothing.
        let told = [
            ("stdout", never_wait_on(std::io::stdout()).err()),
            ("stderr", never_wait_on(std::io::stderr()).err()),
        ];
        for (stream, refused) in told {
            if let Some(error) = refused {
                streams.push((stream, error.to_string()));
            }
        }
    }
    CarriedOn { session, streams }
}

impl CarriedOn {
    /// Say in the log what [`carry_on`] could not do. The code to exit
    /// with where the worker could not leave its terminal. The log goes
    /// on where a stream could not be told, and such a run may wait.
    fn said(self) -> Result<(), i32> {
        if let Err(err) = self.session {
            error!("{err}");
            return Err(2);
        }
        for (stream, error) in self.streams {
            warn!(%error, stream, "a write to this stream may wait on whoever reads it: it could not be told not to");
        }
        Ok(())
    }
}

/// Do what `cli` says, in the runtime. The process's environment is as
/// every command it starts is to find it, and `paths` is what `main` read
/// of this user's directories before it made it so.
async fn start(cli: Cli, paths: Result<Paths, PathsError>, opened: Option<Opened>) {
    // A session installs the log itself, once it has read the level its
    // request asks for.
    if let Some(opened) = opened {
        let code = session(opened, cli.sets, &cli.log, paths).await;
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }
    // First of all, so that the instant in which a terminal's signal can
    // still reach the run is as short as it can be, and before the log is
    // installed, so that no line is written to a stream that still waits
    // on its reader. A worker that cannot leave its terminal ends as a
    // command line that does not read: with no stream.
    let carried_on = cli.carry_on.then(carry_on);
    install_tracing(&cli.log);
    if let Some(Err(code)) = carried_on.map(CarriedOn::said) {
        std::process::exit(code);
    }
    debug!(cli = ?cli, "parsed cli");

    // `--follow`, `--from` and `--within` say how one run's record is
    // read, and nothing of any other start. Without `--show-run` each is
    // a command line the worker cannot use.
    if (cli.follow || cli.from.is_some() || cli.within.is_some()) && cli.show_run.is_none() {
        error!("--follow, --from or --within is given without --show-run, which each takes");
        std::process::exit(2);
    }
    // A cancel reads no answer: whoever sends one is no front end.
    if cli.answers && cli.cancel_run.is_some() {
        error!("--answers is given beside --cancel-run, which takes none");
        std::process::exit(2);
    }
    // A front end answers the asks of a run it follows, to that run's
    // end: a read that returns at once is there for no ask.
    if cli.answers && cli.show_run.is_some() && !cli.follow {
        error!("--answers is given beside --show-run without --follow, which it takes there");
        std::process::exit(2);
    }
    // A read of the records is no run: it takes nothing of a plan, and
    // writes no stream of its own.
    let read = match (cli.show_run.clone(), cli.cancel_run.clone()) {
        (Some(run), _) => Some(Read::Show {
            run,
            from: cli.from.unwrap_or(0),
            within: cli.within,
            follow: cli.follow,
            answers: cli.answers,
        }),
        (None, Some(run)) => Some(Read::Cancel { run }),
        (None, None) if cli.list_runs => Some(Read::List),
        (None, None) => None,
    };
    if let Some(read) = read {
        if let Err(err) = read_records(read).await {
            error!("{err}");
            std::process::exit(read_exit_code(&err));
        }
        return;
    }
    // What holds a run's directory for its start is no run either.
    // `--stage-of` is there with either flag that names a directory, and
    // only with one: the command line is refused otherwise.
    debug_assert_eq!(
        cli.stage_of.is_some(),
        cli.staged.is_some() || cli.hold_staged.is_some(),
        "a directory was named and no user's stage, or a user's stage and no directory"
    );
    let stage_of = cli.stage_of.as_deref().unwrap_or_default();
    if let Some(name) = cli.hold_staged.as_deref() {
        let code = hold_staged(stage_of, name);
        if code != 0 {
            std::process::exit(code);
        }
        return;
    }
    // What was staged for this run is taken before anything of the run is
    // begun, and given back on every way out from here. A name that is not
    // a directory of the run's to remove ends the start as a command line
    // that does not read: with no stream.
    let staged = match cli
        .staged
        .as_deref()
        .map(|name| Staged::take(stage_of, name))
    {
        Some(Ok(staged)) => {
            staged.clear_left();
            Some(staged)
        }
        Some(Err(err)) => {
            error!("{err}");
            std::process::exit(2);
        }
        None => None,
    };
    // A run was staged a copy of the project exactly where its root lies
    // in the directory it took. A run told of nothing staged, and one
    // whose root is a mount outside that directory, read a project that
    // stays.
    let project = match (&staged, &cli.root_path) {
        (Some(staged), Some(root)) => staged.project_at(root),
        _ => Project::Stays,
    };
    let code = run(cli, paths, project).await;
    if let Some(staged) = staged {
        staged.give_back();
    }
    if code != 0 {
        std::process::exit(code);
    }
}

/// Read the value of `--system`: the JSON of a [`System`].
fn parse_system(json: &str) -> Result<System, String> {
    serde_json::from_str(json).map_err(|error| format!("it does not read as a system: {error}"))
}

/// Make the run's directory `name` in the stage of `user` and hold it
/// until stdin ends, then let it go, and return the code the worker exits
/// with: `2` where the directory could not be made, with nothing on stdout.
///
/// The read of stdin blocks this thread, which runs nothing else. Its end
/// is how a start says it lets go, and how the machine says the start's
/// session has closed: a pipe whose last writer has gone reads as ended.
fn hold_staged(user: &str, name: &str) -> i32 {
    let holder = match Holder::make(user, name) {
        Ok(holder) => holder,
        Err(err) => {
            error!("{err}");
            return 2;
        }
    };
    // The start stages nothing before it has read this line. Where nobody
    // takes it the start has gone, and stdin ends.
    let held = format!("{}\n", lusid_apply::held_line(name));
    let mut stdout = std::io::stdout().lock();
    if let Err(error) = stdout
        .write_all(held.as_bytes())
        .and_then(|()| stdout.flush())
    {
        debug!(%error, "the start that asked for a held directory does not read");
    }
    // A read that fails is a stdin that has ended, as far as a start that
    // would write to it goes.
    let _ = std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink());
    holder.let_go();
    0
}

/// Run the plan as `cli` says, to the run's end, and return the code the
/// worker exits with. A command line the worker cannot use returns `2`,
/// with no stream.
async fn run(cli: Cli, paths: Result<Paths, PathsError>, project: Project) -> i32 {
    // Before the plan is read: every `sudo` of the run is named this
    // binary as its helper.
    if let Err(err) = lusid_apply::askpass::name_helper() {
        error!("{err}");
        return 2;
    }
    let (Some(root_path), Some(plan_path)) = (cli.root_path, cli.plan_path) else {
        error!("--root and --plan are not given, and every run takes both");
        return 2;
    };

    // A plan reads what the machine's entry declares. Read off this
    // machine in its place, one entry would read as another user by
    // another way in, with no word of it.
    let Some(system) = cli.system else {
        error!(
            "--system is not given, and every run takes it: a plan reads what its machine's \
             entry declares, and nothing is read off this machine in its place"
        );
        return 2;
    };

    // A run's set is told apart from another description's by the entry's
    // name alone: nothing stands in for it.
    let Some(set) = cli.set else {
        error!(
            "--set is not given, and every run takes it: the name of the managed set the run \
             keeps on this machine, which the machine's entry in lusid.toml gives"
        );
        return 2;
    };

    // `--change-set-name` names a change set, and says nothing of a run
    // held to none. Without `--change-set` it is a command line the worker
    // cannot use, so it ends as one that does not read: with no stream.
    if cli.change_set_name.is_some() && cli.change_set.is_none() {
        error!("--change-set-name is given without --change-set, which it takes");
        return 2;
    }
    // So is a `--plan` that lies outside the project at `--root`.
    let (root_path, plan_id) = match plan_in_project(&root_path, &plan_path) {
        Ok(found) => found,
        Err(err) => {
            error!("{err}");
            return 2;
        }
    };
    let Ok(hold) = hold_of_a_test() else {
        return 2;
    };
    let options = ApplyOptions {
        carry_on: cli.carry_on,
        answers: cli.answers,
        hold,
        paths,
        root_path,
        project,
        plan_id,
        params_json: cli.params_json,
        identity_path: cli.identity_path,
        secrets_dir: cli.secrets_dir,
        project_secrets_dir: cli.project_secrets_dir,
        guest_mode: cli.guest_mode,
        system,
        offline: cli.offline,
        set,
        sets: cli.sets,
        rights: cli.rights,
        side: cli.side,
        lock: cli.lock,
        listed: cli.listed,
        kinds: cli.kinds,
        mode: if cli.parse_only {
            Mode::ParseOnly
        } else if cli.write_lock {
            Mode::WriteLock
        } else if cli.preview {
            Mode::Preview {
                selection: cli.select,
            }
        } else {
            let selection = cli.select;
            let approval = match (cli.change_set, cli.yes) {
                (Some(path), _) => Approval::ChangeSet {
                    path,
                    name: cli.change_set_name,
                },
                (None, true) => Approval::Yes { selection },
                (None, false) => Approval::Asked { selection },
            };
            Mode::Apply { approval }
        },
    };

    ended(options).await
}

/// A test's hold, which nothing but the environment asks for. One that
/// does not read is logged, and ends the start as a command line that
/// does not: with no stream.
fn hold_of_a_test() -> Result<Option<Hold>, ()> {
    match std::env::var(Hold::VARIABLE) {
        Ok(value) => match Hold::parse(&value) {
            Ok(hold) => Ok(Some(hold)),
            Err(err) => {
                error!("{err}");
                Err(())
            }
        },
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(err) => {
            error!("{} cannot be read: {err}", Hold::VARIABLE);
            Err(())
        }
    }
}

/// Run the plan as `options` say, to the run's end, and return the code
/// the worker exits with: the one its final event's ending gives.
async fn ended(options: ApplyOptions) -> i32 {
    match apply(options).await {
        Ok(()) => 0,
        Err(RunNotSucceeded { message, ending }) => {
            error!("{message}");
            ending.exit_code()
        }
    }
}

/// Map [`ReadError`] to a process exit code: `5` for a run this machine
/// keeps no record of and `7` for a cancel of a run that is over, each of
/// which a caller tells from a read that broke, and `2` for every other,
/// as the environment's faults of a run have.
///
/// A run its machine's list refused ends with `5` too
/// (`RunEnding::exit_code`). A caller tells the two apart by the mode it
/// started the worker in: a worker that reads a record runs no plan, and
/// exits `0` for a record it showed, however that run ended.
fn read_exit_code(error: &ReadError) -> i32 {
    match error {
        ReadError::NoRecord { .. } => 5,

        ReadError::RunOver { .. } => 7,

        ReadError::Paths(_)
        | ReadError::Records(_)
        | ReadError::Read { .. }
        | ReadError::Sync { .. }
        | ReadError::EndedBeforePoint { .. }
        | ReadError::Cancel { .. }
        | ReadError::Json(_)
        | ReadError::WriteStdout(_)
        | ReadError::ReaderGone(_) => 2,
    }
}

/// Install the log, which writes to stderr.
///
/// A line stderr does not take is dropped, with no word of it: a run that
/// carries on has a stderr nobody may read, and waits on no write to it
/// ([`never_wait_on`]). The builder's default is the other way: it reports
/// a failed write through `eprintln!`, which panics where stderr is gone,
/// and would end the run (tracing-subscriber 0.3.23,
/// `SubscriberBuilder::default` in `src/fmt/mod.rs` and `on_event` in
/// `src/fmt/fmt_layer.rs`).
fn install_tracing(level: &str) {
    let filter = EnvFilter::try_new(level).unwrap_or_else(|_| EnvFilter::new("info"));
    fmt()
        .log_internal_errors(false)
        .with_env_filter(filter)
        .with_target(true)
        .with_level(true)
        .with_ansi(true)
        .with_writer(std::io::stderr)
        .init();
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn a_worker_started_with_session_takes_its_sets_and_its_log_and_no_other_argument() {
        let command = Cli::command();
        let mut refused: Vec<&str> = command
            .get_arguments()
            .map(|argument| argument.get_id().as_str())
            .filter(|id| !["session", "sets", "log", "help", "version"].contains(id))
            .collect();
        refused.sort_unstable();
        let mut listed = NOT_OF_A_SESSION.to_vec();
        listed.sort_unstable();

        assert_eq!(
            refused, listed,
            "every argument but the two a session takes is refused beside --session"
        );
    }
}
