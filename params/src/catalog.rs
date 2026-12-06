//! What a resource type's params are, as data a program can read.
//!
//! A type declares its params in one impl of [`DeclaredParams`]: the
//! [`Shape`]s they take, beside the parser that reads one. The words are a
//! plan author's to read, since the MCP tool `resource_types` returns each
//! shape as it is declared here.
//!
//! The parser decides what a plan may write, and the shapes are held to it
//! by a test in `lusid-resource`,
//! `the_catalog_and_the_parser_agree_for_every_type`, which reads what the
//! parser asked for through [`StructFields::asked`].

use rimu::{Spanned, Value};
use serde::Serialize;

use crate::{
    ParamsContext,
    parse::{ParseError, ParseParams, StructFields},
};

/// The type of a param's value. A scalar is written as the word a plan's
/// own `params` schema has for it, and a list as `list of` its item's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Kind {
    /// A text.
    #[serde(rename = "string")]
    String,

    /// A whole number, zero or more.
    #[serde(rename = "number")]
    Number,

    /// `true` or `false`.
    #[serde(rename = "boolean")]
    Boolean,

    /// A path beside the plan file, written relative to it.
    #[serde(rename = "host-path")]
    HostPath,

    /// An absolute path on the machine the plan is applied to.
    #[serde(rename = "target-path")]
    TargetPath,

    /// A list whose items are each a [`Kind::String`].
    #[serde(rename = "list of string")]
    StringList,

    /// A list whose items are each a [`Kind::HostPath`].
    #[serde(rename = "list of host-path")]
    HostPathList,
}

/// One param of a shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Param {
    /// The key a plan writes it under.
    pub name: &'static str,

    /// The type of its value.
    #[serde(rename = "type")]
    pub kind: Kind,

    /// What it means, in a line.
    pub means: &'static str,
}

impl Param {
    /// The param a plan writes under `name`, of the type `kind`, which
    /// means what `means` says.
    pub const fn new(name: &'static str, kind: Kind, means: &'static str) -> Self {
        Self { name, kind, means }
    }
}

/// The param whose value picks a shape, and the value that picks this one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct When {
    /// The param's name.
    pub param: &'static str,

    /// The value of it that picks the shape.
    pub is: &'static str,

    /// What an item of this shape asks for, in a line.
    pub means: &'static str,
}

/// One shape a type's params take: the params an item of the shape must
/// hold, and those it may. An item fits a shape where it holds every
/// required param and no param the shape lacks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Shape {
    /// What picks this shape among the type's, where a param's value does.
    /// `None` for a type's one shape, and for shapes told apart by which
    /// params an item holds.
    pub when: Option<When>,

    /// The params an item of the shape must hold.
    pub required: &'static [Param],

    /// The params an item of the shape may hold.
    pub optional: &'static [Param],
}

impl Shape {
    /// A shape that no param's value picks.
    pub const fn of(required: &'static [Param], optional: &'static [Param]) -> Self {
        Self {
            when: None,
            required,
            optional,
        }
    }

    /// The shape of an item whose `param` is `is`, which asks for what
    /// `means` says.
    pub const fn when(
        param: &'static str,
        is: &'static str,
        means: &'static str,
        required: &'static [Param],
        optional: &'static [Param],
    ) -> Self {
        Self {
            when: Some(When { param, is, means }),
            required,
            optional,
        }
    }

    /// Every param of the shape, the required ones first.
    pub fn params(&self) -> impl Iterator<Item = &'static Param> {
        self.required.iter().chain(self.optional)
    }
}

/// The params of a resource type: what a plan may write for them, as data,
/// and the parser that reads them.
///
/// The two stand in one impl so that a change to one is made beside the
/// other. A type that implements this has [`ParseParams`], which calls
/// [`parse_fields`](Self::parse_fields) and then refuses any key the parser
/// did not take.
pub trait DeclaredParams: Sized {
    /// What the type manages, in a line.
    const MEANS: &'static str;

    /// Each shape the params take. No two shapes are picked by the same
    /// value, and every shape holds each param once.
    const SHAPES: &'static [Shape];

    /// Read the params out of `fields`, which hold the plan's value. Every
    /// key is asked for through `fields`, and none is left for the caller
    /// to check: [`ParseParams::parse_params`] does.
    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>>;
}

impl<P: DeclaredParams> ParseParams for P {
    fn parse_params(
        value: Spanned<Value>,
        ctx: &ParamsContext,
    ) -> Result<Self, Spanned<ParseError>> {
        let mut fields = StructFields::new(value, ctx)?;
        let params = P::parse_fields(&mut fields)?;
        fields.finish()?;
        Ok(params)
    }
}
