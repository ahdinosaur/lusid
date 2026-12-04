//! `lusid.toml` deserialization. Splits into an on-disk `ConfigToml`
//! (deserialized straight from TOML) and an in-memory [`Config`] where plan
//! paths have been resolved to absolute, CLI/env overrides have been
//! applied, and defaults filled in.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::fs::read_to_string;
use toml::Value;

use lusid_machine::Machine;
use lusid_system::{Arch, Hostname, Os};

use crate::Cli;

/// The log level where neither `--log`, `LUSID_LOG` nor `lusid.toml` gives
/// one.
pub const DEFAULT_LOG: &str = "error";

#[derive(Error, Debug)]
pub enum ConfigError {
    #[error("lusid config not found at: {path}")]
    ConfigNotFound { path: PathBuf },

    #[error("local machine not found: {hostname}")]
    LocalMachineNotFound { hostname: Hostname },

    #[error("machine id not found: {machine_id}")]
    MachineIdNotFound { machine_id: String },

    /// A run on this machine was asked for a machine that is another one.
    #[error(
        "machine {machine_id:?} is not this machine: \
         its hostname is {hostname}, and this machine's is {this_hostname}"
    )]
    NotThisMachine {
        machine_id: String,
        hostname: Hostname,
        this_hostname: Hostname,
    },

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

    #[error("failed to resolve plan path: {base_path} + {plan_path}")]
    ResolvingPlanPath {
        base_path: PathBuf,
        plan_path: PathBuf,
    },
}

#[derive(Debug, Clone, Deserialize)]
struct ConfigToml {
    #[serde(default)]
    pub machines: BTreeMap<String, MachineConfigToml>,
    pub log: Option<String>,
}

/// Resolved configuration. `path` is the absolute config file location
/// (used to derive `root()`, the plan-resolution base). `machines` map is
/// keyed by the TOML section name.
#[derive(Debug, Clone)]
pub struct Config {
    pub path: PathBuf,
    pub machines: BTreeMap<String, MachineConfig>,
    pub log: String,
}

#[derive(Debug, Clone, Deserialize)]
struct MachineConfigToml {
    #[serde(flatten)]
    pub machine: Machine,
    pub plan: PathBuf,
    pub params: Option<Value>,
}

/// Per-machine entry. `plan` is already resolved to an absolute path (see
/// [`Config::resolve_plan_path`]); `params` is a raw TOML value that will
/// be converted to JSON and handed to `lusid-apply --params`.
#[derive(Debug, Clone)]
pub struct MachineConfig {
    pub machine: Machine,
    pub plan: PathBuf,
    pub params: Option<Value>,
}

/// One machine as `machines list` reports it: a row of its table, and an
/// object of its `--json` array.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedMachine {
    /// The machine's name in `lusid.toml`, its `[machines.<id>]`.
    pub id: String,
    pub plan: PathBuf,
    pub hostname: Hostname,
    pub arch: Arch,
    /// In the shape `lusid.toml` gives it, `{ type = "linux", ... }`.
    pub os: Os,
    pub remote: Option<ListedRemote>,
}

/// Where `remote apply` reaches a machine, with the defaults it falls back
/// to filled in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListedRemote {
    pub user: String,
    pub host: String,
    pub port: u16,
}

impl Config {
    pub async fn load(path: &Path, cli: &Cli) -> Result<Self, ConfigError> {
        let path = Self::file_path(path).map_err(|source| ConfigError::Absolute {
            path: path.to_owned(),
            source,
        })?;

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

    /// Look up the machine whose hostname matches the host we're running on.
    /// Used by `local apply` - the user doesn't specify which machine to
    /// apply, we infer it. Errors if no configured machine matches.
    pub fn local_machine(&self) -> Result<MachineConfig, ConfigError> {
        let hostname = Hostname::get().map_err(ConfigError::GetHostname)?;
        self.machines
            .values()
            .find(|cfg| cfg.machine.hostname == hostname)
            .ok_or(ConfigError::LocalMachineNotFound { hostname })
            .cloned()
    }

    /// The machine `machine_id` names, where it is the host we're running
    /// on, by its hostname. For a caller that names the machine it means
    /// to run on this host, where `local apply` infers it.
    pub fn this_machine(&self, machine_id: &str) -> Result<MachineConfig, ConfigError> {
        let config = self.get_machine(machine_id)?;
        let this_hostname = Hostname::get().map_err(ConfigError::GetHostname)?;
        if config.machine.hostname != this_hostname {
            return Err(ConfigError::NotThisMachine {
                machine_id: machine_id.to_owned(),
                hostname: config.machine.hostname,
                this_hostname,
            });
        }
        Ok(config)
    }

    /// Every machine of the config, in the order of their ids.
    pub fn machines_list(&self) -> Vec<ListedMachine> {
        self.machines
            .iter()
            .map(|(id, config)| {
                let MachineConfig {
                    machine,
                    plan,
                    params: _,
                } = config;
                let Machine {
                    hostname,
                    arch,
                    os,
                    vm: _,
                    remote,
                } = machine;
                ListedMachine {
                    id: id.clone(),
                    plan: plan.clone(),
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

    /// The config file's absolute path. Callers may pass the directory
    /// that holds `lusid.toml` or the file itself, either one relative.
    /// The path is absolute so that its parent, `root()`, is a directory:
    /// a bare file name's parent is the empty path.
    fn file_path(path: &Path) -> io::Result<PathBuf> {
        let path = std::path::absolute(path)?;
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
        plan_path: &Path,
    ) -> Result<BTreeMap<String, MachineConfig>, ConfigError> {
        machines
            .into_iter()
            .map(|(name, config)| {
                let MachineConfigToml {
                    machine,
                    plan,
                    params,
                } = config;
                Ok((
                    name,
                    MachineConfig {
                        machine,
                        plan: Self::resolve_plan_path(plan_path, &plan)?,
                        params,
                    },
                ))
            })
            .collect::<Result<_, _>>()
    }

    fn resolve_plan_path(base_path: &Path, plan_path: &Path) -> Result<PathBuf, ConfigError> {
        let path = if plan_path.is_absolute() {
            plan_path.to_path_buf()
        } else {
            base_path
                .parent()
                .map(|parent| parent.join(plan_path))
                .ok_or_else(|| ConfigError::ResolvingPlanPath {
                    base_path: base_path.to_owned(),
                    plan_path: plan_path.to_owned(),
                })?
        };
        // Drops each `.` but keeps each `..`, since where a `..` leads
        // depends on the symlinks before it.
        Ok(path.components().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bare_file_name_is_read_in_the_current_directory() {
        // The parent of a bare file name is the empty path, which is no
        // project root: `dev apply` would pass `--root` an empty value.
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
    fn a_plan_path_is_resolved_without_its_dot_components() {
        // `Path` equality skips a `.`, but its string, which a program reads
        // in `machines list --json` and in a plan error's file, does not.
        let config = Path::new("/project/lusid.toml");
        let resolved = |plan: &str| {
            Config::resolve_plan_path(config, Path::new(plan))
                .unwrap()
                .into_os_string()
        };
        assert_eq!(resolved("./plan.lusid"), "/project/plan.lusid");
        assert_eq!(resolved("./plans/./web.lusid"), "/project/plans/web.lusid");
        assert_eq!(resolved("/elsewhere/./web.lusid"), "/elsewhere/web.lusid");
        assert_eq!(
            resolved("../shared/web.lusid"),
            "/project/../shared/web.lusid"
        );
    }

    #[test]
    fn machines_list_holds_each_machine_with_its_remote_or_null() {
        let machine = |toml: &str| MachineConfig {
            machine: toml::from_str(toml).unwrap(),
            plan: PathBuf::from("/project/plan.lusid"),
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

        // In the order of their ids. The remote's port is the default it
        // falls back to, and neither `params`, `vm` nor the SSH key is a
        // field.
        let expected = serde_json::json!([
            {
                "id": "laptop",
                "plan": "/project/plan.lusid",
                "hostname": "laptop",
                "arch": "x86-64",
                "os": { "type": "linux", "linux": "debian", "debian": 13 },
                "remote": null,
            },
            {
                "id": "web",
                "plan": "/project/plan.lusid",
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
