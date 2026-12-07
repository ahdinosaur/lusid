//! Evaluate a plan's `setup(params, system)` Rimu function into a list of `PlanItem`s.

use displaydoc::Display;
use lusid_params::innermost_span;
use lusid_system::System;
use rimu::{ErrorReport, SerdeValue, SourceId, Span, Spanned, Value, call};
use rimu_interop::{FromRimu, to_rimu};
use thiserror::Error;

use crate::model::{IntoPlanItemError, PlanItem, SetupFunction};

#[derive(Debug, Error, Display)]
pub enum EvalError {
    /// Converting system to rimu value failed: {0}
    System(#[from] rimu_interop::ToRimuError),

    /// Calling setup function failed: {0}
    RimuCall(#[from] Box<rimu::EvalError>),

    /// The plan reads `system.user`, and no user is declared for the machine: its entry in `lusid.toml` has no `user`
    NoUser {
        /// Where the plan reads it.
        span: Span,
    },

    /// Setup returned a non-list value
    ReturnedNotList {
        /// The value it returned. Rimu places a value at the expression
        /// that gave it: a variable's where it is read, a rimu function's
        /// result in that function's body, and a native function's where
        /// it is called. So this span is in a plan file.
        span: Span,
    },

    /// Invalid PlanItem value: {0}
    InvalidPlanItem(Box<Spanned<IntoPlanItemError>>),
}

impl EvalError {
    /// The span this error points at, where it has one: the innermost.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::RimuCall(error) => Some(rimu_eval_error_span(error)),
            Self::NoUser { span } | Self::ReturnedNotList { span } => Some(span.clone()),
            Self::InvalidPlanItem(error) => Some(innermost_span(error, IntoPlanItemError::span)),
            Self::System(_) => None,
        }
    }
}

/// The span rimu reports one of its evaluation errors at.
pub(crate) fn rimu_eval_error_span(error: &rimu::EvalError) -> Span {
    ErrorReport::from(error.clone()).span
}

/// Whether `error` is a read of `user` from `system`, which holds none: the
/// key that was not found is `user`, and the object it was read from is the
/// system the plan was handed, `system_value`, wherever the plan passed it
/// on to. Rimu's own error for it dumps the object and names no remedy.
fn reads_no_user(system: &System, system_value: &Spanned<Value>, error: &rimu::EvalError) -> bool {
    let rimu::EvalError::KeyNotFound { key, object, .. } = error else {
        return false;
    };
    system.user.is_none()
        && key == "user"
        && SerdeValue::Object((**object).clone()) == SerdeValue::from(system_value.inner().clone())
}

/// Call the plan's `setup` function with `(params, system)` and parse its returned list
/// into [`PlanItem`]s.
///
/// `params_value` is `None` when the caller provided no params - in that case the first
/// arg is `Null` (rather than e.g. an empty object, to match what a plan's `setup` sees
/// for "no params given"). When provided, the value is passed through as-is.
///
/// The caller (`plan_recursive`) is responsible for running the params through
/// [`lusid_params::validate`] first, which both checks the shape *and* coerces
/// string-shaped paths into the typed Rimu variants. So `setup` sees a
/// `Value::HostPath` for a `host-path` param, and forwarding such a param to a
/// sub-plan is just a typed pass-through - the sub-plan's `validate` doesn't
/// need to re-resolve anything.
pub(crate) fn evaluate(
    setup: Spanned<SetupFunction>,
    params_value: Option<Spanned<Value>>,
    system: &System,
) -> Result<Vec<Spanned<PlanItem>>, EvalError> {
    let (setup, setup_span) = setup.take();

    let system_value = to_rimu(system, SourceId::empty())?;

    let args = match params_value {
        None => vec![
            Spanned::new(Value::Null, Span::new(SourceId::empty(), 0, 0)),
            system_value,
        ],
        Some(params_value) => vec![params_value, system_value],
    };

    let result = call(setup_span, setup.0, &args).map_err(|error| {
        if reads_no_user(system, &args[1], &error) {
            EvalError::NoUser {
                span: rimu_eval_error_span(&error),
            }
        } else {
            EvalError::RimuCall(Box::new(error))
        }
    })?;
    let (result, result_span) = result.take();

    let Value::List(items) = result else {
        return Err(EvalError::ReturnedNotList { span: result_span });
    };

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let call = PlanItem::from_rimu_spanned(item)
            .map_err(|error| EvalError::InvalidPlanItem(Box::new(error)))?;
        out.push(call)
    }
    Ok(out)
}
