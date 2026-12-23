//! Parameter schemas, validation, and typed parsing. See the crate README
//! for components, path-type conventions, and union semantics.
//!
//! Spans are load-bearing: schemas, values, and errors are all `Spanned<T>`
//! so diagnostics can point at the offending plan line. When adding a new
//! type or error variant, keep the span all the way through.

pub mod catalog;
pub mod parse;
mod source;
mod spelling;

pub use crate::catalog::{DeclaredParams, Kind, Param, Shape, When};
pub use crate::parse::{
    Asked, How, ParseError, ParseParams, QuotedValue, StructFields, parse_bool, parse_host_path,
    parse_list, parse_number, parse_string, parse_target_path, parse_u32,
};
pub use crate::source::SourceName;
pub use crate::spelling::{DotDotAfterSymlink, leaves_project, resolve_by_text};

use std::{
    fmt,
    path::{Path, PathBuf},
};

use displaydoc::Display;
use indexmap::IndexMap;
use rimu::{Span, Spanned, Value, ValueObject};
use rimu_interop::FromRimu;
use thiserror::Error;

use lusid_system::{OsKind, is_relative};

use crate::parse::expected;

/// Coercion context for [`validate`], and what a parser of params is handed
/// ([`ParseParams`]): the project's directory, which a `host-path` is named
/// within ([`SourceName`]).
///
/// For [`validate`] it carries the **fallback root path** used to resolve relative `host-path` strings
/// whose value span doesn't point at a real source file - e.g. CLI-supplied
/// `--params` JSON, where the `SourceId` is empty. Strings whose span carries a
/// real `.lusid` source resolve against that file's parent directory instead,
/// so a literal `"./rel"` written in a plan resolves the way the plan author
/// wrote it - independent of which plan's `validate` happens to run.
///
/// Sub-plans share their parent's `ParamsContext`. By the time forwarded values
/// reach a sub-plan they're already typed (`Value::HostPath`) - `validate`
/// rewrote them at the parent boundary - so the root path is only consulted for
/// literal strings that arrive at the sub-plan boundary. That makes parent →
/// child forwarding behave consistently regardless of how deep the recursion
/// runs.
///
/// The root path is the project's directory as the machine that reads the
/// plan holds it. On a run in a dev VM or over SSH that is the copy `lusid`
/// staged, which holds each file a param names at its place in the project,
/// so a relative `host-path` given on the command line resolves the same
/// way by every way in.
///
/// It holds the system the plan is for too, the kind of the declared OS,
/// which a `target-path` is spelled for ([`parse_target_path`]). It is
/// never the system of the machine that reads the plan: a check on Linux
/// reads a Windows entry's plan.
#[derive(Debug, Clone)]
pub struct ParamsContext {
    root_path: PathBuf,
    os: OsKind,
}

impl ParamsContext {
    /// For the project at `root_path`, read for a machine of `os`.
    pub fn new(root_path: impl Into<PathBuf>, os: OsKind) -> Self {
        Self {
            root_path: root_path.into(),
            os,
        }
    }

    pub fn root_path(&self) -> &Path {
        &self.root_path
    }

    /// The system the plan is for.
    pub fn os(&self) -> OsKind {
        self.os
    }
}

/// Schema node: the allowed shape of a single value.
///
/// - `List` / `Object` are homogeneous containers - every element/value
///   matches the inner type.
/// - `HostPath` / `TargetPath` carry stricter semantics than `String` (see
///   the module-level docs).
#[derive(Debug, Clone)]
pub enum ParamType {
    Boolean,

    String,

    Number,

    List { item: Box<Spanned<ParamType>> },

    Object { value: Box<Spanned<ParamType>> },

    HostPath,

    TargetPath,
}

#[derive(Debug, Clone)]
pub struct ParamField {
    typ: ParamType,
    optional: bool,
}

impl ParamField {
    pub const fn new(typ: ParamType) -> Self {
        Self {
            typ,
            optional: false,
        }
    }

    pub fn with_optional(self) -> Self {
        Self {
            typ: self.typ,
            optional: true,
        }
    }

    pub fn typ(&self) -> &ParamType {
        &self.typ
    }

    pub fn optional(&self) -> &bool {
        &self.optional
    }
}

/// Ordered map of field name → field schema. `IndexMap` is deliberate - we
/// preserve declaration order for stable diagnostics and rendering.
pub type ParamsStruct = IndexMap<String, Spanned<ParamField>>;

/// Top-level schema: either a single struct, or a union of candidate structs.
#[derive(Debug, Clone)]
pub enum ParamTypes {
    /// A single object structure: keys -> fields
    Struct(ParamsStruct),

    /// A union of possible object structures. Validation tries cases in order
    /// and returns the first that matches (see module docs).
    Union(Vec<ParamsStruct>),
}

#[derive(Debug, Clone, Error, Display)]
pub enum ParamTypeFromRimuError {
    /// Expected an object for parameter type
    NotAnObject,

    /// Missing property: "type"
    HasNoType,

    /// The "type" property must be a string
    TypeNotAString { span: Span },

    /// Unknown parameter type: {0}
    UnknownType(String),

    /// List type is missing required "item" property
    ListMissingItem,

    /// Invalid "item" type in list: {0}
    ListItem(Box<Spanned<ParamTypeFromRimuError>>),

    /// Object type is missing required "value" property
    ObjectMissingValue,

    /// Invalid "value" type in object: {0}
    ObjectValue(Box<Spanned<ParamTypeFromRimuError>>),
}

impl ParamTypeFromRimuError {
    /// The span this error carries, where it has one: the innermost.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::TypeNotAString { span } => Some(span.clone()),
            Self::ListItem(error) | Self::ObjectValue(error) => {
                Some(innermost_span(error, Self::span))
            }
            Self::NotAnObject
            | Self::HasNoType
            | Self::UnknownType(_)
            | Self::ListMissingItem
            | Self::ObjectMissingValue => None,
        }
    }
}

impl FromRimu for ParamType {
    type Error = ParamTypeFromRimuError;

    fn from_rimu(value: Value) -> Result<Self, Self::Error> {
        let Value::Object(mut object) = value else {
            return Err(ParamTypeFromRimuError::NotAnObject);
        };

        let Some(typ) = object.get("type") else {
            return Err(ParamTypeFromRimuError::HasNoType);
        };

        let (typ, typ_span) = typ.clone().take();
        let Value::String(typ) = typ else {
            return Err(ParamTypeFromRimuError::TypeNotAString { span: typ_span });
        };

        match typ.as_str() {
            "boolean" => Ok(ParamType::Boolean),
            "string" => Ok(ParamType::String),
            "number" => Ok(ParamType::Number),
            "host-path" => Ok(ParamType::HostPath),
            "target-path" => Ok(ParamType::TargetPath),
            "list" => {
                let item = object
                    .swap_remove("item")
                    .ok_or(ParamTypeFromRimuError::ListMissingItem)?;
                let item = ParamType::from_rimu_spanned(item)
                    .map_err(|error| ParamTypeFromRimuError::ListItem(Box::new(error)))?;
                Ok(ParamType::List {
                    item: Box::new(item),
                })
            }
            "object" => {
                let value = object
                    .swap_remove("value")
                    .ok_or(ParamTypeFromRimuError::ObjectMissingValue)?;
                let value = ParamType::from_rimu_spanned(value)
                    .map_err(|error| ParamTypeFromRimuError::ObjectValue(Box::new(error)))?;
                Ok(ParamType::Object {
                    value: Box::new(value),
                })
            }
            other => Err(ParamTypeFromRimuError::UnknownType(other.to_string())),
        }
    }
}

#[derive(Debug, Clone, Error, Display)]
pub enum ParamFieldFromRimuError {
    /// Expected an object for parameter field
    NotAnObject,

    /// The "optional" property must be a boolean
    OptionalNotABoolean { span: Span },

    /// Invalid field type: {0}
    FieldType(#[from] ParamTypeFromRimuError),
}

impl ParamFieldFromRimuError {
    /// The span this error carries, where it has one: the innermost.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::OptionalNotABoolean { span } => Some(span.clone()),
            Self::FieldType(error) => error.span(),
            Self::NotAnObject => None,
        }
    }
}

impl FromRimu for ParamField {
    type Error = ParamFieldFromRimuError;

    fn from_rimu(value: Value) -> Result<Self, Self::Error> {
        let Value::Object(mut object) = value else {
            return Err(ParamFieldFromRimuError::NotAnObject);
        };

        let optional = if let Some(optional_value) = object.swap_remove("optional") {
            let (inner, span) = optional_value.take();
            match inner {
                Value::Boolean(b) => b,
                _ => {
                    return Err(ParamFieldFromRimuError::OptionalNotABoolean { span });
                }
            }
        } else {
            false
        };

        let typ = ParamType::from_rimu(Value::Object(object))?;
        Ok(ParamField { typ, optional })
    }
}

#[derive(Debug, Clone, Error, Display)]
pub enum ParamTypesFromRimuError {
    /// Expected an object (struct) or a list (union) for parameter types
    NotAnObjectOrList,

    /// Invalid struct entry for key "{key}": {error}
    StructEntry {
        key: String,
        error: Box<Spanned<ParamFieldFromRimuError>>,
    },

    /// Union item at index {index} is not an object
    UnionItemNotAnObject { index: usize, span: Span },

    /// Invalid union item entry for key "{key}" at index {index}: {error}
    UnionItemEntry {
        index: usize,
        key: String,
        error: Box<Spanned<ParamFieldFromRimuError>>,
    },
}

impl ParamTypesFromRimuError {
    /// The span this error carries, where it has one: the innermost.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::StructEntry { error, .. } | Self::UnionItemEntry { error, .. } => {
                Some(innermost_span(error, ParamFieldFromRimuError::span))
            }
            Self::UnionItemNotAnObject { span, .. } => Some(span.clone()),
            Self::NotAnObjectOrList => None,
        }
    }
}

impl FromRimu for ParamTypes {
    type Error = ParamTypesFromRimuError;

    /// Parse a schema declaration in the plan:
    /// - An **object** defines a [`ParamTypes::Struct`] - the map of fields.
    /// - A **list** defines a [`ParamTypes::Union`] - each item is an object
    ///   defining one candidate case (first-match wins during validation).
    fn from_rimu(value: Value) -> Result<Self, Self::Error> {
        match value {
            Value::Object(map) => {
                let mut out: IndexMap<String, Spanned<ParamField>> =
                    IndexMap::with_capacity(map.len());

                for (key, value) in map {
                    let field = match ParamField::from_rimu_spanned(value) {
                        Ok(field) => field,
                        Err(error) => {
                            return Err(ParamTypesFromRimuError::StructEntry {
                                key: key.clone(),
                                error: Box::new(error),
                            });
                        }
                    };
                    out.insert(key, field);
                }

                Ok(ParamTypes::Struct(out))
            }
            Value::List(items) => {
                let mut cases: Vec<IndexMap<String, Spanned<ParamField>>> =
                    Vec::with_capacity(items.len());

                for (index, spanned_item) in items.into_iter().enumerate() {
                    let (inner, span) = spanned_item.clone().take();
                    let Value::Object(case_map) = inner else {
                        return Err(ParamTypesFromRimuError::UnionItemNotAnObject { index, span });
                    };

                    let mut case_out: IndexMap<String, Spanned<ParamField>> =
                        IndexMap::with_capacity(case_map.len());

                    for (key, value) in case_map {
                        let field = match ParamField::from_rimu_spanned(value) {
                            Ok(field) => field,
                            Err(error) => {
                                return Err(ParamTypesFromRimuError::UnionItemEntry {
                                    index,
                                    key: key.clone(),
                                    error: Box::new(error),
                                });
                            }
                        };
                        case_out.insert(key, field);
                    }

                    cases.push(case_out);
                }

                Ok(ParamTypes::Union(cases))
            }
            _ => Err(ParamTypesFromRimuError::NotAnObjectOrList),
        }
    }
}

/// What a value of the type must be, in the words a resource's parse error
/// uses for the same type, as `number` or `target-path or absolute string`.
impl fmt::Display for ParamType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Boolean => expected::BOOLEAN,
            Self::String => expected::STRING,
            Self::Number => expected::NUMBER,
            Self::List { .. } => expected::LIST,
            Self::Object { .. } => expected::OBJECT,
            Self::HostPath => expected::HOST_PATH,
            Self::TargetPath => expected::TARGET_PATH,
        })
    }
}

#[derive(Debug, Clone, Error, Display)]
pub enum ValidateValueError {
    /// Expected {expected_type}, got value {got_value}
    TypeMismatch {
        expected_type: Box<Spanned<ParamType>>,
        got_value: Box<Spanned<QuotedValue>>,
    },

    /// Invalid list item at index {index}: {error}
    ListItem {
        index: usize,
        #[source]
        error: Box<ValidateValueError>,
    },

    /// Invalid object entry for key "{key}": {error}
    ObjectEntry {
        key: String,
        #[source]
        error: Box<ValidateValueError>,
    },

    /// {error}
    Parse {
        expected_type: Box<Spanned<ParamType>>,
        error: Box<Spanned<ParseError>>,
    },
}

impl ValidateValueError {
    /// The span of the value that did not validate, where the error holds
    /// it: the innermost. A value in no file, as one given on the command
    /// line, is placed by where the schema declares its type.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::TypeMismatch {
                expected_type,
                got_value,
            } => Some(in_a_file(got_value.span()).unwrap_or_else(|| expected_type.span())),
            Self::Parse {
                expected_type,
                error,
            } => Some(in_a_file(error.span()).unwrap_or_else(|| expected_type.span())),
            Self::ListItem { error, .. } | Self::ObjectEntry { error, .. } => error.span(),
        }
    }
}

#[derive(Debug, Clone, Error, Display)]
pub enum ParamValidationError {
    /// Missing required parameter "{key}"
    MissingParam {
        key: String,
        expected_type: Box<Spanned<ParamType>>,
    },

    /// Unknown parameter "{key}"
    UnknownParam {
        key: String,
        value: Box<Spanned<Value>>,
    },

    /// Invalid parameter "{key}": {error}
    InvalidParam {
        key: String,
        error: Box<ValidateValueError>,
    },
}

impl ParamValidationError {
    /// The span this error points at: the value that is wrong or unknown,
    /// or for a missing parameter, where the schema declares it. `None`
    /// for a span in no file, so that the first error with a place is the
    /// one its struct or its union is placed by.
    pub fn span(&self) -> Option<Span> {
        let span = match self {
            Self::MissingParam { expected_type, .. } => Some(expected_type.span()),
            Self::UnknownParam { value, .. } => Some(value.span()),
            Self::InvalidParam { error, .. } => error.span(),
        };
        span.and_then(in_a_file)
    }
}

/// The errors of a struct's fields, each by its own message.
#[derive(Debug, Clone, Error)]
pub struct ParamsStructValidationError {
    errors: Vec<ParamValidationError>,
}

impl fmt::Display for ParamsStructValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, error) in self.errors.iter().enumerate() {
            if index > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{error}")?;
        }
        Ok(())
    }
}

impl ParamsStructValidationError {
    /// The span of the first of its errors that carries one.
    pub fn span(&self) -> Option<Span> {
        self.errors.iter().find_map(ParamValidationError::span)
    }
}

#[derive(Debug, Clone, Error, Display)]
pub enum ParamsValidationError {
    /// Parameter values without parameter types
    ValuesWithoutTypes {
        /// The values.
        span: Span,
    },

    /// Expected an object for parameter values
    ValuesNotAnObject {
        /// The values, or the schema where the values are in no file, as
        /// those given on the command line are.
        span: Span,
    },

    /// Parameter struct did not match all fields: {0}
    Struct(#[from] Box<ParamsStructValidationError>),

    /// Parameter union did not match any case: {0}
    Union(UnionCaseErrors),

    /// Parameter union type is empty
    EmptyUnion {
        /// The schema.
        span: Span,
    },
}

impl ParamsValidationError {
    /// The span this error points at, where it has one. A union that
    /// matched no case points where its first case's first error does.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::Struct(error) => error.span(),
            Self::Union(case_errors) => case_errors
                .0
                .iter()
                .find_map(ParamsStructValidationError::span),
            Self::ValuesWithoutTypes { span }
            | Self::ValuesNotAnObject { span }
            | Self::EmptyUnion { span } => Some(span.clone()),
        }
    }
}

/// The errors of each case of a union that matched none, in the order the
/// cases are declared.
#[derive(Debug, Clone)]
pub struct UnionCaseErrors(Vec<ParamsStructValidationError>);

/// Each case by its index, then its errors.
impl fmt::Display for UnionCaseErrors {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (index, error) in self.0.iter().enumerate() {
            if index > 0 {
                f.write_str("; ")?;
            }
            write!(f, "case at index {index}: {error}")?;
        }
        Ok(())
    }
}

/// `span`, unless it is in no file, as the span of a value given on the
/// command line is.
pub fn in_a_file(span: Span) -> Option<Span> {
    (!span.source().as_str().is_empty()).then_some(span)
}

/// The innermost span of a spanned error: the one `inner` finds beneath it,
/// or else its own.
pub fn innermost_span<E: Clone>(error: &Spanned<E>, inner: impl Fn(&E) -> Option<Span>) -> Span {
    inner(error.inner()).unwrap_or_else(|| error.span())
}

fn mismatch(typ: &Spanned<ParamType>, value: Value, span: Span) -> ValidateValueError {
    ValidateValueError::TypeMismatch {
        expected_type: Box::new(typ.clone()),
        got_value: Box::new(Spanned::new(QuotedValue::new(value), span)),
    }
}

/// Pick a directory to resolve a relative path-typed string against.
///
/// Prefer the value's own span source (the `.lusid` file the literal was
/// written in) - that way a literal string keeps the same meaning whether the
/// parent or a sub-plan happens to validate it. Fall back to `ctx.root_path`
/// when the span carries no real source (CLI-supplied `--params` have an empty
/// `SourceId`) or when the source has no parent directory to anchor against.
fn coerce_origin(span: &Span, ctx: &ParamsContext) -> PathBuf {
    let source_id = span.source();
    let source = source_id.as_str();
    if source.is_empty() {
        return ctx.root_path.to_path_buf();
    }
    match Path::new(source).parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => ctx.root_path.to_path_buf(),
    }
}

fn coerce_type(
    param_type: &Spanned<ParamType>,
    value: Spanned<Value>,
    ctx: &ParamsContext,
) -> Result<Spanned<Value>, ValidateValueError> {
    let typ_inner = param_type.inner();
    let (value_inner, span) = value.take();

    match (typ_inner, value_inner) {
        (ParamType::Boolean, val @ Value::Boolean(_)) => Ok(Spanned::new(val, span)),

        (ParamType::String, val @ Value::String(_)) => Ok(Spanned::new(val, span)),

        (ParamType::Number, val @ Value::Number(_)) => Ok(Spanned::new(val, span)),

        // HostPath: typed values pass through unchanged; relative strings get
        // resolved against the value-span's source dir (or `ctx.root_path` if
        // the span has no real source) and re-emitted as a typed `Value::HostPath`.
        // One that leads outside the project is refused.
        // The rewrite is what fixes parent → sub-plan forwarding: the parent's
        // validate produces a typed path, and rimu's `Environment` stores
        // typed `SpannedValue` directly, so the sub-plan never sees a string.
        (ParamType::HostPath, val @ Value::HostPath(_)) => Ok(Spanned::new(val, span)),
        (ParamType::HostPath, Value::String(s)) => {
            let path = Path::new(&s);
            if !is_relative(OsKind::BUILT_FOR, &s) {
                return Err(ValidateValueError::Parse {
                    expected_type: Box::new(param_type.clone()),
                    error: Box::new(Spanned::new(
                        ParseError::HostPathNotRelative { value: s },
                        span,
                    )),
                });
            }
            let location = coerce_origin(&span, ctx).join(path);
            // Refused here, where the path is still as it was written.
            if leaves_project(ctx.root_path(), &location) {
                return Err(ValidateValueError::Parse {
                    expected_type: Box::new(param_type.clone()),
                    error: Box::new(Spanned::new(
                        ParseError::HostPathOutsideProject { value: s },
                        span,
                    )),
                });
            }
            Ok(Spanned::new(Value::HostPath(location), span))
        }

        // TargetPath: typed or a string, held to the rule a resource holds its
        // own target paths to, for the system the plan is for, so the error
        // stands at the value the caller wrote. A string is re-emitted typed.
        // No resolution: target paths live on the managed host.
        (ParamType::TargetPath, val @ (Value::TargetPath(_) | Value::String(_))) => {
            let path = parse_target_path(Spanned::new(val.clone(), span.clone()), ctx.os())
                .map_err(|error| ValidateValueError::Parse {
                    expected_type: Box::new(param_type.clone()),
                    error: Box::new(error),
                })?;
            let typed = match val {
                Value::String(_) => Value::TargetPath(path.into()),
                typed => typed,
            };
            Ok(Spanned::new(typed, span))
        }

        (ParamType::List { item }, Value::List(items)) => {
            let mut out = Vec::with_capacity(items.len());
            for (index, item_value) in items.into_iter().enumerate() {
                match coerce_type(item, item_value, ctx) {
                    Ok(coerced) => out.push(coerced),
                    Err(error) => {
                        return Err(ValidateValueError::ListItem {
                            index,
                            error: Box::new(error),
                        });
                    }
                }
            }
            Ok(Spanned::new(Value::List(out), span))
        }

        (ParamType::Object { value: value_type }, Value::Object(map)) => {
            let mut out = ValueObject::with_capacity(map.len());
            for (key, entry_value) in map {
                match coerce_type(value_type, entry_value, ctx) {
                    Ok(coerced) => {
                        out.insert(key, coerced);
                    }
                    Err(error) => {
                        return Err(ValidateValueError::ObjectEntry {
                            key,
                            error: Box::new(error),
                        });
                    }
                }
            }
            Ok(Spanned::new(Value::Object(out), span))
        }

        (_, value_inner) => Err(mismatch(param_type, value_inner, span)),
    }
}

fn coerce_struct(
    fields: &IndexMap<String, Spanned<ParamField>>,
    mut values: ValueObject,
    span: Span,
    ctx: &ParamsContext,
) -> Result<Spanned<Value>, ParamsStructValidationError> {
    let mut errors: Vec<ParamValidationError> = Vec::new();
    let mut coerced: ValueObject = IndexMap::with_capacity(fields.len());

    // Walk the schema in declaration order: take each declared field out of
    // `values`, coerce it, and insert into `coerced`. Anything still in
    // `values` after this loop is an unknown key.
    for (key, spanned_field) in fields.iter() {
        let (field, field_span) = spanned_field.clone().take();
        let spanned_type = Spanned::new(field.typ().clone(), field_span);

        match values.swap_remove(key) {
            Some(spanned_value) => match coerce_type(&spanned_type, spanned_value, ctx) {
                Ok(coerced_value) => {
                    coerced.insert(key.clone(), coerced_value);
                }
                Err(error) => {
                    errors.push(ParamValidationError::InvalidParam {
                        key: key.clone(),
                        error: Box::new(error),
                    });
                }
            },
            None => {
                if !field.optional {
                    errors.push(ParamValidationError::MissingParam {
                        key: key.clone(),
                        expected_type: Box::new(spanned_type),
                    });
                }
            }
        }
    }

    for (key, spanned_value) in values {
        errors.push(ParamValidationError::UnknownParam {
            key,
            value: Box::new(spanned_value),
        });
    }

    if errors.is_empty() {
        Ok(Spanned::new(Value::Object(coerced), span))
    } else {
        Err(ParamsStructValidationError { errors })
    }
}

/// Validate parameter values against a plan-declared schema, returning the
/// **coerced** values.
///
/// Validation walks the schema and the value tree together. Path-typed leaves
/// (`host-path`, `target-path`) are rewritten in place: a relative
/// `Value::String` for a `host-path` becomes a `Value::HostPath` whose
/// `PathBuf` has been resolved against the appropriate origin (see
/// [`ParamsContext`]). Everything else passes through unchanged.
///
/// - `Struct` schemas must match all fields exactly (required fields present,
///   unknown fields rejected, each value the right type).
/// - `Union` schemas try cases in order and return the first that validates;
///   if none match, all per-case errors are returned together.
///
/// Resource params don't go through this - they parse straight to typed Rust
/// values via [`ParseParams`]. This function is plan-only: it catches user
/// `--params` mistakes against the plan's declared schema before `setup`
/// runs, *and* turns string-shaped paths into the typed Rimu variants so
/// downstream sub-plans see a uniform value shape.
pub fn validate(
    param_types: Option<&Spanned<ParamTypes>>,
    param_values: Option<Spanned<Value>>,
    ctx: &ParamsContext,
) -> Result<Option<Spanned<Value>>, ParamsValidationError> {
    let (param_types, param_values) = match (param_types, param_values) {
        (Some(param_types), Some(param_values)) => (param_types, param_values),
        // No values forwarded for a plan that declares a schema. Synthesise
        // an empty values object so the schema's own structural rules decide
        // the outcome: empty / all-optional schemas pass; schemas with
        // required fields produce per-field `MissingParam` errors that point
        // at the schema declaration. Anchoring the synthetic span on the
        // schema location keeps those errors attributable.
        (Some(param_types), None) => {
            let empty = Spanned::new(Value::Object(ValueObject::new()), param_types.span());
            (param_types, empty)
        }
        (None, Some(param_values)) => {
            return Err(ParamsValidationError::ValuesWithoutTypes {
                span: param_values.span(),
            });
        }
        (None, None) => {
            return Ok(None);
        }
    };

    let (values_inner, values_span) = param_values.take();
    let Value::Object(values_map) = values_inner else {
        return Err(ParamsValidationError::ValuesNotAnObject {
            span: in_a_file(values_span).unwrap_or_else(|| param_types.span()),
        });
    };

    match param_types.inner() {
        ParamTypes::Struct(map) => {
            let coerced = coerce_struct(map, values_map, values_span, ctx).map_err(Box::new)?;
            Ok(Some(coerced))
        }
        ParamTypes::Union(cases) => {
            if cases.is_empty() {
                return Err(ParamsValidationError::EmptyUnion {
                    span: param_types.span(),
                });
            }

            // Try each case in declaration order. Each attempt consumes a
            // clone of the values map - first match wins. We can't peek the
            // discriminant cheaply because cases share the same `ValueObject`
            // shape, so the cost is N clones for an N-case union. In
            // practice unions are short (the `file` resource has three
            // cases) so this is fine.
            let mut case_errors: Vec<ParamsStructValidationError> = Vec::with_capacity(cases.len());

            for case in cases {
                match coerce_struct(case, values_map.clone(), values_span.clone(), ctx) {
                    Ok(coerced) => return Ok(Some(coerced)),
                    Err(error) => case_errors.push(error),
                }
            }

            Err(ParamsValidationError::Union(UnionCaseErrors(case_errors)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rimu::{Number, SourceId};

    fn ctx() -> ParamsContext {
        ParamsContext::new("/project/root", OsKind::Linux)
    }

    fn empty_span() -> Span {
        Span::new(SourceId::empty(), 0, 0)
    }

    fn file_span(path: &str) -> Span {
        Span::new(SourceId::from(path.to_string()), 0, 0)
    }

    fn struct_schema(fields: Vec<(&str, ParamType, bool)>) -> Spanned<ParamTypes> {
        let mut out = ParamsStruct::new();
        for (name, ty, optional) in fields {
            let mut field = ParamField::new(ty);
            if optional {
                field = field.with_optional();
            }
            out.insert(name.to_string(), Spanned::new(field, empty_span()));
        }
        Spanned::new(ParamTypes::Struct(out), empty_span())
    }

    fn obj(entries: Vec<(&str, Value)>, span: Span) -> Spanned<Value> {
        let mut map = ValueObject::with_capacity(entries.len());
        for (k, v) in entries {
            map.insert(k.to_string(), Spanned::new(v, span.clone()));
        }
        Spanned::new(Value::Object(map), span)
    }

    fn unwrap_object(value: Spanned<Value>) -> ValueObject {
        match value.into_inner() {
            Value::Object(o) => o,
            other => panic!("expected object, got {other:?}"),
        }
    }

    /// A value of the wrong type points at itself where it is written in a
    /// plan file. One given on the command line is in no file, so its error
    /// points at where the schema declares the type.
    #[test]
    fn a_mismatched_value_in_no_file_points_at_its_type_in_the_schema() {
        let declared = Span::new(SourceId::from("/plans/a.lusid".to_string()), 40, 54);
        let mut fields = IndexMap::new();
        fields.insert(
            "count".to_string(),
            Spanned::new(ParamField::new(ParamType::Number), declared.clone()),
        );
        let schema = Spanned::new(ParamTypes::Struct(fields), file_span("/plans/a.lusid"));
        let span_of = |value_span: Span| {
            let values = obj(vec![("count", Value::String("three".into()))], value_span);
            validate(Some(&schema), Some(values), &ctx())
                .unwrap_err()
                .span()
        };

        let written = Span::new(SourceId::from("/plans/b.lusid".to_string()), 7, 14);
        assert_eq!(span_of(written.clone()), Some(written));
        assert_eq!(span_of(empty_span()), Some(declared));
    }

    /// A union is placed by the first of its cases' errors that is in a
    /// file. The first case here takes no parameter, so its one error is
    /// the unknown `count`, a value in no file. The second declares it.
    #[test]
    fn a_union_s_error_skips_an_error_that_is_in_no_file() {
        let declared = Span::new(SourceId::from("/plans/a.lusid".to_string()), 40, 54);
        let mut second = IndexMap::new();
        second.insert(
            "count".to_string(),
            Spanned::new(ParamField::new(ParamType::Number), declared.clone()),
        );
        let schema = Spanned::new(
            ParamTypes::Union(vec![IndexMap::new(), second]),
            file_span("/plans/a.lusid"),
        );
        let values = obj(vec![("count", Value::String("three".into()))], empty_span());

        let err = validate(Some(&schema), Some(values), &ctx()).unwrap_err();
        assert_eq!(err.span(), Some(declared));
    }

    #[test]
    fn returns_none_when_no_schema_and_no_values() {
        assert!(validate(None, None, &ctx()).expect("ok").is_none());
    }

    #[test]
    fn missing_required_field_when_no_values_forwarded() {
        let schema = struct_schema(vec![("path", ParamType::HostPath, false)]);
        let err = validate(Some(&schema), None, &ctx()).unwrap_err();
        let ParamsValidationError::Struct(boxed) = err else {
            panic!("expected Struct error, got {err:?}");
        };
        assert!(matches!(
            boxed.errors.as_slice(),
            [ParamValidationError::MissingParam { key, .. }] if key == "path"
        ));
    }

    #[test]
    fn empty_schema_with_no_values_succeeds() {
        let schema = struct_schema(vec![]);
        let coerced = validate(Some(&schema), None, &ctx())
            .expect("ok")
            .expect("some");
        assert!(unwrap_object(coerced).is_empty());
    }

    #[test]
    fn all_optional_schema_with_no_values_succeeds() {
        let schema = struct_schema(vec![("path", ParamType::HostPath, true)]);
        let coerced = validate(Some(&schema), None, &ctx())
            .expect("ok")
            .expect("some");
        assert!(unwrap_object(coerced).is_empty());
    }

    #[test]
    fn errors_when_values_present_but_no_types() {
        let value = obj(vec![("path", Value::String("./foo".into()))], empty_span());
        let err = validate(None, Some(value), &ctx()).unwrap_err();
        assert!(matches!(
            err,
            ParamsValidationError::ValuesWithoutTypes { .. }
        ));
    }

    #[test]
    fn passes_through_typed_host_path() {
        let schema = struct_schema(vec![("path", ParamType::HostPath, false)]);
        let typed_path = PathBuf::from("/already/absolute");
        let value = obj(
            vec![("path", Value::HostPath(typed_path.clone()))],
            empty_span(),
        );
        let coerced = validate(Some(&schema), Some(value), &ctx())
            .expect("ok")
            .expect("some");
        let map = unwrap_object(coerced);
        match map.get("path").expect("path field").inner() {
            Value::HostPath(p) => assert_eq!(p, &typed_path),
            other => panic!("expected HostPath, got {other:?}"),
        }
    }

    #[test]
    fn coerces_relative_string_using_file_source_dir() {
        let schema = struct_schema(vec![("path", ParamType::HostPath, false)]);
        let span = file_span("/project/root/plans/foo.lusid");
        let value = obj(vec![("path", Value::String("bar".into()))], span);
        let coerced = validate(Some(&schema), Some(value), &ctx())
            .expect("ok")
            .expect("some");
        let map = unwrap_object(coerced);
        match map.get("path").expect("path field").inner() {
            Value::HostPath(p) => assert_eq!(p, &PathBuf::from("/project/root/plans/bar")),
            other => panic!("expected HostPath, got {other:?}"),
        }
    }

    /// A relative string that leads outside the project is refused where
    /// it is made a host path, by the text it was written as: one written
    /// in a plan file, and one given on the command line, which is
    /// resolved against the project's directory.
    #[test]
    fn a_relative_string_for_a_host_path_that_leads_outside_the_project_is_refused_as_written() {
        let schema = struct_schema(vec![("path", ParamType::HostPath, false)]);
        let cases = [
            (file_span("/project/root/plans/foo.lusid"), "../../../bar"),
            (empty_span(), "../bar"),
            (empty_span(), "files/../../bar"),
        ];
        for (span, written) in cases {
            let value = obj(vec![("path", Value::String(written.into()))], span);
            let err = validate(Some(&schema), Some(value), &ctx()).unwrap_err();
            let ParamsValidationError::Struct(boxed) = err else {
                panic!("expected Struct error");
            };
            match boxed.errors.first() {
                Some(ParamValidationError::InvalidParam { error, .. }) => assert!(
                    matches!(
                        error.as_ref(),
                        ValidateValueError::Parse { error, .. } if matches!(
                            error.inner(),
                            ParseError::HostPathOutsideProject { value } if value == written
                        )
                    ),
                    "expected HostPathOutsideProject, got {error:?}"
                ),
                other => panic!("expected InvalidParam, got {other:?}"),
            }
        }
    }

    #[test]
    fn coerces_relative_string_using_ctx_root_path_for_empty_source() {
        let schema = struct_schema(vec![("path", ParamType::HostPath, false)]);
        let value = obj(vec![("path", Value::String("bar".into()))], empty_span());
        let coerced = validate(Some(&schema), Some(value), &ctx())
            .expect("ok")
            .expect("some");
        let map = unwrap_object(coerced);
        match map.get("path").expect("path field").inner() {
            Value::HostPath(p) => assert_eq!(p, &PathBuf::from("/project/root/bar")),
            other => panic!("expected HostPath, got {other:?}"),
        }
    }

    #[test]
    fn rejects_absolute_string_for_host_path() {
        // Forwarded host paths arrive typed as `Value::HostPath` - an
        // absolute *string* for a `host-path` field is a bug
        // (no source-dir to anchor against, no path-typed sender to credit).
        let schema = struct_schema(vec![("path", ParamType::HostPath, false)]);
        let value = obj(
            vec![("path", Value::String("/abs/path".into()))],
            empty_span(),
        );
        let err = validate(Some(&schema), Some(value), &ctx()).unwrap_err();
        let ParamsValidationError::Struct(boxed) = err else {
            panic!("expected Struct error");
        };
        // Pin down the *cause* - the rule a resource's host path is held
        // to, not e.g. a structural `MissingParam`.
        match boxed.errors.first() {
            Some(ParamValidationError::InvalidParam { error, .. }) => {
                assert!(
                    matches!(
                        error.as_ref(),
                        ValidateValueError::Parse { error, .. }
                            if matches!(error.inner(), ParseError::HostPathNotRelative { .. })
                    ),
                    "expected HostPathNotRelative, got {error:?}"
                );
            }
            other => panic!("expected InvalidParam, got {other:?}"),
        }
    }

    /// A value the type refuses is said as a resource's parse error says it:
    /// one of the wrong type by the type it wants and the value it got, as a
    /// plan writes it.
    #[test]
    fn a_value_the_type_refuses_says_why_as_a_resource_s_parse_error_does() {
        for (typ, value, says) in [
            (
                ParamType::Boolean,
                Value::Number(Number::from(1u32)),
                r#"Invalid parameter "p": Expected boolean, got value 1"#,
            ),
            (
                ParamType::HostPath,
                Value::Boolean(false),
                r#"Invalid parameter "p": Expected host-path or relative string, got value false"#,
            ),
            (
                ParamType::HostPath,
                Value::String("/abs/path".into()),
                r#"Invalid parameter "p": Host-path string "/abs/path" must be relative"#,
            ),
            (
                ParamType::TargetPath,
                Value::Boolean(true),
                r#"Invalid parameter "p": Expected target-path or absolute string, got value true"#,
            ),
        ] {
            let schema = struct_schema(vec![("p", typ, false)]);
            let error = validate(
                Some(&schema),
                Some(obj(vec![("p", value)], empty_span())),
                &ctx(),
            )
            .expect_err("the type refuses the value");
            assert_eq!(
                error.to_string(),
                format!("Parameter struct did not match all fields: {says}")
            );
        }
    }

    #[test]
    fn passes_through_typed_target_path() {
        let schema = struct_schema(vec![("path", ParamType::TargetPath, false)]);
        let value = obj(
            vec![("path", Value::TargetPath("/abs".into()))],
            empty_span(),
        );
        let coerced = validate(Some(&schema), Some(value), &ctx())
            .expect("ok")
            .expect("some");
        let map = unwrap_object(coerced);
        match map.get("path").expect("path field").inner() {
            Value::TargetPath(s) => assert_eq!(s, "/abs"),
            other => panic!("expected TargetPath, got {other:?}"),
        }
    }

    #[test]
    fn wraps_absolute_string_as_target_path() {
        let schema = struct_schema(vec![("path", ParamType::TargetPath, false)]);
        let value = obj(vec![("path", Value::String("/abs".into()))], empty_span());
        let coerced = validate(Some(&schema), Some(value), &ctx())
            .expect("ok")
            .expect("some");
        let map = unwrap_object(coerced);
        match map.get("path").expect("path field").inner() {
            Value::TargetPath(s) => assert_eq!(s, "/abs"),
            other => panic!("expected TargetPath, got {other:?}"),
        }
    }

    /// The target-path error `value` gets as the `path` param, written at
    /// `written`, and where it points.
    fn target_path_refused(value: Value, written: Span) -> (ParseError, Option<Span>) {
        let schema = struct_schema(vec![("path", ParamType::TargetPath, false)]);
        let error = validate(
            Some(&schema),
            Some(obj(vec![("path", value)], written)),
            &ctx(),
        )
        .expect_err("the target path is refused");
        let span = error.span();
        let ParamsValidationError::Struct(boxed) = error else {
            panic!("expected Struct error, got {error:?}");
        };
        match boxed.errors.as_slice() {
            [ParamValidationError::InvalidParam { error, .. }] => match error.as_ref() {
                ValidateValueError::Parse { error, .. } => (error.inner().clone(), span),
                error => panic!("expected Parse, got {error:?}"),
            },
            errors => panic!("expected one InvalidParam, got {errors:?}"),
        }
    }

    #[test]
    fn a_relative_target_path_param_is_refused_typed_or_a_string() {
        for value in [Value::String("rel".into()), Value::TargetPath("rel".into())] {
            let (error, _) = target_path_refused(value, empty_span());
            assert!(
                matches!(&error, ParseError::TargetPathNotAbsolute { value } if value == "rel"),
                "{error:?}"
            );
        }
    }

    /// A plan's own `target-path` param is spelled one way by the rule a
    /// resource's is, and is refused at the value the caller wrote.
    #[test]
    fn a_target_path_param_spelled_another_way_is_refused_at_the_value_written() {
        let written = Span::new(SourceId::from("/plans/caller.lusid".to_string()), 21, 34);
        for other in ["/srv/a/../b", "/srv/./b", "/srv//b", "/srv/b/"] {
            for value in [Value::String(other.into()), Value::TargetPath(other.into())] {
                let (error, span) = target_path_refused(value.clone(), written.clone());
                assert!(
                    matches!(&error, ParseError::TargetPathNotOneSpelling { value } if value == other),
                    "{value:?}: {error:?}"
                );
                assert_eq!(span, Some(written.clone()), "{value:?}");
            }
        }
    }

    #[test]
    fn missing_required_field_is_an_error() {
        let schema = struct_schema(vec![("path", ParamType::HostPath, false)]);
        let value = obj(vec![], empty_span());
        let err = validate(Some(&schema), Some(value), &ctx()).unwrap_err();
        let ParamsValidationError::Struct(boxed) = err else {
            panic!("expected Struct error");
        };
        assert!(matches!(
            boxed.errors.first(),
            Some(ParamValidationError::MissingParam { .. })
        ));
    }

    #[test]
    fn optional_missing_field_is_ok() {
        let schema = struct_schema(vec![("path", ParamType::HostPath, true)]);
        let value = obj(vec![], empty_span());
        let coerced = validate(Some(&schema), Some(value), &ctx())
            .expect("ok")
            .expect("some");
        assert!(unwrap_object(coerced).is_empty());
    }

    #[test]
    fn unknown_field_is_an_error() {
        let schema = struct_schema(vec![("path", ParamType::HostPath, true)]);
        let value = obj(
            vec![
                ("path", Value::HostPath("/abs".into())),
                ("extra", Value::String("oops".into())),
            ],
            empty_span(),
        );
        let err = validate(Some(&schema), Some(value), &ctx()).unwrap_err();
        let ParamsValidationError::Struct(boxed) = err else {
            panic!("expected Struct error");
        };
        assert!(boxed.errors.iter().any(|e| matches!(
            e,
            ParamValidationError::UnknownParam { key, .. } if key == "extra"
        )));
    }

    #[test]
    fn union_first_match_wins() {
        let mut a = ParamsStruct::new();
        a.insert(
            "name".into(),
            Spanned::new(ParamField::new(ParamType::String), empty_span()),
        );
        let mut b = ParamsStruct::new();
        b.insert(
            "id".into(),
            Spanned::new(ParamField::new(ParamType::Number), empty_span()),
        );
        let schema = Spanned::new(ParamTypes::Union(vec![a, b]), empty_span());
        let value = obj(
            vec![("id", Value::Number(Number::from(42u32)))],
            empty_span(),
        );
        let coerced = validate(Some(&schema), Some(value), &ctx())
            .expect("ok")
            .expect("some");
        assert!(unwrap_object(coerced).contains_key("id"));
    }

    #[test]
    fn empty_union_is_an_error() {
        let schema = Spanned::new(ParamTypes::Union(Vec::new()), empty_span());
        let value = obj(vec![], empty_span());
        let err = validate(Some(&schema), Some(value), &ctx()).unwrap_err();
        assert!(matches!(err, ParamsValidationError::EmptyUnion { .. }));
    }

    /// Values that are no object are placed where they are written, and
    /// values written in no file, as those given on the command line, by
    /// the schema they were checked against.
    #[test]
    fn values_that_are_no_object_are_placed_by_the_values_or_else_the_schema() {
        let schema = Spanned::new(
            struct_schema(vec![("path", ParamType::String, false)]).into_inner(),
            Span::new(SourceId::from("plan.lusid".to_string()), 1, 2),
        );
        for (values_span, expected, case) in [
            (
                Span::new(SourceId::from("caller.lusid".to_string()), 5, 6),
                Span::new(SourceId::from("caller.lusid".to_string()), 5, 6),
                "values in a file",
            ),
            (
                empty_span(),
                Span::new(SourceId::from("plan.lusid".to_string()), 1, 2),
                "values in no file",
            ),
        ] {
            let values = Spanned::new(Value::Number(Number::from(5u32)), values_span);
            let err = validate(Some(&schema), Some(values), &ctx()).unwrap_err();
            assert!(
                matches!(err, ParamsValidationError::ValuesNotAnObject { .. }),
                "{case}: {err:?}"
            );
            assert_eq!(err.span(), Some(expected), "{case}");
        }
    }
}
