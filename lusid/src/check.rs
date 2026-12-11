//! `lusid check`: say whether a machine's plan is sound, with no machine
//! reached.
//!
//! The plan is read in this process, on this machine, as far as a parse
//! goes ([`lusid_apply::check`]). No worker is started, so no stream is
//! written and no record is kept. Nothing the plan reads comes from this
//! machine but the files it names, the project's and a `host-path` source
//! wherever its path leads: its `system` is what the machine's entry in
//! `lusid.toml` declares ([`declared_system`]).

use std::path::Path;

use serde::Serialize;

use lusid_apply::{CheckOptions, Sound};
use lusid_apply_stdio::RunError;
use lusid_machine::Machine;
use lusid_system::System;

use crate::AppError;
use crate::config::{Config, MachineConfig};
use crate::reach::project_of_a_run;
use crate::tui::{kind_word, placed};

/// What a plan of `machine` reads as `system`, in a check and in a run by
/// every way in: the `hostname`, the `arch` and the `os` its entry
/// declares, and its `user` where it declares one. An entry that declares
/// none gives a system with no user, and a plan that reads `system.user`
/// is then a mistake at the read. The entry's `remote.user` is the SSH
/// login, and stands in for nothing.
pub(crate) fn declared_system(machine: &Machine) -> System {
    System {
        hostname: machine.hostname.clone(),
        arch: machine.arch,
        os: machine.os.clone(),
        user: machine.user.clone(),
    }
}

/// What a read of the plan of `entry` is handed, in the project at `root`
/// whose secrets are in `secrets_dir`: the entry's plan file and params,
/// as `system` what the entry declares, and as `project` whether a run of
/// the entry is staged a copy of the project (`project_of_a_run`). A
/// check reads the plan with it, and so does the read of what a run
/// stages (`stage::read_beside`), which holds nothing to `project`.
pub(crate) fn check_options(
    root: &Path,
    entry: &MachineConfig,
    secrets_dir: &Path,
) -> Result<CheckOptions, serde_json::Error> {
    let MachineConfig {
        machine,
        plan,
        set: _,
        side: _,
        // A check reads the plan for no machine, and holds it to no lock.
        lock: _,
        // Nor to a list: a check reaches no machine.
        list: _,
        params,
    } = entry;
    Ok(CheckOptions {
        root_path: root.to_path_buf(),
        project: project_of_a_run(machine),
        plan_id: plan.clone(),
        params_json: params.as_ref().map(serde_json::to_string).transpose()?,
        secrets_dir: Some(secrets_dir.to_path_buf()),
        system: declared_system(machine),
    })
}

/// One machine's plan, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Checked {
    /// The machine's id in `lusid.toml`.
    pub id: String,

    /// The machine's plan file, by its name in the project.
    pub plan: String,

    /// What the plan was given as `system`.
    pub system: System,

    /// What the plan reads to, or its mistake, as a failed run's final
    /// event would hold it.
    pub result: Result<Sound, RunError>,
}

/// Check the plan of the machine `id`, whose entry is `entry`, in the
/// project of `config`.
pub(crate) async fn check_machine(
    config: &Config,
    id: String,
    entry: MachineConfig,
    secrets_dir: &Path,
) -> Result<Checked, AppError> {
    let options = check_options(config.root(), &entry, secrets_dir)?;
    let system = options.system.clone();
    let result = lusid_apply::check(options).await;
    Ok(Checked {
        id,
        plan: entry.plan.name(),
        system,
        result,
    })
}

impl Checked {
    /// The line of the plain form. A mistake is placed as a failed run's
    /// plan error is: the plan file, then the line and the column.
    pub fn line(&self) -> String {
        let Self {
            id, plan, result, ..
        } = self;
        match result {
            Ok(Sound { atoms, epochs }) => {
                format!("[sound] {id}: {plan}: {atoms} atom(s) in {epochs} epoch(s)")
            }
            Err(error) => format!(
                "[mistake] {id} ({}): {}",
                kind_word(&error.kind),
                placed(&error.kind, &error.message)
            ),
        }
    }
}

/// The JSON form of a check: whether every plan is sound, and each
/// machine in the order it was checked.
#[derive(Serialize)]
struct Report<'a> {
    sound: bool,
    machines: Vec<MachineReport<'a>>,
}

#[derive(Serialize)]
struct MachineReport<'a> {
    id: &'a str,
    plan: &'a str,
    system: &'a System,
    sound: bool,
    #[serde(flatten)]
    outcome: Outcome<'a>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum Outcome<'a> {
    Sound { atoms: usize, epochs: usize },
    Mistake { error: &'a RunError },
}

/// `checked` as the one JSON object `check --json` writes.
pub(crate) fn report_json(checked: &[Checked]) -> Result<String, serde_json::Error> {
    let machines = checked
        .iter()
        .map(|checked| MachineReport {
            id: &checked.id,
            plan: &checked.plan,
            system: &checked.system,
            sound: checked.result.is_ok(),
            outcome: match &checked.result {
                Ok(Sound { atoms, epochs }) => Outcome::Sound {
                    atoms: *atoms,
                    epochs: *epochs,
                },
                Err(error) => Outcome::Mistake { error },
            },
        })
        .collect();
    serde_json::to_string(&Report {
        sound: checked.iter().all(|checked| checked.result.is_ok()),
        machines,
    })
}
