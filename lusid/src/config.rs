//! `lusid.toml` deserialization. Splits into an on-disk `ConfigToml`
//! (deserialized straight from TOML) and an in-memory [`Config`] where each
//! plan path has been resolved to the plan file's name in the project,
//! CLI/env overrides have been applied, and defaults filled in.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::fs::read_to_string;
use toml::Value;

use lusid_apply::{EntryList, List, SetName, SetNameError, Side, SideError};
use lusid_machine::Machine;
use lusid_params::{DotDotAfterSymlink, resolve_by_text};
use lusid_plan::{PlanId, PlanNameError};
use lusid_system::{Arch, Hostname, Os, OsKind, is_relative};

use crate::Cli;
use crate::reach::{DevWorker, dev_worker, gives_a_login_password};

/// The log level where neither `--log`, `LUSID_LOG` nor `lusid.toml` gives
/// one.
pub const DEFAULT_LOG: &str = "error";

/// A way in that is not the local one: what lusid has for a Linux
/// machine and not for a Mac or a Windows machine, what an entry that
/// says a `side` is refused, and what a build for macOS or for Windows
/// does not hold ([`holds`](crate::holds)).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtherWay {
    /// The machine's dev VM.
    DevVm,

    /// A build into a root.
    Root,

    /// The entry's `remote`.
    Remote,
}

/// Why `way` reaches no Mac, for the refusal to say.
fn reaches_no_mac(way: OtherWay) -> &'static str {
    match way {
        OtherWay::DevVm => "lusid has no dev VM for a Mac",
        OtherWay::Root => "lusid builds no root of a Mac",
        OtherWay::Remote => "its entry has a `remote`, where lusid reaches no Mac over SSH",
    }
}

/// Why `way` reaches no Windows machine, for the refusal to say.
fn reaches_no_windows(way: OtherWay) -> &'static str {
    match way {
        OtherWay::DevVm => "lusid has no dev VM for a Windows machine",
        OtherWay::Root => "lusid builds no root of a Windows machine",
        OtherWay::Remote => {
            "its entry has a `remote`, where lusid reaches no Windows machine over SSH"
        }
    }
}

/// What an entry that says a `side` meets on `way`, a way that is not
/// the local one, for the refusal to say.
fn side_meets(way: OtherWay) -> &'static str {
    match way {
        OtherWay::DevVm => "a run in its dev VM is told no side",
        OtherWay::Root => "a build into a root applies the whole description",
        OtherWay::Remote => "its entry has a `remote`, whose worker is root and is told no side",
    }
}

/// The roads out of [`ConfigError::NotThisMachine`] that the refusal
/// offers. `roads_out` in `lusid/src/reach.rs` fills it, and says what
/// leaves a road out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RoadsOut {
    /// A `remote` in the entry, to reach its machine over SSH.
    pub remote: bool,

    /// The machine's dev VM.
    pub dev_vm: bool,

    /// This machine's hostname in the entry, where it is this machine.
    pub hostname: bool,

    /// The system the entry declares, which says how the text names the
    /// machine where neither a `remote` nor the dev VM reaches it.
    pub declares: OsKind,
}

impl RoadsOut {
    /// The roads as the refusal says them, in one sentence. Where
    /// nothing reaches the machine from here, the one road to it is a
    /// `lusid` run on it, so the sentence names that road only there.
    fn said(&self, this_hostname: &Hostname) -> String {
        let run_there = match self.declares {
            OsKind::Macos => "Run lusid on that Mac",
            OsKind::Linux | OsKind::Windows => "Run lusid on that machine",
        };
        // The road the sentence opens with, and whether the dev VM
        // follows it.
        let (first, then_dev_vm) = match (self.remote, self.dev_vm) {
            (true, dev_vm) => ("Give its entry a `remote` to reach it from here", dev_vm),
            (false, true) => ("Use its dev VM in its place", false),
            (false, false) => (run_there, false),
        };
        let mut later = Vec::new();
        if then_dev_vm {
            later.push("use its dev VM in its place".to_owned());
        }
        if self.hostname {
            later.push(format!(
                "set its `hostname` to {this_hostname} if it is this machine"
            ));
        }
        match later.split_last() {
            None => first.to_owned(),
            Some((last, between)) => {
                let between: String = between.iter().map(|road| format!(", {road}")).collect();
                format!("{first}{between}, or {last}")
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("lusid config not found at: {path}")]
    ConfigNotFound { path: PathBuf },

    #[error("machine id not found: {machine_id}")]
    MachineIdNotFound { machine_id: String },

    /// A key of `[machines.<id>]` that is not one name. An id names the
    /// directory of the machine's dev VM, so such an id could lead to
    /// another machine's VM, or out of lusid's data directory. The
    /// operator renames the key to one name.
    #[error(
        "machine id {machine_id:?} is not one name: {source}. An id is not \
         empty, is not `.` or `..`, and holds no `/`"
    )]
    MachineIdNotAName {
        machine_id: String,
        #[source]
        source: MachineIdError,
    },

    /// A run on this machine was asked for a machine that is another one.
    /// The text offers the roads out that `roads` holds and no other. It
    /// serves the command line and the MCP tools alike, so it names the
    /// dev VM and no flag that only one of them spells.
    #[error(
        "machine {machine_id:?} is not this machine: its entry has no `remote`, \
         so lusid takes it to be the machine lusid runs on, but its hostname is \
         {hostname} and this machine's is {this_hostname}. {}",
        roads.said(this_hostname)
    )]
    NotThisMachine {
        machine_id: String,
        hostname: Hostname,
        this_hostname: Hostname,
        roads: RoadsOut,
    },

    /// A way in that reaches no Mac was asked for an entry that declares
    /// macOS. The text serves the command line and the MCP tools alike,
    /// so it names the way and no flag.
    #[error(
        "machine {machine_id:?} declares macOS, and {}: lusid applies a Mac's description \
         only on that Mac. Run lusid there, under an entry with no `remote`",
        reaches_no_mac(*way)
    )]
    NoWayToAMac { machine_id: String, way: OtherWay },

    /// A way in that reaches no Windows machine was asked for an entry
    /// that declares Windows. The text serves the command line and the
    /// MCP tools alike, so it names the way and no flag.
    #[error(
        "machine {machine_id:?} declares Windows, and {}: lusid applies a Windows machine's \
         description only on that machine. Run lusid there, under an entry with no `remote`",
        reaches_no_windows(*way)
    )]
    NoWayToWindows { machine_id: String, way: OtherWay },

    /// An entry that declares Windows names a `lock`, as `lusid.toml`
    /// loads: a lock holds apt's packages and apt's sources, and a
    /// locked run reads both off the machine. The operator takes the key
    /// out.
    #[error(
        "machine {machine_id:?} declares Windows and names a `lock`: a lock holds apt's \
         packages and sources, which no Windows machine has. Take `lock` out of its entry"
    )]
    LockOnWindows { machine_id: String },

    /// An entry that declares Windows holds a `vm`, as `lusid.toml`
    /// loads: the table shapes the entry's dev VM, and lusid has none
    /// for a Windows machine. The operator takes the key out.
    #[error(
        "machine {machine_id:?} declares Windows and holds a `vm`: the table shapes the \
         entry's dev VM, and lusid has no dev VM for a Windows machine. Take `vm` out of its \
         entry"
    )]
    VmOnWindows { machine_id: String },

    /// An entry that declares Windows says its machine is listed, as
    /// `lusid.toml` loads. A Windows machine holds no list, so a worker
    /// there would refuse every run of the entry. The operator takes the
    /// key out.
    #[error(
        "machine {machine_id:?} declares Windows and says `listed = true`: a Windows machine \
         holds no list, so every run of the entry would be refused. Take `listed` out of its \
         entry. Its `kinds` still hold a run to the kinds the entry takes"
    )]
    ListedOnWindows { machine_id: String },

    /// A way in that this build of lusid does not hold was asked for
    /// ([`holds`](crate::holds)). Raised where the way is picked, so
    /// nothing was reached and nothing was started. The text serves the
    /// command line and the MCP tools alike, so it names the way and no
    /// flag.
    #[error(
        "machine {machine_id:?} would be reached {}, which this build of lusid does not hold: \
         {}",
        crate::holds::reached(*way),
        crate::holds::holds_the_local_mode_alone(*os)
    )]
    NotInThisBuild {
        machine_id: String,
        way: OtherWay,
        os: OsKind,
    },

    /// An entry that names no managed set. The name is the one thing that
    /// tells one description's set from another's on a machine, so
    /// nothing stands in for it.
    #[error(
        "machine {machine_id:?} names no set: give its entry `set = \"<name>\"`, the name of \
         the managed set its runs keep on the machine, as the project's own name, with a word \
         after it where one project keeps two descriptions on one machine"
    )]
    NoSet { machine_id: String },

    /// An entry whose `set` is not one word of an id's alphabet.
    #[error("machine {machine_id:?}: {source}")]
    SetNotAName {
        machine_id: String,
        #[source]
        source: SetNameError,
    },

    /// An entry whose `side` is no side lusid knows.
    #[error("machine {machine_id:?}: {source}")]
    SideNotASide {
        machine_id: String,
        #[source]
        source: SideError,
    },

    /// An entry that says a `side`, asked for by another way than the
    /// local one: a run of one side is of the machine `lusid` runs on,
    /// by one of its two accounts, and no other way tells its worker a
    /// side.
    #[error(
        "machine {machine_id:?} has `side = \"{side}\"`, a run of one side of its description \
         on the machine itself, and {}: take `side` out of its entry for such a run", side_meets(*way)
    )]
    SideByAnotherWay {
        machine_id: String,
        side: Side,
        way: OtherWay,
    },

    /// An entry whose `side` is `"user"`, asked for its lock: the read of
    /// a machine's lock fetches apt's lists as root, and a user's own run
    /// starts no `sudo`.
    #[error(
        "machine {machine_id:?} has `side = \"user\"`, a run of the user's own, which starts no \
         sudo, and a machine's lock is read as root: write the lock by an entry that says \
         `side = \"machine\"`, or no side"
    )]
    UsersSideWritesNoLock { machine_id: String },

    /// An entry that gives its dev VM's login a password, where the worker
    /// in that VM is root: the login starts that worker under `sudo -n`,
    /// which a `sudo` that asks for a password refuses.
    #[error(
        "machine {machine_id:?}: `vm.login_password` gives the login of its dev VM a `sudo` \
         that asks for a password, and the worker in that VM is root, since its entry has a \
         `remote` or declares the user `root`: the login starts that worker under `sudo -n`, \
         which such a `sudo` refuses. Take `login_password` out of its `vm`, or rehearse a \
         `sudo` that asks under an entry with no `remote` whose `user` is not `root`"
    )]
    LoginPasswordWhereTheWorkerIsRoot { machine_id: String },

    /// A key of an entry that no field takes: nothing would read it, so
    /// a misspelled `listed` would turn off what it guards. The operator
    /// spells the key as one the message lists, or takes it out.
    #[error(
        "machine {machine_id:?}: `{key}` is no key of an entry: an entry takes {}",
        ENTRY_KEYS.map(|key| format!("`{key}`")).join(", ")
    )]
    UnknownKey { machine_id: String, key: String },

    #[error("failed to get hostname: {0}")]
    GetHostname(#[source] io::Error),

    #[error("failed to make the config path {path} absolute: {source}")]
    Absolute {
        path: PathBuf,
        #[source]
        source: io::Error,
    },

    #[error("failed to read machines file {path}: {source}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("failed to parse machines file {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },

    /// A `..` of the path to `lusid.toml` follows a symlink.
    #[error("the config path cannot be spelled one way: {0}")]
    ConfigPath(#[source] DotDotAfterSymlink),

    /// A machine's `plan` is absolute, names the project's directory, leads
    /// outside the project, or leads through a `..` that follows a
    /// symlink, so the file has no name in the project.
    #[error(
        "machine {machine_id:?}: the plan {plan:?} is no plan file of the project at {project:?}: {source}"
    )]
    PlanNotInProject {
        machine_id: String,
        plan: PathBuf,
        project: PathBuf,
        #[source]
        source: PlanNameError,
    },

    /// A machine's `lock` is absolute, names the project's directory,
    /// leads outside the project, or leads through a `..` that follows a
    /// symlink, so the file has no place in the project.
    #[error(
        "machine {machine_id:?}: the lock {lock:?} is no file of the project at {project:?}: {source}"
    )]
    LockNotInProject {
        machine_id: String,
        lock: PathBuf,
        project: PathBuf,
        #[source]
        source: PlanNameError,
    },
}

/// Why a key of `[machines.<id>]` is not one name.
#[derive(Error, Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineIdError {
    #[error("it is empty")]
    Empty,

    #[error("it is `.`")]
    Dot,

    #[error("it is `..`")]
    DotDot,

    #[error("it holds a `/`")]
    Slash,
}

/// Hold a machine's id to one name, which a Unix path joins as one
/// component and no more. A Windows path would also split it at a `\`.
///
/// Note(cc): the id is a `String` from here to `Paths::instance_dir` and
/// to the directory of an entry's builds (`builds_state_dir`), held
/// to this rule only because `Config` is the one place an id is read. A
/// second place that reads one makes a `MachineId` type worth having.
fn check_machine_id(id: &str) -> Result<(), MachineIdError> {
    match id {
        "" => Err(MachineIdError::Empty),
        "." => Err(MachineIdError::Dot),
        ".." => Err(MachineIdError::DotDot),
        _ if id.contains('/') => Err(MachineIdError::Slash),
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, Deserialize)]
struct ConfigToml {
    #[serde(default)]
    pub machines: BTreeMap<String, MachineConfigToml>,
    pub log: Option<String>,
}

/// Resolved configuration. `path` is the absolute config file location,
/// spelled one way (used to derive `root()`, the project's directory, which
/// a plan file is named within). `machines` map is keyed by the TOML
/// section name.
#[derive(Debug, Clone)]
pub struct Config {
    pub path: PathBuf,
    pub machines: BTreeMap<String, MachineConfig>,
    pub log: String,
}

/// Every key of `[machines.<id>]`: the machine's facts, which [`Machine`]
/// takes, and the entry's own, which [`MachineConfigToml`] takes. A
/// refusal of a key no field takes lists them.
const ENTRY_KEYS: [&str; 13] = [
    "hostname", "arch", "os", "user", "vm", "remote", "plan", "set", "side", "lock", "listed",
    "kinds", "params",
];

#[derive(Debug, Clone, Deserialize)]
struct MachineConfigToml {
    #[serde(flatten)]
    pub machine: Machine,
    /// The keys neither the entry nor its machine takes. The first, in
    /// the map's order, is refused with the entry's id. Serde documents `deny_unknown_fields` as
    /// unsupported beside `flatten` (serde.rs, "Field attributes",
    /// `flatten`), so the keys are held here. A flattened struct takes
    /// its own keys out of what is left, and this map, flattened after
    /// it, is given the rest (serde 1.0.228, `src/private/de.rs`,
    /// `flat_map_take_entry` and `FlatMapAccess`), so it stays below
    /// `machine`.
    #[serde(flatten)]
    pub unknown: BTreeMap<String, IgnoredAny>,
    pub plan: PathBuf,
    /// Read as a string, so that an entry with none, or with a name that
    /// is not one, is refused with the entry's id.
    pub set: Option<String>,
    /// Read as a string, so that a word that is no side is refused with
    /// the entry's id.
    pub side: Option<String>,
    pub lock: Option<PathBuf>,
    /// Whether the entry says the machine is listed. `false` is as an
    /// entry that does not say.
    #[serde(default)]
    pub listed: bool,
    /// The kinds of change the entry takes, each held to what a kind of
    /// a list is as the file loads.
    pub kinds: Option<List>,
    pub params: Option<Value>,
}

/// Per-machine entry. `plan` is the plan file's name in the project (see
/// [`Config::plan_name`]); `set` is the name of the managed set its runs
/// keep on the machine, handed to `lusid-apply --set`; `side` is the
/// side of the description its runs apply where they do not apply both,
/// `"machine"` or `"user"`, handed to the worker of the local way as
/// `--side`; `lock` is the
/// place in the project of the machine's lock file, named as a plan file
/// is, and `None` for a machine that floats; `list` is what the entry
/// says of the machine's list, its `listed` and its `kinds`, handed to
/// the worker as `--listed` and `--kinds`; `params` is a raw TOML
/// value that will be converted to JSON and handed to
/// `lusid-apply --params`.
#[derive(Debug, Clone)]
pub struct MachineConfig {
    pub machine: Machine,
    pub plan: PlanId,
    pub set: SetName,
    pub side: Option<Side>,
    pub lock: Option<PathBuf>,
    pub list: EntryList,
    pub params: Option<Value>,
}

/// One machine as `machines list` reports it: a row of its table, and an
/// object of its `--json` array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedMachine {
    /// The machine's name in `lusid.toml`, its `[machines.<id>]`.
    pub id: String,
    /// The plan file's name, its place in the project, as
    /// `plans/web.lusid`: the same on every machine and however the
    /// project was named.
    pub plan: String,
    pub hostname: Hostname,
    pub arch: Arch,
    /// In the shape `lusid.toml` gives it, `{ type = "linux", ... }`.
    pub os: Os,
    pub remote: Option<ListedRemote>,
}

/// Where lusid reaches a machine over SSH, with the defaults it falls back
/// to filled in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedRemote {
    pub user: String,
    pub host: String,
    pub port: u16,
}

impl Config {
    pub async fn load(path: &Path, cli: &Cli) -> Result<Self, ConfigError> {
        let path = Self::file_path(path)?;

        let config = Self::load_config(&path).await?;
        let ConfigToml { machines, log } = config;

        let machines = Self::resolve_machines(machines, &path)?;

        let log = cli.log.clone().or(log).unwrap_or(DEFAULT_LOG.into());

        Ok(Config {
            path,
            machines,
            log,
        })
    }

    /// Read the file again, as it stands now. The log level stays as it
    /// was loaded: the log is installed once, when `lusid` starts.
    pub async fn reload(&self) -> Result<Self, ConfigError> {
        let ConfigToml { machines, log: _ } = Self::load_config(&self.path).await?;
        Ok(Config {
            path: self.path.clone(),
            machines: Self::resolve_machines(machines, &self.path)?,
            log: self.log.clone(),
        })
    }

    pub fn get_machine(&self, machine_id: &str) -> Result<MachineConfig, ConfigError> {
        self.machines
            .get(machine_id)
            .cloned()
            .ok_or_else(|| ConfigError::MachineIdNotFound {
                machine_id: machine_id.to_string(),
            })
    }

    /// Every machine of the config, in the order of their ids.
    pub fn machines_list(&self) -> Vec<ListedMachine> {
        self.machines
            .iter()
            .map(|(id, config)| {
                let MachineConfig {
                    machine,
                    plan,
                    set: _,
                    side: _,
                    lock: _,
                    list: _,
                    params: _,
                } = config;
                let Machine {
                    hostname,
                    arch,
                    os,
                    user: _,
                    vm: _,
                    remote,
                } = machine;
                ListedMachine {
                    id: id.clone(),
                    plan: plan.name(),
                    hostname: hostname.clone(),
                    arch: *arch,
                    os: os.clone(),
                    remote: remote.as_ref().map(|remote| ListedRemote {
                        user: remote.user().to_owned(),
                        host: remote.host.clone(),
                        port: remote.port(),
                    }),
                }
            })
            .collect()
    }

    pub fn root(&self) -> &Path {
        self.path.parent().unwrap()
    }

    /// The config file's absolute path, spelled one way by its text.
    /// Callers may pass the directory that holds `lusid.toml` or the file
    /// itself, either one relative. The path is absolute so that its
    /// parent, `root()`, is a directory: a bare file name's parent is the
    /// empty path. It is spelled one way so that a plan file's location
    /// starts with it, which is how the file gets its name.
    fn file_path(path: &Path) -> Result<PathBuf, ConfigError> {
        let absolute = std::path::absolute(path).map_err(|source| ConfigError::Absolute {
            path: path.to_owned(),
            source,
        })?;
        let path = resolve_by_text(&absolute).map_err(ConfigError::ConfigPath)?;
        Ok(if path.is_dir() {
            path.join("lusid.toml")
        } else {
            path
        })
    }

    async fn load_config(path: &Path) -> Result<ConfigToml, ConfigError> {
        let string = read_to_string(path)
            .await
            .map_err(|source| ConfigError::Read {
                path: path.to_owned(),
                source,
            })?;
        let config = toml::from_str(&string).map_err(|source| ConfigError::Parse {
            path: path.to_owned(),
            source,
        })?;
        Ok(config)
    }

    fn resolve_machines(
        machines: BTreeMap<String, MachineConfigToml>,
        config_path: &Path,
    ) -> Result<BTreeMap<String, MachineConfig>, ConfigError> {
        machines
            .into_iter()
            .map(|(name, config)| {
                check_machine_id(&name).map_err(|source| ConfigError::MachineIdNotAName {
                    machine_id: name.clone(),
                    source,
                })?;
                let MachineConfigToml {
                    machine,
                    unknown,
                    plan,
                    set,
                    side,
                    lock,
                    listed,
                    kinds,
                    params,
                } = config;
                if let Some(key) = unknown.into_keys().next() {
                    return Err(ConfigError::UnknownKey {
                        machine_id: name.clone(),
                        key,
                    });
                }
                let side = side
                    .map(|side| side.parse())
                    .transpose()
                    .map_err(|source| ConfigError::SideNotASide {
                        machine_id: name.clone(),
                        source,
                    })?;
                let set = set
                    .ok_or_else(|| ConfigError::NoSet {
                        machine_id: name.clone(),
                    })?
                    .parse()
                    .map_err(|source| ConfigError::SetNotAName {
                        machine_id: name.clone(),
                        source,
                    })?;
                let plan = Self::plan_name(config_path, &plan).map_err(|source| {
                    ConfigError::PlanNotInProject {
                        machine_id: name.clone(),
                        plan,
                        project: config_path.parent().unwrap_or(config_path).to_owned(),
                        source,
                    }
                })?;
                // The lock is named as the plan file is: by its place
                // in the project, the same in every checkout.
                let project = || config_path.parent().unwrap_or(config_path).to_owned();
                let lock = lock
                    .map(|lock| match Self::plan_name(config_path, &lock) {
                        Ok(PlanId::Path(place)) => Ok(place),
                        Ok(PlanId::Git(..)) => unreachable!("a path of the project names a file"),
                        Err(source) => Err(ConfigError::LockNotInProject {
                            machine_id: name.clone(),
                            lock,
                            project: project(),
                            source,
                        }),
                    })
                    .transpose()?;
                // What only a Linux machine can meet is refused of a
                // Windows entry here, as the file loads, by the key.
                if machine.os.kind() == OsKind::Windows {
                    if lock.is_some() {
                        return Err(ConfigError::LockOnWindows {
                            machine_id: name.clone(),
                        });
                    }
                    if machine.vm.is_some() {
                        return Err(ConfigError::VmOnWindows {
                            machine_id: name.clone(),
                        });
                    }
                    if listed {
                        return Err(ConfigError::ListedOnWindows {
                            machine_id: name.clone(),
                        });
                    }
                }
                if gives_a_login_password(&machine) && dev_worker(&machine) == DevWorker::Root {
                    return Err(ConfigError::LoginPasswordWhereTheWorkerIsRoot {
                        machine_id: name.clone(),
                    });
                }
                let config = MachineConfig {
                    machine,
                    plan,
                    set,
                    side,
                    lock,
                    list: EntryList { listed, kinds },
                    params,
                };
                Ok((name, config))
            })
            .collect::<Result<_, _>>()
    }

    /// The name of the plan file a machine's `plan` leads to, in the
    /// project of the config file at `config_path`: its location within
    /// the project, with each `.` and `..` of `plan` taken out by the text
    /// alone. A `plan` that leads outside the project names no plan file,
    /// nor does one whose `..` follows a symlink, where the text and the
    /// disk part ways.
    ///
    /// An absolute `plan` names none either, though it may lie in the
    /// project here: it reads in one checkout, and in this one only by the
    /// spelling of the project's path that `--config` or the working
    /// directory gave. Nor does one that leaves the project and comes back,
    /// as `../desk/plan.lusid` in a checkout named `desk`: the name it comes
    /// back by is another in the next clone ([`PlanId::as_written`]).
    fn plan_name(config_path: &Path, plan: &Path) -> Result<PlanId, PlanNameError> {
        if !is_relative(OsKind::BUILT_FOR, &plan.to_string_lossy()) {
            return Err(PlanNameError::Absolute);
        }
        let root = config_path.parent().unwrap_or(config_path);
        PlanId::as_written(root, &root.join(plan))
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[test]
    fn a_bare_file_name_is_read_in_the_current_directory() {
        // The parent of a bare file name is the empty path, which is no
        // project root: a dev run would pass `--root` an empty value.
        let path = Config::file_path(Path::new("system.toml")).unwrap();
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(path, cwd.join("system.toml"));
        assert_eq!(path.parent(), Some(cwd.as_path()));
    }

    #[test]
    fn a_directory_is_read_as_its_lusid_toml() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR"));
        let path = Config::file_path(dir).unwrap();
        assert_eq!(path, dir.join("lusid.toml"));
    }

    #[test]
    fn a_plan_is_named_by_its_location_within_the_project() {
        // A program reads the name in a plan error's file and in each id
        // of the tree, so one file has one spelling.
        let config = Path::new("/project/lusid.toml");
        let named = |plan: &str| Config::plan_name(config, Path::new(plan)).map(|id| id.name());
        assert_eq!(named("./plan.lusid"), Ok("plan.lusid".into()));
        assert_eq!(named("./plans/./web.lusid"), Ok("plans/web.lusid".into()));
        assert_eq!(named("plans/../web.lusid"), Ok("web.lusid".into()));
    }

    #[test]
    fn a_plan_outside_the_project_has_no_name() {
        let config = Path::new("/project/lusid.toml");
        let named = |plan: &str| Config::plan_name(config, Path::new(plan));
        let outside = Err(PlanNameError::OutsideProject);
        assert_eq!(named("../shared/web.lusid"), outside);
        assert_eq!(named("plans/../../project-2/web.lusid"), outside);
        // It leaves though it comes back: the name it comes back by is
        // this checkout's directory, and another in the next clone.
        assert_eq!(named("../project/web.lusid"), outside);
        assert_eq!(named("plans/../../project/web.lusid"), outside);
    }

    #[test]
    fn an_absolute_plan_has_no_name_wherever_it_leads() {
        // `lusid.toml` names one checkout by an absolute path, and the
        // project through a symlink by another spelling of it.
        let config = Path::new("/project/lusid.toml");
        let named = |plan: &str| Config::plan_name(config, Path::new(plan));
        let absolute = Err(PlanNameError::Absolute);
        assert_eq!(named("/project/plans/web.lusid"), absolute);
        assert_eq!(named("/elsewhere/./web.lusid"), absolute);
    }

    #[test]
    fn a_plan_that_names_the_project_directory_names_no_file() {
        let config = Path::new("/project/lusid.toml");
        let named = |plan: &str| Config::plan_name(config, Path::new(plan));
        let no_file = Err(PlanNameError::ProjectDirectory);
        assert_eq!(named("."), no_file);
        assert_eq!(named(""), no_file);
    }

    /// Load a `lusid.toml` that holds one machine under the key `key`,
    /// spelled as TOML spells a key, from a scratch directory.
    async fn load_with_key(key: &str) -> Result<Config, ConfigError> {
        load_entry(key, r#"set = "web""#).await
    }

    /// Load a `lusid.toml` that holds one machine under the key `key`,
    /// whose entry holds the lines `lines` beside its facts and its plan,
    /// from a scratch directory.
    async fn load_entry(key: &str, lines: &str) -> Result<Config, ConfigError> {
        let dir = tempfile::tempdir().expect("make a scratch directory");
        let toml = format!(
            r#"
[machines.{key}]
hostname = "web-a"
arch = "x86-64"
os = {{ type = "linux", linux = "debian", debian = 13 }}
plan = "./plan.lusid"
{lines}
"#
        );
        std::fs::write(dir.path().join("lusid.toml"), toml).expect("write lusid.toml");
        let cli = Cli::try_parse_from(["lusid", "machines", "list"]).expect("the command reads");
        Config::load(dir.path(), &cli).await
    }

    /// The worker in such an entry's dev VM is root, whom the VM's login
    /// starts under `sudo -n`.
    #[tokio::test]
    async fn a_login_password_for_an_entry_whose_dev_worker_is_root_does_not_load_and_the_error_names_the_entry_and_the_key()
     {
        let password = r#"vm = { login_password = "rehearsal" }"#;
        for whose_worker_is_root in [
            r#"remote = { host = "web-a.lan", user = "deploy" }"#,
            r#"user = { name = "root", home = "/root", primary_group = "root" }"#,
        ] {
            let lines = format!("set = \"web\"\n{password}\n{whose_worker_is_root}");
            let error = load_entry("web", &lines)
                .await
                .expect_err(&format!("refused: {whose_worker_is_root}"));

            let ConfigError::LoginPasswordWhereTheWorkerIsRoot { machine_id } = &error else {
                panic!("{whose_worker_is_root}: refused for its login password, not: {error}");
            };
            assert_eq!(machine_id, "web");
            let message = error.to_string();
            assert!(
                message.starts_with(r#"machine "web": `vm.login_password`"#),
                "{message}"
            );
            assert!(message.contains("`sudo -n`"), "{message}");

            // The same entry loads with no password.
            let lines = format!("set = \"web\"\n{whose_worker_is_root}");
            load_entry("web", &lines).await.expect("the entry loads");
        }
    }

    /// The login of such an entry's dev VM is the worker: the user the
    /// entry declares, or the image's own.
    #[tokio::test]
    async fn a_login_password_for_an_entry_whose_dev_worker_is_its_vm_s_login_loads() {
        for whose_worker_is_the_login in [
            r#"user = { name = "deploy", home = "/srv/deploy", primary_group = "deploy" }"#,
            "",
        ] {
            let lines = format!(
                "set = \"web\"\nvm = {{ login_password = \"rehearsal\" }}\n{whose_worker_is_the_login}"
            );
            let config = load_entry("web", &lines)
                .await
                .unwrap_or_else(|error| panic!("{whose_worker_is_the_login}: {error}"));

            let vm = config.machines["web"].machine.vm.as_ref().expect("the vm");
            assert_eq!(
                vm.login_password.as_ref().map(|password| password.as_str()),
                Some("rehearsal")
            );
        }
    }

    /// An entry says which side of its description its runs apply by
    /// `side`, and one that says nothing applies both. A word that is no
    /// side does not load.
    #[tokio::test]
    async fn an_entry_s_side_is_the_machine_s_the_user_s_or_none_and_any_other_word_does_not_load_and_the_error_names_the_entry()
     {
        let config = load_entry("web", "set = \"web\"\nside = \"user\"")
            .await
            .expect("the entry loads");
        assert_eq!(config.machines["web"].side, Some(Side::User));
        let config = load_entry("web", "set = \"web\"\nside = \"machine\"")
            .await
            .expect("the entry loads");
        assert_eq!(config.machines["web"].side, Some(Side::Machine));
        let config = load_entry("web", "set = \"web\"")
            .await
            .expect("the entry loads");
        assert_eq!(config.machines["web"].side, None);

        let error = load_entry("web", "set = \"web\"\nside = \"both\"")
            .await
            .expect_err("no side");
        assert!(
            matches!(&error, ConfigError::SideNotASide { machine_id, .. } if machine_id == "web"),
            "{error}"
        );
        assert!(error.to_string().contains("\"both\""), "{error}");
    }

    #[tokio::test]
    async fn an_entry_that_names_no_set_does_not_load_and_the_error_names_the_entry() {
        // The name is the one thing that tells two descriptions' sets
        // apart on a machine, so no default stands in for it.
        let error = load_entry("web", "")
            .await
            .expect_err("an entry with no set is refused");
        let ConfigError::NoSet { machine_id } = &error else {
            panic!("the entry is refused for its missing set, not: {error}");
        };
        assert_eq!(machine_id, "web");
        assert!(
            error.to_string().contains(r#"machine "web" names no set"#),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_set_off_an_id_s_alphabet_does_not_load_and_the_error_names_the_entry_and_the_name() {
        for name in [
            "",
            "Wormfarm",
            "worm.farm",
            "../etc",
            "-wormfarm",
            "worm farm",
        ] {
            let error = load_entry("web", &format!("set = {name:?}"))
                .await
                .expect_err(&format!("the set {name:?} is refused"));
            let ConfigError::SetNotAName { machine_id, source } = &error else {
                panic!("the set {name:?} is refused for its form, not: {error}");
            };
            assert_eq!((machine_id.as_str(), source.name.as_str()), ("web", name));
            let message = error.to_string();
            assert!(
                message.contains(r#"machine "web""#) && message.contains(&format!("{name:?}")),
                "the refusal names the entry and {name:?}: {message}"
            );
        }
    }

    #[tokio::test]
    async fn an_entry_s_set_is_its_name() {
        for name in ["wormfarm", "wormfarm-nas", "worm-screen", "2"] {
            let config = load_entry("web", &format!("set = {name:?}"))
                .await
                .unwrap_or_else(|error| panic!("the set {name:?} loads: {error}"));
            assert_eq!(config.machines["web"].set.as_str(), name);
        }
    }

    /// Two entries may name one lock, each by its own spelling of the
    /// file's place in the project, and an entry that names none has
    /// none. A lock outside the project is refused with the entry's id.
    #[tokio::test]
    async fn two_entries_may_name_one_lock_and_an_entry_with_none_has_none() {
        let dir = tempfile::tempdir().expect("make a scratch directory");
        let entry = |id: &str, lines: &str| {
            format!(
                r#"
[machines.{id}]
hostname = "{id}"
arch = "x86-64"
os = {{ type = "linux", linux = "debian", debian = 13 }}
plan = "./plan.lusid"
set = "web"
{lines}
"#
            )
        };
        let load = async |toml: String| {
            let path = dir.path().join("lusid.toml");
            std::fs::write(&path, toml).expect("write lusid.toml");
            let cli =
                Cli::try_parse_from(["lusid", "machines", "list"]).expect("the command reads");
            Config::load(&path, &cli).await
        };
        let toml = [
            entry("web-a", r#"lock = "./locks/web.lock""#),
            entry("web-b", r#"lock = "locks/../locks/web.lock""#),
            entry("desk", ""),
        ]
        .concat();

        let config = load(toml).await.expect("the config loads");

        let lock_of = |id: &str| config.machines[id].lock.clone();
        let one = Some(PathBuf::from("locks/web.lock"));
        assert_eq!(lock_of("web-a"), one);
        assert_eq!(lock_of("web-b"), one);
        assert_eq!(lock_of("desk"), None);

        for outside in ["../web.lock", "/etc/web.lock", "plans/../.."] {
            let toml = entry("web-a", &format!("lock = {outside:?}"));
            let error = load(toml)
                .await
                .expect_err("the lock is not in the project");
            assert!(
                matches!(&error, ConfigError::LockNotInProject { machine_id, .. } if machine_id == "web-a"),
                "{error}"
            );
            assert!(error.to_string().contains(outside), "{error}");
        }
    }

    /// A user outside its rules is refused by the key and at its entry,
    /// as the reference shows it, for a Linux entry and a Windows one:
    /// the rule reads the entry's `os`, so the entry is its place.
    #[tokio::test]
    async fn a_declared_user_outside_its_rules_does_not_load_and_the_error_is_placed_at_its_entry()
    {
        let dir = tempfile::tempdir().expect("make a scratch directory");
        for (os, user, said) in [
            (
                r#"{ type = "linux", linux = "debian", debian = 13 }"#,
                r#"{ name = "deploy", home = "srv/deploy", primary_group = "deploy" }"#,
                r#"a user's `home` "srv/deploy" must be absolute"#,
            ),
            (
                r#"{ type = "linux", linux = "debian", debian = 13 }"#,
                r#"{ name = "deploy", home = "/srv/deploy" }"#,
                "missing field `primary_group`",
            ),
            (
                r#"{ type = "windows", windows = 11 }"#,
                r#"{ name = "ada", home = "/home/ada" }"#,
                "must start at a drive's root",
            ),
        ] {
            let toml = format!(
                r#"[machines.first]
hostname = "first"
arch = "x86-64"
os = {{ type = "linux", linux = "debian", debian = 13 }}
plan = "./plan.lusid"
set = "first"

[machines.second]
hostname = "second"
arch = "x86-64"
os = {os}
plan = "./plan.lusid"
set = "second"
user = {user}
"#
            );
            let path = dir.path().join("lusid.toml");
            std::fs::write(&path, &toml).expect("write lusid.toml");
            let cli =
                Cli::try_parse_from(["lusid", "machines", "list"]).expect("the command reads");

            let error = Config::load(&path, &cli)
                .await
                .expect_err("the user is refused");

            let ConfigError::Parse { source, .. } = &error else {
                panic!("{user}: refused as the file is parsed, not: {error}");
            };
            assert!(source.message().contains(said), "{user}: {source}");
            let entry = toml.find("[machines.second]").expect("the entry's header");
            assert_eq!(
                source.span().map(|span| span.start),
                Some(entry),
                "{user}: {source}"
            );
        }
    }

    /// A lock is apt's, and a `vm` shapes a dev VM, which a Linux
    /// machine alone has: a Windows entry with either does not load, and
    /// the error names the entry and the key. A `remote` loads, and is
    /// refused where its way is picked, as a Mac's is.
    #[tokio::test]
    async fn a_windows_entry_with_a_lock_a_vm_or_listed_does_not_load_and_the_error_names_the_entry_and_the_key()
     {
        let dir = tempfile::tempdir().expect("make a scratch directory");
        let load = async |os: &str, lines: &str| {
            let toml = format!(
                r#"
[machines.desk]
hostname = "desk"
arch = "x86-64"
os = {os}
plan = "./plan.lusid"
set = "desk"
{lines}
"#
            );
            let path = dir.path().join("lusid.toml");
            std::fs::write(&path, toml).expect("write lusid.toml");
            let cli =
                Cli::try_parse_from(["lusid", "machines", "list"]).expect("the command reads");
            Config::load(&path, &cli).await
        };
        let windows = r#"{ type = "windows", windows = 11 }"#;
        let lock = r#"lock = "./locks/desk.lock""#;
        let vm = "vm = { graphics = false }";

        let error = load(windows, lock).await.expect_err("a lock is apt's");
        assert!(
            matches!(&error, ConfigError::LockOnWindows { machine_id } if machine_id == "desk"),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            "machine \"desk\" declares Windows and names a `lock`: a lock holds apt's packages \
             and sources, which no Windows machine has. Take `lock` out of its entry"
        );

        let error = load(windows, vm).await.expect_err("a dev VM is Linux's");
        assert!(
            matches!(&error, ConfigError::VmOnWindows { machine_id } if machine_id == "desk"),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .starts_with("machine \"desk\" declares Windows and holds a `vm`: "),
            "{error}"
        );

        let error = load(windows, "listed = true")
            .await
            .expect_err("a Windows machine holds no list");
        assert!(
            matches!(&error, ConfigError::ListedOnWindows { machine_id } if machine_id == "desk"),
            "{error}"
        );
        assert!(
            error
                .to_string()
                .starts_with("machine \"desk\" declares Windows and says `listed = true`: "),
            "{error}"
        );
        // The entry's kinds are its own word, and load.
        load(windows, "kinds = []")
            .await
            .expect("a Windows entry gives the kinds it takes");

        // The entry loads with neither, and with a `remote`.
        let remote = r#"remote = { host = "desk.lan" }"#;
        for lines in ["", remote] {
            let config = load(windows, lines).await.expect("the entry loads");
            assert_eq!(config.machines["desk"].machine.os.to_string(), "windows-11");
        }
        // A Linux entry holds both.
        let debian = r#"{ type = "linux", linux = "debian", debian = 13 }"#;
        load(debian, &format!("{lock}\n{vm}"))
            .await
            .expect("a Linux entry holds a lock and a vm");
    }

    /// An entry may say the machine is listed, and may give the kinds
    /// it takes. One that says neither says nothing of the list.
    #[tokio::test]
    async fn an_entry_may_say_its_machine_is_listed_and_give_the_kinds_it_takes_and_one_that_says_neither_says_nothing()
     {
        let list_of = async |lines: &str| {
            let lines = format!("set = \"web\"\n{lines}");
            let config = load_entry("web", &lines).await.expect("the config loads");
            config.machines["web"].list.clone()
        };
        assert_eq!(list_of("").await, EntryList::default());
        // `false` is as an entry that does not say: it turns nothing off.
        assert_eq!(list_of("listed = false").await, EntryList::default());

        let said = list_of(
            r#"listed = true
kinds = [
  { key = "file:/etc/caddy/Caddyfile", change = "modified" },
  { key = "apt:caddy", change = "added" },
]"#,
        )
        .await;
        assert!(said.listed);
        assert_eq!(
            said.args(),
            [
                "--listed",
                "--kinds",
                r#"[{"key":"file:/etc/caddy/Caddyfile","change":"modified"},{"key":"apt:caddy","change":"added"}]"#,
            ]
        );
        // Kinds that are none are kinds: the entry takes no change.
        let none = list_of("kinds = []").await;
        assert_eq!(none.args(), ["--kinds", "[]"]);
        assert!(!none.listed);
    }

    /// A kind of an entry is held to what a kind of a machine's list is,
    /// as the file loads.
    #[tokio::test]
    async fn an_entry_whose_kinds_hold_what_is_no_kind_of_a_list_does_not_load_and_the_error_shows_the_key()
     {
        for (kinds, named) in [
            (
                r#"[{ key = "file:/etc/caddy/*", change = "modified" }]"#,
                "write each key out whole",
            ),
            (
                r#"[{ key = "motd:/etc/motd", change = "added" }]"#,
                "no resource type of lusid's",
            ),
            (r#"[{ key = "/etc/motd", change = "added" }]"#, "no \":\""),
            (
                r#"[{ key = "file:/etc/motd", change = "replaced" }]"#,
                "replaced",
            ),
            (
                r#"[{ key = "file:/etc/motd", change = "added", deny = true }]"#,
                "deny",
            ),
        ] {
            let lines = format!("set = \"web\"\nkinds = {kinds}");
            let error = load_entry("web", &lines)
                .await
                .expect_err(&format!("refused: {kinds}"));
            assert!(matches!(error, ConfigError::Parse { .. }), "{error}");
            let ConfigError::Parse { source, .. } = &error else {
                unreachable!()
            };
            let said = source.to_string();
            assert!(said.contains(named), "{named}: {said}");
            // The error shows the entry's own line.
            assert!(said.contains("kinds = ["), "{said}");
        }
    }

    /// A key nothing reads is a mistake: a misspelled `listed` would else
    /// turn off what it guards and say nothing.
    #[tokio::test]
    async fn an_entry_with_a_key_lusid_does_not_know_does_not_load_and_the_error_names_the_key_and_the_entry()
     {
        for (lines, key) in [
            ("lisetd = true", "lisetd"),
            (
                r#"kind = [{ key = "apt:caddy", change = "added" }]"#,
                "kind",
            ),
            ("[machines.web.paramz]\ngreeting = \"hi\"", "paramz"),
        ] {
            let lines = format!("set = \"web\"\n{lines}");
            let error = load_entry("web", &lines)
                .await
                .expect_err(&format!("refused: {key}"));
            let ConfigError::UnknownKey {
                machine_id,
                key: named,
            } = &error
            else {
                panic!("{key}: refused for the key, not: {error}");
            };
            assert_eq!((machine_id.as_str(), named.as_str()), ("web", key));
            let message = error.to_string();
            assert!(
                message.starts_with(&format!(r#"machine "web": `{key}` is no key"#)),
                "{message}"
            );
            assert!(message.contains("`listed`"), "{message}");
        }
    }

    /// An entry may hold every key lusid knows at once: the machine's
    /// facts and the entry's own.
    #[tokio::test]
    async fn an_entry_with_every_key_lusid_knows_loads() {
        let lines = r#"user = { name = "deploy", home = "/srv/deploy", primary_group = "deploy" }
vm = { cpu_count = 2 }
remote = { host = "web-a.lan", user = "deploy" }
set = "web"
side = "machine"
lock = "./locks/web.lock"
listed = true
kinds = [{ key = "apt:caddy", change = "added" }]
params = { greeting = "hi" }"#;
        let config = load_entry("web", lines).await.expect("the entry loads");

        let entry = &config.machines["web"];
        assert_eq!(entry.machine.hostname.to_string(), "web-a");
        assert_eq!(entry.plan.name(), "plan.lusid");
        assert_eq!(entry.set.as_str(), "web");
        assert_eq!(entry.side, Some(Side::Machine));
        assert_eq!(entry.lock, Some(PathBuf::from("locks/web.lock")));
        assert!(entry.list.listed);
        assert!(entry.machine.user.is_some());
        assert!(entry.machine.vm.is_some());
        assert!(entry.machine.remote.is_some());
        assert!(entry.params.is_some());
        // A field added to an entry or to its machine stops this build,
        // so its key joins `ENTRY_KEYS` and the lines above.
        let _every_field = |entry: MachineConfigToml| {
            let MachineConfigToml {
                machine,
                unknown: _,
                plan: _,
                set: _,
                side: _,
                lock: _,
                listed: _,
                kinds: _,
                params: _,
            } = entry;
            let Machine {
                hostname: _,
                arch: _,
                os: _,
                user: _,
                vm: _,
                remote: _,
            } = machine;
        };
        // The test writes each key a refusal lists, and no other.
        let mut written: Vec<&str> = ["hostname", "arch", "os", "plan"]
            .into_iter()
            .chain(lines.lines().map(|line| line.split(" = ").next().unwrap()))
            .collect();
        written.sort_unstable();
        let mut known = ENTRY_KEYS;
        known.sort_unstable();
        assert_eq!(written, known);
    }

    #[tokio::test]
    async fn a_machine_id_that_is_not_one_name_does_not_load_and_is_named() {
        // An id names the machine's dev VM's directory, so an id that is
        // not one name of a directory could name another machine's VM, or
        // a directory that is not lusid's.
        let refused = [
            (r#""""#, "", MachineIdError::Empty),
            (r#"".""#, ".", MachineIdError::Dot),
            (r#""..""#, "..", MachineIdError::DotDot),
            (r#""web/../here""#, "web/../here", MachineIdError::Slash),
            (
                r#""../../elsewhere""#,
                "../../elsewhere",
                MachineIdError::Slash,
            ),
            (r#""/abs""#, "/abs", MachineIdError::Slash),
            (r#""web/""#, "web/", MachineIdError::Slash),
        ];
        for (key, id, why) in refused {
            let error = load_with_key(key)
                .await
                .expect_err(&format!("the id {id:?} is refused"));
            let ConfigError::MachineIdNotAName { machine_id, source } = &error else {
                panic!("the id {id:?} is refused for its form, not: {error}");
            };
            assert_eq!((machine_id.as_str(), *source), (id, why));
            assert!(
                error.to_string().contains(&format!("{id:?}")),
                "the refusal names the id {id:?}: {error}"
            );
        }
    }

    #[tokio::test]
    async fn a_machine_id_that_is_one_name_loads() {
        for (key, id) in [
            ("web", "web"),
            ("web-a", "web-a"),
            (r#""web.lan""#, "web.lan"),
            (r#""...""#, "..."),
            (r#"".web""#, ".web"),
        ] {
            let config = load_with_key(key)
                .await
                .unwrap_or_else(|error| panic!("the id {id:?} loads: {error}"));
            assert!(config.machines.contains_key(id), "{id:?}");
        }
    }

    #[test]
    fn machines_list_holds_each_machine_with_its_remote_or_null() {
        let machine = |toml: &str| MachineConfig {
            machine: toml::from_str(toml).unwrap(),
            plan: PlanId::Path(PathBuf::from("plan.lusid")),
            set: "web".parse().expect("the test's set is a name"),
            side: None,
            lock: None,
            list: EntryList::default(),
            params: Some(toml::from_str("secret = \"not listed\"").unwrap()),
        };
        let config = Config {
            path: PathBuf::from("/project/lusid.toml"),
            machines: BTreeMap::from([
                (
                    "web".to_owned(),
                    machine(
                        r#"
hostname = "web-a"
arch = "aarch64"
os = { type = "linux", linux = "ubuntu", ubuntu = "24.04" }
remote = { host = "web-a.lan", user = "mikey", ssh_key = "/home/mikey/.ssh/web" }
"#,
                    ),
                ),
                (
                    "laptop".to_owned(),
                    machine(
                        r#"
hostname = "laptop"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
vm = { cpu_count = 2 }
"#,
                    ),
                ),
            ]),
            log: DEFAULT_LOG.to_owned(),
        };

        // In the order of their ids. The plan is the file's name, the
        // remote's port is the default it falls back to, and neither
        // `params`, `vm` nor the SSH key is a field.
        let expected = serde_json::json!([
            {
                "id": "laptop",
                "plan": "plan.lusid",
                "hostname": "laptop",
                "arch": "x86-64",
                "os": { "type": "linux", "linux": "debian", "debian": 13 },
                "remote": null,
            },
            {
                "id": "web",
                "plan": "plan.lusid",
                "hostname": "web-a",
                "arch": "aarch64",
                "os": { "type": "linux", "linux": "ubuntu", "ubuntu": "24.04" },
                "remote": { "user": "mikey", "host": "web-a.lan", "port": 22 },
            },
        ]);
        assert_eq!(
            serde_json::to_value(config.machines_list()).unwrap(),
            expected
        );
    }
}
