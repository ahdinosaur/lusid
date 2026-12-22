//! Parse `.lusid` Rimu source into a [`Plan`] value (with spans preserved for
//! diagnostics).

use std::{
    cell::RefCell,
    fmt,
    path::{Path, PathBuf},
    rc::Rc,
};

use displaydoc::Display;
use rimu::{
    Environment, ErrorReport, Function, FunctionBody, SerdeValue, SourceId, Span, Spanned, Value,
};
use rimu_interop::FromRimu;
use rimu_value::NativeFunction;
use thiserror::Error;

use lusid_params::innermost_span;

use crate::{
    eval::rimu_eval_error_span,
    model::{Plan, PlanFromRimuError},
};

#[derive(Debug, Error, Display)]
pub enum LoadError {
    /// Rimu parse failed: {0}
    RimuParse(ParseReports),

    /// No code found in source
    NoCode,

    /// Evaluating Rimu AST failed: {0}
    RimuEval(#[from] Box<rimu::EvalError>),

    /// Failed to convert Rimu value into Plan: {0}
    PlanFromRimu(Box<Spanned<PlanFromRimuError>>),
}

/// Rimu's report of each error it met parsing a plan file, in order.
#[derive(Debug)]
pub struct ParseReports(pub Vec<ErrorReport>);

/// Each report's message, then the sentence of each of its labels. The
/// labels' spans are left out: the error's place is said beside it. A
/// report's notes are left out too, since rimu writes none for a parse error.
impl fmt::Display for ParseReports {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, report) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str("; ")?;
            }
            write_on_one_line(&report.message, f)?;
            for (label_index, (_, label)) in report.labels.iter().enumerate() {
                f.write_str(if label_index == 0 { ": " } else { ", " })?;
                write_on_one_line(label, f)?;
            }
        }
        Ok(())
    }
}

/// `text` with each control character escaped, as a token rimu quotes may be
/// a newline, and a message is one line of `lusid check`.
fn write_on_one_line(text: &str, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    for character in text.chars() {
        if character.is_control() {
            write!(f, "{}", character.escape_default())?;
        } else {
            write!(f, "{character}")?;
        }
    }
    Ok(())
}

impl LoadError {
    /// The span this error points at, where it has one: the innermost, and
    /// the first of several parse errors'.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::RimuParse(reports) => reports.0.first().map(|report| report.span.clone()),
            Self::RimuEval(error) => Some(rimu_eval_error_span(error)),
            Self::PlanFromRimu(error) => Some(innermost_span(error, PlanFromRimuError::span)),
            Self::NoCode => None,
        }
    }
}

/// What `host_path()` takes, as the error for another argument says it.
const HOST_PATH_ARGUMENT: &str = "a path relative to the plan file that calls host_path()";

/// The `host_path` a plan calls: a [`Value::HostPath`] of a relative
/// string, joined to the directory of the plan file the call stands in.
///
/// It stands in for rimu's own, which takes an absolute path too and keeps
/// it. Once joined, an absolute argument and a relative one are one value,
/// so this call is the one place that can refuse an absolute path, and it
/// does, wherever the path leads: the project is another directory on the
/// next machine. Whether a relative one stays in the project is asked
/// where the value is read (`lusid_params::parse_host_path`).
fn host_path() -> Function {
    let function = |span: Span, args: &[Spanned<Value>]| {
        let (arg, arg_span) = args[0].clone().take();
        let refused = |got: SerdeValue| rimu::EvalError::TypeError {
            span: arg_span.clone(),
            expected: HOST_PATH_ARGUMENT.into(),
            got: Box::new(got),
        };
        let Value::String(written) = arg else {
            return Err(refused(arg.into()));
        };
        if Path::new(&written).is_absolute() {
            return Err(refused(SerdeValue::String(written)));
        }
        // A plan file is read at a location under the project's
        // directory, so its source always has a directory.
        let source = PathBuf::from(span.source().as_str());
        let Some(source_dir) = source.parent() else {
            return Err(rimu::EvalError::TypeError {
                span: span.clone(),
                expected: "a call of host_path() in a file that has a directory".into(),
                got: Box::new(SerdeValue::String(span.source().as_str().to_owned())),
            });
        };
        Ok(Spanned::new(
            Value::HostPath(source_dir.join(written)),
            span,
        ))
    };
    Function {
        args: vec!["arg".into()],
        env: Rc::new(RefCell::new(Environment::new())),
        body: FunctionBody::Native(NativeFunction::new("host_path", function)),
    }
}

/// Parse Rimu source, evaluate it against an environment seeded with the Rimu stdlib,
/// and project the resulting value into a [`Plan`] (name, version, params schema, setup
/// function). The stdlib's `host_path` is lusid's own ([`host_path`]).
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
        return Err(LoadError::RimuParse(ParseReports(
            errors.into_iter().map(ErrorReport::from).collect(),
        )));
    }
    let Some(ast) = ast else {
        return Err(LoadError::NoCode);
    };

    let mut env = rimu::Environment::new();
    for (key, value) in rimu::create_stdlib() {
        env.insert(key, value);
    }
    env.insert("host_path", SerdeValue::from(host_path()));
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

    /// What `load` says of `code`, a plan file that does not parse.
    fn parse_failure(code: &str) -> String {
        let source_id = SourceId::from("/project/plan.lusid".to_string());
        match load(code, source_id) {
            Err(error @ LoadError::RimuParse(_)) => error.to_string(),
            Err(other) => panic!("{code:?} parsed, and failed with: {other}"),
            Ok(_) => panic!("{code:?} parsed"),
        }
    }

    /// Each parse error of a plan file is said whole, with `; ` between two
    /// and nowhere else: a file with one, and a file with two.
    #[test]
    fn each_parse_error_of_a_plan_file_is_said_whole_with_a_semicolon_between_two() {
        // A backtick is no character of rimu's, and each one is an error.
        let one = parse_failure("a: `x\n");
        let backtick = one
            .strip_prefix("Rimu parse failed: ")
            .unwrap_or_else(|| panic!("the error is a parse failure: {one}"));
        assert!(!backtick.is_empty(), "{one}");
        assert!(!backtick.contains("; "), "one error, said once: {one}");

        assert_eq!(
            parse_failure("a: `x\nb: `y\n"),
            format!("{one}; {backtick}")
        );
    }

    /// `host_path` called with `argument`, in the plan file
    /// `/project/plans/web.lusid`.
    fn host_path_of(argument: Value) -> Result<Value, rimu::EvalError> {
        let source = SourceId::from("/project/plans/web.lusid".to_string());
        let call = Span::new(source.clone(), 10, 30);
        let argument = Spanned::new(argument, Span::new(source, 20, 29));
        rimu::call(call, host_path(), &[argument]).map(Spanned::into_inner)
    }

    #[test]
    fn host_path_joins_a_relative_path_to_its_plan_file_s_directory() {
        for (written, joined) in [
            ("./files/motd", "/project/plans/./files/motd"),
            ("../shared/motd", "/project/plans/../shared/motd"),
        ] {
            assert_eq!(
                host_path_of(Value::String(written.into())).expect("a host path"),
                Value::HostPath(PathBuf::from(joined))
            );
        }
    }

    /// Once joined to the plan file's directory an absolute path and a
    /// relative one are one value, so the call refuses it, at the argument.
    // Rests on a path that starts with `/` being absolute on the machine
    // lusid runs on, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn host_path_refuses_an_absolute_path_wherever_it_leads_and_a_value_that_is_no_string() {
        let absolute = |path: &str| Value::String(path.into());
        let refused = [
            absolute("/etc/hostname"),
            absolute("/project/files/motd"),
            Value::Number(3.into()),
        ];
        for argument in refused {
            let error = host_path_of(argument.clone()).expect_err("the call refuses it");
            let rimu::EvalError::TypeError { span, expected, .. } = error else {
                panic!("{argument}: {error}");
            };
            assert_eq!(expected, HOST_PATH_ARGUMENT);
            assert_eq!((span.start(), span.end()), (20, 29), "{argument}");
        }
    }
}
