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

use crate::OperationType;
use crate::spawn::spawn_checked;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SystemdOperation {
    Enable { name: String, user: bool },
    Disable { name: String, user: bool },
    Start { name: String, user: bool },
    Stop { name: String, user: bool },
    Restart { name: String, user: bool },
    Reload { name: String, user: bool },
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

/// Parse a unit's name, which must be its whole name: one that ends in a
/// unit type's suffix, as `nginx.service`.
///
/// `systemctl` completes a name with no suffix, with one that depends on the
/// command, so `nginx` is a second spelling of a unit and is refused, never
/// completed. The rule goes by the suffix alone: what stands before it is
/// systemd's to refuse.
pub fn parse_unit_name(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span();
    let name = parse_string(value)?;
    if !UNIT_TYPES.iter().any(|suffix| name.ends_with(suffix)) {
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
        let (verb, name, user) = match operation {
            SystemdOperation::Enable { name, user } => ("enable", name, *user),
            SystemdOperation::Disable { name, user } => ("disable", name, *user),
            SystemdOperation::Start { name, user } => ("start", name, *user),
            SystemdOperation::Stop { name, user } => ("stop", name, *user),
            SystemdOperation::Restart { name, user } => ("restart", name, *user),
            SystemdOperation::Reload { name, user } => ("reload", name, *user),
        };
        info!(user, "[systemd] {verb}: {name}");

        let mut cmd = Command::new("systemctl");

        if user {
            cmd.arg("--user");
        }

        // `--no-ask-password` is kept for both buses: on the system bus it prevents
        // sudo/polkit from blocking on a tty prompt; on the user bus it's a no-op
        // because the per-user systemd instance never asks for a password.
        cmd.arg("--no-ask-password").arg(verb).arg(name);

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
        for name in ["nginx", "nginx.conf", "getty@tty1", "nginx.service.d", ""] {
            let error = parsed_unit_name(name).expect_err("no unit type ends the name");
            assert_eq!(error.span().range(), 3..9, "{name}");
            match error.inner() {
                ParseError::UnitNameWithoutType { value } => assert_eq!(value, name),
                error => panic!("expected UnitNameWithoutType, got {error:?}"),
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
