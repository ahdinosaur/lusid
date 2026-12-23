//! `@operation/<id>` is the imperative-action namespace. Operations live only
//! inside an `on_change` block on a `@resource/*` plan item - they're the
//! actions to run when the resource has a non-empty state diff.
//!
//! This module mirrors [`crate::resource`] for that surface: it routes an
//! `@operation/<id>` module string to the typed [`Operation`] value parsed
//! from the plan's Rimu params.

use lusid_operation::{
    Operation,
    operations::{command::CommandOperation, podman::PodmanOperation, systemd::SystemdOperation},
};
use lusid_params::{ParamsContext, ParseParams};
use lusid_system::OsKind;
use rimu::{Span, Spanned, Value};

use crate::PlanItemToResourceError;

/// Operations exposed in the `@operation/<id>` namespace.
///
/// Single source of truth - the dispatcher in [`operation_module`] matches
/// against these, and the [`PlanItemToResourceError::UnsupportedOperationModuleId`]
/// error message reads from here so the two never drift.
///
/// TODO(cc): more operation modules. Each apt/pacman/file/etc. family
/// exists internally as the result of a resource's change ops; promoting
/// any of them to author-facing means adding the id here, a parser arm in
/// `operation_module`, and a doc page. Workaround today is
/// `@operation/command "sudo apt update"` and friends.
pub const AVAILABLE_OPERATION_MODULES: &[&str] = &["command", "systemd", "podman"];

/// Returns the operation id (e.g. `"systemd"`) if `module` uses the
/// `@operation/<id>` prefix, otherwise `None`.
pub fn is_operation_module(module: &Spanned<String>) -> Option<&str> {
    module.inner().strip_prefix("@operation/")
}

/// Parse `params` into a typed [`Operation`] for the given operation id, or
/// error with a span pointing at the module string. `ctx` holds the
/// project's directory, which a `host-path` is named within, and the
/// system the plan is for: an operation in a plan for Windows is refused
/// by its name, at its module, before its params are read.
pub fn operation_module(
    operation_module_id: &str,
    params: Option<Spanned<Value>>,
    span: Span,
    ctx: &ParamsContext,
) -> Result<Operation, PlanItemToResourceError> {
    // Each operation a hook can name starts a Unix program, so none is
    // for Windows. An id that names no operation is said as that, on
    // every system.
    // Note(cc): one refusal for every operation, where a resource type
    // says its systems. Trigger: the first operation built for Windows,
    // which gives each operation its systems.
    let os = ctx.os();
    if os == OsKind::Windows && AVAILABLE_OPERATION_MODULES.contains(&operation_module_id) {
        return Err(PlanItemToResourceError::OperationNotForSystem {
            id: operation_module_id.to_string(),
            os,
            span,
        });
    }
    match operation_module_id {
        "command" => parse::<CommandOperation>(params, &span, ctx).map(Operation::Command),
        "systemd" => parse::<SystemdOperation>(params, &span, ctx).map(Operation::Systemd),
        "podman" => parse::<PodmanOperation>(params, &span, ctx).map(Operation::Podman),
        other => Err(PlanItemToResourceError::UnsupportedOperationModuleId {
            id: other.to_string(),
            available: AVAILABLE_OPERATION_MODULES.join(", "),
            span,
        }),
    }
}

/// `span` is the module string's, which an operation with no params is
/// placed by.
fn parse<O: ParseParams>(
    params: Option<Spanned<Value>>,
    span: &Span,
    ctx: &ParamsContext,
) -> Result<O, PlanItemToResourceError> {
    let value =
        params.ok_or_else(|| PlanItemToResourceError::MissingParams { span: span.clone() })?;
    O::parse_params(value, ctx).map_err(PlanItemToResourceError::Parse)
}
