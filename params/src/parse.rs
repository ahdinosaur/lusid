//! One-pass parse-and-validate from a Rimu [`Value`] into a resource's typed
//! `Params`.
//!
//! This is the lusid-side of "Option C" in the params roadmap: the schema
//! ([`ParamType`] / [`ParamTypes`]) and the typed extraction live in the same
//! pass. A resource's `Params` type has [`ParseParams`] through its
//! [`DeclaredParams`](crate::DeclaredParams), which holds the parser beside
//! what it takes, as data. An operation implements [`ParseParams`] itself.
//! Both pull fields out via [`StructFields`].
//!
//! # Path types
//!
//! Rimu carries first-class [`Value::HostPath`] / [`Value::TargetPath`]
//! variants (built via the `host_path("./...")` / `target_path("/...")`
//! stdlib functions). The parsers here accept those variants directly, and
//! also accept plain [`Value::String`]s for plans that pre-date typed paths:
//!
//! - [`parse_host_path`] resolves a relative string against the source
//!   span's parent directory. Absolute strings are rejected - they have no
//!   anchoring source dir to credit, and forwarded host paths arrive
//!   typed. Either way a path that leads outside the project is refused.
//! - [`parse_target_path`] requires an absolute path, typed or a string,
//!   and refuses a second spelling of one location, as `/etc/a/../b`.
//!
//! Once typed paths are universal in plans, the string-fallback arms can go.
//!
//! # Extending
//!
//! New scalar types: write a `parse_<name>(value: Spanned<Value>) -> Result<T, _>`
//! function. New container types compose via [`parse_list`].
//! The convenience `required_*` / `optional_*` methods on [`StructFields`]
//! are sugar - anything they don't cover is one [`StructFields::required`]
//! / [`StructFields::optional`] call away with a custom parser closure.
//!
//! # Span propagation
//!
//! Every parse error is wrapped in a [`Spanned<ParseError>`], so diagnostics
//! point back at the offending value in the source `.lusid` file. Helpers
//! attach the field's span where the field-level error originated, not the
//! enclosing struct.

use std::{
    fmt,
    path::{Path, PathBuf},
};

use displaydoc::Display;
use indexmap::IndexMap;
use rimu::{Number, Span, Spanned, Value};
use thiserror::Error;

use lusid_system::{OsKind, is_relative, name_in_project};

use crate::{
    ParamsContext, SourceName, innermost_span,
    spelling::{leaves_project, resolve_by_text},
};

/// A value an error quotes back, written as a plan writes it: a string or a
/// path in quotes, a list and an object with their items, and no span.
#[derive(Debug, Clone)]
pub struct QuotedValue(Box<Value>);

impl QuotedValue {
    /// The value, to be quoted back as it is.
    pub fn new(value: Value) -> Self {
        Self(Box::new(value))
    }
}

impl fmt::Display for QuotedValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_quoted(&self.0, f)
    }
}

fn write_quoted(value: &Value, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match value {
        Value::String(string) => write!(f, "{string:?}"),
        // Note(cc): a host path is held as rimu resolved it, under the plan
        // file's directory on the worker's machine, so this writes that
        // location and not the source's name in the project.
        Value::HostPath(path) => write!(f, "{:?}", path.display().to_string()),
        Value::TargetPath(path) => write!(f, "{:?}", path.as_str()),
        Value::List(items) => {
            f.write_str("[")?;
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    f.write_str(", ")?;
                }
                write_quoted(item.inner(), f)?;
            }
            f.write_str("]")
        }
        Value::Object(entries) => {
            f.write_str("{")?;
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    f.write_str(", ")?;
                }
                write!(f, "{key:?}: ")?;
                write_quoted(item.inner(), f)?;
            }
            f.write_str("}")
        }
        Value::Null | Value::Boolean(_) | Value::Number(_) | Value::Function(_) => {
            write!(f, "{value}")
        }
    }
}

/// What a value of each type must be, as an error says it: here, and for
/// a plan's declared param by `ParamType`'s `Display`.
pub(crate) mod expected {
    pub const BOOLEAN: &str = "boolean";

    pub const STRING: &str = "string";

    pub const NUMBER: &str = "number";

    pub const LIST: &str = "list";

    pub const OBJECT: &str = "object";

    pub const HOST_PATH: &str = "host-path or relative string";

    pub const TARGET_PATH: &str = "target-path or absolute string";
}

/// Failures while parsing a Rimu value into a typed Rust value.
#[derive(Debug, Clone, Error, Display)]
pub enum ParseError {
    /// Expected {expected}, got value {got}
    TypeMismatch {
        expected: &'static str,
        got: QuotedValue,
    },

    /// Number {value} is not a non-negative integer that fits in u32
    NumberOutOfRangeU32 { value: Number },

    /// Host-path string "{value}" must be relative
    HostPathNotRelative { value: String },

    /// Host-path "{value}" leads outside the project: every file a plan reads lies in the project, the directory that holds lusid.toml
    HostPathOutsideProject { value: String },

    /// Cannot resolve relative host-path "{value}": its value-span source ({source_id:?}) has no parent directory to anchor against. This usually means the value came from CLI `--params` JSON (empty source) or a synthesised string. Declare the field as `host-path` in the plan's params schema so [`crate::validate`] coerces it once at the plan boundary against `ctx.root_path`.
    HostPathNoSourceDir { value: String, source_id: String },

    /// Host-path "{value}" cannot be spelled one way: a ".." in it follows the symlink "{symlink}", so its text and the disk lead to different files
    HostPathDotDotAfterSymlink { value: String, symlink: String },

    /// Target-path string "{value}" must be absolute
    TargetPathNotAbsolute { value: String },

    /// Target-path string "{value}" must be spelled one way: with no "." or ".." part, no empty part and no "/" at its end
    TargetPathNotOneSpelling { value: String },

    /// Target-path string "{value}" must start at a drive's root for windows, as "C:\Users"
    TargetPathNotFromADrive { value: String },

    /// Target-path string "{value}" must be spelled one way for windows: after the drive's root, parts joined by one "\", each a name Windows takes as written, with no "/", no "." or ".." part, no empty part and no "\" at its end
    TargetPathNotOneWindowsSpelling { value: String },

    /// Unit name "{value}" ends in no unit type's suffix, as ".service" or ".timer": write the unit's whole name, as "{value}.service" for a service
    UnitNameWithoutType { value: String },

    /// Unit name "{value}" holds {character:?}, which no unit's name holds: before its type's suffix stand only ASCII letters, digits and ":", "-", "_", ".", "\" and "@"
    UnitNameCharacter { value: String, character: char },

    /// Unit name "{value}" names no unit: a unit's name is one or more characters, then its type's suffix
    UnitNameEmpty { value: String },

    /// Failed to parse list at index {index}: {error}
    ListItem {
        index: usize,
        error: Box<Spanned<ParseError>>,
    },

    /// Failed to parse field "{key}": {error}
    Field {
        key: String,
        error: Box<Spanned<ParseError>>,
    },

    /// Missing required field "{key}"
    MissingField { key: String },

    /// Unknown field "{key}"
    UnknownField { key: String, value: Box<Value> },

    /// Discriminator field "{key}" had unexpected value {got}; expected one of: {expected:?}
    UnknownDiscriminator {
        key: &'static str,
        got: QuotedValue,
        expected: Vec<&'static str>,
    },

    /// Value {got} is invalid: {reason}
    InvalidValue {
        reason: &'static str,
        got: QuotedValue,
    },
}

impl ParseError {
    /// Whether this error, or the innermost error it wraps, refuses a
    /// host path for a `..` that follows a symlink. The symlink is on the
    /// machine the path was read on, so that machine alone can refuse it.
    pub fn dot_dot_after_symlink(&self) -> bool {
        match self {
            Self::ListItem { error, .. } | Self::Field { error, .. } => {
                error.inner().dot_dot_after_symlink()
            }
            Self::HostPathDotDotAfterSymlink { .. } => true,
            Self::TypeMismatch { .. }
            | Self::NumberOutOfRangeU32 { .. }
            | Self::HostPathNotRelative { .. }
            | Self::HostPathOutsideProject { .. }
            | Self::HostPathNoSourceDir { .. }
            | Self::TargetPathNotAbsolute { .. }
            | Self::TargetPathNotOneSpelling { .. }
            | Self::TargetPathNotFromADrive { .. }
            | Self::TargetPathNotOneWindowsSpelling { .. }
            | Self::UnitNameWithoutType { .. }
            | Self::UnitNameCharacter { .. }
            | Self::UnitNameEmpty { .. }
            | Self::MissingField { .. }
            | Self::UnknownField { .. }
            | Self::UnknownDiscriminator { .. }
            | Self::InvalidValue { .. } => false,
        }
    }

    /// The span of the innermost error this one wraps, where it wraps one.
    /// An error that wraps none is placed by the span it is carried under.
    pub fn span(&self) -> Option<Span> {
        match self {
            Self::ListItem { error, .. } | Self::Field { error, .. } => {
                Some(innermost_span(error, Self::span))
            }
            Self::TypeMismatch { .. }
            | Self::NumberOutOfRangeU32 { .. }
            | Self::HostPathNotRelative { .. }
            | Self::HostPathOutsideProject { .. }
            | Self::HostPathNoSourceDir { .. }
            | Self::HostPathDotDotAfterSymlink { .. }
            | Self::TargetPathNotAbsolute { .. }
            | Self::TargetPathNotOneSpelling { .. }
            | Self::TargetPathNotFromADrive { .. }
            | Self::TargetPathNotOneWindowsSpelling { .. }
            | Self::UnitNameWithoutType { .. }
            | Self::UnitNameCharacter { .. }
            | Self::UnitNameEmpty { .. }
            | Self::MissingField { .. }
            | Self::UnknownField { .. }
            | Self::UnknownDiscriminator { .. }
            | Self::InvalidValue { .. } => None,
        }
    }
}

/// Parse a typed Rust value from a Rimu [`Spanned<Value>`].
///
/// Implementors decide how to read their shape out of the dynamic Rimu value.
/// This is the resource-boundary trait: an `@operation/<id>` implements it,
/// and the `Params` type of a `@resource/<id>` has it through its
/// [`DeclaredParams`](crate::DeclaredParams).
///
/// `ctx` holds the project's directory as this machine holds it, which a
/// `host-path` is named within ([`SourceName`]).
pub trait ParseParams: Sized {
    fn parse_params(
        value: Spanned<Value>,
        ctx: &ParamsContext,
    ) -> Result<Self, Spanned<ParseError>>;
}

/// Helper that consumes a Rimu object's fields by name, returning typed values
/// and tracking which keys haven't been read.
///
/// Construct with [`StructFields::new`], call `required_*` / `optional_*` for
/// each declared field, then [`StructFields::finish`] to assert no unknown
/// fields remain.
///
/// `finish` must be called even on the optional path - otherwise extra keys
/// the user passed go undetected. A parser that is handed its fields, as
/// [`DeclaredParams::parse_fields`](crate::DeclaredParams::parse_fields) is,
/// leaves that to its caller.
pub struct StructFields {
    map: IndexMap<String, Spanned<Value>>,
    span: Span,
    asked: Vec<Asked>,
    /// The project's directory, which a `host-path` field is named within.
    root: PathBuf,
    /// The system the plan is for, which a `target-path` field is spelled
    /// for.
    os: OsKind,
}

/// One key a parser asked [`StructFields`] for, and how it asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asked {
    /// The key it asked for.
    pub key: String,

    /// How it asked.
    pub how: How,
}

/// How a parser asked for a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum How {
    /// As a field the value must hold.
    Required,

    /// As a field the value may leave out.
    Optional,

    /// As the field whose value picks the shape, which is one of these.
    OneOf(Vec<&'static str>),

    /// Only for whether it is there, to pick the shape.
    Peeked,
}

impl StructFields {
    /// Take the value apart as an object, in the project `ctx` holds the
    /// directory of. Errors if the value isn't an object.
    pub fn new(value: Spanned<Value>, ctx: &ParamsContext) -> Result<Self, Spanned<ParseError>> {
        let (value, span) = value.take();
        match value {
            Value::Object(map) => Ok(StructFields {
                map,
                span,
                asked: Vec::new(),
                root: ctx.root_path().to_path_buf(),
                os: ctx.os(),
            }),
            other => Err(Spanned::new(
                ParseError::TypeMismatch {
                    expected: expected::OBJECT,
                    got: QuotedValue::new(other),
                },
                span,
            )),
        }
    }

    /// Peek at whether a key is present without consuming it. Useful for
    /// untagged-union dispatch (e.g. apt's `package` vs `packages`).
    pub fn has(&mut self, key: &str) -> bool {
        self.note(key, How::Peeked);
        self.map.contains_key(key)
    }

    /// Each key the parser has asked for, in the order it asked, whether
    /// or not the value holds it. This is what the parser takes, read from
    /// the parser itself, which a resource type's declared shapes are held
    /// to (`DeclaredParams` in `catalog.rs`).
    pub fn asked(&self) -> &[Asked] {
        &self.asked
    }

    fn note(&mut self, key: &str, how: How) {
        self.asked.push(Asked {
            key: key.to_string(),
            how,
        });
    }

    fn take(&mut self, key: &str, how: How) -> Option<Spanned<Value>> {
        self.note(key, how);
        self.map.swap_remove(key)
    }

    fn missing(&self, key: &str) -> Spanned<ParseError> {
        Spanned::new(
            ParseError::MissingField {
                key: key.to_string(),
            },
            self.span.clone(),
        )
    }

    fn wrap_field(key: &str, error: Spanned<ParseError>) -> Spanned<ParseError> {
        let span = error.span().clone();
        Spanned::new(
            ParseError::Field {
                key: key.to_string(),
                error: Box::new(error),
            },
            span,
        )
    }

    /// Read a required field via the supplied `parse` function.
    pub fn required<T, F>(&mut self, key: &str, parse: F) -> Result<T, Spanned<ParseError>>
    where
        F: FnOnce(Spanned<Value>) -> Result<T, Spanned<ParseError>>,
    {
        let value = self
            .take(key, How::Required)
            .ok_or_else(|| self.missing(key))?;
        parse(value).map_err(|error| Self::wrap_field(key, error))
    }

    /// Read an optional field. Returns `Ok(None)` when the key is absent or
    /// when its value is `Null` (so plans can write `field: null` to mean
    /// "use the default").
    pub fn optional<T, F>(&mut self, key: &str, parse: F) -> Result<Option<T>, Spanned<ParseError>>
    where
        F: FnOnce(Spanned<Value>) -> Result<T, Spanned<ParseError>>,
    {
        let Some(value) = self.take(key, How::Optional) else {
            return Ok(None);
        };
        if matches!(value.inner(), Value::Null) {
            return Ok(None);
        }
        parse(value)
            .map(Some)
            .map_err(|error| Self::wrap_field(key, error))
    }

    /// Read a tagged-union discriminator: a required string field whose value
    /// must match one of `expected` (typically the case tags `"present"`,
    /// `"absent"`, etc.). Returns the matched `&'static str` so the caller
    /// can dispatch on it.
    ///
    /// On a mismatch, emits [`ParseError::UnknownDiscriminator`] listing the
    /// allowed tags - better than a generic literal-mismatch when the user
    /// typo'd a tag name.
    pub fn take_discriminator(
        &mut self,
        key: &'static str,
        expected: &[&'static str],
    ) -> Result<&'static str, Spanned<ParseError>> {
        let value = self
            .take(key, How::OneOf(expected.to_vec()))
            .ok_or_else(|| self.missing(key))?;
        let (inner, span) = value.take();
        let Value::String(got) = inner else {
            return Err(Self::wrap_field(
                key,
                Spanned::new(
                    ParseError::TypeMismatch {
                        expected: "string discriminator",
                        got: QuotedValue::new(inner),
                    },
                    span,
                ),
            ));
        };
        match expected.iter().find(|tag| **tag == got).copied() {
            Some(tag) => Ok(tag),
            None => Err(Spanned::new(
                ParseError::UnknownDiscriminator {
                    key,
                    got: QuotedValue::new(Value::String(got)),
                    expected: expected.to_vec(),
                },
                span,
            )),
        }
    }

    /// Convenience: read a required `String` field.
    pub fn required_string(&mut self, key: &str) -> Result<String, Spanned<ParseError>> {
        self.required(key, parse_string)
    }

    /// Convenience: read an optional `String` field.
    pub fn optional_string(&mut self, key: &str) -> Result<Option<String>, Spanned<ParseError>> {
        self.optional(key, parse_string)
    }

    /// Convenience: read a required boolean field.
    pub fn required_bool(&mut self, key: &str) -> Result<bool, Spanned<ParseError>> {
        self.required(key, parse_bool)
    }

    /// Convenience: read an optional boolean field.
    pub fn optional_bool(&mut self, key: &str) -> Result<Option<bool>, Spanned<ParseError>> {
        self.optional(key, parse_bool)
    }

    /// Convenience: read a required u32 (non-negative integer) field.
    pub fn required_u32(&mut self, key: &str) -> Result<u32, Spanned<ParseError>> {
        self.required(key, parse_u32)
    }

    /// Convenience: read an optional u32 (non-negative integer) field.
    pub fn optional_u32(&mut self, key: &str) -> Result<Option<u32>, Spanned<ParseError>> {
        self.optional(key, parse_u32)
    }

    /// Read a required host-path field: the name of the source it leads
    /// to ([`SourceName`]), with the [`Span`] of the value, so a later
    /// failure (e.g. "source missing on disk") can point at the offending
    /// `.lusid` line.
    pub fn required_host_path_spanned(
        &mut self,
        key: &str,
    ) -> Result<Spanned<SourceName>, Spanned<ParseError>> {
        let root = self.root.clone();
        self.required(key, |value| parse_source_name(value, &root))
    }

    /// Convenience: read a required target-path field, returning the absolute
    /// path string verbatim.
    pub fn required_target_path(&mut self, key: &str) -> Result<String, Spanned<ParseError>> {
        let os = self.os;
        self.required(key, |value| parse_target_path(value, os))
    }

    /// Convenience: read an optional target-path field.
    pub fn optional_target_path(
        &mut self,
        key: &str,
    ) -> Result<Option<String>, Spanned<ParseError>> {
        let os = self.os;
        self.optional(key, |value| parse_target_path(value, os))
    }

    /// The system the plan is for: the kind of the declared OS. A parser
    /// whose rule for a value differs by system asks it here.
    pub fn os(&self) -> OsKind {
        self.os
    }

    /// Convenience: read a required `Vec<String>` field.
    pub fn required_string_list(&mut self, key: &str) -> Result<Vec<String>, Spanned<ParseError>> {
        self.required(key, |value| parse_list(value, parse_string))
    }

    /// Convenience: read an optional `Vec<String>` field.
    pub fn optional_string_list(
        &mut self,
        key: &str,
    ) -> Result<Option<Vec<String>>, Spanned<ParseError>> {
        self.optional(key, |value| parse_list(value, parse_string))
    }

    /// Assert no unknown fields remain. Call once after consuming every
    /// declared field.
    ///
    /// Fails fast on the first unknown key (unlike the historic
    /// `validate_struct` which collected all of them). Multi-error reporting
    /// would let plan authors see every typo at once, but means the rest of
    /// the parse must keep going after a hard failure - not worth the
    /// complexity for the resource boundary, where the immediate first
    /// unknown is usually enough to point at.
    pub fn finish(self) -> Result<(), Spanned<ParseError>> {
        if let Some((key, value)) = self.map.into_iter().next() {
            let (inner, span) = value.take();
            return Err(Spanned::new(
                ParseError::UnknownField {
                    key,
                    value: Box::new(inner),
                },
                span,
            ));
        }
        Ok(())
    }
}

/// Parse a Rimu string value.
pub fn parse_string(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let (value, span) = value.take();
    match value {
        Value::String(s) => Ok(s),
        other => Err(Spanned::new(
            ParseError::TypeMismatch {
                expected: expected::STRING,
                got: QuotedValue::new(other),
            },
            span,
        )),
    }
}

/// Parse a Rimu boolean value.
pub fn parse_bool(value: Spanned<Value>) -> Result<bool, Spanned<ParseError>> {
    let (value, span) = value.take();
    match value {
        Value::Boolean(b) => Ok(b),
        other => Err(Spanned::new(
            ParseError::TypeMismatch {
                expected: expected::BOOLEAN,
                got: QuotedValue::new(other),
            },
            span,
        )),
    }
}

/// Parse a Rimu number into the schema's [`Number`] type.
pub fn parse_number(value: Spanned<Value>) -> Result<Number, Spanned<ParseError>> {
    let (value, span) = value.take();
    match value {
        Value::Number(n) => Ok(n),
        other => Err(Spanned::new(
            ParseError::TypeMismatch {
                expected: expected::NUMBER,
                got: QuotedValue::new(other),
            },
            span,
        )),
    }
}

/// Parse a Rimu number as a non-negative `u32`.
pub fn parse_u32(value: Spanned<Value>) -> Result<u32, Spanned<ParseError>> {
    let span = value.span().clone();
    let number = parse_number(value)?;
    number
        .to_u32()
        .ok_or_else(|| Spanned::new(ParseError::NumberOutOfRangeU32 { value: number }, span))
}

/// Parse a host-path field into a [`PathBuf`], for the project at `root`.
///
/// Accepts either:
/// - a [`Value::HostPath`], made by `host_path("./rel")` or from a plan's
///   `host-path` param (already joined to its source dir where it was
///   made), or
/// - a [`Value::String`] holding a *relative* path, which is resolved here
///   against the source span's parent directory - preserving behaviour for
///   plans that wrote `source: "./gitconfig"` rather than
///   `source: host_path("./gitconfig")`.
///
/// Either way the path lies in the project, by its text
/// ([`leaves_project`]): one that leads outside it is refused, whatever
/// lies above the project on this machine. And it is spelled one way, by
/// [`resolve_by_text`]: it holds no `.` and no `..`, so one host file that
/// two plan files reach by different relative paths has one location. A
/// `..` that follows a symlink is refused.
///
/// The result is absolute, under `root`: the worker reads every plan file
/// from under its root, which it holds as an absolute path. No symlink is
/// followed.
pub fn parse_host_path(value: Spanned<Value>, root: &Path) -> Result<PathBuf, Spanned<ParseError>> {
    let (value, span) = value.take();
    let source = span.source();
    let source_dir = Path::new(source.as_str()).parent();
    // A path is named in an error from the plan file's directory where it
    // is under it, which is how the plan wrote it, and else from the
    // project's. Every path a plan can give is joined under one of the
    // two, so the message holds no location on the worker's machine.
    let written = |path: &Path| {
        let under = [source_dir, Some(root)]
            .into_iter()
            .flatten()
            .filter_map(|dir| path.strip_prefix(dir).ok())
            .find(|under| !under.as_os_str().is_empty());
        match under {
            // With `/` between its parts on every system, as a plan
            // writes it.
            Some(under) => name_in_project(OsKind::BUILT_FOR, under),
            None => path.to_path_buf(),
        }
        .to_string_lossy()
        .into_owned()
    };
    let (path, string) = match value {
        Value::HostPath(path) => (path, None),
        Value::String(s) => {
            let value_path = PathBuf::from(&s);
            // Forwarded host paths arrive typed as `Value::HostPath` -
            // an absolute *string* for a `host-path` field is
            // a bug at the call site (no source-dir to anchor against, no
            // path-typed sender to credit). Reject up front.
            if !is_relative(OsKind::BUILT_FOR, &s) {
                return Err(Spanned::new(
                    ParseError::HostPathNotRelative { value: s },
                    span,
                ));
            }
            let Some(source_dir) = source_dir else {
                return Err(Spanned::new(
                    ParseError::HostPathNoSourceDir {
                        value: s,
                        source_id: source.as_str().to_owned(),
                    },
                    span,
                ));
            };
            (source_dir.join(value_path), Some(s))
        }
        other => {
            return Err(Spanned::new(
                ParseError::TypeMismatch {
                    expected: expected::HOST_PATH,
                    got: QuotedValue::new(other),
                },
                span,
            ));
        }
    };
    // Asked of the text before the disk: a `..` that climbs out of a
    // project reached through a symlink follows that symlink, and is
    // outside the project all the same.
    if leaves_project(root, &path) {
        let value = string.unwrap_or_else(|| written(&path));
        return Err(Spanned::new(
            ParseError::HostPathOutsideProject { value },
            span,
        ));
    }
    resolve_by_text(&path).map_err(|error| {
        let error = ParseError::HostPathDotDotAfterSymlink {
            value: written(&error.path),
            symlink: written(&error.symlink),
        };
        Spanned::new(error, span)
    })
}

/// The name of the source a host-path field leads to, for the project at
/// `root`, with the field's span. The path is resolved as
/// [`parse_host_path`] resolves it, and named by where that is
/// ([`SourceName::within`]).
fn parse_source_name(
    value: Spanned<Value>,
    root: &Path,
) -> Result<Spanned<SourceName>, Spanned<ParseError>> {
    let span = value.span();
    let location = parse_host_path(value, root)?;
    Ok(Spanned::new(SourceName::within(root, &location), span))
}

/// Parse a target-path field into an absolute path string on a machine of
/// `os`, the system the plan is for.
///
/// Accepts a [`Value::TargetPath`], or a [`Value::String`]. Either way the
/// path must be absolute and spelled the one way
/// [`lusid_system::is_one_spelling`] allows a path of `os`, so that one
/// location is written one way in every plan. So a Windows entry's plan
/// takes `C:\Users\ada` and refuses `/home/ada`, and a plan for Linux or
/// macOS the reverse, whatever system reads the plan.
pub fn parse_target_path(value: Spanned<Value>, os: OsKind) -> Result<String, Spanned<ParseError>> {
    let (value, span) = value.take();
    let path = match value {
        Value::TargetPath(path) => path.to_string(),
        Value::String(path) => path,
        other => {
            return Err(Spanned::new(
                ParseError::TypeMismatch {
                    expected: expected::TARGET_PATH,
                    got: QuotedValue::new(other),
                },
                span,
            ));
        }
    };
    if !lusid_system::is_absolute(os, &path) {
        let error = match os {
            OsKind::Linux | OsKind::Macos => ParseError::TargetPathNotAbsolute { value: path },
            OsKind::Windows => ParseError::TargetPathNotFromADrive { value: path },
        };
        return Err(Spanned::new(error, span));
    }
    if !lusid_system::is_one_spelling(os, &path) {
        let error = match os {
            OsKind::Linux | OsKind::Macos => ParseError::TargetPathNotOneSpelling { value: path },
            OsKind::Windows => ParseError::TargetPathNotOneWindowsSpelling { value: path },
        };
        return Err(Spanned::new(error, span));
    }
    Ok(path)
}

/// Parse a homogeneous list, applying `parse_item` to each element.
pub fn parse_list<T, F>(value: Spanned<Value>, parse_item: F) -> Result<Vec<T>, Spanned<ParseError>>
where
    F: Fn(Spanned<Value>) -> Result<T, Spanned<ParseError>>,
{
    let (value, span) = value.take();
    let Value::List(items) = value else {
        return Err(Spanned::new(
            ParseError::TypeMismatch {
                expected: expected::LIST,
                got: QuotedValue::new(value),
            },
            span,
        ));
    };

    let mut out = Vec::with_capacity(items.len());
    for (index, item) in items.into_iter().enumerate() {
        let item_span = item.span().clone();
        match parse_item(item) {
            Ok(value) => out.push(value),
            Err(error) => {
                return Err(Spanned::new(
                    ParseError::ListItem {
                        index,
                        error: Box::new(error),
                    },
                    item_span,
                ));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rimu::SourceId;

    fn span(source: &str) -> Span {
        Span::new(SourceId::from(source.to_string()), 0, 0)
    }

    fn empty_span() -> Span {
        Span::new(SourceId::empty(), 0, 0)
    }

    /// A value an error quotes back is written as a plan writes it, nested
    /// or not, with no variant's name and no span: its items' spans hold
    /// the plan file's location on the worker's machine.
    #[test]
    fn a_value_an_error_quotes_back_is_written_as_a_plan_writes_it() {
        let at = |value| Spanned::new(value, span("/root/project/plan.lusid"));
        let object = rimu::ValueObject::from_iter([
            ("on".to_string(), at(Value::Boolean(true))),
            ("to".to_string(), at(Value::Null)),
        ]);
        let value = Value::List(vec![
            at(Value::String("a \"b\"".into())),
            at(Value::Number(3.into())),
            at(Value::Object(object)),
            at(Value::List(vec![])),
        ]);
        let error = ParseError::TypeMismatch {
            expected: expected::STRING,
            got: QuotedValue::new(value),
        };
        assert_eq!(
            error.to_string(),
            r#"Expected string, got value ["a \"b\"", 3, {"on": true, "to": null}, []]"#,
        );
    }

    #[test]
    fn the_fields_keep_each_key_a_parser_asked_for_and_how_whether_or_not_it_is_there() {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        let state = Value::String("present".into());
        map.insert("state".into(), Spanned::new(state, empty_span()));
        let value = Spanned::new(Value::Object(map), empty_span());
        let mut fields = StructFields::new(value, &ParamsContext::new("/project", OsKind::Linux))
            .expect("an object");

        assert!(!fields.has("packages"));
        let state = fields.take_discriminator("state", &["present", "absent"]);
        let name = fields.required_string("name");
        let sudo = fields.optional_bool("sudo");

        assert_eq!(state.ok(), Some("present"));
        assert!(name.is_err(), "the value holds no name");
        assert_eq!(sudo.ok(), Some(None));
        let asked = |key: &str, how| Asked {
            key: key.to_owned(),
            how,
        };
        assert_eq!(
            fields.asked(),
            [
                asked("packages", How::Peeked),
                asked("state", How::OneOf(vec!["present", "absent"])),
                asked("name", How::Required),
                asked("sudo", How::Optional),
            ]
        );
    }

    /// A boolean field reads as the plan wrote it: `false` as much as
    /// `true`, required or optional.
    #[test]
    fn a_boolean_field_reads_as_the_plan_wrote_it_false_as_much_as_true() {
        for written in [false, true] {
            let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
            for key in ["enabled", "sudo"] {
                map.insert(
                    key.into(),
                    Spanned::new(Value::Boolean(written), empty_span()),
                );
            }
            let value = Spanned::new(Value::Object(map), empty_span());
            let mut fields =
                StructFields::new(value, &ParamsContext::new("/project", OsKind::Linux))
                    .expect("an object");

            assert_eq!(fields.required_bool("enabled").ok(), Some(written));
            assert_eq!(fields.optional_bool("sudo").ok(), Some(Some(written)));
        }
    }

    /// The name a parser is given for the host-path `written` in the plan
    /// file `plans/web.lusid` of the project at `root`.
    fn named(root: &str, written: &str) -> SourceName {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        let plan_file = span(&format!("{root}/plans/web.lusid"));
        let source = Value::String(written.into());
        map.insert("source".into(), Spanned::new(source, plan_file));
        let value = Spanned::new(Value::Object(map), empty_span());
        let mut fields =
            StructFields::new(value, &ParamsContext::new(root, OsKind::Linux)).expect("an object");
        let name = fields.required_host_path_spanned("source");
        name.expect("a host path").take().0
    }

    #[test]
    fn a_host_path_field_is_named_by_its_place_in_the_project_whatever_the_project_s_root() {
        let in_project = SourceName::InProject("files/motd".into());
        assert_eq!(named("/project", "../files/motd"), in_project);
        assert_eq!(named("/stage/runs/a/project", "../files/motd"), in_project);
        assert_eq!(named("/stage/runs/b/project", "../files/motd"), in_project);
    }

    /// The refusal of the host path `value`, read in the project at
    /// `/home/ada/project`.
    fn refused_as_outside(value: Value, source: Span) -> String {
        let root = Path::new("/home/ada/project");
        let error = parse_host_path(Spanned::new(value, source.clone()), root).unwrap_err();
        assert_eq!(error.span(), source);
        match error.into_inner() {
            ParseError::HostPathOutsideProject { value } => value,
            other => panic!("expected HostPathOutsideProject, got {other:?}"),
        }
    }

    /// The refusal names the path as the plan wrote it, which holds no
    /// location on the machine that reads the plan.
    #[test]
    fn a_host_path_that_leads_outside_the_project_is_refused_by_the_path_as_the_plan_wrote_it() {
        let web = || span("/home/ada/project/plans/web.lusid");
        let string = |written: &str| Value::String(written.into());
        let typed = |location: &str| Value::HostPath(PathBuf::from(location));

        for written in ["../../shared/motd", "./../files/../../motd"] {
            assert_eq!(refused_as_outside(string(written), web()), written);
        }
        // A typed value was joined to the directory of the plan file that
        // made it. Where that is the file it is read in, it is named as
        // that file wrote it.
        assert_eq!(
            refused_as_outside(typed("/home/ada/project/plans/../../shared/motd"), web()),
            "../../shared/motd"
        );
        // Read in another plan file, or in none, it is named from the
        // project's directory.
        for source in [span("/home/ada/project/shared/tools.lusid"), empty_span()] {
            assert_eq!(
                refused_as_outside(typed("/home/ada/project/plans/../../motd"), source),
                "plans/../../motd"
            );
        }
        // A path that leaves the project and comes back names the
        // directory above the project, which is another on the next
        // machine.
        assert_eq!(
            refused_as_outside(string("../../project/files/motd"), web()),
            "../../project/files/motd"
        );
    }

    #[test]
    fn parse_host_path_passes_through_typed_value() {
        let value = Spanned::new(Value::HostPath(PathBuf::from("/abs/motd")), empty_span());
        let result = parse_host_path(value, Path::new("/abs")).expect("ok");
        assert_eq!(result, PathBuf::from("/abs/motd"));
    }

    #[test]
    fn parse_host_path_resolves_relative_string_against_file_source_dir() {
        let value = Spanned::new(Value::String("bar".into()), span("/plans/foo.lusid"));
        let result = parse_host_path(value, Path::new("/plans")).expect("ok");
        assert_eq!(result, PathBuf::from("/plans/bar"));
    }

    #[test]
    fn parse_host_path_spells_a_path_one_way_whichever_plan_file_reaches_it() {
        let from = |source: &str, written: &str| {
            parse_host_path(
                Spanned::new(Value::String(written.into()), span(source)),
                Path::new("/plans"),
            )
            .expect("ok")
        };
        let shared = PathBuf::from("/plans/shared/motd");
        assert_eq!(from("/plans/a/web.lusid", "../shared/motd"), shared);
        assert_eq!(from("/plans/b/web.lusid", "./../shared/./motd"), shared);
        // A typed value was joined where it was made, and is spelled here.
        let typed = Value::HostPath(PathBuf::from("/plans/a/./../shared/motd"));
        assert_eq!(
            parse_host_path(Spanned::new(typed, empty_span()), Path::new("/plans")).expect("ok"),
            shared
        );
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn parse_host_path_refuses_a_dot_dot_that_follows_a_symlink() {
        let dir = tempfile::tempdir().expect("create the temp dir");
        std::fs::create_dir(dir.path().join("real")).expect("create the real directory");
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("linked"))
            .expect("create the symlink");
        let plan = dir.path().join("plan.lusid");
        let source = plan.to_str().expect("the temp dir's path is UTF-8");

        let value = Spanned::new(Value::String("./linked/../motd".into()), span(source));
        let err = parse_host_path(value, dir.path()).unwrap_err();
        // Both are named from the plan file's directory.
        assert_eq!(
            err.inner().to_string(),
            r#"Host-path "linked/../motd" cannot be spelled one way: a ".." in it follows the symlink "linked", so its text and the disk lead to different files"#
        );
    }

    #[test]
    fn parse_host_path_rejects_absolute_string() {
        // An absolute string for a `host-path` field cannot be a flattened forwarded value.
        let value = Spanned::new(Value::String("/abs".into()), span("/plans/foo.lusid"));
        let err = parse_host_path(value, Path::new("/plans")).unwrap_err();
        assert!(matches!(
            err.inner(),
            ParseError::HostPathNotRelative { .. }
        ));
    }

    /// From the plan file's directory that directory itself has no name,
    /// so where it is the symlink the `..` follows, the refusal names it
    /// by its place in the project: a name a reader can find, and one
    /// that holds no location on the machine.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_refusal_of_a_host_path_names_the_symlink_by_its_place_in_the_project_where_it_is_the_plan_file_s_own_directory()
     {
        let dir = tempfile::tempdir().expect("create the temp dir");
        std::fs::create_dir(dir.path().join("real")).expect("create the real directory");
        let plans = dir.path().join("plans");
        std::os::unix::fs::symlink("real", &plans).expect("create the symlink");
        let plan_file = plans.join("web.lusid");
        let source = plan_file.to_str().expect("the temp dir is UTF-8");

        let value = Spanned::new(Value::String("../motd".into()), span(source));
        let error = parse_host_path(value, dir.path()).unwrap_err();

        match error.inner() {
            ParseError::HostPathDotDotAfterSymlink { value, symlink } => {
                assert_eq!(value, "../motd");
                assert_eq!(symlink, "plans");
            }
            other => panic!("expected HostPathDotDotAfterSymlink, got {other:?}"),
        }
        assert!(error.inner().dot_dot_after_symlink());
    }

    /// Empty span source means the value has no anchoring file (CLI params,
    /// synthesised values). Surface a dedicated error that points at the fix
    /// - declaring the field as `host-path` in the plan's schema.
    #[test]
    fn parse_host_path_empty_source_returns_no_source_dir_error() {
        let value = Spanned::new(Value::String("bar".into()), empty_span());
        let err = parse_host_path(value, Path::new("/plans")).unwrap_err();
        match err.inner() {
            ParseError::HostPathNoSourceDir { value, source_id } => {
                assert_eq!(value, "bar");
                assert_eq!(source_id, "");
            }
            other => panic!("expected HostPathNoSourceDir, got {other:?}"),
        }
    }

    #[test]
    fn parse_target_path_rejects_relative_string() {
        let value = Spanned::new(Value::String("rel".into()), empty_span());
        let err = parse_target_path(value, OsKind::Linux).unwrap_err();
        assert!(matches!(
            err.inner(),
            ParseError::TargetPathNotAbsolute { .. }
        ));
    }

    /// One location has one spelling, so that what is there has one key.
    /// The rule goes by the text alone and follows no symlink.
    #[test]
    fn a_target_path_spelled_another_way_is_refused_at_its_place() {
        let typed = |path: &str| Value::TargetPath(path.into());
        let string = |path: &str| Value::String(path.into());
        let place = span("/plans/foo.lusid");

        for one in ["/", "/etc", "/etc/b", "/etc/.b", "/etc/b..", "/etc/a b"] {
            for value in [typed(one), string(one)] {
                let parsed = parse_target_path(Spanned::new(value, place.clone()), OsKind::Linux);
                assert_eq!(parsed.ok().as_deref(), Some(one), "{one:?}");
            }
        }

        let others = [
            "/etc/a/../b",
            "/etc/./b",
            "/etc//b",
            "//etc/b",
            "/etc/b/",
            "/etc/b/.",
            "/etc/b/..",
            "/.",
            "/..",
            "//",
        ];
        for other in others {
            for value in [typed(other), string(other)] {
                let error = parse_target_path(Spanned::new(value, place.clone()), OsKind::Linux)
                    .expect_err("another spelling of a location is refused");
                assert_eq!(error.span(), place, "{other:?}");
                match error.inner() {
                    ParseError::TargetPathNotOneSpelling { value } => assert_eq!(value, other),
                    error => panic!("expected TargetPathNotOneSpelling, got {error:?}"),
                }
            }
        }
    }

    /// The system is the one the plan is for, whatever system this runs
    /// on, for a typed target path and for a string alike.
    #[test]
    fn a_target_path_is_held_to_the_system_its_plan_is_for_so_a_windows_plan_takes_a_windows_path_and_refuses_a_unix_one_and_a_linux_plan_the_reverse()
     {
        let typed = |path: &str| Value::TargetPath(path.into());
        let string = |path: &str| Value::String(path.into());
        let place = span("/plans/foo.lusid");
        let parsed = |value: Value, os| parse_target_path(Spanned::new(value, place.clone()), os);
        let (unix, windows) = ("/home/ada/motd", r"C:\Users\ada\motd");

        for value in [typed(windows), string(windows)] {
            let taken = parsed(value.clone(), OsKind::Windows);
            assert_eq!(taken.ok().as_deref(), Some(windows));
            for os in [OsKind::Linux, OsKind::Macos] {
                let error = parsed(value.clone(), os).expect_err("a Windows path");
                assert_eq!(error.span(), place, "{os}");
                assert!(
                    matches!(error.inner(), ParseError::TargetPathNotAbsolute { value } if value == windows),
                    "{os}: {error:?}"
                );
            }
        }
        for value in [typed(unix), string(unix)] {
            for os in [OsKind::Linux, OsKind::Macos] {
                let taken = parsed(value.clone(), os);
                assert_eq!(taken.ok().as_deref(), Some(unix), "{os}");
            }
            let error = parsed(value, OsKind::Windows).expect_err("a Unix path");
            assert_eq!(error.span(), place);
            assert!(
                matches!(error.inner(), ParseError::TargetPathNotFromADrive { value } if value == unix),
                "{error:?}"
            );
            assert_eq!(
                error.inner().to_string(),
                r#"Target-path string "/home/ada/motd" must start at a drive's root for windows, as "C:\Users""#
            );
        }
    }

    #[test]
    fn a_windows_target_path_spelled_another_way_or_with_a_part_windows_does_not_take_as_written_is_refused_at_its_place()
     {
        let place = span("/plans/foo.lusid");
        for other in [
            r"C:\Users\ada\",
            r"C:\Users\\ada",
            r"C:\Users\..\ada",
            "C:\\Users/ada",
            // What `+` gives of a path and a string that names a drive.
            r"C:\Users\D:\me",
            r"C:\Users\ada.",
            r"C:\Users\NUL",
        ] {
            for value in [Value::TargetPath(other.into()), Value::String(other.into())] {
                let error = parse_target_path(Spanned::new(value, place.clone()), OsKind::Windows)
                    .expect_err("another spelling of a location is refused");
                assert_eq!(error.span(), place, "{other:?}");
                match error.inner() {
                    ParseError::TargetPathNotOneWindowsSpelling { value } => {
                        assert_eq!(value, other)
                    }
                    error => panic!("expected TargetPathNotOneWindowsSpelling, got {error:?}"),
                }
            }
        }
    }

    /// A typed target path is held to the rule as a string is.
    #[test]
    fn parse_target_path_rejects_a_relative_typed_value() {
        let value = Spanned::new(Value::TargetPath("rel".into()), empty_span());
        let err = parse_target_path(value, OsKind::Linux).unwrap_err();
        assert!(matches!(
            err.inner(),
            ParseError::TargetPathNotAbsolute { .. }
        ));
    }

    #[test]
    fn parse_list_of_host_paths_preserves_per_element_spans() {
        let span_a = span("/plans/a.lusid");
        let span_b = span("/plans/b.lusid");
        let items = Value::List(vec![
            Spanned::new(Value::HostPath(PathBuf::from("/host/a")), span_a.clone()),
            Spanned::new(Value::HostPath(PathBuf::from("/host/b")), span_b.clone()),
        ]);
        let parsed = parse_list(Spanned::new(items, empty_span()), |item| {
            let span = item.span();
            parse_host_path(item, Path::new("/host")).map(|path| Spanned::new(path, span))
        })
        .expect("ok");
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].inner(), &PathBuf::from("/host/a"));
        assert_eq!(parsed[0].span().source().as_str(), "/plans/a.lusid");
        assert_eq!(parsed[1].inner(), &PathBuf::from("/host/b"));
        assert_eq!(parsed[1].span().source().as_str(), "/plans/b.lusid");
    }

    /// An error that wraps others is placed by the innermost, whatever span
    /// each wrapper is carried under. Every parser today reports a wrapped
    /// error at the span its wrapper is carried under, a field's value or a
    /// list's item, so no plan can tell the two apart, and this test builds
    /// the errors by hand.
    #[test]
    fn a_wrapping_error_s_span_is_its_innermost_error_s() {
        let at = |start, end| Span::new(SourceId::empty(), start, end);
        let innermost = Spanned::new(ParseError::MissingField { key: "a".into() }, at(5, 6));
        let item = Spanned::new(
            ParseError::ListItem {
                index: 0,
                error: Box::new(innermost),
            },
            at(3, 8),
        );
        let field = ParseError::Field {
            key: "b".into(),
            error: Box::new(item),
        };
        assert_eq!(field.span(), Some(at(5, 6)));
        assert_eq!(ParseError::MissingField { key: "a".into() }.span(), None);
    }
}
