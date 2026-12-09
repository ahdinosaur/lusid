use async_trait::async_trait;
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_params::{ParamsContext, ParseError, ParseParams, StructFields, parse_string};
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, fmt::Display, pin::Pin};
use thiserror::Error;
use tokio::process::{ChildStderr, ChildStdout};
use tracing::info;

use crate::spawn::spawn_checked;
use crate::{Offline, OperationType};

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SystemdOperation {
    Enable { name: String, user: bool },
    Disable { name: String, user: bool },
    Start { name: String, user: bool },
    Stop { name: String, user: bool },
    Restart { name: String, user: bool },
    Reload { name: String, user: bool },
}

impl SystemdOperation {
    /// Whether `systemctl` runs under `sudo`: the system instance, and
    /// never the user's own.
    pub fn under_sudo(&self) -> bool {
        !self.parts().2
    }
}

impl Display for SystemdOperation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (verb, name, user) = match self {
            SystemdOperation::Enable { name, user } => ("Enable", name, user),
            SystemdOperation::Disable { name, user } => ("Disable", name, user),
            SystemdOperation::Start { name, user } => ("Start", name, user),
            SystemdOperation::Stop { name, user } => ("Stop", name, user),
            SystemdOperation::Restart { name, user } => ("Restart", name, user),
            SystemdOperation::Reload { name, user } => ("Reload", name, user),
        };
        let scope = if *user { " --user" } else { "" };
        write!(f, "Systemd::{verb}({name}){scope}")
    }
}

/// The suffix of each unit type, as systemd.unit(5) of systemd 257 lists
/// them. A unit's whole name ends in one.
const UNIT_TYPES: [&str; 11] = [
    ".service",
    ".socket",
    ".device",
    ".mount",
    ".automount",
    ".swap",
    ".target",
    ".path",
    ".timer",
    ".slice",
    ".scope",
];

/// Whether a character may stand in a unit's name before its type's suffix:
/// the seven kinds systemd.unit(5) gives a unit name prefix, and the `@` of a
/// template and its instance.
fn is_unit_name_character(character: char) -> bool {
    character.is_ascii_alphanumeric() || matches!(character, ':' | '-' | '_' | '.' | '\\' | '@')
}

/// Parse a unit's name, which must be its whole name: one or more of a unit
/// name's characters, then a unit type's suffix, as `nginx.service`.
///
/// `systemctl` completes a name with no suffix, with one that depends on the
/// command, so `nginx` is a second spelling of a unit and is refused, never
/// completed. It reads `*`, `?` and `[` as a pattern and escapes or rewrites
/// some other characters, so a name that holds one could be a second
/// spelling too, and is refused. Nothing is escaped or rewritten here. Where
/// an `@` stands and how long a name is are left to `systemctl`.
pub fn parse_unit_name(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span();
    let name = parse_string(value)?;
    let suffix = UNIT_TYPES.iter().find(|suffix| name.ends_with(*suffix));
    let before = match suffix {
        Some(suffix) => &name[..name.len() - suffix.len()],
        None => name.as_str(),
    };
    // A name with a stray character is told of it first, since the name it
    // would be told to write with `.service` would be no unit's either.
    if let Some(character) = before.chars().find(|c| !is_unit_name_character(*c)) {
        return Err(Spanned::new(
            ParseError::UnitNameCharacter {
                value: name,
                character,
            },
            span,
        ));
    }
    if before.is_empty() {
        return Err(Spanned::new(
            ParseError::UnitNameEmpty { value: name },
            span,
        ));
    }
    if suffix.is_none() {
        return Err(Spanned::new(
            ParseError::UnitNameWithoutType { value: name },
            span,
        ));
    }
    Ok(name)
}

impl ParseParams for SystemdOperation {
    fn parse_params(
        value: Spanned<Value>,
        ctx: &ParamsContext,
    ) -> Result<Self, Spanned<ParseError>> {
        let mut fields = StructFields::new(value, ctx)?;
        let action = fields.take_discriminator(
            "action",
            &["enable", "disable", "start", "stop", "restart", "reload"],
        )?;
        let name = fields.required("name", parse_unit_name)?;
        let user = fields.optional_bool("user")?.unwrap_or(false);
        fields.finish()?;
        Ok(match action {
            "enable" => SystemdOperation::Enable { name, user },
            "disable" => SystemdOperation::Disable { name, user },
            "start" => SystemdOperation::Start { name, user },
            "stop" => SystemdOperation::Stop { name, user },
            "restart" => SystemdOperation::Restart { name, user },
            "reload" => SystemdOperation::Reload { name, user },
            _ => unreachable!(),
        })
    }
}

impl SystemdOperation {
    fn parts(&self) -> (&'static str, &str, bool) {
        match self {
            SystemdOperation::Enable { name, user } => ("enable", name, *user),
            SystemdOperation::Disable { name, user } => ("disable", name, *user),
            SystemdOperation::Start { name, user } => ("start", name, *user),
            SystemdOperation::Stop { name, user } => ("stop", name, *user),
            SystemdOperation::Restart { name, user } => ("restart", name, *user),
            SystemdOperation::Reload { name, user } => ("reload", name, *user),
        }
    }

    /// The arguments `systemctl` is handed for this operation. `--` stands
    /// before the unit's name, so a name that starts with `-`, as the root
    /// mount's `-.mount`, is read as a name and never as an option.
    fn systemctl_args(&self) -> Vec<&str> {
        let (verb, name, user) = self.parts();
        let mut args = Vec::new();
        if user {
            args.push("--user");
        }
        // `--no-ask-password` is kept for both buses: on the system bus it prevents
        // sudo/polkit from blocking on a tty prompt; on the user bus it's a no-op
        // because the per-user systemd instance never asks for a password.
        args.extend(["--no-ask-password", verb, "--", name]);
        args
    }
}

#[derive(Error, Debug)]
pub enum SystemdApplyError {
    #[error(transparent)]
    Command(#[from] CommandError),
}

#[derive(Debug, Clone)]
pub struct Systemd;

#[async_trait]
impl OperationType for Systemd {
    type Operation = SystemdOperation;

    /// Enabling and disabling act on the unit files, so they run as on a
    /// live machine. The other four act on a running unit, and nothing
    /// runs where no machine is booted: under `SYSTEMD_OFFLINE=1`
    /// `systemctl` would exit 0 for each and do nothing, so none is
    /// started and read as done, for the system's unit or a user's. The
    /// unit files of a user's own instance cannot be reached: the worker
    /// is root there, and acts as no other user.
    fn offline(operation: &Self::Operation) -> Offline {
        match operation {
            SystemdOperation::Enable { user: true, .. }
            | SystemdOperation::Disable { user: true, .. } => Offline::PlanError,
            SystemdOperation::Enable { .. } | SystemdOperation::Disable { .. } => Offline::AsLive,
            SystemdOperation::Start { .. }
            | SystemdOperation::Stop { .. }
            | SystemdOperation::Restart { .. }
            | SystemdOperation::Reload { .. } => Offline::NothingToDo,
        }
    }

    // Dedup identical `(verb, name, user)` ops within an epoch. This is the
    // mechanism by which N inline `on_change: @operation/systemd { action: ... }`
    // ops fanning out from sibling resources collapse to a single invocation
    // (the canonical case: ten config files all reloading nginx → one reload).
    // Safe because enable/disable/start/stop/restart/reload are all idempotent
    // for a given unit within a single apply. Cross-epoch dedup is deliberately
    // not handled here - see AGENTS.md "Install hooks" limitations.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        let mut seen = HashSet::new();
        let mut out = Vec::with_capacity(operations.len());
        for op in operations {
            if seen.insert(op.clone()) {
                out.push(op);
            }
        }
        out
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = SystemdApplyError;
    type ApplyStdout = ChildStdout;
    type ApplyStderr = ChildStderr;

    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        let (verb, name, user) = operation.parts();
        info!(user, "[systemd] {verb}: {name}");

        let mut cmd = Command::new("systemctl");
        cmd.args(operation.systemctl_args());

        // User-instance commands talk to `$XDG_RUNTIME_DIR/systemd/private` as the
        // invoking user - wrapping in `sudo` would target root's user instance (or
        // fail entirely without a session bus), which is the opposite of what we want.
        if !user {
            cmd = cmd.sudo();
        }

        spawn_checked(cmd).await
    }
}

#[cfg(test)]
mod tests {
    use rimu::{SourceId, Span};

    use super::*;

    fn parsed_unit_name(name: &str) -> Result<String, Spanned<ParseError>> {
        let span = Span::new(SourceId::from("plan.lusid".to_string()), 3, 9);
        parse_unit_name(Spanned::new(Value::String(name.into()), span))
    }

    #[test]
    fn a_unit_s_whole_name_of_each_type_passes() {
        for name in [
            "nginx.service",
            "getty@tty1.service",
            "sshd.socket",
            "dev-sda1.device",
            "home.mount",
            "proc-sys-fs-binfmt_misc.automount",
            "dev-zram0.swap",
            "multi-user.target",
            "cups.path",
            "fstrim.timer",
            "user-1000.slice",
            "session-2.scope",
        ] {
            assert_eq!(parsed_unit_name(name).ok().as_deref(), Some(name));
        }
    }

    #[test]
    fn a_unit_name_that_ends_in_no_unit_type_is_refused_at_its_place() {
        for name in ["nginx", "nginx.conf", "getty@tty1", "nginx.service.d"] {
            let error = parsed_unit_name(name).expect_err("no unit type ends the name");
            assert_eq!(error.span().range(), 3..9, "{name}");
            match error.inner() {
                ParseError::UnitNameWithoutType { value } => assert_eq!(value, name),
                error => panic!("expected UnitNameWithoutType, got {error:?}"),
            }
        }
        let error = parsed_unit_name("nginx").expect_err("no unit type ends the name");
        assert!(
            error.inner().to_string().contains(r#"as "nginx.service""#),
            "{}",
            error.inner()
        );
    }

    #[test]
    fn a_unit_name_of_every_allowed_kind_of_character_passes() {
        for name in [r"A:b_c.d\x2de@f1.service", "Z9.mount", "a.service.service"] {
            assert_eq!(parsed_unit_name(name).ok().as_deref(), Some(name));
        }
    }

    /// `systemctl` reads `ss*.service` as a pattern, escapes the space of
    /// `a b.service` and makes `home.mount.mount` of `/home.mount`, so each
    /// would be a second spelling of a unit that is there or of none.
    #[test]
    fn a_unit_name_with_a_character_no_unit_name_holds_is_refused_at_its_place() {
        for (name, character) in [
            ("ss*.service", '*'),
            ("ss?.service", '?'),
            ("ss[h].service", '['),
            ("a b.service", ' '),
            ("/home.mount", '/'),
            ("/home", '/'),
            ("nginx.sérvice", 'é'),
        ] {
            let error = parsed_unit_name(name).expect_err("the name holds a stray character");
            assert_eq!(error.span().range(), 3..9, "{name}");
            match error.inner() {
                ParseError::UnitNameCharacter {
                    value,
                    character: found,
                } => {
                    assert_eq!(value, name);
                    assert_eq!(*found, character, "{name}");
                }
                error => panic!("expected UnitNameCharacter for {name}, got {error:?}"),
            }
        }
    }

    /// Lusid does not guess the unit, so a name it cannot mend is told of
    /// its fault and given no name to write in its place.
    #[test]
    fn the_error_for_a_stray_character_names_no_unit_to_write() {
        let message = parsed_unit_name("/home")
            .expect_err("the name holds a stray character")
            .inner()
            .to_string();
        assert!(message.contains("'/'"), "{message}");
        assert!(!message.contains(".service\""), "{message}");
        assert!(!message.contains("write"), "{message}");
    }

    #[test]
    fn a_unit_name_with_nothing_before_its_suffix_is_refused_at_its_place() {
        for name in [".service", ".mount", ""] {
            let error = parsed_unit_name(name).expect_err("nothing names the unit");
            assert_eq!(error.span().range(), 3..9, "{name:?}");
            match error.inner() {
                ParseError::UnitNameEmpty { value } => assert_eq!(value, name),
                error => panic!("expected UnitNameEmpty for {name:?}, got {error:?}"),
            }
        }
    }

    type Make = fn(String, bool) -> SystemdOperation;

    /// Each verb, as an operation on `name`.
    const VERBS: [(&str, Make); 6] = [
        ("enable", |name, user| SystemdOperation::Enable {
            name,
            user,
        }),
        ("disable", |name, user| SystemdOperation::Disable {
            name,
            user,
        }),
        ("start", |name, user| SystemdOperation::Start { name, user }),
        ("stop", |name, user| SystemdOperation::Stop { name, user }),
        ("restart", |name, user| SystemdOperation::Restart {
            name,
            user,
        }),
        ("reload", |name, user| SystemdOperation::Reload {
            name,
            user,
        }),
    ];

    /// A name that starts with `-`, as the root mount's `-.mount`, is read
    /// by `systemctl` as an option unless `--` stands before it.
    #[test]
    fn each_verb_hands_systemctl_its_unit_s_name_after_a_double_dash() {
        for user in [false, true] {
            for (verb, make) in VERBS {
                let operation = make("-.mount".into(), user);
                let args = operation.systemctl_args();
                let scope: &[&str] = if user { &["--user"] } else { &[] };
                let expected = [scope, &["--no-ask-password", verb, "--", "-.mount"]].concat();
                assert_eq!(args, expected, "{operation}");
            }
        }
    }

    /// What acts on a running unit is nothing to do, whose unit it is.
    /// What acts on the unit files runs for the system's unit, and is a
    /// plan error for a user's, which the worker cannot reach.
    #[test]
    fn a_systemd_operation_on_a_running_unit_is_nothing_to_do_offline_and_one_on_the_unit_files_runs_or_is_a_plan_error_for_a_user_s_unit()
     {
        for (verb, make) in VERBS {
            for user in [false, true] {
                let expected = match (verb, user) {
                    ("enable" | "disable", false) => Offline::AsLive,
                    ("enable" | "disable", true) => Offline::PlanError,
                    _ => Offline::NothingToDo,
                };
                let operation = make("nginx.service".into(), user);
                assert_eq!(Systemd::offline(&operation), expected, "{operation}");
            }
        }
    }

    #[test]
    fn merge_dedups_identical_restarts() {
        let op = SystemdOperation::Restart {
            name: "nginx.service".to_string(),
            user: false,
        };
        let out = Systemd::merge(vec![op.clone(), op.clone(), op]);
        assert_eq!(out.len(), 1);
    }

    #[test]
    fn merge_preserves_distinct_units() {
        let nginx = SystemdOperation::Restart {
            name: "nginx.service".to_string(),
            user: false,
        };
        let php = SystemdOperation::Restart {
            name: "php-fpm.service".to_string(),
            user: false,
        };
        let out = Systemd::merge(vec![nginx.clone(), php.clone(), nginx]);
        assert_eq!(out.len(), 2);
        // First-seen order preserved.
        assert!(
            matches!(&out[0], SystemdOperation::Restart { name, .. } if name == "nginx.service")
        );
        assert!(
            matches!(&out[1], SystemdOperation::Restart { name, .. } if name == "php-fpm.service")
        );
    }

    #[test]
    fn merge_distinguishes_user_scope() {
        // Same name+verb but different `user` flag must NOT be deduped - they
        // target different systemd buses.
        let system = SystemdOperation::Start {
            name: "foo.service".to_string(),
            user: false,
        };
        let user = SystemdOperation::Start {
            name: "foo.service".to_string(),
            user: true,
        };
        assert_eq!(Systemd::merge(vec![system, user]).len(), 2);
    }

    #[test]
    fn merge_distinguishes_verbs() {
        // A `restart` and `reload` of the same unit are different ops; both
        // must survive (semantically distinct actions).
        let restart = SystemdOperation::Restart {
            name: "nginx.service".to_string(),
            user: false,
        };
        let reload = SystemdOperation::Reload {
            name: "nginx.service".to_string(),
            user: false,
        };
        assert_eq!(Systemd::merge(vec![restart, reload]).len(), 2);
    }
}
