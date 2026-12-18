use std::fmt::Display;
use std::process::ExitStatus;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError, CommandOutcome};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::systemd::{SystemdOperation, parse_unit_name},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::OsKind;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AtomKey, ChangeKind, Did, First, Left, Made, Offline, ResourceChangeTrait, ResourceType, Scope,
    Undo, UndoReach,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemdParams {
    pub name: String,
    pub enabled: Option<bool>,
    pub active: Option<bool>,
    /// `None` defaults to the system instance.
    pub user: Option<bool>,
}

impl DeclaredParams for SystemdParams {
    const MEANS: &'static str =
        "A systemd unit: whether it starts at boot, and whether it runs now.";

    const SHAPES: &'static [Shape] = &[Shape::of(
        &[Param::new(
            "name",
            Kind::String,
            "The unit's whole name, with its type's suffix, as `nginx.service`.",
        )],
        &[
            Param::new(
                "enabled",
                Kind::Boolean,
                "Whether the unit starts at boot. True where it is left out.",
            ),
            Param::new(
                "active",
                Kind::Boolean,
                "Whether the unit runs now. True where it is left out.",
            ),
            Param::new(
                "user",
                Kind::Boolean,
                "True for a unit of the user's own systemd instance. False where it is left out.",
            ),
        ],
    )];

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let name = fields.required("name", parse_unit_name)?;
        let enabled = fields.optional_bool("enabled")?;
        let active = fields.optional_bool("active")?;
        let user = fields.optional_bool("user")?;
        Ok(SystemdParams {
            name,
            enabled,
            active,
            user,
        })
    }
}

impl Display for SystemdParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            name,
            enabled,
            active,
            user,
        } = self;
        write!(
            f,
            "Systemd(name = {name}, enabled = {enabled:?}, active = {active:?}, user = {user:?})"
        )
    }
}

/// A unit held to what it is wanted to be. An item holds both aspects:
/// whether the unit starts at boot and whether it runs. The undo of a
/// unit lusid made holds only what lusid made, and wants nothing of the
/// other aspect, which is `None`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemdResource {
    pub name: String,
    pub enabled: Option<bool>,
    pub active: Option<bool>,
    /// `true` ⇒ the per-user systemd instance, `false` ⇒ the system instance.
    /// Determines whether `systemctl` runs with `--user` and without `sudo`.
    pub user: bool,
}

impl Display for SystemdResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            name,
            enabled,
            active,
            user,
        } = self;
        write!(
            f,
            "Systemd(name = {name}, enabled = {enabled:?}, active = {active:?}, user = {user})"
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemdState {
    pub enabled: bool,
    /// Whether the unit runs, and `None` where that was not read: on a
    /// machine that is not booted nothing runs and nothing can start, so
    /// the probe reads the unit files alone.
    pub active: Option<bool>,
}

impl Display for SystemdState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { enabled, active } = self;
        match active {
            Some(active) => write!(f, "Systemd(enabled = {enabled}, active = {active})"),
            None => write!(f, "Systemd(enabled = {enabled}, active = not read)"),
        }
    }
}

#[derive(Error, Debug)]
pub enum SystemdStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error("failed to parse systemctl show output: missing {field}")]
    MissingField { field: &'static str },

    #[error("unknown systemd ActiveState: {state}")]
    UnknownActiveState { state: String },

    #[error("unknown systemd UnitFileState: {state}")]
    UnknownUnitFileState { state: String },

    #[error("`{command}` gave no answer: {status}: {stderr}")]
    NoAnswer {
        command: String,
        status: ExitStatus,
        stderr: String,
    },
}

/// Desired-state delta for a systemd unit. `enable` / `active` are `Some(desired)` if a
/// transition is needed on that dimension, `None` if the current state already matches.
/// At least one field is `Some` - otherwise [`Systemd::change`] returns `None`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemdChange {
    pub name: String,
    pub enable: Option<bool>,
    pub active: Option<bool>,
    pub user: bool,
}

impl Display for SystemdChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            name,
            enable,
            active,
            user,
        } = self;
        let mut verbs: Vec<&'static str> = Vec::new();
        if let Some(enable) = enable {
            verbs.push(if *enable { "enable" } else { "disable" });
        }
        if let Some(active) = active {
            verbs.push(if *active { "start" } else { "stop" });
        }
        let scope = if *user { " --user" } else { "" };
        write!(f, "Systemd::{}({name}){scope}", verbs.join("+"))
    }
}

impl ResourceChangeTrait for SystemdChange {
    /// A systemd change is always a transition on an existing unit's
    /// enable/active dimension. There is no add/remove of the unit itself
    /// at this layer (units are created/removed by separate file resources),
    /// so every variant lands in [`ChangeKind::Modified`].
    fn kind(&self) -> ChangeKind {
        ChangeKind::Modified
    }
}

#[derive(Debug, Clone)]
pub struct Systemd;

#[async_trait]
impl ResourceType for Systemd {
    const ID: &'static str = "systemd";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = SystemdParams;
    type Resource = SystemdResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            SystemdResource {
                name: params.name,
                enabled: Some(params.enabled.unwrap_or(true)),
                active: Some(params.active.unwrap_or(true)),
                user: params.user.unwrap_or(false),
            },
        )]
    }

    /// A unit of the system's instance applies in part: whether it
    /// starts at boot is read from the unit files and set on them, and
    /// whether it runs is neither read nor changed, since nothing can
    /// start. A unit wanted running is left not started, and a unit
    /// wanted stopped wants nothing of that part: nothing runs there.
    ///
    /// A unit of a user's own instance cannot be reached: the worker is
    /// root there, and acts as no other user.
    fn offline(resource: &Self::Resource) -> Offline {
        if resource.user {
            return Offline::PlanError;
        }
        Offline::InPart {
            left: (resource.active == Some(true)).then_some(Left::Start),
        }
    }

    /// A unit is enabled and started from what the machine holds.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there, for each aspect: a unit that is disabled, and a
        // unit that is stopped. An aspect the atom wants nothing of is as
        // wanted, whatever it was.
        let aspect = |wanted: Option<bool>, was: bool| {
            Did::read(wanted.is_none_or(|wanted| wanted == was), !was)
        };
        let first = First::Unit {
            enabling: aspect(resource.enabled, state.enabled),
            starting: state.active.map(|active| aspect(resource.active, active)),
        };
        // Found is where `change` gives none, as for every type.
        debug_assert_eq!(
            Self::change(resource, state).is_none(),
            matches!(
                first,
                First::Unit {
                    enabling: Did::Found,
                    starting: None | Some(Did::Found),
                }
            )
        );
        first
    }

    /// A unit lusid made is taken back aspect by aspect: disabled where
    /// lusid made its enabling, and stopped where lusid made its starting.
    /// The undo wants nothing of an aspect lusid found or changed, so a
    /// unit lusid enabled and found running is disabled and left running.
    ///
    /// On a machine that is not booted the probe reads no running, so the
    /// undo stops nothing there, as an atom of a plan starts nothing.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        let First::Unit { enabling, starting } = made.first else {
            return Undo::Wait;
        };
        let undone = |did: Option<Did>| (did == Some(Did::Made)).then_some(false);
        let (enabled, active) = (undone(Some(enabling)), undone(starting));
        if enabled.is_none() && active.is_none() {
            return Undo::Wait;
        }
        Undo::Remove(SystemdResource {
            name: made.key.name().to_owned(),
            enabled,
            active,
            user: made.key.scope() == Scope::User,
        })
    }

    /// A unit that stops may write as it goes, and `systemctl disable`
    /// deletes links.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, &resource.name).in_scope(Scope::of_user(resource.user))
    }

    type State = SystemdState;
    type StateError = SystemdStateError;

    /// The probe starts `systemctl`. A unit that is not there is no such
    /// case: the probe answers disabled and inactive for it.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, SystemdStateError::Command(error) if error.program_not_found())
    }

    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        // On a machine that is not booted no manager answers: `systemctl
        // show` prints that it is ignored and exits 0. `is-enabled` reads
        // the unit files there, so it is the probe, and whether the unit
        // runs is not read.
        if lusid_cmd::is_told_offline() {
            let mut command = Command::new("systemctl");
            command.args(offline_probe_args(resource));
            let outcome = command.outcome().await?;
            let enabled = read_is_enabled(&command.to_string(), outcome)?;
            return Ok(SystemdState {
                enabled,
                active: None,
            });
        }

        // `systemctl show` is the stable, scriptable interface: it always exits 0 and
        // emits `Key=Value` lines. For a missing unit it still exits 0 with
        // `LoadState=not-found`, so we detect missing units from the output rather than
        // from exit status.
        //
        // System and user instances are entirely separate - `systemctl show foo` on the
        // system bus reports `not-found` for a unit that exists on the user bus, and
        // vice versa - so we must probe whichever bus the resource targets. `--user`
        // also routes the IPC over `$XDG_RUNTIME_DIR/systemd/private` so it requires
        // no privilege escalation.
        //
        // Note(cc): user-bus access depends on the invoking process inheriting
        // `XDG_RUNTIME_DIR` (and, for some unit operations, `DBUS_SESSION_BUS_ADDRESS`)
        // from an active login session. A future apply over SSH without a tty
        // session may need `loginctl enable-linger` on the target account, or an
        // explicit `XDG_RUNTIME_DIR=/run/user/<uid>` in the apply environment.
        let output = Command::new("systemctl")
            .args(probe_args(resource))
            .run()
            .await?;
        let output = String::from_utf8_lossy(&output);

        let mut load_state: Option<&str> = None;
        let mut active_state: Option<&str> = None;
        let mut unit_file_state: Option<&str> = None;
        for line in output.lines() {
            if let Some(v) = line.strip_prefix("LoadState=") {
                load_state = Some(v);
            } else if let Some(v) = line.strip_prefix("ActiveState=") {
                active_state = Some(v);
            } else if let Some(v) = line.strip_prefix("UnitFileState=") {
                unit_file_state = Some(v);
            }
        }

        let load_state =
            load_state.ok_or(SystemdStateError::MissingField { field: "LoadState" })?;
        if load_state == "not-found" {
            // An absent unit file is a valid "nothing here yet" state, not an error -
            // the same shape as apt/pacman's `NotInstalled`. State probing runs once
            // up front before any operations, so a systemd resource whose unit file
            // will be provided by an earlier epoch (e.g. `@resource/pacman` installing
            // `lightdm`) legitimately reports not-found at probe time. Represent it
            // as disabled+inactive; the later `systemctl enable|start` op then runs
            // after the unit is on disk. If the unit is still missing at operation
            // time, systemctl's own stderr surfaces through the apply.
            return Ok(SystemdState {
                enabled: false,
                active: Some(false),
            });
        }

        let active_state = active_state.ok_or(SystemdStateError::MissingField {
            field: "ActiveState",
        })?;
        let active = parse_active_state(active_state)?;

        let unit_file_state = unit_file_state.ok_or(SystemdStateError::MissingField {
            field: "UnitFileState",
        })?;
        let enabled = parse_unit_file_state(unit_file_state)?;

        Ok(SystemdState {
            enabled,
            active: Some(active),
        })
    }

    type Change = SystemdChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        let enable = resource.enabled.filter(|enabled| *enabled != state.enabled);
        // A state that was not read asks for no change: nothing can start
        // or stop on a machine that is not booted.
        let active = resource
            .active
            .filter(|active| state.active.is_some_and(|was| was != *active));
        if enable.is_none() && active.is_none() {
            return None;
        }
        Some(SystemdChange {
            name: resource.name.clone(),
            enable,
            active,
            user: resource.user,
        })
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let SystemdChange {
            name,
            enable,
            active,
            user,
        } = change;
        let mut ops: Vec<CausalityTree<Operation>> = Vec::new();
        if let Some(enable) = enable {
            let op = if enable {
                SystemdOperation::Enable {
                    name: name.clone(),
                    user,
                }
            } else {
                SystemdOperation::Disable {
                    name: name.clone(),
                    user,
                }
            };
            ops.push(CausalityTree::leaf(
                CausalityMeta::default(),
                Operation::Systemd(op),
            ));
        }
        if let Some(active) = active {
            let op = if active {
                SystemdOperation::Start { name, user }
            } else {
                SystemdOperation::Stop { name, user }
            };
            ops.push(CausalityTree::leaf(
                CausalityMeta::default(),
                Operation::Systemd(op),
            ));
        }
        ops
    }
}

/// The arguments `systemctl` is handed for a unit's probe. `--` stands before
/// the unit's name, so a name that starts with `-`, as the root mount's
/// `-.mount`, is read as a name and never as an option.
fn probe_args(resource: &SystemdResource) -> Vec<&str> {
    let mut args = Vec::new();
    if resource.user {
        args.push("--user");
    }
    args.extend([
        "show",
        "--property=LoadState,ActiveState,UnitFileState",
        "--",
        &resource.name,
    ]);
    args
}

/// The arguments `systemctl` is handed for a unit's probe on a machine that
/// is not booted, where the unit is the system's: `is-enabled` reads the
/// unit files, with no `--root=`, since the worker is inside the root.
fn offline_probe_args(resource: &SystemdResource) -> [&str; 3] {
    debug_assert!(
        !resource.user,
        "a user's unit is a plan error offline, so it is never probed there"
    );
    ["is-enabled", "--", &resource.name]
}

/// Whether a unit starts at boot, as `systemctl is-enabled` answered for
/// it: a pure function of what `command` printed and how it exited.
///
/// The answer is the word on the first line of its stdout. The exit code
/// says no more than the word does: `systemctl` exits 0 for `enabled` and
/// `static`, 1 for `disabled` and `masked`, and 4 for `not-found`. So a
/// word is read whatever the code, and only an exit with no word is a
/// failed probe. `not-found` is a unit with no unit file, which is not
/// enabled, as on a live machine. Every other word is a `UnitFileState`,
/// read as the live probe reads it ([`parse_unit_file_state`]), and a word
/// that function does not know, `bad` among them, is a failed probe.
fn read_is_enabled(command: &str, outcome: CommandOutcome) -> Result<bool, SystemdStateError> {
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    match stdout.lines().next().map(str::trim) {
        None | Some("") => Err(SystemdStateError::NoAnswer {
            command: command.to_owned(),
            status: outcome.status,
            stderr: String::from_utf8_lossy(&outcome.stderr).trim().to_owned(),
        }),
        Some("not-found") => Ok(false),
        Some(word) => parse_unit_file_state(word),
    }
}

/// Map systemd's `ActiveState` string to a boolean "is running" view.
///
/// Transitional states (`activating`, `reloading`) are treated as `active` to avoid
/// thrashing a service mid-transition. `failed` maps to `inactive` so that a user who
/// declared `active: true` still gets a `start` attempt - if the unit keeps failing,
/// the apply surfaces systemctl's stderr.
fn parse_active_state(state: &str) -> Result<bool, SystemdStateError> {
    match state {
        "active" | "reloading" | "activating" => Ok(true),
        "inactive" | "deactivating" | "failed" => Ok(false),
        other => Err(SystemdStateError::UnknownActiveState {
            state: other.to_string(),
        }),
    }
}

/// Map systemd's `UnitFileState` string to a boolean "is enabled at boot" view.
///
/// `static`, `alias`, `indirect`, `linked*`, `generated`, and `transient` all report
/// as enabled because their presence is authoritative - `systemctl enable` is a no-op
/// on these and `disable` refuses. `masked` reports as disabled (masking blocks
/// activation entirely, which is stricter than disable). Empty `UnitFileState` is
/// common for runtime-only units that have no install hook; treat as disabled.
fn parse_unit_file_state(state: &str) -> Result<bool, SystemdStateError> {
    match state {
        "enabled" | "enabled-runtime" | "static" | "alias" | "indirect" | "linked"
        | "linked-runtime" | "generated" | "transient" => Ok(true),
        "disabled" | "masked" | "masked-runtime" | "" => Ok(false),
        other => Err(SystemdStateError::UnknownUnitFileState {
            state: other.to_string(),
        }),
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    /// The system's units and those of a user's own instance are two sets,
    /// so one name in each is two keys. The name is taken as it is written.
    #[test]
    fn a_systemd_atom_s_key_is_the_unit_s_name_in_its_instance() {
        let unit = |name: &str, user| SystemdParams {
            name: name.into(),
            enabled: None,
            active: Some(false),
            user,
        };
        assert_eq!(
            written_keys::<Systemd>(unit("nginx.service", None)),
            ["systemd:nginx.service"]
        );
        assert_eq!(
            written_keys::<Systemd>(unit("nginx.service", Some(false))),
            ["systemd:nginx.service"]
        );
        assert_eq!(
            written_keys::<Systemd>(unit("syncthing.service", Some(true))),
            ["systemd@user:syncthing.service"]
        );
    }

    #[test]
    fn two_systemd_atoms_of_one_key_agree_on_enabled_and_on_active() {
        let unit = |enabled, active| {
            ResourceParams::Systemd(SystemdParams {
                name: "nginx.service".into(),
                enabled,
                active,
                user: None,
            })
        };
        let key = "systemd:nginx.service";
        assert_eq!(
            agreement(unit(Some(true), Some(true)), unit(Some(true), Some(true))),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(unit(Some(true), Some(true)), unit(Some(false), Some(true))),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(unit(Some(true), Some(true)), unit(Some(true), Some(false))),
            [format!("{key} differs")]
        );
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    /// A name that starts with `-`, as the root mount's `-.mount`, is read
    /// by `systemctl` as an option unless `--` stands before it.
    #[test]
    fn the_probe_hands_systemctl_its_unit_s_name_after_a_double_dash() {
        let unit = |user| SystemdResource {
            name: "-.mount".into(),
            enabled: Some(true),
            active: Some(true),
            user,
        };
        let show = [
            "show",
            "--property=LoadState,ActiveState,UnitFileState",
            "--",
            "-.mount",
        ];
        assert_eq!(probe_args(&unit(false)), show);
        assert_eq!(probe_args(&unit(true)), [&["--user"][..], &show].concat());
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_systemd_atom_cannot_be_probed_yet_where_systemctl_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Systemd::cannot_probe_yet(&error.into()))
            .await;
    }

    fn unit(active: bool, user: Option<bool>) -> SystemdParams {
        SystemdParams {
            name: "nginx.service".into(),
            enabled: Some(true),
            active: Some(active),
            user,
        }
    }

    #[test]
    fn a_systemd_atom_applies_in_part_offline_and_a_unit_wanted_running_is_left_not_started() {
        assert_eq!(
            crate::key::offline_answers::<Systemd>(unit(true, None)),
            [Offline::InPart {
                left: Some(Left::Start)
            }]
        );
        assert_eq!(
            crate::key::offline_answers::<Systemd>(unit(false, None)),
            [Offline::InPart { left: None }]
        );
    }

    #[test]
    fn a_systemd_atom_fetches_nothing() {
        assert_eq!(
            crate::key::fetch_answers::<Systemd>(unit(true, None)),
            [crate::Fetch::Nothing]
        );
    }

    #[test]
    fn a_unit_of_a_user_s_own_instance_is_a_plan_error_offline() {
        for active in [true, false] {
            assert_eq!(
                crate::key::offline_answers::<Systemd>(unit(active, Some(true))),
                [Offline::PlanError]
            );
        }
    }
}

#[cfg(test)]
mod offline_probe_tests {
    use std::os::unix::process::ExitStatusExt;

    use super::*;

    fn nginx(enabled: bool, active: bool) -> SystemdResource {
        SystemdResource {
            name: "nginx.service".into(),
            enabled: Some(enabled),
            active: Some(active),
            user: false,
        }
    }

    /// What the probe makes of `stdout` where `systemctl` exited with
    /// `code`.
    fn read(stdout: &str, code: i32) -> Result<bool, SystemdStateError> {
        let outcome = CommandOutcome {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.as_bytes().to_vec(),
            stderr: b"Failed to connect".to_vec(),
        };
        read_is_enabled("systemctl is-enabled -- nginx.service", outcome)
    }

    /// The code beside each word is the one systemd 257 exits with for it.
    #[test]
    fn is_enabled_s_answer_enabled_is_a_unit_that_starts_at_boot() {
        assert!(read("enabled\n", 0).unwrap());
    }

    #[test]
    fn is_enabled_s_answer_disabled_is_a_unit_that_does_not_start_at_boot() {
        assert!(!read("disabled\n", 1).unwrap());
    }

    #[test]
    fn is_enabled_s_answer_not_found_is_a_unit_that_does_not_start_at_boot() {
        assert!(!read("not-found\n", 4).unwrap());
    }

    #[test]
    fn is_enabled_s_answer_static_is_a_unit_that_starts_at_boot() {
        assert!(read("static\n", 0).unwrap());
    }

    #[test]
    fn is_enabled_s_answers_masked_are_a_unit_that_does_not_start_at_boot() {
        for word in ["masked", "masked-runtime"] {
            assert!(!read(&format!("{word}\n"), 1).unwrap(), "{word}");
        }
    }

    #[test]
    fn is_enabled_s_other_answers_of_a_unit_file_that_is_in_force_are_a_unit_that_starts_at_boot() {
        for (word, code) in [
            ("enabled-runtime", 0),
            ("alias", 0),
            ("indirect", 0),
            ("generated", 0),
            ("transient", 0),
            ("linked", 1),
            ("linked-runtime", 1),
        ] {
            assert!(read(&format!("{word}\n"), code).unwrap(), "{word}");
        }
    }

    #[test]
    fn is_enabled_s_answer_bad_and_a_word_it_does_not_know_are_a_failed_probe() {
        for word in ["bad", "enabled-somehow"] {
            match read(&format!("{word}\n"), 1) {
                Err(SystemdStateError::UnknownUnitFileState { state }) => assert_eq!(state, word),
                other => panic!("expected UnknownUnitFileState for {word}, got {other:?}"),
            }
        }
    }

    /// The word is the answer, so an exit with none is no answer, whatever
    /// its code: 0 too, as `systemctl show` exits where it is ignored.
    #[test]
    fn is_enabled_with_no_word_is_a_failed_probe_that_holds_its_exit_and_its_stderr() {
        for (stdout, code) in [("", 1), ("", 0), ("\n", 1)] {
            match read(stdout, code) {
                Err(SystemdStateError::NoAnswer {
                    command,
                    status,
                    stderr,
                }) => {
                    assert_eq!(command, "systemctl is-enabled -- nginx.service");
                    assert_eq!(status.code(), Some(code));
                    assert_eq!(stderr, "Failed to connect");
                }
                other => panic!("expected NoAnswer for {stdout:?}, got {other:?}"),
            }
        }
    }

    /// `--` stands before the name, as in the live probe, and no `--root=`
    /// is given: the worker is inside the root.
    #[test]
    fn the_offline_probe_asks_is_enabled_of_the_unit_s_name_after_a_double_dash() {
        assert_eq!(
            offline_probe_args(&nginx(true, true)),
            ["is-enabled", "--", "nginx.service"]
        );
    }

    #[test]
    fn a_unit_whose_running_was_not_read_gets_its_enabling_changed_and_no_start_or_stop() {
        let read = |enabled| SystemdState {
            enabled,
            active: None,
        };
        for active in [true, false] {
            assert!(Systemd::change(&nginx(true, active), &read(true)).is_none());
            let change = Systemd::change(&nginx(true, active), &read(false)).unwrap();
            assert_eq!((change.enable, change.active), (Some(true), None));
            let operations: Vec<String> = crate::key::leaves(Systemd::operations(change))
                .iter()
                .map(Operation::to_string)
                .collect();
            assert_eq!(operations, ["Systemd::Enable(nginx.service)"]);
        }
    }

    /// The probe of a worker that was not told it is offline: it asks
    /// `show`, and reads whether the unit runs.
    #[test]
    fn a_unit_whose_running_was_read_is_started_and_stopped_as_wanted() {
        let read = |active| SystemdState {
            enabled: true,
            active: Some(active),
        };
        assert!(Systemd::change(&nginx(true, true), &read(true)).is_none());
        let start = Systemd::change(&nginx(true, true), &read(false)).unwrap();
        assert_eq!((start.enable, start.active), (None, Some(true)));
        let stop = Systemd::change(&nginx(true, false), &read(true)).unwrap();
        assert_eq!((stop.enable, stop.active), (None, Some(false)));
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;

    fn unit(enabled: bool, active: bool) -> SystemdResource {
        SystemdResource {
            name: "nginx.service".into(),
            enabled: Some(enabled),
            active: Some(active),
            user: false,
        }
    }

    fn was(enabled: bool, active: Option<bool>) -> SystemdState {
        SystemdState { enabled, active }
    }

    #[test]
    fn a_unit_disabled_and_stopped_reads_both_aspects_as_made() {
        assert_eq!(
            Systemd::first(&unit(true, true), &was(false, Some(false))),
            First::Unit {
                enabling: Did::Made,
                starting: Some(Did::Made),
            }
        );
    }

    #[test]
    fn a_unit_whose_active_was_not_read_gives_a_reading_of_its_enabling_alone() {
        assert_eq!(
            Systemd::first(&unit(true, true), &was(false, None)),
            First::Unit {
                enabling: Did::Made,
                starting: None,
            }
        );
        assert_eq!(
            Systemd::first(&unit(true, true), &was(true, None)),
            First::Unit {
                enabling: Did::Found,
                starting: None,
            }
        );
    }

    #[test]
    fn each_aspect_of_a_unit_is_read_alone() {
        assert_eq!(
            Systemd::first(&unit(true, true), &was(true, Some(false))),
            First::Unit {
                enabling: Did::Found,
                starting: Some(Did::Made),
            }
        );
        assert_eq!(
            Systemd::first(&unit(true, true), &was(false, Some(true))),
            First::Unit {
                enabling: Did::Made,
                starting: Some(Did::Found),
            }
        );
    }

    /// An aspect that is wanted off is never made: disabling a unit that
    /// was enabled, and stopping one that ran, each change what was there.
    #[test]
    fn a_unit_wanted_disabled_and_stopped_reads_as_changed_where_it_was_on_and_as_found_where_off()
    {
        assert_eq!(
            Systemd::first(&unit(false, false), &was(true, Some(true))),
            First::Unit {
                enabling: Did::Changed,
                starting: Some(Did::Changed),
            }
        );
        assert_eq!(
            Systemd::first(&unit(false, false), &was(false, Some(false))),
            First::Unit {
                enabling: Did::Found,
                starting: Some(Did::Found),
            }
        );
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;

    fn undo_of(key: &AtomKey, enabling: Did, starting: Option<Did>) -> Undo<SystemdResource> {
        Systemd::undo(&Made {
            key,
            sudo: false,
            first: First::Unit { enabling, starting },
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    /// The operations the undo lowers to, where its probe found the unit
    /// enabled and, where it read it, running.
    fn undone(undo: &SystemdResource, active: Option<bool>) -> Vec<String> {
        let found = SystemdState {
            enabled: true,
            active,
        };
        let Some(change) = Systemd::change(undo, &found) else {
            return Vec::new();
        };
        crate::key::leaves(Systemd::operations(change))
            .iter()
            .map(Operation::to_string)
            .collect()
    }

    /// Each aspect lusid made is taken back, and no other: a unit lusid
    /// enabled is disabled, one lusid started is stopped, and the undo
    /// wants nothing of an aspect lusid found, so it starts or enables
    /// nothing either.
    #[test]
    fn a_dropped_unit_whose_enabling_lusid_made_gives_a_disable_one_whose_starting_lusid_made_gives_a_stop_and_one_lusid_found_gives_neither()
     {
        let key = AtomKey::new("systemd", "nginx.service");
        let undo = |enabling, starting| match undo_of(&key, enabling, starting) {
            Undo::Remove(undo) => undo,
            other => panic!("a unit lusid made has an undo, got {other:?}"),
        };

        let enabling = undo(Did::Made, Some(Did::Found));
        assert_eq!(Systemd::key(&enabling, &""), key);
        assert_eq!((enabling.enabled, enabling.active), (Some(false), None));
        assert_eq!(
            undone(&enabling, Some(true)),
            ["Systemd::Disable(nginx.service)"]
        );

        let starting = undo(Did::Found, Some(Did::Made));
        assert_eq!((starting.enabled, starting.active), (None, Some(false)));
        assert_eq!(
            undone(&starting, Some(true)),
            ["Systemd::Stop(nginx.service)"]
        );

        let both = undo(Did::Made, Some(Did::Made));
        assert_eq!(
            undone(&both, Some(true)),
            [
                "Systemd::Disable(nginx.service)",
                "Systemd::Stop(nginx.service)"
            ]
        );

        // A unit already off has nothing to undo.
        let off = SystemdState {
            enabled: false,
            active: Some(false),
        };
        assert!(Systemd::change(&both, &off).is_none());

        for (enabling, starting) in [
            (Did::Found, Some(Did::Found)),
            (Did::Changed, Some(Did::Changed)),
            (Did::Found, None),
        ] {
            assert_eq!(undo_of(&key, enabling, starting), Undo::Wait);
        }
    }

    /// A unit of a user's own instance is undone in that instance.
    #[test]
    fn the_undo_of_a_user_s_unit_is_in_the_user_s_instance() {
        let key = AtomKey::new("systemd", "syncthing.service").in_scope(Scope::User);
        let Undo::Remove(undo) = undo_of(&key, Did::Made, Some(Did::Made)) else {
            panic!("a unit lusid made has an undo");
        };
        assert!(undo.user);
        assert_eq!(Systemd::key(&undo, &""), key);
        assert_eq!(
            undone(&undo, Some(true)),
            [
                "Systemd::Disable(syncthing.service) --user",
                "Systemd::Stop(syncthing.service) --user"
            ]
        );
    }

    /// Offline the probe reads no running, so a unit lusid started is not
    /// stopped there, and the undo is left nothing a machine that is not
    /// booted cannot give: it wants no unit to start.
    #[test]
    fn offline_a_dropped_unit_gives_no_stop() {
        let key = AtomKey::new("systemd", "nginx.service");
        let Undo::Remove(undo) = undo_of(&key, Did::Made, Some(Did::Made)) else {
            panic!("a unit lusid made has an undo");
        };
        assert_eq!(undone(&undo, None), ["Systemd::Disable(nginx.service)"]);
        assert_eq!(Systemd::offline(&undo), Offline::InPart { left: None });

        let Undo::Remove(started) = undo_of(&key, Did::Found, Some(Did::Made)) else {
            panic!("a unit lusid started has an undo");
        };
        assert!(undone(&started, None).is_empty());
    }
}
