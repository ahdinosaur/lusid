//! Parse `.lusid` Rimu source into a [`Plan`] value (with spans preserved for
//! diagnostics).

use std::{cell::RefCell, rc::Rc};

use displaydoc::Display;
use rimu::{ErrorReport, SourceId, Span, Spanned};
use rimu_interop::FromRimu;
use thiserror::Error;

use lusid_params::innermost_span;

use crate::{
    eval::rimu_eval_error_span,
    model::{Plan, PlanFromRimuError},
};

#[derive(Debug, Error, Display)]
pub enum LoadError {
    /// Rimu parse failed: {errors}
    RimuParse {
        /// The errors, as rimu prints them.
        errors: String,
        /// Each error's span, in the same order.
        spans: Vec<Span>,
    },

    /// No code found in source
    NoCode,

    /// Evaluating Rimu AST failed
    RimuEval(#[from] Box<rimu::EvalError>),

    /// Failed to convert Rimu value into Plan
    PlanFromRimu(Box<Spanned<PlanFromRimuError>>),
}

impl LoadError {
    /// The span this error points at, where it has one: the innermost, and
    /// the first of several parse errors'.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::RimuParse { spans, .. } => spans.first().cloned(),
            Self::RimuEval(error) => Some(rimu_eval_error_span(error)),
            Self::PlanFromRimu(error) => Some(innermost_span(error, PlanFromRimuError::span)),
            Self::NoCode => None,
        }
    }
}

/// Parse Rimu source, evaluate it against an environment seeded with the Rimu stdlib,
/// and project the resulting value into a [`Plan`] (name, version, params schema, setup
/// function).
///
/// The stdlib is in scope at both top-level evaluation and inside the `setup` closure
/// it returns (the closure captures this environment), so plan authors can call
/// `to_string`, `length`, `map`, `range`, `host_path`, `target_path` from any plan
/// expression.
///
/// `source_id` is the plan file's [`PlanId::source_id`](crate::PlanId::source_id), so
/// downstream span-aware errors can point back at the real file.
pub fn load(code: &str, source_id: SourceId) -> Result<Spanned<Plan>, LoadError> {
    let (ast, errors) = rimu::parse(code, source_id);
    if !errors.is_empty() {
        // Rimu's parse error gives up its span only by value, so its text
        // is taken first.
        return Err(LoadError::RimuParse {
            errors: format!("{errors:?}"),
            spans: errors
                .into_iter()
                .map(|error| ErrorReport::from(error).span)
                .collect(),
        });
    }
    let Some(ast) = ast else {
        return Err(LoadError::NoCode);
    };

    let mut env = rimu::Environment::new();
    for (key, value) in rimu::create_stdlib() {
        env.insert(key, value);
    }
    let env = Rc::new(RefCell::new(env));
    let value = rimu::evaluate(&ast, env).map_err(Box::new)?;
    let plan =
        Plan::from_rimu_spanned(value).map_err(|error| LoadError::PlanFromRimu(Box::new(error)))?;
    Ok(plan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stdlib_in_scope_at_top_level() {
        let code = r#"
name: "test"
version: to_string(0) + ".1.0"

setup: (params, ctx) => []
"#;
        let source_id = SourceId::from("/tmp/test.lusid".to_string());
        load(code, source_id).expect("load should see to_string in scope");
    }
}
