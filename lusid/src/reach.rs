//! How `lusid` reaches a machine to run a worker there.
//!
//! A [`Way`] is one way in. `local`, `dev` and `remote` are three, each a
//! type in the crate root, and [`run_worker`] runs a worker by any of them:
//! it is the one place a worker is started. [`way_in`] says which of the
//! three a run of a machine takes, from the machine's entry in `lusid.toml`.
//! A fourth, the way into a root that is not booted, is in
//! [`root`](crate::root), and a flag names it.
//!
//! The dev and the remote way hold a [`Session`], which every step they
//! take on their machine goes through, and so does the way into a root: an
//! SSH session, a root that is entered, or in a test a stand-in that
//! records each step and starts a worker of its own. So the
//! steps before a worker starts, and what a way gives back after it, run in
//! a test with no connection.

use std::{
    borrow::Cow,
    ffi::OsString,
    fmt::Write as _,
    path::{Path, PathBuf},
    pin::Pin,
};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use lusid_apply::{EntryList, Lock, Project, Read, SetName, Side};
use lusid_apply_stdio::{ChangeSet, RunName};
use lusid_cmd::Command;
use lusid_machine::Machine;
use lusid_plan::{PlanId, SelectionName};
#[cfg(target_os = "linux")]
use lusid_ssh::{Ssh, SshVolume};
use lusid_system::{Arch, Hostname, Linux, Os, OsKind, System, User};

use crate::config::{ConfigError, OtherWay, RoadsOut};
use crate::leave::Watched;
use crate::tui::{PassedTo, TuiError};
use crate::worker::{WorkerEnd, WorkerFailure};
use crate::{AppError, Renderer, RunStage, render};

/// Which way in a run takes: where its worker runs, and how `lusid` gets
/// there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum WayIn {
    /// On this machine, as a child of `lusid`.
    Local,

    /// In the machine's dev VM on this machine, over SSH.
    Dev,

    /// On the machine itself, over SSH.
    Remote,

    /// On a strict box, over SSH: by sessions of the one command its sshd
    /// allows, the box's own worker ([`strict`](crate::strict)).
    Strict,
}

/// The way in a run of `machine` takes, the entry `machine_id` names in
/// `lusid.toml`. `dev` is the flag that rehearses in the machine's dev VM,
/// and `this_hostname` is the hostname of the machine `lusid` runs on.
///
/// - With `dev`, the dev VM, whatever the entry holds: the machine itself
///   is not reached.
/// - An entry with a `remote` is reached over SSH, from any machine. Its
///   `hostname` is not read, so the entry is reached one way wherever it
///   is named, the machine it declares included. One whose `remote` says
///   `strict = true` is a strict box, reached by sessions alone.
/// - An entry with none is this machine, and is refused where its
///   `hostname` is not this machine's: nothing says how to reach it. The
///   refusal offers the roads out a run of the entry has in this build
///   ([`roads_out`]). `side` is the entry's, and is read for that alone.
/// - An entry that declares macOS or Windows has the last way alone: with
///   `dev` or with a `remote` it is refused ([`refuses_for_its_os`]).
/// - A way a build for `os` does not hold is refused
///   ([`holds::refuses`](crate::holds::refuses)): `os` is the system this
///   `lusid` was built for. It is refused first, as each road that picks
///   a way refuses it, so a build says one thing of a way whatever the
///   entry declares.
/// - The last way is a worker `lusid` starts on this machine, which
///   every build holds.
pub(crate) fn way_in(
    os: OsKind,
    machine_id: &str,
    machine: &Machine,
    side: Option<Side>,
    dev: bool,
    this_hostname: &Hostname,
) -> Result<WayIn, ConfigError> {
    if dev {
        crate::holds::refuses(os, machine_id, OtherWay::DevVm)?;
        refuses_for_its_os(machine_id, machine, OtherWay::DevVm)?;
        return Ok(WayIn::Dev);
    }
    if let Some(remote) = &machine.remote {
        crate::holds::refuses(os, machine_id, OtherWay::Remote)?;
        refuses_for_its_os(machine_id, machine, OtherWay::Remote)?;
        return Ok(match remote.strict {
            true => WayIn::Strict,
            false => WayIn::Remote,
        });
    }
    if machine.hostname != *this_hostname {
        return Err(ConfigError::NotThisMachine {
            machine_id: machine_id.to_owned(),
            hostname: machine.hostname.clone(),
            this_hostname: this_hostname.clone(),
            roads: roads_out(os, machine_id, machine, side),
        });
    }
    Ok(WayIn::Local)
}

/// The roads out of the hostname's refusal for `machine`, an entry that
/// says `side`, in a build for `os`. A road is left out where a run of
/// the entry would be refused it for the entry's system, its `side`,
/// its dev VM's login, its dev VM's image or the build, so the refusal
/// sends nobody to one of those refusals.
///
/// - A `remote` and the dev VM, each where none of the three functions
///   that refuse a way for a run refuses it: the build holds it, the
///   entry's system has it and the entry says no `side`. A function
///   that comes to refuse a way for an entry or a build is added here.
/// - A `remote`, only where the entry gives its dev VM's login no
///   password: with both, `lusid.toml` does not load
///   (`ConfigError::LoginPasswordWhereTheWorkerIsRoot`).
/// - The dev VM, only where lusid has an image of the entry's `arch`
///   and `os` ([`has_an_image`]). No way is refused for an image where
///   it is picked: a run in the dev VM of an entry with none gets as
///   far as the VM's setup, which ends it for the image
///   (`VmImageError::NoImage`) where nothing there ends it sooner.
/// - This machine's hostname, where the entry declares the build's own
///   system. The worker ends a run of an entry that declares another OS
///   than its machine's (`ApplyError::OtherOs`), and a build runs on a
///   machine of the system it was built for.
///
/// Note(cc): some refusals are not asked, so a road it offers may still
/// end in one:
///
/// - The dev VM, where the operator's identity lies in the project the
///   VM would mount (`AppError::IdentityInTheShare`), which is no fact
///   of the entry, and where this build embeds no worker of the entry's
///   architecture (`EmbeddedError::NotEmbedded`).
/// - The hostname, for an entry that declares another version or
///   distribution of the build's system than this machine's: nothing
///   here reads the machine.
/// - The hostname and a run on that machine, for `lusid ssh`, which
///   gives this refusal too: it opens no shell on the machine `lusid`
///   runs on. It takes a `remote` and the dev VM.
fn roads_out(os: OsKind, machine_id: &str, machine: &Machine, side: Option<Side>) -> RoadsOut {
    let takes = |way: OtherWay| {
        crate::holds::refuses(os, machine_id, way).is_ok()
            && refuses_for_its_os(machine_id, machine, way).is_ok()
            && refuses_a_side(machine_id, side, way).is_ok()
    };
    let declares = machine.os.kind();
    RoadsOut {
        remote: takes(OtherWay::Remote) && !gives_a_login_password(machine),
        dev_vm: takes(OtherWay::DevVm) && has_an_image(machine),
        hostname: declares == os,
        declares,
    }
}

/// The systems lusid has a dev VM's image for, each the `arch` and the
/// `os` of an image in `vm/images.toml`, which `lusid-vm` compiles in.
/// They stand here too since a build for Linux alone links that crate,
/// and [`roads_out`] is built and tested on every system. A test holds
/// this list to that file.
const IMAGES: &[(Arch, Os)] = &[
    (Arch::X86_64, Os::Linux(Linux::Debian { version: 13 })),
    (Arch::X86_64, Os::Linux(Linux::Arch)),
];

/// Whether lusid has an image for the dev VM of `machine`: one of the
/// entry's `arch` and of its `os`, version and all, which is how
/// `lusid-vm` picks an image (`find_image_index_for_machine`). The dev
/// VM of any other entry is never made (`VmImageError::NoImage`).
fn has_an_image(machine: &Machine) -> bool {
    IMAGES
        .iter()
        .any(|(arch, os)| *arch == machine.arch && *os == machine.os)
}

/// Whether `machine` gives the login of its dev VM a password, its
/// `vm.login_password`. `Config::load` refuses one where the worker in
/// that VM is root ([`dev_worker`]), as it is for an entry with a
/// `remote`.
pub(crate) fn gives_a_login_password(machine: &Machine) -> bool {
    machine
        .vm
        .as_ref()
        .is_some_and(|vm| vm.login_password.is_some())
}

/// Refuse `way` for an entry that declares macOS or Windows, before the
/// way is taken: a description for either is applied on the machine
/// itself alone, so a run reaches one by no VM, no root and no SSH. An
/// entry that declares a Linux has every way. Called where each way is
/// picked: [`way_in`] for the dev VM's flag and a `remote`, the MCP tool
/// that rehearses and `dev_vm` for the dev VM, and the read of a root.
/// [`roads_out`] asks it of a way nobody took.
pub(crate) fn refuses_for_its_os(
    machine_id: &str,
    machine: &Machine,
    way: OtherWay,
) -> Result<(), ConfigError> {
    let machine_id = machine_id.to_owned();
    match machine.os.kind() {
        OsKind::Linux => Ok(()),
        OsKind::Macos => Err(ConfigError::NoWayToAMac { machine_id, way }),
        OsKind::Windows => Err(ConfigError::NoWayToWindows { machine_id, way }),
    }
}

/// Refuse `way`, one that is not the local way, for an entry that says
/// a `side`: such a run is of the machine `lusid` runs on, by one of its
/// two accounts, and the local way alone tells its worker a side. Called
/// where each other way is taken: the run of a `preview` or an `apply`,
/// the MCP tool that rehearses, the read of a root, and `dev_vm`, behind
/// every road to the dev VM. [`roads_out`] asks it of a way nobody took.
pub(crate) fn refuses_a_side(
    machine_id: &str,
    side: Option<Side>,
    way: OtherWay,
) -> Result<(), ConfigError> {
    match side {
        Some(side) => Err(ConfigError::SideByAnotherWay {
            machine_id: machine_id.to_owned(),
            side,
            way,
        }),
        None => Ok(()),
    }
}

/// [`refuses_a_side`], for the way a run takes: the local way is that
/// of a run of one side, and every other is refused it.
pub(crate) fn refuses_a_side_by(
    machine_id: &str,
    side: Option<Side>,
    way: WayIn,
) -> Result<(), ConfigError> {
    let way = match way {
        WayIn::Local => return Ok(()),
        WayIn::Dev => OtherWay::DevVm,
        WayIn::Remote | WayIn::Strict => OtherWay::Remote,
    };
    refuses_a_side(machine_id, side, way)
}

/// Refuse a `preview --write-lock` of an entry whose `side` is the
/// user's, before anyone is asked about the write and before any way in
/// is taken: the read of a machine's lock fetches apt's lists as root.
/// An entry of the machine's side writes its lock, by a worker told no
/// side ([`WorkerCommand::of_the_local_way`]).
pub(crate) fn refuses_a_user_s_lock(
    machine_id: &str,
    side: Option<Side>,
) -> Result<(), ConfigError> {
    match side {
        Some(Side::User) => Err(ConfigError::UsersSideWritesNoLock {
            machine_id: machine_id.to_owned(),
        }),
        Some(Side::Machine) | None => Ok(()),
    }
}

/// The side the local way tells the worker of a run in `mode`, for an
/// entry that says `side`: the entry's, but for a preview that writes
/// the machine's lock, whose worker is told none, since a lock is read
/// of the whole description.
pub(crate) fn side_told(mode: &Mode, side: Option<Side>) -> Option<Side> {
    match mode {
        Mode::WriteLock { .. } => None,
        Mode::Apply { .. } | Mode::Preview { .. } | Mode::Parse | Mode::Runs(_) => side,
    }
}

/// Who the worker of a run in a machine's dev VM is: who the entry's own
/// way in would have it be, so that a rehearsal's worker is the real run's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DevWorker<'a> {
    /// Root, as over SSH and as on a machine whose declared user is root.
    /// The VM's login stays the image's, which starts the worker under
    /// `sudo -n`.
    Root,

    /// The user the entry declares, as on the machine itself, where the
    /// entry is written for whoever runs `lusid`. The VM is made with
    /// this user as its login, and the image's own login is not made.
    Declared(&'a User),

    /// The image's login: the entry says nothing of who runs there.
    ImagesLogin,
}

impl<'a> DevWorker<'a> {
    /// The login the machine's dev VM is made with for this worker: the
    /// declared user where the worker is that user, and `None`, the
    /// image's own login, for every other.
    pub(crate) fn login(self) -> Option<&'a User> {
        match self {
            DevWorker::Declared(user) => Some(user),
            DevWorker::Root | DevWorker::ImagesLogin => None,
        }
    }
}

/// Who the worker of a run in the dev VM of `machine` is, a pure function
/// of the machine's entry.
///
/// - An entry with a `remote`: root, whatever user it declares. Over SSH
///   the worker is root whoever logs in.
/// - An entry with none that declares a user: that user, and root where
///   that user is root.
/// - An entry with neither: the image's login.
///
/// A run, a read of the records and a cancel each start their worker by
/// this, so that a read finds the state directory the run wrote.
pub(crate) fn dev_worker(machine: &Machine) -> DevWorker<'_> {
    match (&machine.remote, &machine.user) {
        (Some(_), _) => DevWorker::Root,
        (None, Some(user)) if user.name == ROOT => DevWorker::Root,
        (None, Some(user)) => DevWorker::Declared(user),
        (None, None) => DevWorker::ImagesLogin,
    }
}

/// The directory the dev VM of `machine` mounts, a pure function of the
/// machine's entry and the project's directory, `project`.
///
/// - An entry with no `remote` is a machine `lusid` runs on, where a plan
///   reads the project where it stands. Its dev VM mounts the project at
///   the path it has here, read-only.
/// - An entry with a `remote` is reached over SSH, and is handed a copy.
///   Its dev VM mounts nothing.
///
/// Every road into a dev VM hands `Vm::run` this, through
/// `share_of_the_dev_vm` in `lusid/src/lib.rs`, which refuses an identity
/// that lies in the share.
pub(crate) fn dev_share<'a>(machine: &Machine, project: &'a Path) -> Option<&'a Path> {
    match project_of_a_run(machine) {
        Project::Stays => Some(project),
        Project::StagedForOneRun => None,
    }
}

/// What becomes of the project a run of `machine` reads, once the run
/// has ended: a pure function of the machine's entry, which is why a
/// check can say it with no machine reached.
///
/// - An entry with a `remote` is reached over SSH from every machine, and
///   its dev VM mounts nothing ([`dev_share`], which asks here): each run
///   is staged a copy of the project, which the run removes as it ends.
/// - An entry with no `remote` is run on this machine, where the project
///   stands, or in a dev VM that mounts it.
///
/// A check holds a plan to it (`check_options`), and the worker of a run
/// reads the same off where its `--root` lies.
///
/// Note(cc): a build into a root is held to neither. `RootWay` brings a
/// copy of the project that goes with the run's `/run`, whatever the
/// entry holds, and tells the worker of no staged directory, so a
/// `linked` item there makes a link that leads to nothing in the root.
/// Whether such a build refuses the item, or links to where the machine
/// made from the root will hold the project, is a design nobody has
/// made.
pub(crate) fn project_of_a_run(machine: &Machine) -> Project {
    match machine.remote {
        Some(_) => Project::StagedForOneRun,
        None => Project::Stays,
    }
}

/// The id `lusid-vm` keeps the dev VM of the machine `machine_id` names
/// under, a pure function of that id and the project's directory,
/// `project`: the machine's id, a `-`, and the first eight hex digits of
/// the SHA-256 of the project's path, as `Config::root` spells it, byte
/// for byte.
///
/// A dev VM is one project's machine: it mounts that project, and holds
/// the managed set that project's runs keep. So two projects with one
/// machine id each have a VM, and so do two checkouts of one project. A
/// project that is moved is another project by this, and makes its VM
/// again.
///
/// The digest is one a later `lusid` computes the same, or that `lusid`
/// would not find the VMs this one made. A machine's id alone is the
/// name an earlier `lusid` kept a VM under: `dev_vm` in `lusid/src/lib.rs`
/// hands `lusid-vm` both.
pub(crate) fn dev_vm_id(machine_id: &str, project: &Path) -> String {
    // The path's own bytes on Unix, where alone a dev VM is made. std
    // promises no form for them: the test that holds an id as text would
    // fail on another.
    let digest = Sha256::digest(project.as_os_str().as_encoded_bytes());
    let mut id = format!("{machine_id}-");
    for byte in &digest[..4] {
        // A write to a `String` does not fail.
        let _ = write!(id, "{byte:02x}");
    }
    id
}

/// The name of the user who needs no `sudo`.
pub(crate) const ROOT: &str = "root";

/// What approves the operations of an apply.
///
/// An apply that is held to no change set holds a `selection`: the names
/// of the part of the plan the run covers, each as `--select` gave it,
/// and none for the whole plan. The worker covers the atoms the names
/// name and every atom those require, and probes and changes no other.
#[derive(Debug, Clone)]
pub(crate) enum Approval {
    /// The worker asks before each epoch that has something to do, and
    /// whoever reads its stream answers: the worker is started as
    /// `--answers`. Only a front end that can show an ask and answer it
    /// starts such an apply, which the terminal UI alone can.
    Asked { selection: Vec<SelectionName> },

    /// The worker answers each ask about a change itself, unseen: `--yes`.
    ///
    /// A yes is no password. Where `sudo` asks such a run for one, the
    /// worker asks, and `answers` is whether whoever reads its stream can
    /// show that ask and answer it: the worker is started as `--answers`
    /// then, beside `--yes`, and reads the password's line from its stdin.
    Yes {
        selection: Vec<SelectionName>,
        answers: bool,
    },

    /// The change set a preview gave, which was approved whole. The worker
    /// applies each epoch it finds as the change set holds it, and stops
    /// before the first operation of one that is not. It takes no
    /// selection: the change set holds that of its own preview, and the
    /// run covers the same part.
    ///
    /// Such a run asks about one thing, a change the preview could not
    /// know. `answers` is whether whoever reads the worker's stream can
    /// show that ask and answer it, which the terminal UI alone can. The
    /// worker is started as `--answers` then, and reads the answer from
    /// its stdin. Where it is not, and no front end that answers has
    /// attached to the run by the time it asks, the run ends there as one
    /// that needs approval.
    ///
    /// `name` is what whoever handed the change set over calls it: the
    /// file it was read from, as the command line named it, or what the
    /// terminal UI showed it as. The worker reads a copy a way in staged,
    /// and is told this name for the change set, so that its refusal of
    /// one names what the operator knows it by, and no copy that is gone.
    ChangeSet {
        change_set: ChangeSet,
        answers: bool,
        name: String,
    },
}

/// What a run has its worker do with the plan.
#[derive(Debug, Clone)]
pub(crate) enum Mode {
    /// Apply the plan, with no operation that `approval` does not cover.
    Apply { approval: Approval },

    /// Read the plan as far as its tree of atoms in epochs, and probe
    /// nothing.
    Parse,

    /// Probe every atom and change nothing: the worker's preview, whose
    /// stream holds the change set. It asks about no change. `selection`
    /// is as an [`Approval`] has it.
    ///
    /// Where `sudo` asks a preview with a probe under it for a password,
    /// the worker asks, and `answers` is whether whoever reads its stream
    /// can show that ask and answer it, as [`Approval::Yes`] has it.
    Preview {
        selection: Vec<SelectionName>,
        answers: bool,
    },

    /// Read the machine's lock off the machine: the preview that writes
    /// a lock, whose stream holds the lock and no change set. It covers
    /// the whole plan, and its worker is handed no lock to be held to,
    /// so a machine whose lock is not there yet, or holds what the
    /// machine is ahead of, is refused nothing. `answers` is as a
    /// [`Preview`](Self::Preview) has it: the fetch of apt's lists runs
    /// under `sudo`.
    WriteLock { answers: bool },

    /// Read the records the machine keeps of its runs, and run no plan:
    /// the worker's reading mode, which the [`Read`] says what to read in.
    /// It is no run. A way stages the worker for it and nothing else: no
    /// plan, no secrets and no change set, and it clears nothing a run
    /// staged.
    ///
    /// For a listing the worker's stdout is one JSON document, and no
    /// stream. For one run it is the record's lines, which read as the
    /// run's stream did: from a point where the read names one, and where
    /// it follows the run, with each line the run writes meanwhile, to the
    /// run's end. For a cancel it is empty: the worker tells the run to
    /// stop, and returns.
    Runs(Read),
}

impl Mode {
    /// The names of the part of the plan the run covers, and none for the
    /// whole plan.
    fn selection(&self) -> &[SelectionName] {
        match self {
            Mode::Apply {
                approval: Approval::Asked { selection } | Approval::Yes { selection, .. },
            }
            | Mode::Preview { selection, .. } => selection,
            Mode::Apply {
                approval: Approval::ChangeSet { .. },
            }
            | Mode::Parse
            | Mode::WriteLock { .. }
            | Mode::Runs(_) => &[],
        }
    }

    /// Whether the worker reads the machine's records and runs no plan, so
    /// that a way stages nothing of a run for it.
    pub fn reads_the_records(&self) -> bool {
        matches!(self, Mode::Runs(_))
    }

    /// Whether the worker writes a cancel onto a run's road, and reads
    /// nothing.
    pub fn cancels(&self) -> bool {
        matches!(self, Mode::Runs(Read::Cancel { .. }))
    }

    /// The run the worker follows through its record, to the run's end,
    /// for a read that follows one.
    pub fn follows(&self) -> Option<&RunName> {
        match self {
            Mode::Runs(Read::Show {
                run, follow: true, ..
            }) => Some(run),
            _ => None,
        }
    }
}

/// A file or a directory of the project that a plan reads from outside
/// the directory of its plan file, by its place in the project: a nested
/// plan, or a `host-path` source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Beside {
    File(PathBuf),

    Directory(PathBuf),
}

impl Beside {
    /// Its place in the project.
    pub fn place(&self) -> &Path {
        match self {
            Beside::File(place) | Beside::Directory(place) => place,
        }
    }
}

/// What one run asks of its worker, the same whatever the way in.
#[derive(Debug, Clone)]
pub(crate) struct Job<'a> {
    /// The project's directory on the operator's machine: the one that
    /// holds `lusid.toml`.
    pub root: &'a Path,

    /// The machine's plan file, by its name in the project. A way that
    /// stages the plan uploads the directory that holds it, to the same
    /// place in a project directory of the worker's machine
    /// ([`staged`](Self::staged)), so the file has its name there too.
    pub plan: PlanId,

    /// What the plan reads of the project beside that directory, which a
    /// way that stages the plan stages too (`stage::read_beside`). A way
    /// whose worker reads the project where it stands is handed none.
    pub beside: Vec<Beside>,

    /// The place of the project's secrets directory in the project, for a
    /// way that stages its worker's secrets apart from the project, the
    /// dev and the remote way (`stage::secrets_place`): its worker is told
    /// the directory at that place in the project on its machine, the
    /// staged copy or the one a dev VM mounts, as `--project-secrets-dir`,
    /// and marks a file sourced from under it as a secret. `None` where
    /// the directory lies outside the project, so that nothing under it is
    /// staged, and for a way whose worker reads its secrets from the
    /// project's own directory, which is told it as `--secrets-dir`.
    pub secrets_place: Option<PathBuf>,

    pub log: &'a str,

    /// What the plan reads as `system`: what the machine's entry declares
    /// (`check::declared_system`), handed to the worker as JSON by every
    /// way in. So one entry's plan reads one thing wherever its worker
    /// runs, and what a check of it reads.
    pub system: System,

    /// The name of the managed set the machine's entry names, handed to
    /// the worker as `--set` by every way in, so a run of one entry is told
    /// one name whichever way reached its machine.
    pub set: SetName,

    /// The machine's lock file, by its place in the project, for a
    /// machine whose entry names one ([`held_lock`]). Every way in hands
    /// the worker the file as `--lock`, at that place in the project on
    /// the worker's machine, and a way that stages the plan stages the
    /// file there ([`staged`](Self::staged)). `None` for a machine that
    /// floats.
    pub lock: Option<PathBuf>,

    /// What the machine's entry says of the machine's list: that the
    /// machine is listed, and the kinds the entry takes. Every way in
    /// hands the worker both, as `--listed` and `--kinds`, the way into
    /// a root among them, whose worker is told it is offline and reads
    /// neither.
    pub list: EntryList,

    /// The machine's `params` in `lusid.toml`, handed to the worker as
    /// JSON.
    pub params: Option<&'a toml::Value>,

    pub mode: Mode,
}

impl Job<'_> {
    /// What a renderer calls the run: what the run does, then the machine
    /// by its id, then `--dev` where `dev` says the run is in its dev VM,
    /// as `apply web --dev`.
    pub fn label(&self, machine_id: &str, dev: bool) -> String {
        let verb = match self.mode {
            Mode::Apply { .. } => "apply",
            Mode::Parse => "parse",
            Mode::Preview { .. } | Mode::WriteLock { .. } => "preview",
            Mode::Runs(_) => "runs",
        };
        let dev = if dev { " --dev" } else { "" };
        format!("{verb} {machine_id}{dev}")
    }

    /// The change set this run's apply is held to, as the file the worker
    /// reads it from: its JSON. `None` for a run held to none. Every way
    /// in stages these bytes on its machine before it starts the worker,
    /// and hands [`command`](Self::command) where it put them.
    pub fn change_set_file(&self) -> Result<Option<Vec<u8>>, AppError> {
        match &self.mode {
            Mode::Apply {
                approval: Approval::ChangeSet { change_set, .. },
            } => serde_json::to_vec(change_set)
                .map(Some)
                .map_err(AppError::ChangeSetToJson),
            Mode::Apply {
                approval: Approval::Asked { .. } | Approval::Yes { .. },
            }
            | Mode::Parse
            | Mode::Preview { .. }
            | Mode::WriteLock { .. }
            | Mode::Runs(_) => Ok(None),
        }
    }

    /// The directory that holds the plan file on the operator's machine,
    /// and where it goes under `project`, the project's directory on the
    /// worker's machine: the plan's own place in the project.
    fn staged_plan_dir(&self, project: &str) -> (PathBuf, String) {
        let parent = |location: PathBuf| {
            location
                .parent()
                .expect("a plan file's name ends in a file name, so its location has a parent")
                .to_path_buf()
        };
        let local = parent(self.plan.location(self.root));
        let staged = parent(self.plan.location(Path::new(project)));
        (local, staged.to_string_lossy().into_owned())
    }

    /// What a way that stages the plan puts under `project`, the
    /// project's directory on the worker's machine, each at its own place
    /// in the project: the directory that holds the plan file, then each
    /// file and each directory of [`beside`](Self::beside), then the
    /// machine's lock file where it has one. So the worker finds there
    /// every file of the project the plan read here, and its lock.
    pub fn staged(&self, project: &str) -> Vec<Volume> {
        let staged_at = |place: &Path| {
            Path::new(project)
                .join(place)
                .to_string_lossy()
                .into_owned()
        };
        let (local, remote) = self.staged_plan_dir(project);
        let mut volumes = vec![Volume::DirPath { local, remote }];
        volumes.extend(self.beside.iter().map(|beside| match beside {
            Beside::File(place) => Volume::FilePath {
                local: self.root.join(place),
                remote: staged_at(place),
            },
            Beside::Directory(place) => Volume::DirPath {
                local: self.root.join(place),
                remote: staged_at(place),
            },
        }));
        if let Some(place) = &self.lock {
            volumes.push(Volume::FilePath {
                local: self.root.join(place),
                remote: staged_at(place),
            });
        }
        volumes
    }

    /// The command that starts the worker at `worker` over the project at
    /// `project`, both as the worker's own machine names them. The worker
    /// is told the project's directory and the plan file in it, at its
    /// name, which is how every way in names one plan file one way: the
    /// worker names a file by its location within `--root`. `secrets` is
    /// the arguments that say where the worker's secrets are, which each
    /// way in gives its own. Where the job holds the place of the
    /// project's secrets directory ([`secrets_place`](Self::secrets_place)),
    /// the worker is told that directory under `project` too, as
    /// `--project-secrets-dir`. `change_set` is where the way staged the
    /// file of [`change_set_file`](Self::change_set_file), as the worker's
    /// machine names it. `staged` is the directory the way staged for this
    /// run alone, which holds all of those, and `None` for a way that
    /// stages no such directory: the worker is told whose part of the
    /// stage it is in as `--stage-of` and its name as `--staged`, builds
    /// the path itself, and removes the directory at the run's end, since
    /// the way may be gone by then.
    ///
    /// An apply held to a change set that the way staged nowhere is
    /// refused: its worker would be started with no approval, and ask.
    /// The worker is told what the change set is called, as
    /// `--change-set-name`.
    ///
    /// The worker is told what the plan reads as `system`, the entry's
    /// declared facts, as `--system`: it reads none off its machine. And
    /// it is told the name of the set the entry names, as `--set`. The
    /// worker of a locked machine is told its lock file under `project`,
    /// as `--lock`. And it is told what the entry says of the machine's
    /// list, as `--listed` and `--kinds`, where the entry says either.
    ///
    /// Each name of the run's selection is handed on as `--select <name>`.
    ///
    /// A read of the records takes the log level and what to read, and
    /// nothing of a plan: no project, no declared facts, no secrets and no
    /// change set. One that follows a run as a front end that answers its
    /// asks is told so as `--answers`, as the worker of a run is.
    ///
    /// Note(cc): a path of the worker's machine is put together here, in
    /// [`staged`](Self::staged) and in the steps of the dev and the remote
    /// way by `Path::join`, so by the rule of the machine `lusid` runs on.
    /// The two are one machine by the local way, and both are Unix by
    /// every other way a build holds. A build for Windows would join a
    /// Linux machine's path with `\`, and the tests of those lines and
    /// steps are not built there for it. Trigger: a build for Windows that
    /// holds another way than the local one, which joins such a path by
    /// the worker's system.
    pub fn command(
        &self,
        worker: impl Into<OsString>,
        project: &str,
        secrets: Vec<String>,
        change_set: Option<&str>,
        staged: Option<&RunStage>,
    ) -> Result<WorkerCommand, AppError> {
        if let Mode::Runs(read) = &self.mode {
            debug_assert!(
                secrets.is_empty() && change_set.is_none() && staged.is_none(),
                "a run's files were staged for a read of the records"
            );
            let mut args = vec!["--log".to_owned(), self.log.to_owned()];
            match read {
                Read::List => args.push("--list-runs".to_owned()),
                Read::Show {
                    run,
                    from,
                    within,
                    follow,
                    answers,
                } => {
                    args.push("--show-run".to_owned());
                    args.push(run.to_string());
                    if *follow {
                        args.push("--follow".to_owned());
                    }
                    if *from > 0 {
                        args.push("--from".to_owned());
                        args.push(from.to_string());
                    }
                    if let Some(within) = within {
                        args.push("--within".to_owned());
                        args.push(within.to_string());
                    }
                    if *answers {
                        args.push("--answers".to_owned());
                    }
                }
                Read::Cancel { run } => {
                    args.push("--cancel-run".to_owned());
                    args.push(run.to_string());
                }
            }
            return Ok(WorkerCommand::new(worker, args));
        }
        let mut args = vec![
            "--root".to_owned(),
            project.to_owned(),
            "--plan".to_owned(),
            self.plan
                .location(Path::new(project))
                .to_string_lossy()
                .into_owned(),
            "--log".to_owned(),
            self.log.to_owned(),
            "--system".to_owned(),
            serde_json::to_string(&self.system).map_err(AppError::SystemToJson)?,
            "--set".to_owned(),
            self.set.to_string(),
        ];
        if let Some(place) = &self.lock {
            args.push("--lock".to_owned());
            args.push(
                Path::new(project)
                    .join(place)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        args.extend(self.list.args());
        args.extend(secrets);
        if let Some(place) = &self.secrets_place {
            args.push("--project-secrets-dir".to_owned());
            args.push(
                Path::new(project)
                    .join(place)
                    .to_string_lossy()
                    .into_owned(),
            );
        }
        debug_assert!(
            change_set.is_none()
                || matches!(
                    self.mode,
                    Mode::Apply {
                        approval: Approval::ChangeSet { .. }
                    }
                ),
            "a change set was staged for a run that is held to none"
        );
        match &self.mode {
            Mode::Apply {
                approval: Approval::Asked { .. },
            } => args.push("--answers".to_owned()),
            Mode::Apply {
                approval: Approval::Yes { answers, .. },
            } => {
                args.push("--yes".to_owned());
                if *answers {
                    args.push("--answers".to_owned());
                }
            }
            Mode::Apply {
                approval: Approval::ChangeSet { answers, name, .. },
            } => {
                let staged = change_set.ok_or(AppError::ChangeSetNotStaged)?;
                args.push("--change-set".to_owned());
                args.push(staged.to_owned());
                args.push("--change-set-name".to_owned());
                args.push(name.clone());
                if *answers {
                    args.push("--answers".to_owned());
                }
            }
            Mode::Parse => args.push("--parse-only".to_owned()),
            Mode::Preview { answers, .. } => {
                args.push("--preview".to_owned());
                if *answers {
                    args.push("--answers".to_owned());
                }
            }
            Mode::WriteLock { answers } => {
                args.push("--preview".to_owned());
                args.push("--write-lock".to_owned());
                if *answers {
                    args.push("--answers".to_owned());
                }
            }
            Mode::Runs(_) => unreachable!("a read of the records returned above"),
        }
        // Each name is one word, passed on as it was given.
        for name in self.mode.selection() {
            args.push("--select".to_owned());
            args.push(name.to_string());
        }
        if let Some(params) = self.params {
            args.push("--params".to_owned());
            args.push(serde_json::to_string(params)?);
        }
        if let Some(staged) = staged {
            for word in ["--stage-of", &staged.user, "--staged", &staged.name] {
                args.push(word.to_owned());
            }
        }
        Ok(WorkerCommand::new(worker, args))
    }
}

impl Job<'_> {
    /// The request of a session that asks a strict box's own worker for
    /// this job, as the bytes of its file: the twin of
    /// [`command`](Self::command), which holds each word that hands a
    /// worker, less every one that names a place on the box. So a new
    /// word of the worker's that a sender says goes to both, and gets its
    /// key in `Request::parse` (`lusid-apply/src/opening.rs`), which a
    /// test here reads each request with.
    ///
    /// The plan file, the lock and the project's secrets directory are
    /// each named by its place in the project, where the session's files
    /// hold them. The request says nothing of where the secrets lie or of
    /// the key that opens them, of the change set's file, or of a
    /// directory staged for the run: the box's worker knows each. And it
    /// has no word for a run that carries on, which every run of a
    /// session does.
    pub fn request(&self) -> Result<Vec<u8>, AppError> {
        use serde_json::{Value, json};

        let mut request = serde_json::Map::new();
        let mut say = |key: &str, value: Value| {
            request.insert(key.to_owned(), value);
        };
        say("log", json!(self.log));
        if let Mode::Runs(read) = &self.mode {
            match read {
                Read::List => say("request", json!("list")),
                Read::Show {
                    run,
                    from,
                    within,
                    follow,
                    answers,
                } => {
                    say("request", json!("show"));
                    say("run", json!(run.to_string()));
                    if *follow {
                        say("follow", json!(true));
                    }
                    if *from > 0 {
                        say("from", json!(from));
                    }
                    if let Some(within) = within {
                        say("within", json!(within));
                    }
                    if *answers {
                        say("answers", json!(true));
                    }
                }
                Read::Cancel { run } => {
                    say("request", json!("cancel"));
                    say("run", json!(run.to_string()));
                }
            }
            return serde_json::to_vec(&request).map_err(AppError::RequestToJson);
        }
        let place = |place: &Path| json!(place.to_string_lossy());
        say("plan", place(&self.plan.location(Path::new(""))));
        say(
            "system",
            serde_json::to_value(&self.system).map_err(AppError::SystemToJson)?,
        );
        say("set", json!(self.set.to_string()));
        if let Some(lock) = &self.lock {
            say("lock", place(lock));
        }
        if self.list.listed {
            say("listed", json!(true));
        }
        if let Some(kinds) = &self.list.kinds {
            say(
                "kinds",
                serde_json::to_value(kinds).map_err(AppError::RequestToJson)?,
            );
        }
        if let Some(secrets) = &self.secrets_place {
            say("secrets", place(secrets));
        }
        let answers = match &self.mode {
            Mode::Apply { approval } => {
                say("request", json!("apply"));
                match approval {
                    Approval::Asked { .. } => {
                        say("approval", json!("asked"));
                        true
                    }
                    Approval::Yes { answers, .. } => {
                        say("approval", json!("yes"));
                        *answers
                    }
                    Approval::ChangeSet { answers, name, .. } => {
                        say("approval", json!("change-set"));
                        say("change_set_name", json!(name));
                        *answers
                    }
                }
            }
            Mode::Parse => {
                say("request", json!("parse"));
                false
            }
            Mode::Preview { answers, .. } => {
                say("request", json!("preview"));
                *answers
            }
            Mode::WriteLock { answers } => {
                say("request", json!("write-lock"));
                *answers
            }
            Mode::Runs(_) => unreachable!("a read of the records returned above"),
        };
        if answers {
            say("answers", json!(true));
        }
        let selection = self.mode.selection();
        if !selection.is_empty() {
            let names: Vec<String> = selection.iter().map(ToString::to_string).collect();
            say("select", json!(names));
        }
        if let Some(params) = self.params {
            say("params", serde_json::to_value(params)?);
        }
        serde_json::to_vec(&request).map_err(AppError::RequestToJson)
    }

    /// This job as a read that follows its run `run` from its start, to
    /// the run's end, and answers no ask: how a `lusid` that started a
    /// run reads it.
    pub fn following_job(&self, run: &RunName) -> Self {
        let read = Read::Show {
            run: run.clone(),
            from: 0,
            within: None,
            follow: true,
            answers: false,
        };
        Job {
            mode: Mode::Runs(read),
            ..self.clone()
        }
    }

    /// The command that starts the worker at `worker` in its reading mode,
    /// to follow the run `run` of this job from its start, to the run's
    /// end: how a `lusid` that started a run reads it. It answers no ask:
    /// the `lusid` that started a run answers on the stdin of the run's
    /// own worker.
    pub fn following(
        &self,
        worker: impl Into<OsString>,
        run: &RunName,
    ) -> Result<WorkerCommand, AppError> {
        // A read of the records is told nothing of a project.
        self.following_job(run)
            .command(worker, "", Vec::new(), None, None)
    }
}

/// The lock a run of `mode` hands its worker: `lock`, the place in the
/// project at `root` that the machine's entry names, and `None` for an
/// entry that names none. The file is read here, on the operator's
/// machine, so a locked machine whose lock is not there, or is no lock,
/// is refused by the file's name before any way in is taken and any
/// worker started. A read of the records is no run of a plan, and is
/// handed none. Nor is the preview that writes the lock: it is held to
/// no lock, and the file may not be there yet.
pub(crate) fn held_lock(
    root: &Path,
    lock: Option<PathBuf>,
    mode: &Mode,
) -> Result<Option<PathBuf>, AppError> {
    let held_to_none = matches!(mode, Mode::Runs(_) | Mode::WriteLock { .. });
    let Some(place) = lock.filter(|_| !held_to_none) else {
        return Ok(None);
    };
    Lock::read(&root.join(&place))?;
    Ok(Some(place))
}

/// The name a way in gives the file it stages an approved change set as:
/// in the directory it stages for the one run, and for the local way after
/// a word for the one start in lusid's cache.
pub(crate) const CHANGE_SET_FILE: &str = "change-set.json";

/// The arguments that point a worker at secrets staged for its machine
/// alone: `dir` holds them, re-encrypted for the key at `identity`, both as
/// the worker's machine names them.
pub(crate) fn staged_secrets(identity: &str, dir: &str) -> Vec<String> {
    vec![
        "--guest-mode".to_owned(),
        "--identity".to_owned(),
        identity.to_owned(),
        "--secrets-dir".to_owned(),
        dir.to_owned(),
    ]
}

/// A test's door, which nothing a person is told of opens: the variable
/// of `lusid`'s own environment that names a directory for the sets of a
/// worker `lusid` starts on this machine itself, in place of the machine's
/// own `/var/lib/lusid/sets`. The local way hands its value to the worker
/// of a run as `--sets`, and no worker here is started with the variable
/// in its environment, so no command of a plan reads it.
///
/// The dev way, the remote way and the way into a root never read it: a
/// set there lies on the machine, or in the root, it is about.
pub(crate) const LOCAL_SETS: &str = "LUSID_LOCAL_SETS";

/// A test's door, as [`LOCAL_SETS`] is: the variable of `lusid`'s own
/// environment that names the rights the worker of a run `lusid` starts
/// on this machine reads itself as holding, in place of those its session
/// holds. The local way hands its value to that worker as `--rights`,
/// which a worker built for Windows alone takes, so the suite reads the
/// same in a standard user's session and in an administrator's. No worker
/// here is started with the variable in its environment.
pub(crate) const LOCAL_RIGHTS: &str = "LUSID_LOCAL_RIGHTS";

/// The command that starts a worker, as its words: the program, then each
/// argument. A machine that takes a line for its shell is given
/// [`shell_line`](Self::shell_line), where each word is quoted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkerCommand {
    program: OsString,
    args: Vec<String>,
}

impl WorkerCommand {
    pub fn new(program: impl Into<OsString>, args: Vec<String>) -> Self {
        Self {
            program: program.into(),
            args,
        }
    }

    /// The same command as root, through a `sudo` that never asks for a
    /// password.
    pub fn under_sudo(self) -> Self {
        let mut args = vec!["-n".to_owned(), self.program.to_string_lossy().into_owned()];
        args.extend(self.args);
        Self {
            program: "sudo".into(),
            args,
        }
    }

    /// The same command, with the worker told that the run is its own:
    /// `--carry-on`. It makes itself a session with no terminal, and
    /// writes its stream on its stdout only as far as the line that names
    /// the run, so nobody who reads it holds the run. Every way in but the
    /// one into a root gives it to the worker of a run, and none to a read
    /// of the records.
    pub fn carrying_on(mut self) -> Self {
        self.args.push("--carry-on".to_owned());
        self
    }

    /// The same command, with the worker handed `dir` for its sets, in
    /// place of the machine's own: `--sets`. The local way gives it where
    /// a test asked for it ([`LOCAL_SETS`]), and no other way ever does.
    pub fn keeping_sets_in(mut self, dir: OsString) -> Self {
        self.args.push("--sets".to_owned());
        self.args.push(dir.to_string_lossy().into_owned());
        self
    }

    /// The same command, as the local way starts it: with the worker of
    /// a run told the side of the description it applies, where the
    /// machine's entry says one, as `--side`, and handed `sets` for the
    /// machine's sets and `rights` for the rights it holds, as `--rights`,
    /// where a test asked for each ([`LOCAL_SETS`], [`LOCAL_RIGHTS`]).
    /// `reads` says the worker reads the records, which keeps no set and
    /// is told none of them. No other way gives any.
    pub fn of_the_local_way(
        self,
        side: Option<Side>,
        sets: Option<OsString>,
        rights: Option<OsString>,
        reads: bool,
    ) -> Self {
        if reads {
            return self;
        }
        let mut command = match sets {
            Some(sets) => self.keeping_sets_in(sets),
            None => self,
        };
        if let Some(rights) = rights {
            command.args.push("--rights".to_owned());
            command.args.push(rights.to_string_lossy().into_owned());
        }
        if let Some(side) = side {
            command.args.push("--side".to_owned());
            command.args.push(side.to_string());
        }
        command
    }

    /// The same command, with the worker told that its machine is not
    /// booted: `--offline`. The way into a root gives it, and no other.
    pub fn told_offline(mut self) -> Self {
        self.args.push("--offline".to_owned());
        self
    }

    /// The command's words, the program first: for a way in that starts
    /// the worker by no shell.
    pub fn words(&self) -> impl Iterator<Item = &std::ffi::OsStr> {
        std::iter::once(self.program.as_os_str()).chain(self.args.iter().map(std::ffi::OsStr::new))
    }

    /// The command as one line for a POSIX shell, each word quoted where it
    /// needs to be.
    pub fn shell_line(&self) -> String {
        let program = self.program.to_string_lossy();
        shell_words::join(std::iter::once(&*program).chain(self.args.iter().map(String::as_str)))
    }
}

/// A worker that has started: its three streams, and how it ends.
pub(crate) struct Worker {
    /// Where a front end that answers writes its answer to an ask, for a
    /// worker that was started with `--answers`. Nothing else goes there,
    /// and it stays open for as long as the front end is there: the worker
    /// reads its closing as the front end gone.
    pub stdin: Pin<Box<dyn AsyncWrite + Send>>,

    /// The worker's event stream.
    pub stdout: Pin<Box<dyn AsyncRead + Send>>,

    pub stderr: Pin<Box<dyn AsyncRead + Send>>,

    /// Resolves once the worker has ended, with how its machine says it
    /// ended, or with why that could not be read.
    pub ended: Pin<Box<dyn Future<Output = Result<WorkerEnd, TuiError>> + Send>>,

    /// The worker's process on this machine, where it is a child of this
    /// one. `None` for a worker on another machine.
    pub process: Option<u32>,
}

/// One way into a machine: what `lusid` needs of a machine to run a worker
/// on it. `local`, `dev` and `remote` each meet it, and a new way in, such
/// as a root that is entered and not booted, is one more type that does.
///
/// Each method's future is `Send`, and so is a [`Session`]'s, so that a
/// run by a way whose session's type is not named can go on a task: the
/// MCP server's run in a dev VM, which a test hands a stand-in.
pub(crate) trait Way: Send {
    /// Put on the machine what the worker needs there, lusid's own files
    /// and no more, and start the worker. A step that fails ends the run
    /// before any worker starts, and the start lets go of the run's own
    /// directory, or the local way's change set, where it staged one: no
    /// worker began that would give it back.
    fn start(&mut self) -> impl Future<Output = Result<Worker, AppError>> + Send;

    /// Give back what the way took for this run and the run does not give
    /// back itself: its session, and for the local way the change set it
    /// staged. Called after every start, one that failed included. It
    /// cannot fail the run, so it logs what goes wrong.
    ///
    /// What the dev and the remote way staged for the run is the run's to
    /// give back: its worker removes it at the run's end, which may come
    /// after `lusid` has gone.
    fn give_back(&mut self) -> impl Future<Output = ()> + Send;
}

/// Run a worker on the machine `way` reaches, render its stream to its end
/// with `renderer`, then give back what the way took, however the run
/// ended. Fails with a [`WorkerFailure`] when the worker ended any way but
/// cleanly, or with the refusal of a stream its reader would not take
/// ([`TuiError::Stream`]). A start that fails is given back too, and the
/// run fails with the start's error.
///
/// A worker in its reading mode that follows a run is the worker of a
/// front end, which may leave that run: `follows` is what `lusid` knows of
/// it, the run's name set, and its stream is then rendered until `lusid`
/// stops watching ([`follow_or_leave`](crate::follow_or_leave)). Every
/// other worker is handed `None`.
///
/// Every command and every MCP tool that runs a worker starts it here.
pub(crate) async fn run_worker<W, Out>(
    mut way: W,
    label: &str,
    renderer: Renderer<'_, Out>,
    follows: Option<&Watched>,
) -> Result<(), AppError>
where
    W: Way,
    Out: PassedTo,
{
    let worker = match way.start().await {
        Ok(worker) => worker,
        Err(error) => {
            way.give_back().await;
            return Err(error);
        }
    };
    let rendering = rendered(worker, label, renderer);
    let Some(followed) = follows else {
        let result = rendering.await;
        way.give_back().await;
        return result;
    };
    crate::follow_or_leave(rendering, way.give_back(), followed).await
}

/// Render the stream of `worker`, which has started, to its end with
/// `renderer`. Fails as [`run_worker`] does.
async fn rendered<Out>(
    worker: Worker,
    label: &str,
    renderer: Renderer<'_, Out>,
) -> Result<(), AppError>
where
    Out: PassedTo,
{
    let Worker {
        stdin,
        stdout,
        stderr,
        ended,
        process: _,
    } = worker;
    // Where this command's preview writes a lock, the lock is read off
    // the stream as it passes, whatever shows the stream.
    let stdout = crate::lock::tapped(stdout);
    let wait = Box::pin(async move {
        WorkerFailure::from_end(ended.await?)?;
        Ok::<_, TuiError>(())
    });
    render(label, renderer, stdin, stdout, stderr, wait).await?;
    Ok(())
}

/// Start the worker `command` names as a child of this process, on this
/// machine, in this process's group, so a terminal's Ctrl-C reaches it
/// as it reaches `lusid`: a read of the records, and the worker a strict
/// box's forced command stands in for. A cancel has a group of its own
/// ([`start_reader_here`]), and the worker of a run that is to outlive
/// `lusid` is started by [`start_a_run_here`].
///
/// What is taken out of the worker's environment is taken out on every
/// system.
pub(crate) async fn start_here(command: &WorkerCommand) -> Result<Worker, AppError> {
    let mut child = Command::new(&command.program);
    child.args(&command.args);
    started_here(child).await
}

/// Start the worker of a run, which `command` names, as a child of this
/// process, on this machine. It was given `--carry-on`, and the run is
/// its own from there.
///
/// On Linux and on a Mac it is started in this process's group, and
/// makes itself a session of its own as it starts, so a signal a terminal
/// sends to `lusid`'s group reaches it only in the instant before that
/// ([`leave`](crate::leave)).
///
/// On Windows it is started on `lusid`'s console, which it leaves as it
/// starts, so a Ctrl-C there reaches it only in that same instant. It is
/// started outside the job `lusid` is in, where that job lets it leave
/// ([`job_object`](crate::job_object)): a job that does not keeps it,
/// and `lusid` says so in its log, at `warn`.
pub(crate) async fn start_a_run_here(command: &WorkerCommand) -> Result<Worker, AppError> {
    let mut child = Command::new(&command.program);
    child.args(&command.args);
    #[cfg(windows)]
    match crate::job_object::start_in(crate::job_object::read().map_err(AppError::JobObject)?) {
        crate::job_object::Start::AsAnyCommand => {}
        crate::job_object::Start::OutOfTheJob => {
            child.out_of_its_starter_s_job();
        }
        crate::job_object::Start::InTheJob => {
            tracing::warn!("{}", crate::job_object::KEPT_IN_THE_JOB)
        }
    }
    started_here(child).await
}

/// Start `command`, a reading worker, as a child of this process in a
/// process group of its own, so that a terminal's Ctrl-C reaches `lusid`
/// and not that worker.
///
/// On Linux and on a Mac it holds the interrupt blocked from its start,
/// for good, which [`Command::in_a_group_of_its_own`] gives the reason
/// for. A reading worker starts no program, and nothing here ends one by
/// an interrupt.
///
/// Two are started so:
///
/// - The worker that follows a run this process started. Its end by the
///   signal is never taken for why `lusid` stopped watching: `lusid` says
///   the signal's own name as it leaves. Left behind, it ends by its own
///   watch on its stdout, once this process has gone and nobody reads it.
///   On Windows it watches no pipe, and ends at the run's next line,
///   which nobody takes, or at the run's end.
/// - The worker that writes a cancel. A Ctrl-C after the one that sent it
///   would end it before it is written, where `lusid` waits on it
///   ([`leave`](crate::leave)). A worker ended by a signal there writes
///   nothing on the run's road: the cancel is one write of a line no
///   longer than `PIPE_BUF`, so it is all there or none of it.
pub(crate) async fn start_reader_here(command: &WorkerCommand) -> Result<Worker, AppError> {
    let mut child = Command::new(&command.program);
    child.args(&command.args).in_a_group_of_its_own();
    started_here(child).await
}

/// Start `child` on this machine, as a worker.
async fn started_here(mut child: Command) -> Result<Worker, AppError> {
    child.env_remove(LOCAL_SETS).env_remove(LOCAL_RIGHTS);
    let output = child.output().await?;
    let status = output.status;
    Ok(Worker {
        stdin: Box::pin(output.stdin),
        stdout: Box::pin(output.stdout),
        stderr: Box::pin(output.stderr),
        ended: Box::pin(async move { Ok(WorkerEnd::Status(status.await?)) }),
        process: output.id,
    })
}

/// What a short command on a machine came to: the exit status its session
/// reported, or `None` where it reported none, then all of its stdout and
/// of its stderr.
pub(crate) type Ran = (Option<u32>, String, String);

/// One of lusid's own files, or a directory of them, and where a
/// [`Session`] puts it on its machine.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Volume {
    /// The directory at `local`, as the directory `remote`.
    DirPath { local: PathBuf, remote: String },

    /// The file at `local`, as the file `remote`.
    FilePath { local: PathBuf, remote: String },

    /// Bytes held in memory, as the file `remote`. `local` is a `Cow` so
    /// a caller hands over bytes it built, as a re-encrypted secret, or
    /// bytes this binary embeds, as the worker, with no copy of them.
    FileBytes {
        local: Cow<'static, [u8]>,
        permissions: Option<u32>,
        remote: String,
    },
}

/// The bytes of a file are not printed: they may be a secret's.
impl std::fmt::Debug for Volume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Volume::DirPath { local, remote } | Volume::FilePath { local, remote } => {
                write!(f, "{}:{}", local.display(), remote)
            }
            Volume::FileBytes { local, remote, .. } => {
                write!(f, "<{} bytes>:{}", local.len(), remote)
            }
        }
    }
}

#[cfg(target_os = "linux")]
impl From<Volume> for SshVolume {
    fn from(volume: Volume) -> Self {
        match volume {
            Volume::DirPath { local, remote } => SshVolume::DirPath { local, remote },
            Volume::FilePath { local, remote } => SshVolume::FilePath { local, remote },
            Volume::FileBytes {
                local,
                permissions,
                remote,
            } => SshVolume::FileBytes {
                local,
                permissions,
                remote,
            },
        }
    }
}

/// The connection the dev and the remote way reach their machine over,
/// and the way into a root its root. Every step one of them takes there
/// is one of these five, so a stand-in for the session sees them all.
pub(crate) trait Session: Send {
    /// Run a short **one-shot** command to its end, where the caller wants
    /// to inspect the output (bootstrap, install, cleanup).
    ///
    /// Don't use this for long-running or self-daemonizing commands: it
    /// blocks until both stdout and stderr hit EOF, which only happens when
    /// the remote process closes its file descriptors. The worker is
    /// started through [`start`](Self::start).
    fn run(&mut self, command: &str) -> impl Future<Output = Result<Ran, AppError>> + Send;

    /// Put one of lusid's own files, or a directory of them, on the
    /// machine.
    fn put(&mut self, volume: Volume) -> impl Future<Output = Result<(), AppError>> + Send;

    /// Start the worker, through the machine's shell.
    fn start(
        &mut self,
        command: &WorkerCommand,
    ) -> impl Future<Output = Result<Worker, AppError>> + Send;

    /// Start the worker's file as what holds a run's directory for this
    /// start, through the machine's shell: a process of this session,
    /// which makes the directory, says so on its stdout
    /// ([`lusid_apply::held_line`]), and holds the directory until its
    /// stdin ends. It ends then, and its stdin ends
    /// when the session closes, whoever closes it. So a start that is
    /// ended leaves a directory nobody holds, and takes no step for it.
    fn hold(
        &mut self,
        command: &WorkerCommand,
    ) -> impl Future<Output = Result<Worker, AppError>> + Send;

    /// Close the session. It cannot fail the run, so it logs what goes
    /// wrong.
    fn close(&mut self) -> impl Future<Output = ()> + Send;

    /// Whether the connection has gone since it was opened, so that no
    /// step can be taken over it: its machine went down, or closed it.
    /// For a caller that was handed a session some time ago, as the MCP
    /// server is by a dev VM's boot. A session that cannot go says no.
    fn gone(&self) -> bool {
        false
    }
}

/// Run `worker`, a short command that has started, to its end, and give
/// what it came to. Its stdin is ended first: a short command reads
/// none, and a strict box, which answers any command with its own worker,
/// then finds a session with no opening and refuses it, where it would
/// else wait for one for as long as the connection stands. Both streams
/// are drained at once, so a full buffer of one cannot hold the other.
pub(crate) async fn ran(mut worker: Worker) -> Result<Ran, AppError> {
    end(&mut worker.stdin).await;
    let mut stdout = String::new();
    let mut stderr = String::new();
    let stdout_fut = worker.stdout.read_to_string(&mut stdout);
    let stderr_fut = worker.stderr.read_to_string(&mut stderr);
    tokio::try_join!(stdout_fut, stderr_fut).map_err(AppError::ReadSshOutput)?;
    let end = worker.ended.await?;
    Ok((exit_of(&end), stdout, stderr))
}

/// End `stdin`: tell whoever reads it that nothing more comes, and let it
/// go. An SSH channel's stdin ends as it is shut down, and a pipe to a
/// child of this process only once it is dropped, so both are done. It
/// cannot fail its caller, which has nothing more to write.
pub(crate) async fn end(stdin: &mut Pin<Box<dyn AsyncWrite + Send>>) {
    if let Err(err) = stdin.shutdown().await {
        tracing::debug!(?err, "a stdin could not be shut down");
    }
    *stdin = Box::pin(tokio::io::sink());
}

/// The exit status a command ended with, and `None` where a signal ended
/// it or its machine said nothing.
pub(crate) fn exit_of(end: &WorkerEnd) -> Option<u32> {
    match end {
        WorkerEnd::Channel(exit) => *exit,
        WorkerEnd::ChannelSignal(_) => None,
        WorkerEnd::Status(status) => status.code().and_then(|code| u32::try_from(code).ok()),
    }
}

/// Start `line`, a line for the machine's shell, as one more channel of
/// `ssh`. The stdin is taken before the channel moves into the future
/// that waits for its end, so the renderer keeps a writer for an epoch's
/// answer while that future owns the channel.
#[cfg(target_os = "linux")]
async fn started_over(ssh: &mut Ssh, line: &str) -> Result<Worker, AppError> {
    let handle = ssh.command(line).await?;
    let stdin = Box::pin(handle.channel.stdin());
    let mut channel = handle.channel;
    Ok(Worker {
        stdin,
        stdout: Box::pin(handle.stdout),
        stderr: Box::pin(handle.stderr),
        ended: Box::pin(async move { Ok(WorkerEnd::from(channel.wait().await?)) }),
        process: None,
    })
}

#[cfg(target_os = "linux")]
impl Session for Ssh {
    async fn run(&mut self, command: &str) -> Result<Ran, AppError> {
        ran(started_over(self, command).await?).await
    }

    async fn put(&mut self, volume: Volume) -> Result<(), AppError> {
        self.sync(volume.into()).await?;
        Ok(())
    }

    async fn start(&mut self, command: &WorkerCommand) -> Result<Worker, AppError> {
        started_over(self, &command.shell_line()).await
    }

    /// Started as the worker is: one more channel of the session, whose
    /// stdin the server ends when the session goes.
    async fn hold(&mut self, command: &WorkerCommand) -> Result<Worker, AppError> {
        self.start(command).await
    }

    async fn close(&mut self) {
        if let Err(err) = self.disconnect().await {
            tracing::debug!(?err, "ssh disconnect failed");
        }
    }
    fn gone(&self) -> bool {
        self.is_closed()
    }
}

/// A [`Session`] with no machine behind it, for the tests of the dev and
/// the remote way.
#[cfg(test)]
pub(crate) mod stand_in {
    use std::io::Cursor;
    use std::sync::{Arc, Mutex};

    use tokio::sync::watch;

    use super::*;

    /// What a stand-in session was asked for, in order, each step a line:
    /// `run <command>`, `put <what> at <where>`, `put that failed at
    /// <where>`, `hold <command line>`, `the holder let go`, `start
    /// <command line>`, `stdin <what was written>` where the session keeps
    /// it, `the worker ended` and `close`. A test keeps a
    /// handle to it, since the session moves into the way under test.
    #[derive(Debug, Clone, Default)]
    pub(crate) struct Steps(Arc<Mutex<Vec<String>>>);

    impl Steps {
        fn push(&self, step: String) {
            self.0.lock().unwrap().push(step);
        }

        /// A step whose text grows as the way writes: the stdin of a
        /// worker that was started. With it, what tells that the stdin
        /// holds the line that begins a session, or has ended.
        fn push_stdin(&self) -> (Stdin, watch::Receiver<()>) {
            let mut steps = self.0.lock().unwrap();
            steps.push("stdin ".to_owned());
            let (began, begins) = watch::channel(());
            let stdin = Stdin {
                steps: self.0.clone(),
                at: steps.len() - 1,
                began,
            };
            (stdin, begins)
        }

        /// The steps taken so far.
        pub fn taken(&self) -> Vec<String> {
            self.0.lock().unwrap().clone()
        }
    }

    /// The stdin of a worker a stand-in started. What is written on it
    /// is recorded, as text, in the step `stdin <what was written>` that
    /// follows the start.
    struct Stdin {
        steps: Arc<Mutex<Vec<String>>>,
        at: usize,

        /// Told once the stdin holds the line that begins a session, and
        /// once it has ended. A stdin that is dropped ends the wait too.
        began: watch::Sender<()>,
    }

    impl AsyncWrite for Stdin {
        fn poll_write(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
            bytes: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            let mut steps = self.steps.lock().unwrap();
            steps[self.at].push_str(&String::from_utf8_lossy(bytes));
            if steps[self.at].ends_with("{\"begin\":true}\n") {
                self.began.send_replace(());
            }
            std::task::Poll::Ready(Ok(bytes.len()))
        }

        fn poll_flush(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            self.began.send_replace(());
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A session that records each step it is asked for and reaches no
    /// machine. Its worker writes `stream` on its stdout and ends as `end`
    /// says, at once or when a test lets it go
    /// ([`in_flight_until`](Self::in_flight_until)). What holds a run's
    /// directory for a start says that it is held, and ends once its stdin
    /// has ended, which is recorded as `the holder let go` where the way
    /// waits on that end: a session that closes ends it too, with no step
    /// of the way's.
    pub(crate) struct StandIn {
        steps: Steps,
        stream: String,
        end: WorkerEnd,
        refuses: Option<&'static str>,
        fails_puts_at: Option<&'static str>,
        disk: Option<PathBuf>,
        in_flight_until: Option<watch::Receiver<()>>,
        gone: bool,
        keeps_what_is_sent: bool,
    }

    impl StandIn {
        pub fn new(stream: &str, end: WorkerEnd) -> Self {
            Self {
                steps: Steps::default(),
                stream: stream.to_owned(),
                end,
                refuses: None,
                fails_puts_at: None,
                disk: None,
                in_flight_until: None,
                gone: false,
                keeps_what_is_sent: false,
            }
        }

        /// The same session, where what a way writes on the stdin of a
        /// worker it started is recorded as one more step, `stdin <what
        /// was written>`, after that worker's start: for a way that hands
        /// its worker a run on its stdin. Such a worker writes the first
        /// line of its stream as it starts, and the rest once its stdin
        /// holds the line that begins a session or has ended, as the
        /// worker of a strict box does.
        pub fn keeping_what_is_sent(mut self) -> Self {
            self.keeps_what_is_sent = true;
            self
        }

        /// The same session, whose worker is in flight once it has written
        /// its stream: its stdout stays open and it has not ended, until
        /// the sender of `let_go` is dropped. For a test of what returns
        /// while a run goes on, which waits on no clock.
        pub fn in_flight_until(mut self, let_go: watch::Receiver<()>) -> Self {
            self.in_flight_until = Some(let_go);
            self
        }

        /// The same session, where each file and each directory of this
        /// machine it is asked to put is also copied under `disk`, at the
        /// place it is put at: a stand-in for the machine's disk, for a
        /// test that reads what a way staged. As an upload does, the copy
        /// reads what is put through a symlink, and leaves out every
        /// symlink inside a directory. Bytes that are put are recorded
        /// and not written.
        pub fn onto(mut self, disk: &Path) -> Self {
            self.disk = Some(disk.to_path_buf());
            self
        }

        /// The same session, where a short command that holds `text` exits
        /// 1 and writes `refused` on its stderr, and so does what holds a
        /// run's directory where its command line holds `text`, with
        /// nothing on its stdout. Every other one exits 0.
        pub fn refusing(mut self, text: &'static str) -> Self {
            self.refuses = Some(text);
            self
        }

        /// The same session, where a put at a place that holds `text`
        /// fails, as an upload the machine does not take. It is recorded
        /// as `put that failed at <where>`, and nothing is put.
        pub fn failing_puts_at(mut self, text: &'static str) -> Self {
            self.fails_puts_at = Some(text);
            self
        }

        /// The same session, which has gone: its machine went down since
        /// it was opened.
        pub fn gone(mut self) -> Self {
            self.gone = true;
            self
        }

        pub fn steps(&self) -> Steps {
            self.steps.clone()
        }
    }

    impl Session for StandIn {
        async fn run(&mut self, command: &str) -> Result<Ran, AppError> {
            self.steps.push(format!("run {command}"));
            let refused = self.refuses.is_some_and(|text| command.contains(text));
            Ok(if refused {
                (Some(1), String::new(), "refused".to_owned())
            } else {
                (Some(0), String::new(), String::new())
            })
        }

        async fn put(&mut self, volume: Volume) -> Result<(), AppError> {
            let (Volume::DirPath { remote, .. }
            | Volume::FilePath { remote, .. }
            | Volume::FileBytes { remote, .. }) = &volume;
            if self.fails_puts_at.is_some_and(|text| remote.contains(text)) {
                self.steps.push(format!("put that failed at {remote}"));
                let refused = std::io::Error::other("the stand-in machine took no upload");
                return Err(AppError::PutRefused(refused));
            }
            if let (
                Some(disk),
                Volume::DirPath { local, remote } | Volume::FilePath { local, remote },
            ) = (&self.disk, &volume)
            {
                copy_as_an_upload(local, &disk.join(remote.trim_start_matches('/')))
                    .expect("copy what was put onto the stand-in disk");
            }
            self.steps.push(match volume {
                Volume::DirPath { local, remote } => {
                    format!("put the directory {} at {remote}", local.display())
                }
                Volume::FilePath { local, remote } => {
                    format!("put the file {} at {remote}", local.display())
                }
                Volume::FileBytes {
                    local,
                    permissions,
                    remote,
                } => {
                    let bytes = String::from_utf8_lossy(&local);
                    match permissions {
                        Some(mode) => format!("put {bytes:?} at {remote}, mode {mode:o}"),
                        None => format!("put {bytes:?} at {remote}"),
                    }
                }
            });
            Ok(())
        }

        async fn start(&mut self, command: &WorkerCommand) -> Result<Worker, AppError> {
            self.steps.push(format!("start {}", command.shell_line()));
            let steps = self.steps.clone();
            let end = self.end.clone();
            type Written = Pin<Box<dyn AsyncWrite + Send>>;
            type Read = Pin<Box<dyn AsyncRead + Send>>;
            let (stdin, stream): (Written, Read) = match self.keeps_what_is_sent {
                true => {
                    // As a box's worker: its first line as it starts,
                    // and the rest once it has read the line that
                    // begins, or the end of its stdin.
                    let (stdin, mut begins) = self.steps.push_stdin();
                    let first = self.stream.find('\n').map_or(0, |end| end + 1);
                    let (first, rest) = self.stream.split_at(first);
                    let (first, rest) = (first.as_bytes().to_vec(), rest.as_bytes().to_vec());
                    let (after, mut writes) = tokio::io::duplex(rest.len().max(1));
                    // A stream with no line is a command that wrote
                    // nothing and ended, whatever it was sent.
                    let waits = !first.is_empty();
                    tokio::spawn(async move {
                        if waits {
                            let _ = begins.changed().await;
                        }
                        let _ = writes.write_all(&rest).await;
                    });
                    (Box::pin(stdin), Box::pin(Cursor::new(first).chain(after)))
                }
                false => (
                    Box::pin(tokio::io::sink()),
                    Box::pin(Cursor::new(self.stream.clone().into_bytes())),
                ),
            };
            // A sender that is dropped ends each wait on it.
            let mut let_go = self.in_flight_until.clone();
            let open = let_go.clone().map(|mut let_go| {
                let (stdout, held_open) = tokio::io::duplex(1);
                tokio::spawn(async move {
                    let _ = let_go.changed().await;
                    drop(held_open);
                });
                stdout
            });
            Ok(Worker {
                stdin,
                stdout: match open {
                    Some(open) => Box::pin(stream.chain(open)),
                    None => Box::pin(stream),
                },
                stderr: Box::pin(tokio::io::empty()),
                ended: Box::pin(async move {
                    if let Some(let_go) = &mut let_go {
                        let _ = let_go.changed().await;
                    }
                    steps.push("the worker ended".to_owned());
                    Ok(end)
                }),
                process: None,
            })
        }

        async fn hold(&mut self, command: &WorkerCommand) -> Result<Worker, AppError> {
            let line = command.shell_line();
            self.steps.push(format!("hold {line}"));
            if self.refuses.is_some_and(|text| line.contains(text)) {
                return Ok(Worker {
                    stdin: Box::pin(tokio::io::sink()),
                    stdout: Box::pin(tokio::io::empty()),
                    stderr: Box::pin(Cursor::new(b"refused".to_vec())),
                    ended: Box::pin(async { Ok(WorkerEnd::Channel(Some(1))) }),
                    process: None,
                });
            }
            // The holder's stdin, and the end the holder reads it from.
            let (stdin, mut read) = tokio::io::duplex(64);
            let steps = self.steps.clone();
            // The name is the word after the flag, the command's last.
            let name = line.rsplit(' ').next().unwrap_or_default();
            let held = format!("{}\n", lusid_apply::held_line(name));
            Ok(Worker {
                stdin: Box::pin(stdin),
                stdout: Box::pin(Cursor::new(held.into_bytes())),
                stderr: Box::pin(tokio::io::empty()),
                ended: Box::pin(async move {
                    let _ = tokio::io::copy(&mut read, &mut tokio::io::sink()).await;
                    steps.push("the holder let go".to_owned());
                    Ok(WorkerEnd::Channel(Some(0)))
                }),
                process: None,
            })
        }

        async fn close(&mut self) {
            self.steps.push("close".to_owned());
        }

        fn gone(&self) -> bool {
            self.gone
        }
    }

    /// Copy the file or the directory at `from` to `to`, with every
    /// directory above `to` made. `from` is read through a symlink, and
    /// a symlink inside a directory is not copied, which is what an
    /// upload does (`sftp_upload_dir` in `ssh/src/sync.rs`).
    fn copy_as_an_upload(from: &Path, to: &Path) -> std::io::Result<()> {
        if !std::fs::metadata(from)?.is_dir() {
            if let Some(parent) = to.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::copy(from, to)?;
            return Ok(());
        }
        std::fs::create_dir_all(to)?;
        for entry in std::fs::read_dir(from)? {
            let entry = entry?;
            if !entry.file_type()?.is_symlink() {
                copy_as_an_upload(&entry.path(), &to.join(entry.file_name()))?;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const THIS_HOSTNAME: &str = "laptop";

    /// An entry of `lusid.toml` whose hostname is `hostname`, with a
    /// `remote` or with none.
    fn entry(hostname: &str, remote: bool) -> Machine {
        let remote = if remote {
            r#"remote = { host = "web-a.lan" }"#
        } else {
            ""
        };
        let toml = format!(
            r#"
hostname = "{hostname}"
arch = "x86-64"
os = {{ type = "linux", linux = "debian", debian = 13 }}
{remote}
"#
        );
        toml::from_str(&toml).expect("the test's entry is one")
    }

    /// The way in a run of `machine` takes on the machine `THIS_HOSTNAME`.
    fn way(machine: &Machine, dev: bool) -> Result<WayIn, ConfigError> {
        way_of_a_build_for(OsKind::Linux, machine, dev)
    }

    /// As [`way`], for a `lusid` built for `os`.
    fn way_of_a_build_for(os: OsKind, machine: &Machine, dev: bool) -> Result<WayIn, ConfigError> {
        let this = Hostname::from(THIS_HOSTNAME.to_owned());
        way_in(os, "web", machine, None, dev, &this)
    }

    #[test]
    fn a_build_for_macos_takes_the_local_way_and_refuses_the_dev_vm_and_a_remote_where_the_way_is_picked()
     {
        let here = entry(THIS_HOSTNAME, false);
        let with_remote = entry("web-a", true);
        let mut strict = with_remote.clone();
        strict.remote.as_mut().expect("a remote").strict = true;
        let mac = OsKind::Macos;

        assert_eq!(way_of_a_build_for(mac, &here, false).unwrap(), WayIn::Local);
        for (machine, dev, refused) in [
            (&here, true, OtherWay::DevVm),
            (&with_remote, true, OtherWay::DevVm),
            (&with_remote, false, OtherWay::Remote),
            (&strict, false, OtherWay::Remote),
        ] {
            match way_of_a_build_for(mac, machine, dev) {
                Err(ConfigError::NotInThisBuild {
                    machine_id,
                    way,
                    os,
                }) => {
                    assert_eq!((machine_id.as_str(), way, os), ("web", refused, mac));
                }
                other => panic!("{refused:?} was not refused: {other:?}"),
            }
            // A build for Linux takes each.
            assert!(way_of_a_build_for(OsKind::Linux, machine, dev).is_ok());
        }
    }

    /// A build for Windows holds the local mode alone, as a Mac's does,
    /// and an entry that declares Windows has the local way alone in
    /// every build: a build for Linux refuses the entry by the entry's
    /// system, and a build that holds no other way refuses the way first.
    #[test]
    fn a_windows_entry_has_the_local_way_alone_and_a_build_for_windows_takes_no_other() {
        let windows_entry = |hostname: &str, remote: bool| Machine {
            os: lusid_system::Os::Windows { version: 11 },
            ..entry(hostname, remote)
        };
        let here = windows_entry(THIS_HOSTNAME, false);
        let with_remote = windows_entry("desk-a", true);
        let windows = OsKind::Windows;

        // The local way is every build's, for an entry of this machine
        // whatever it declares.
        for machine in [&here, &entry(THIS_HOSTNAME, false)] {
            for os in OsKind::all() {
                let local = way_of_a_build_for(*os, machine, false);
                assert_eq!(local.unwrap(), WayIn::Local, "{os}");
            }
        }
        // An entry of another machine is refused as that in every build,
        // before a worker is started. The entry's hostname is in the form
        // a Windows 11 machine gave its own, small letters and a hyphen,
        // with the name changed.
        let elsewhere = windows_entry("windy-harbor", false);
        for os in OsKind::all() {
            let refused = way_of_a_build_for(*os, &elsewhere, false).unwrap_err();
            assert!(
                matches!(&refused, ConfigError::NotThisMachine { hostname, this_hostname, .. }
                    if hostname.as_ref() == "windy-harbor"
                        && this_hostname.as_ref() == THIS_HOSTNAME),
                "{os}: {refused:?}"
            );
        }
        for (machine, dev, refused) in [
            (&here, true, OtherWay::DevVm),
            (&with_remote, true, OtherWay::DevVm),
            (&with_remote, false, OtherWay::Remote),
        ] {
            // A build for Linux holds the way, and the entry has none of it.
            match way_of_a_build_for(OsKind::Linux, machine, dev) {
                Err(ConfigError::NoWayToWindows { machine_id, way }) => {
                    assert_eq!((machine_id.as_str(), way), ("web", refused));
                }
                other => panic!("{refused:?} was not refused: {other:?}"),
            }
            // A build for Windows does not hold the way, whatever the
            // entry declares.
            for machine in [machine, &entry("web-a", machine.remote.is_some())] {
                match way_of_a_build_for(windows, machine, dev) {
                    Err(ConfigError::NotInThisBuild {
                        machine_id,
                        way,
                        os,
                    }) => {
                        assert_eq!((machine_id.as_str(), way, os), ("web", refused, windows));
                    }
                    other => panic!("{refused:?} was not refused: {other:?}"),
                }
            }
        }

        // An entry that declares a Linux has every way.
        for way in [OtherWay::Remote, OtherWay::DevVm, OtherWay::Root] {
            assert!(refuses_for_its_os("web", &entry("web-a", true), way).is_ok());
        }
    }

    #[test]
    fn a_command_told_to_carry_on_holds_the_flag_after_its_other_words() {
        let words = vec!["--root".to_owned(), "/srv/project".to_owned()];
        let command = WorkerCommand::new("/cache/lusid-apply", words);

        assert_eq!(
            command.carrying_on().shell_line(),
            "/cache/lusid-apply --root /srv/project --carry-on"
        );
    }

    #[test]
    fn the_way_in_is_read_from_the_entry_and_the_dev_flag_picks_the_dev_vm_for_either() {
        let elsewhere_with_remote = entry("web-a", true);
        let here_with_none = entry(THIS_HOSTNAME, false);

        // An entry with a `remote` is reached over SSH, and one with none
        // is this machine.
        assert_eq!(way(&elsewhere_with_remote, false).unwrap(), WayIn::Remote);
        assert_eq!(way(&here_with_none, false).unwrap(), WayIn::Local);
        // The flag picks the dev VM for either, and for an entry with no
        // `remote` that is another machine: its VM is on this one.
        assert_eq!(way(&elsewhere_with_remote, true).unwrap(), WayIn::Dev);
        assert_eq!(way(&here_with_none, true).unwrap(), WayIn::Dev);
        assert_eq!(way(&entry("web-a", false), true).unwrap(), WayIn::Dev);
    }

    /// The entry says its box is strict in its `remote`, and the dev VM's
    /// flag picks the dev VM all the same: a dev VM is no strict box.
    #[test]
    fn an_entry_whose_remote_says_strict_is_reached_by_sessions_alone_and_its_dev_vm_as_any_other()
    {
        let strict = Machine {
            remote: Some(
                toml::from_str(
                    r#"host = "web-a.lan"
strict = true"#,
                )
                .expect("a remote"),
            ),
            ..entry("web-a", false)
        };
        let said_plain = Machine {
            remote: Some(
                toml::from_str(
                    r#"host = "web-a.lan"
strict = false"#,
                )
                .expect("a remote"),
            ),
            ..entry("web-a", false)
        };

        assert_eq!(way(&strict, false).unwrap(), WayIn::Strict);
        assert_eq!(way(&strict, true).unwrap(), WayIn::Dev);
        assert_eq!(way(&said_plain, false).unwrap(), WayIn::Remote);
        // Its dev VM's worker is root and is staged a copy, as for any
        // entry with a `remote`.
        assert_eq!(dev_worker(&strict), DevWorker::Root);
        assert_eq!(project_of_a_run(&strict), Project::StagedForOneRun);
    }

    /// The user an entry declares under the name `name`.
    fn declared(name: &str) -> User {
        User {
            name: name.to_owned(),
            home: PathBuf::from("/srv").join(name),
            primary_group: Some(name.to_owned()),
        }
    }

    #[test]
    fn the_worker_of_a_dev_run_is_who_the_entry_s_own_way_gives_root_the_declared_user_or_the_image_s_login()
     {
        let with = |remote: bool, user: Option<&str>| Machine {
            user: user.map(declared),
            ..entry("web-a", remote)
        };
        let deploy = declared("deploy");

        // Over SSH the worker is root, whatever user the entry declares.
        assert_eq!(dev_worker(&with(true, Some("deploy"))), DevWorker::Root);
        assert_eq!(dev_worker(&with(true, None)), DevWorker::Root);
        // On the machine itself the worker is whoever runs `lusid`, whom
        // the entry declares: root, or another user.
        assert_eq!(dev_worker(&with(false, Some("root"))), DevWorker::Root);
        assert_eq!(
            dev_worker(&with(false, Some("deploy"))),
            DevWorker::Declared(&deploy)
        );
        // An entry that says neither leaves the image's login.
        assert_eq!(dev_worker(&with(false, None)), DevWorker::ImagesLogin);
    }

    #[test]
    fn two_projects_with_one_machine_id_each_have_a_dev_vm_of_their_own_and_one_project_has_the_same_one_at_every_run()
     {
        let desk = dev_vm_id("desk", Path::new("/home/mikey/repos/desk"));
        let other = dev_vm_id("desk", Path::new("/home/mikey/repos/other"));

        assert_ne!(desk, other);
        assert!(desk.starts_with("desk-") && other.starts_with("desk-"));
        assert_eq!(desk, dev_vm_id("desk", Path::new("/home/mikey/repos/desk")));
        // Held as text: a `lusid` that named this VM otherwise would not
        // find the VM this one made.
        assert_eq!(desk, "desk-e8c63926");
        assert_ne!(
            desk,
            dev_vm_id("web-a", Path::new("/home/mikey/repos/desk"))
        );
    }

    #[test]
    fn the_dev_vm_of_an_entry_with_no_remote_mounts_the_project_and_the_dev_vm_of_one_with_a_remote_mounts_nothing()
     {
        let project = Path::new("/home/mikey/repos/desk");

        assert_eq!(dev_share(&entry("desk", false), project), Some(project));
        assert_eq!(dev_share(&entry("web-a", true), project), None);
    }

    /// The same line as the mount's: a run reads a copy of the project
    /// exactly where its dev VM mounts nothing.
    #[test]
    fn a_run_of_an_entry_with_a_remote_is_staged_a_copy_of_the_project_and_one_with_none_reads_a_project_that_stays()
     {
        let project = |remote: bool| project_of_a_run(&entry("web-a", remote));

        assert_eq!(project(true), Project::StagedForOneRun);
        assert_eq!(project(false), Project::Stays);
    }

    /// `None` is the image's own login, of which the VM's seed says
    /// nothing.
    #[test]
    fn the_dev_vm_of_an_entry_with_no_remote_and_a_declared_user_is_made_with_that_user_as_its_login_and_every_other_with_the_image_s()
     {
        let with = |remote: bool, user: Option<&str>| Machine {
            user: user.map(declared),
            ..entry("web-a", remote)
        };
        let login = |machine: &Machine| dev_worker(machine).login().cloned();

        assert_eq!(
            login(&with(false, Some("deploy"))),
            Some(declared("deploy"))
        );
        // An entry with no declared user, and one with a `remote`.
        assert_eq!(login(&with(false, None)), None);
        assert_eq!(login(&with(true, None)), None);
        assert_eq!(login(&with(true, Some("deploy"))), None);
        // Root is no login: the image's starts the worker under `sudo`.
        assert_eq!(login(&with(false, Some("root"))), None);
    }

    #[test]
    fn an_entry_with_no_remote_and_another_hostname_is_refused_with_why_and_the_roads_out() {
        let refusal = way(&entry("web-a", false), false).unwrap_err();

        let ConfigError::NotThisMachine {
            machine_id,
            hostname,
            this_hostname,
            ..
        } = &refusal
        else {
            panic!("refused as another machine: {refusal:?}");
        };
        assert_eq!(machine_id, "web");
        assert_eq!(hostname.to_string(), "web-a");
        assert_eq!(this_hostname.to_string(), THIS_HOSTNAME);
        // It names the machine and both hostnames, says that the entry
        // having no `remote` is why the machine was taken to be this one,
        // and gives the roads out: a `remote`, the dev VM, or this
        // machine's hostname.
        assert_eq!(
            refusal.to_string(),
            "machine \"web\" is not this machine: its entry has no `remote`, so lusid \
             takes it to be the machine lusid runs on, but its hostname is web-a and \
             this machine's is laptop. Give its entry a `remote` to reach it from here, \
             use its dev VM in its place, or set its `hostname` to laptop if it is this \
             machine"
        );
    }

    /// An entry that declares a system of the kind `os`, whose hostname
    /// is `hostname`, with a `remote` or with none.
    fn declaring(os: OsKind, hostname: &str, remote: bool) -> Machine {
        let linux = entry(hostname, remote);
        match os {
            OsKind::Linux => linux,
            OsKind::Macos => Machine {
                os: lusid_system::Os::Macos { version: 15 },
                ..linux
            },
            OsKind::Windows => Machine {
                os: lusid_system::Os::Windows { version: 11 },
                ..linux
            },
        }
    }

    /// The hostname's refusal of `elsewhere`, an entry of another machine
    /// that says `side`, in a build for `build`: the roads it holds, and
    /// the sentence that offers them, which follows the words every case
    /// opens with.
    fn roads_of(build: OsKind, elsewhere: &Machine, side: Option<Side>) -> (RoadsOut, String) {
        let this = Hostname::from(THIS_HOSTNAME.to_owned());
        let refusal = way_in(build, "web", elsewhere, side, false, &this).unwrap_err();
        let ConfigError::NotThisMachine { roads, .. } = &refusal else {
            panic!("refused as another machine: {refusal:?}");
        };
        // Each case names both hostnames and says why the machine was
        // taken to be this one.
        let opening = "machine \"web\" is not this machine: its entry has no `remote`, so lusid \
                       takes it to be the machine lusid runs on, but its hostname is web-a and \
                       this machine's is laptop. ";
        let said = refusal.to_string();
        let offered = said
            .strip_prefix(opening)
            .unwrap_or_else(|| panic!("{build} build, {elsewhere:?}, {side:?}: {said}"));
        (*roads, offered.to_owned())
    }

    /// The refusal sends nobody to a road a run of the entry is refused
    /// for its system, its `side` or the build. A `remote` and the dev
    /// VM are for a Linux entry with no `side` in a build for Linux, and
    /// the hostname is for an entry of the build's own system. Where
    /// nothing reaches the machine from here, the text says to run lusid
    /// on it. The Linux entry is one lusid has an image for: the test
    /// below this one holds the entries it has none for.
    #[test]
    fn the_hostname_s_refusal_offers_a_remote_the_dev_vm_and_the_hostname_only_where_the_entry_has_that_road_in_the_build()
     {
        let (linux, mac, windows) = (OsKind::Linux, OsKind::Macos, OsKind::Windows);
        let every = "Give its entry a `remote` to reach it from here, use its dev VM in its \
                     place, or set its `hostname` to laptop if it is this machine";
        let there_or_hostname =
            "Run lusid on that machine, or set its `hostname` to laptop if it is this machine";
        let that_mac_or_hostname =
            "Run lusid on that Mac, or set its `hostname` to laptop if it is this machine";
        let there = "Run lusid on that machine";
        let that_mac = "Run lusid on that Mac";

        // The entry's system, the build's, and the roads offered to an
        // entry with no `side`.
        let cases = [
            (linux, linux, every),
            (mac, mac, that_mac_or_hostname),
            (mac, linux, that_mac),
            (linux, mac, there),
            (windows, windows, there_or_hostname),
            (windows, linux, there),
            (windows, mac, there),
            (linux, windows, there),
            (mac, windows, that_mac),
        ];
        for (declares, build, offered) in cases {
            let elsewhere = declaring(declares, "web-a", false);
            let (_, said) = roads_of(build, &elsewhere, None);
            assert_eq!(said, offered, "{declares} entry, {build} build");

            // A run of one side takes the local way alone, so a `side`
            // takes the `remote` and the dev VM out of the one case that
            // offers them, and changes no other.
            let with_a_side = match (declares, build) {
                (OsKind::Linux, OsKind::Linux) => there_or_hostname,
                _ => offered,
            };
            for side in [Side::Machine, Side::User] {
                let (_, said) = roads_of(build, &elsewhere, Some(side));
                assert_eq!(said, with_a_side, "{declares} entry, {build} build, {side}");
            }
        }

        // An entry that gives its dev VM's login a password does not
        // load with a `remote`, whose worker in that VM is root, so it
        // is offered none. Its dev VM stands.
        let with_a_password = Machine {
            vm: Some(toml::from_str(r#"login_password = "rehearsal""#).expect("a vm")),
            ..declaring(linux, "web-a", false)
        };
        assert!(gives_a_login_password(&with_a_password));
        assert_eq!(
            dev_worker(&Machine {
                remote: entry("web-a", true).remote,
                ..with_a_password.clone()
            }),
            DevWorker::Root
        );
        let (_, said) = roads_of(linux, &with_a_password, None);
        assert_eq!(
            said,
            "Use its dev VM in its place, or set its `hostname` to laptop if it is this machine"
        );
    }

    /// The dev VM is offered to a Linux entry only where lusid has an
    /// image of the entry's `arch` and `os`: the dev VM of any other is
    /// never made. Such an entry keeps the roads it still has, and the
    /// text of one with an image stands.
    #[test]
    fn the_hostname_s_refusal_offers_the_dev_vm_only_to_a_linux_entry_lusid_has_an_image_for() {
        let linux = OsKind::Linux;
        let of = |arch: Arch, os: Os| Machine {
            arch,
            os,
            ..entry("web-a", false)
        };
        let with_a_password = |machine: &Machine| Machine {
            vm: Some(toml::from_str(r#"login_password = "rehearsal""#).expect("a vm")),
            ..machine.clone()
        };
        let hostname = "set its `hostname` to laptop if it is this machine";

        // Every image's entry, so one added to the list is held too.
        for (arch, os) in IMAGES {
            let machine = of(*arch, os.clone());
            let (_, said) = roads_of(linux, &machine, None);
            assert_eq!(
                said,
                format!(
                    "Give its entry a `remote` to reach it from here, use its dev VM in its \
                     place, or {hostname}"
                ),
                "{machine:?}"
            );
            let (_, said) = roads_of(linux, &with_a_password(&machine), None);
            assert_eq!(
                said,
                format!("Use its dev VM in its place, or {hostname}"),
                "{machine:?}"
            );
        }

        // Each differs from an image in one thing: its architecture, its
        // version or its distribution.
        let with_no_image = [
            (Arch::Aarch64, Linux::Debian { version: 13 }),
            (Arch::Aarch64, Linux::Arch),
            (Arch::X86_64, Linux::Debian { version: 12 }),
            (
                Arch::X86_64,
                Linux::Ubuntu {
                    version: "24.04".to_owned(),
                },
            ),
        ];
        for (arch, os) in with_no_image {
            let machine = &of(arch, Os::Linux(os));
            let (_, said) = roads_of(linux, machine, None);
            assert_eq!(
                said,
                format!("Give its entry a `remote` to reach it from here, or {hostname}"),
                "{machine:?}"
            );
            // With a password for its dev VM's login it is offered no
            // `remote` either, so nothing reaches it from here.
            let (_, said) = roads_of(linux, &with_a_password(machine), None);
            assert_eq!(
                said,
                format!("Run lusid on that machine, or {hostname}"),
                "{machine:?}"
            );
        }
    }

    /// What the refusal reads as the systems with an image is what
    /// `vm/images.toml` lists, the file `lusid-vm` compiles in: an image
    /// added there, or taken out, fails here until `IMAGES` holds the
    /// same. The file is read as text, so every system builds the test.
    #[test]
    fn the_images_the_hostname_s_refusal_reads_are_the_images_of_vm_images_toml() {
        #[derive(serde::Deserialize)]
        struct Listed {
            arch: Arch,
            os: Os,
        }
        let listed: std::collections::BTreeMap<String, Listed> =
            toml::from_str(include_str!("../../vm/images.toml")).expect("read vm/images.toml");
        let mut listed: Vec<(Arch, Os)> = listed
            .into_values()
            .map(|image| (image.arch, image.os))
            .collect();
        listed.sort();
        let mut read = IMAGES.to_vec();
        read.sort();

        assert_eq!(read, listed);
    }

    /// The `remote` and the dev VM of the texts, held against what lusid
    /// does with a run that takes each, for every build, every system an
    /// entry declares and every `side`. The Linux entry is one lusid has
    /// an image for, since no way is refused for an image where it is
    /// picked: such a run ends at the VM's setup.
    #[test]
    fn the_hostname_s_refusal_offers_a_remote_and_the_dev_vm_exactly_where_a_run_of_that_entry_takes_the_way_in_that_build()
     {
        let this = Hostname::from(THIS_HOSTNAME.to_owned());
        for build in OsKind::all() {
            for declares in OsKind::all() {
                for side in [None, Some(Side::Machine), Some(Side::User)] {
                    let elsewhere = declaring(*declares, "web-a", false);
                    let (roads, _) = roads_of(*build, &elsewhere, side);
                    let case = format!("{build} build, {declares} entry, {side:?}");
                    // A run takes a way where the way is picked and an
                    // entry that says a `side` is not refused it, as
                    // `cmd_run` has it.
                    let taken = |machine: &Machine, dev: bool| {
                        way_in(*build, "web", machine, side, dev, &this)
                            .and_then(|way| refuses_a_side_by("web", side, way).map(|()| way))
                    };

                    // The entry as it is with a `remote`.
                    let over_ssh = taken(&declaring(*declares, "web-a", true), false);
                    assert_eq!(roads.remote, over_ssh.is_ok(), "{case}: {over_ssh:?}");
                    // The entry as it is, in its dev VM.
                    let in_its_vm = taken(&elsewhere, true);
                    assert_eq!(roads.dev_vm, in_its_vm.is_ok(), "{case}: {in_its_vm:?}");
                }
            }
        }
    }

    /// A Mac is applied on that Mac alone: its entry takes the local way,
    /// and each other way is refused by its own name.
    #[test]
    fn a_macos_entry_is_this_machine_or_is_refused_by_the_name_of_the_way_asked_for() {
        let mac = |remote: &str| -> Machine {
            let toml = format!(
                "hostname = \"{THIS_HOSTNAME}\"\narch = \"aarch64\"\n\
                 os = {{ type = \"macos\", macos = 15 }}\n{remote}\n"
            );
            toml::from_str(&toml).expect("the test's entry is one")
        };
        let here = mac("");
        let with_remote = mac(r#"remote = { host = "mac.lan" }"#);

        assert_eq!(way(&here, false).unwrap(), WayIn::Local);
        // The words of each refusal are held over the binary, in
        // `lusid/tests/main/check.rs`.
        let refused_way = |entry: &Machine, dev: bool| match way(entry, dev) {
            Err(ConfigError::NoWayToAMac { way, .. }) => way,
            other => panic!("refused as a way to no Mac: {other:?}"),
        };
        assert_eq!(refused_way(&with_remote, false), OtherWay::Remote);
        assert_eq!(refused_way(&here, true), OtherWay::DevVm);
        assert_eq!(refused_way(&with_remote, true), OtherWay::DevVm);
    }

    /// A run of one side is of the machine `lusid` runs on: the worker of
    /// the local way is told the entry's side, and each other way
    /// refuses such an entry by its own name.
    #[test]
    fn an_entry_s_side_is_handed_to_the_worker_as_an_argument_and_is_refused_by_the_name_of_any_way_but_the_local_one()
     {
        let command = || WorkerCommand::new("lusid-apply", vec!["--yes".to_owned()]);
        let user_s = Some(Side::User);
        let told = command().of_the_local_way(user_s, None, None, false);
        assert_eq!(told.args, ["--yes", "--side", "user"]);
        let machine_s = command().of_the_local_way(Some(Side::Machine), None, None, false);
        assert_eq!(machine_s.args, ["--yes", "--side", "machine"]);
        let beside_sets = command().of_the_local_way(user_s, Some("/tmp/sets".into()), None, false);
        let args = ["--yes", "--sets", "/tmp/sets", "--side", "user"];
        assert_eq!(beside_sets.args, args);
        // A test's door for the rights is handed on as the worker's own.
        let handed = command().of_the_local_way(
            None,
            Some("/tmp/sets".into()),
            Some("standard".into()),
            false,
        );
        let args = ["--yes", "--sets", "/tmp/sets", "--rights", "standard"];
        assert_eq!(handed.args, args);
        // A read of the records keeps no set and reads no rights, and a
        // run of both sides is told no side.
        let reads = command().of_the_local_way(
            user_s,
            Some("/tmp/sets".into()),
            Some("standard".into()),
            true,
        );
        assert_eq!(reads.args, ["--yes"]);
        assert_eq!(
            command().of_the_local_way(None, None, None, false).args,
            ["--yes"]
        );

        for side in [Side::Machine, Side::User] {
            refuses_a_side_by("desk", Some(side), WayIn::Local).expect("the local way is its own");
            for way in [WayIn::Dev, WayIn::Remote, WayIn::Strict] {
                refuses_a_side_by("desk", None, way).expect("a run of both sides takes any way");
                let refused = refuses_a_side_by("desk", Some(side), way);
                assert!(
                    matches!(refused, Err(ConfigError::SideByAnotherWay { .. })),
                    "{way:?}"
                );
            }
        }
        for side in [None, Some(Side::Machine)] {
            refuses_a_user_s_lock("desk", side).expect("the machine's side reads its lock");
        }
        // The worker that writes a lock is told no side, and any other
        // the entry's.
        let writes_lock = Mode::WriteLock { answers: false };
        assert_eq!(side_told(&writes_lock, Some(Side::Machine)), None);
        assert_eq!(
            side_told(&Mode::Parse, Some(Side::Machine)),
            Some(Side::Machine)
        );
        assert_eq!(side_told(&Mode::Parse, None), None);
        let no_lock = refuses_a_user_s_lock("desk", user_s).expect_err("a user's run reads none");
        assert!(no_lock.to_string().contains("is read as root"), "{no_lock}");

        for (way, said) in [
            (OtherWay::DevVm, "dev VM"),
            (OtherWay::Root, "into a root"),
            (OtherWay::Remote, "`remote`"),
        ] {
            refuses_a_side("desk", None, way).expect("a run of both sides takes any way");
            for (side, word) in [
                (Side::User, "side = \"user\""),
                (Side::Machine, "side = \"machine\""),
            ] {
                let refused = refuses_a_side("desk", Some(side), way)
                    .expect_err("a run of one side takes the local way alone");
                let message = refused.to_string();
                for named in ["\"desk\"", word, said] {
                    assert!(message.contains(named), "{named:?} is named: {message}");
                }
            }
        }
    }

    /// One entry is reached one way from every machine: its `remote` says
    /// how, and where the command is run does not.
    #[test]
    fn an_entry_with_a_remote_is_reached_over_ssh_when_it_is_named_on_the_machine_it_declares() {
        let here_with_remote = entry(THIS_HOSTNAME, true);

        assert_eq!(way(&here_with_remote, false).unwrap(), WayIn::Remote);
    }
}
