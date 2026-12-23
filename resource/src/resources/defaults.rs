use std::fmt::Display;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{CommandError, ExitUnderSudo};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::defaults::{DefaultsOperation, DefaultsValue, Real, Setting, defaults},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use lusid_system::OsKind;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::probe::Ran;
use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Scope, Undo,
    UndoReach,
};

/// The value types an item's `type` names, each a plist type `defaults
/// write` has a flag for. A plist type that is not here, as an array, a
/// dictionary, a date or data, is refused by name as the plan is read.
const TYPES: [&str; 4] = ["bool", "int", "float", "string"];

/// The global domain, as `defaults` names it: "'-g' and '-globalDomain'
/// may be used as synonyms for NSGlobalDomain" (defaults(1)).
const GLOBAL_DOMAIN: &str = "NSGlobalDomain";

/// The params of a `defaults` item: one key of one domain, at one value
/// of a written type, or not set.
///
/// Note(cc): a domain is a name, and the machine's settings are named by
/// `sudo: true`, which reads and writes the domain's file under
/// `/Library/Preferences`. So no item names a file by its path, a host's
/// own settings (`-currentHost`) or a container's. Trigger: a setting a
/// description needs that lies in one of those.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DefaultsParams {
    pub domain: String,
    pub key: String,
    /// The value the key is to hold, or `None` for a key that is to be
    /// not set.
    pub value: Option<DefaultsValue>,
    pub sudo: bool,
}

impl DeclaredParams for DefaultsParams {
    const MEANS: &'static str = "One setting of macOS: one key of one domain of the defaults system, at one value, as the `defaults` tool writes it.";

    const SHAPES: &'static [Shape] = {
        const DOMAIN: Param = Param::new(
            "domain",
            Kind::String,
            "The domain's name, as `com.apple.dock`, or `NSGlobalDomain`. A name, and never a path.",
        );
        const KEY: Param = Param::new(
            "key",
            Kind::String,
            "The key within the domain. One key name in two domains is two settings.",
        );
        const STATE: Param = Param::new(
            "state",
            Kind::String,
            "`\"present\"`, which it is where the word is left out: the key holds the value.",
        );
        const SUDO: Param = Param::new(
            "sudo",
            Kind::Boolean,
            "True for a setting of the machine's: it is read and written under `sudo -A`, in the domain's file under `/Library/Preferences`. False where it is left out: the setting is the run's user's own.",
        );
        &[
            Shape::when(
                "type",
                "bool",
                "The key holds a boolean.",
                &[
                    DOMAIN,
                    KEY,
                    Param::new("value", Kind::Boolean, "The boolean the key is to hold."),
                ],
                &[STATE, SUDO],
            ),
            Shape::when(
                "type",
                "int",
                "The key holds an integer.",
                &[
                    DOMAIN,
                    KEY,
                    Param::new(
                        "value",
                        Kind::Number,
                        "The integer the key is to hold: a whole number, which may be less than zero.",
                    ),
                ],
                &[STATE, SUDO],
            ),
            Shape::when(
                "type",
                "float",
                "The key holds a floating point number.",
                &[
                    DOMAIN,
                    KEY,
                    Param::new(
                        "value",
                        Kind::Number,
                        "The number the key is to hold, which may have a fraction and may be less than zero.",
                    ),
                ],
                &[STATE, SUDO],
            ),
            Shape::when(
                "type",
                "string",
                "The key holds a string.",
                &[
                    DOMAIN,
                    KEY,
                    Param::new("value", Kind::String, "The string the key is to hold."),
                ],
                &[STATE, SUDO],
            ),
            Shape::when(
                "state",
                "absent",
                "The key is not set. Such an item holds no `type` and no `value`.",
                &[DOMAIN, KEY],
                &[SUDO],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let (domain, domain_span) = fields.required("domain", |value| {
            let span = value.span().clone();
            Ok((parse_domain(value)?, span))
        })?;
        let key = fields.required("key", parse_key)?;
        // An item with a `type` holds a value. One with neither a `type`
        // nor a `state` lacks its `type`.
        let value = if fields.has("type") || !fields.has("state") {
            let value = match fields.take_discriminator("type", &TYPES)? {
                "bool" => DefaultsValue::Bool(fields.required_bool("value")?),
                "int" => DefaultsValue::Int(fields.required("value", parse_int)?),
                "float" => DefaultsValue::Float(fields.required("value", parse_float)?),
                _ => DefaultsValue::String(fields.required_string("value")?),
            };
            fields.optional("state", parse_present)?;
            Some(value)
        } else {
            fields.take_discriminator("state", &["absent"])?;
            None
        };
        let sudo = fields.optional_bool("sudo")?.unwrap_or(false);
        if sudo && domain == GLOBAL_DOMAIN {
            return Err(refused(
                "the machine's global domain is not held yet: `NSGlobalDomain` is a name of the user's own, and no page of Apple's read for this type says where the machine's lies",
                Value::String(domain),
                domain_span,
            ));
        }
        Ok(DefaultsParams {
            domain,
            key,
            value,
            sudo,
        })
    }
}

fn refused(reason: &'static str, got: Value, span: rimu::Span) -> Spanned<ParseError> {
    let got = QuotedValue::new(got);
    Spanned::new(ParseError::InvalidValue { reason, got }, span)
}

/// A domain's name. A path is refused, since `defaults` reads one as a
/// file and the machine's settings are named with `sudo: true`, and so
/// is a word `defaults` would read as an option.
fn parse_domain(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span().clone();
    let domain = lusid_params::parse_string(value)?;
    let reason = if domain.is_empty() {
        "a domain is a name, as `com.apple.dock`"
    } else if domain.contains('/') || domain == "." || domain == ".." {
        "a domain is a name and never a path: a setting of the machine's is named with `sudo: true`"
    } else if domain.starts_with('-') {
        "a domain is a name and no option of `defaults`: the global domain is `NSGlobalDomain`"
    } else {
        return Ok(domain);
    };
    Err(refused(reason, Value::String(domain), span))
}

fn parse_key(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span().clone();
    let key = lusid_params::parse_string(value)?;
    match key.is_empty() {
        true => Err(refused(
            "a key is one or more characters",
            Value::String(key),
            span,
        )),
        false => Ok(key),
    }
}

/// The `state` of an item that holds a value: `"present"` and no other.
fn parse_present(value: Spanned<Value>) -> Result<(), Spanned<ParseError>> {
    let span = value.span().clone();
    let state = lusid_params::parse_string(value)?;
    match state.as_str() {
        "present" => Ok(()),
        _ => Err(refused(
            "an item with a `type` and a `value` is `\"present\"`: one whose key is to be not set says `state: \"absent\"` and holds neither",
            Value::String(state),
            span,
        )),
    }
}

fn parse_int(value: Spanned<Value>) -> Result<i64, Spanned<ParseError>> {
    let span = value.span().clone();
    let number = lusid_params::parse_number(value)?;
    let whole = number.fract().is_zero().then(|| number.to_i64()).flatten();
    whole.ok_or_else(|| {
        refused(
            "an `int` is a whole number that fits in 64 bits",
            Value::Number(number),
            span,
        )
    })
}

fn parse_float(value: Spanned<Value>) -> Result<Real, Spanned<ParseError>> {
    let span = value.span().clone();
    let number = lusid_params::parse_number(value)?;
    let real = number.to_f64().and_then(Real::new);
    real.ok_or_else(|| refused("a `float` is a number", Value::Number(number), span))
}

impl Display for DefaultsParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let DefaultsParams {
            domain,
            key,
            value,
            sudo,
        } = self;
        write!(f, "Defaults(domain = {domain}, key = {key}")?;
        match value {
            Some(value) => write!(f, ", value = {value}")?,
            None => write!(f, ", state = absent")?,
        }
        if *sudo {
            write!(f, ", sudo")?;
        }
        write!(f, ")")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefaultsResource {
    /// The key holds the value, as the value's type.
    Present {
        setting: Setting,
        value: DefaultsValue,
    },

    /// The key is not set: an item's `state: "absent"`, and the undo of
    /// a key lusid made.
    Absent { setting: Setting },
}

impl DefaultsResource {
    pub fn setting(&self) -> &Setting {
        let (DefaultsResource::Present { setting, .. } | DefaultsResource::Absent { setting }) =
            self;
        setting
    }

    /// Whether the atom is probed and changed under `sudo`: where its
    /// setting is the machine's.
    pub fn sudo(&self) -> bool {
        self.setting().sudo
    }
}

impl Display for DefaultsResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DefaultsResource::Present { setting, value } => {
                write!(f, "Defaults({setting}, value = {value})")
            }
            DefaultsResource::Absent { setting } => write!(f, "Defaults::Absent({setting})"),
        }
    }
}

/// What a probe found of a key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DefaultsState {
    /// `defaults` says the domain is not there, so no key of it is set.
    /// On macOS 26.6.2 it says so of a read of a whole domain alone: a
    /// read of a key, which is what the probe makes, answers
    /// [`NotSet`](Self::NotSet) there.
    NoDomain,

    /// The key is not set, in a domain that is there or in none.
    NotSet,

    /// The key holds this value, of one of the types this type holds.
    Set(DefaultsValue),

    /// The key holds a value of another plist type, as `array`, which is
    /// not read.
    SetAs { plist_type: String },
}

impl DefaultsState {
    /// Whether nothing is there: the key is not set.
    fn nothing_there(&self) -> bool {
        matches!(self, DefaultsState::NoDomain | DefaultsState::NotSet)
    }
}

impl Display for DefaultsState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DefaultsState::NoDomain => write!(f, "Defaults::NoDomain"),
            DefaultsState::NotSet => write!(f, "Defaults::NotSet"),
            DefaultsState::Set(value) => write!(f, "Defaults::Set({value})"),
            DefaultsState::SetAs { plist_type } => write!(f, "Defaults::SetAs({plist_type})"),
        }
    }
}

#[derive(Error, Debug)]
pub enum DefaultsStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error(transparent)]
    Reading(#[from] ReadingError),
}

/// Why what `defaults` came to is no reading of a key.
#[derive(Error, Debug, PartialEq, Eq)]
pub enum ReadingError {
    /// `defaults` failed, and not by saying that the key or the domain
    /// is not there. It is never read as a key that is not set.
    #[error("`defaults` failed, and not for a key or a domain that is not there: {stderr}")]
    Failed { stderr: String },

    /// What `defaults` printed is no text.
    #[error("`defaults` printed what is no text")]
    NotText,

    /// `defaults read-type` printed something other than `Type is` and a
    /// type.
    #[error("`defaults read-type` printed no type: {printed:?}")]
    NoType { printed: String },

    /// `defaults read` printed a value that is not of the type
    /// `defaults read-type` gave for the key.
    #[error("`defaults read` printed {printed:?}, which is no {plist_type}")]
    NotOfItsType {
        plist_type: &'static str,
        printed: String,
    },
}

/// What a read verb of `defaults` answered for a key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
    /// It printed this, less the one line end that closes it.
    Printed(String),

    /// The key is not set: `The domain/default pair of (<domain>, <key>)
    /// does not exist`.
    NoKey,

    /// The domain is not there: `Domain <domain> does not exist`.
    NoDomain,
}

impl Answer {
    /// The answer of a read verb that ran as `ran` says. A read that
    /// failed says why on its stderr, after a line of its own that holds
    /// the time and the process: a key that is not set and a domain that
    /// is not there are answers, and any other failure is the probe's.
    ///
    /// The name in either message is not read: `defaults` writes the
    /// global domain there as `kCFPreferencesAnyApplication`, and a
    /// domain in a container as its file's path.
    pub fn read(ran: &Ran) -> Result<Self, ReadingError> {
        if ran.ok {
            let printed = std::str::from_utf8(&ran.stdout).map_err(|_| ReadingError::NotText)?;
            let printed = printed.strip_suffix('\n').unwrap_or(printed);
            return Ok(Answer::Printed(printed.to_owned()));
        }
        let stderr = String::from_utf8_lossy(&ran.stderr);
        let not_there = |line: &str| {
            let line = line.trim();
            let said = line.strip_suffix(" does not exist")?;
            if said.starts_with("The domain/default pair of (") {
                Some(Answer::NoKey)
            } else if said.starts_with("Domain ") {
                Some(Answer::NoDomain)
            } else {
                None
            }
        };
        stderr
            .lines()
            .find_map(not_there)
            .ok_or_else(|| ReadingError::Failed {
                stderr: stderr.trim().to_owned(),
            })
    }
}

/// A plist type this type holds, as `defaults read-type` names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    Boolean,
    Integer,
    Float,
    String,
}

impl Held {
    fn word(self) -> &'static str {
        match self {
            Held::Boolean => "boolean",
            Held::Integer => "integer",
            Held::Float => "float",
            Held::String => "string",
        }
    }

    /// The value `printed` is, as `defaults read` prints a value of this
    /// type: a boolean as `1` or `0`, a number in digits, and a string
    /// in ASCII ([`string_as_printed`]).
    fn value(self, printed: &str) -> Result<DefaultsValue, ReadingError> {
        let value = match self {
            Held::Boolean => match printed {
                "1" => Some(DefaultsValue::Bool(true)),
                "0" => Some(DefaultsValue::Bool(false)),
                _ => None,
            },
            Held::Integer => printed.parse().ok().map(DefaultsValue::Int),
            Held::Float => {
                let number = printed.parse().ok().and_then(Real::new);
                number.map(DefaultsValue::Float)
            }
            Held::String => string_as_printed(printed).map(DefaultsValue::String),
        };
        value.ok_or_else(|| ReadingError::NotOfItsType {
            plist_type: self.word(),
            printed: printed.to_owned(),
        })
    }
}

/// The string that `defaults read <domain> <key>` printed as `printed`.
///
/// `defaults` prints a string in ASCII alone, as Foundation's non-lossy
/// ASCII encoding writes one, read on macOS 26.6.2:
///
/// - a `\` as `\\`;
/// - a character from U+007F to U+00FF, and a control character such as
///   U+0007, as `\` and three octal digits, so `é` as `\351`;
/// - a character from U+0100 on as `\u` and four hex digits for each of
///   its UTF-16 code units, so `ē` as `\u0113` and one outside the basic
///   plane as two;
/// - everything else as it is, a quote, a tab and a line end among it.
///
/// `None` where a `\` starts none of those, or the code units are no
/// string, as half of a pair is: that is no string as `defaults` prints
/// one, and never a value to compare.
fn string_as_printed(printed: &str) -> Option<String> {
    let mut units: Vec<u16> = Vec::with_capacity(printed.len());
    let mut chars = printed.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            units.extend(c.encode_utf16(&mut [0; 2]).iter());
            continue;
        }
        let unit = match chars.next()? {
            '\\' => u32::from('\\'),
            'u' => digits(&mut chars, None, 4, 16)?,
            first @ '0'..='7' => {
                digits(&mut chars, Some(first), 3, 8).filter(|unit| *unit <= 0xff)?
            }
            _ => return None,
        };
        units.push(u16::try_from(unit).ok()?);
    }
    String::from_utf16(&units).ok()
}

/// The number that `count` digits of `radix` spell: `first`, where it is
/// given, then the next of `chars`. `None` where fewer are there, or one
/// is no digit of the radix.
fn digits(
    chars: &mut std::str::Chars<'_>,
    first: Option<char>,
    count: usize,
    radix: u32,
) -> Option<u32> {
    let mut first = first;
    let mut number = 0;
    for _ in 0..count {
        let digit = first.take().or_else(|| chars.next())?;
        number = number * radix + digit.to_digit(radix)?;
    }
    Some(number)
}

/// What `defaults read-type` says of a key: a type whose value is to be
/// read, or the key's state with nothing more to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypeRead {
    Held(Held),
    Settled(DefaultsState),
}

impl TypeRead {
    /// Read what `defaults read-type <domain> <key>` came to: `Type is`
    /// and the type's name.
    pub fn read(ran: &Ran) -> Result<Self, ReadingError> {
        let printed = match Answer::read(ran)? {
            Answer::Printed(printed) => printed,
            Answer::NoKey => return Ok(TypeRead::Settled(DefaultsState::NotSet)),
            Answer::NoDomain => return Ok(TypeRead::Settled(DefaultsState::NoDomain)),
        };
        let no_type = || ReadingError::NoType {
            printed: printed.clone(),
        };
        let plist_type = printed.strip_prefix("Type is ").ok_or_else(no_type)?;
        let held = [Held::Boolean, Held::Integer, Held::Float, Held::String]
            .into_iter()
            .find(|held| held.word() == plist_type);
        match held {
            Some(held) => Ok(TypeRead::Held(held)),
            None if plist_type.is_empty() || plist_type.contains(char::is_whitespace) => {
                Err(no_type())
            }
            None => Ok(TypeRead::Settled(DefaultsState::SetAs {
                plist_type: plist_type.to_owned(),
            })),
        }
    }
}

/// The state of a key whose type is `held`, from what `defaults read
/// <domain> <key>` came to.
pub fn read_value(held: Held, ran: &Ran) -> Result<DefaultsState, ReadingError> {
    match Answer::read(ran)? {
        Answer::Printed(printed) => Ok(DefaultsState::Set(held.value(&printed)?)),
        Answer::NoKey => Ok(DefaultsState::NotSet),
        Answer::NoDomain => Ok(DefaultsState::NoDomain),
    }
}

/// Whether `found` is the value `wanted`, compared as its type: the same
/// type and the same value, however either was spelled.
///
/// Two floats are the same where `defaults` prints them alike. Read on
/// macOS 26.6.2: `defaults write -float` keeps a number in single
/// precision, and `defaults read` prints that to seven significant
/// digits. So the wanted number is held to what was found in those seven
/// digits of its single precision, and a number written with more reads
/// back as itself.
///
/// Note(cc): a number outside single precision's range, as `1e39`, is
/// held as infinity here, and no reading is one, so such an item is
/// written at each apply. What `defaults` keeps and prints of it was not
/// read. Trigger to refuse it as the plan is read: that reading.
fn same(wanted: &DefaultsValue, found: &DefaultsValue) -> bool {
    match (wanted, found) {
        (DefaultsValue::Float(wanted), DefaultsValue::Float(found)) => {
            let kept = f64::from(wanted.get() as f32);
            seven_digits(kept) == seven_digits(found.get())
        }
        _ => wanted == found,
    }
}

/// `number` to seven significant digits, as one spelling.
fn seven_digits(number: f64) -> String {
    format!("{number:.6e}")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum DefaultsChange {
    /// Write the value. `over` is what the probe found of the key, which
    /// the write replaces: never the value itself.
    Write {
        setting: Setting,
        value: DefaultsValue,
        over: DefaultsState,
    },

    /// Delete the key.
    Delete { setting: Setting },
}

impl Display for DefaultsChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DefaultsChange::Write {
                setting,
                value,
                over,
            } => {
                write!(f, "Defaults::Write({setting}, value = {value}")?;
                match over {
                    DefaultsState::NoDomain | DefaultsState::NotSet => {}
                    DefaultsState::Set(found) => write!(f, ", over = {found}")?,
                    DefaultsState::SetAs { plist_type } => write!(f, ", over = {plist_type}")?,
                }
                write!(f, ")")
            }
            DefaultsChange::Delete { setting } => write!(f, "Defaults::Delete({setting})"),
        }
    }
}

impl ResourceChangeTrait for DefaultsChange {
    fn kind(&self) -> ChangeKind {
        match self {
            DefaultsChange::Write { over, .. } if over.nothing_there() => ChangeKind::Added,
            DefaultsChange::Write { .. } => ChangeKind::Modified,
            DefaultsChange::Delete { .. } => ChangeKind::Removed,
        }
    }
}

/// One start of a read verb of `defaults` over `setting`, under `sudo`
/// where the setting is the machine's.
async fn ask(verb: &str, setting: &Setting) -> Result<Ran, CommandError> {
    let mut cmd = defaults(verb, setting);
    if setting.sudo {
        let asked = cmd.ask_under_sudo().await?;
        return Ok(Ran {
            ok: asked.exit == ExitUnderSudo::Zero,
            stdout: asked.stdout,
            stderr: asked.stderr,
        });
    }
    Ok(cmd.outcome().await?.into())
}

#[derive(Debug, Clone)]
pub struct Defaults;

#[async_trait]
impl ResourceType for Defaults {
    const ID: &'static str = "defaults";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Macos];

    type Params = DefaultsParams;
    type Resource = DefaultsResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let DefaultsParams {
            domain,
            key,
            value,
            sudo,
        } = params;
        let setting = Setting { domain, key, sudo };
        let atom = match value {
            Some(value) => DefaultsResource::Present { setting, value },
            None => DefaultsResource::Absent { setting },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), atom)]
    }

    /// `defaults` asks the preferences daemon of a booted Mac.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// A setting is made from the plan alone.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        First::thing(
            Self::change(resource, state).is_none(),
            state.nothing_there(),
        )
    }

    /// A key lusid made is deleted, by the atom that wants it not set,
    /// whatever it holds by then. The key's scope says whose the setting
    /// is, and its name is the domain, a `/` and the key: a domain holds
    /// no `/`. One lusid changed is never asked for: its value of before
    /// is not kept, so the key stays as it is.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if made.key.aspect().is_some() || !made.first.made() {
            return Undo::Wait;
        }
        let Some((domain, key)) = made.key.name().split_once('/') else {
            return Undo::Wait;
        };
        Undo::Remove(DefaultsResource::Absent {
            setting: Setting {
                domain: domain.to_owned(),
                key: key.to_owned(),
                sudo: made.key.scope() == Scope::System,
            },
        })
    }

    /// The removal deletes a key of the preferences system, which is no
    /// path a key of lusid's names.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The domain, a `/` and the key, in the user's scope for the user's
    /// own setting and in the machine's for one under `sudo`: one key
    /// name in two domains is two keys, and so is one setting of the
    /// user's and of the machine's.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let Setting { domain, key, sudo } = resource.setting();
        AtomKey::new(Self::ID, format!("{domain}/{key}")).in_scope(Scope::of_user(!sudo))
    }

    type State = DefaultsState;
    type StateError = DefaultsStateError;

    /// The probe starts `defaults`, which every Mac holds. Where it is
    /// not there the atom cannot be probed yet, as any program's.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, DefaultsStateError::Command(error) if error.program_not_found())
    }

    /// Read the key's type with `defaults read-type`, then its value
    /// with `defaults read` where the type is one this type holds. Each
    /// runs under `sudo` where the setting is the machine's.
    ///
    /// Note(cc): no test of the suite holds that the probe leaves the
    /// machine as it was, since the suite runs on no Mac's defaults. The
    /// one check is the macos example (`examples/macos`), whose second
    /// apply on a Mac reads its key again and finds it as the first left
    /// it. Trigger: a suite with a defaults system of its own.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let setting = resource.setting();
        let held = match TypeRead::read(&ask("read-type", setting).await?)? {
            TypeRead::Held(held) => held,
            TypeRead::Settled(state) => return Ok(state),
        };
        Ok(read_value(held, &ask("read", setting).await?)?)
    }

    type Change = DefaultsChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match resource {
            DefaultsResource::Present { setting, value } => match state {
                DefaultsState::Set(found) if same(value, found) => None,
                _ => Some(DefaultsChange::Write {
                    setting: setting.clone(),
                    value: value.clone(),
                    over: state.clone(),
                }),
            },
            DefaultsResource::Absent { setting } => match state.nothing_there() {
                true => None,
                false => Some(DefaultsChange::Delete {
                    setting: setting.clone(),
                }),
            },
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let operation = match change {
            DefaultsChange::Write { setting, value, .. } => {
                DefaultsOperation::Write { setting, value }
            }
            DefaultsChange::Delete { setting } => DefaultsOperation::Delete { setting },
        };
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Defaults(operation),
        )]
    }
}

/// Readings of `defaults read-type` and `defaults read`, for the tests.
/// Each was taken on a Mac, macOS 26.6.2 on arm64, with the tool run as a
/// user and by hand:
///
/// - The types but `float`, a boolean as `1` and `0`, an integer, a string
///   in ASCII and one that is empty: keys of the machine's
///   `/Library/Preferences/com.apple.SoftwareUpdate`.
/// - `Type is float`, each float and each string outside plain ASCII:
///   one key of the user's own, written with `defaults write -float` and
///   `-string` and read back. Each pair below is what was written and
///   what `defaults read` then printed.
/// - A key that is not set, whole. A read of a key in a domain that is
///   not there says the same of the pair, by either verb, and never that
///   the domain is not there.
/// - A domain that is not there, whole: the answer to a read of the
///   domain with no key, which the probe never makes.
#[cfg(test)]
mod readings {
    pub const TYPE_BOOLEAN: &str = "Type is boolean\n";
    pub const TYPE_INTEGER: &str = "Type is integer\n";
    pub const TYPE_FLOAT: &str = "Type is float\n";
    pub const TYPE_STRING: &str = "Type is string\n";
    pub const TYPE_ARRAY: &str = "Type is array\n";
    pub const TYPE_DATE: &str = "Type is date\n";

    pub const TRUE: &str = "1\n";
    pub const FALSE: &str = "0\n";
    pub const AN_INTEGER: &str = "0\n";
    pub const A_STRING: &str = "26.6.2 (25G83)\n";
    pub const AN_EMPTY_STRING: &str = "\n";

    /// Floats as `defaults write -float` was given them, and as `defaults
    /// read` printed each: in single precision, to seven digits.
    pub const FLOATS: [(f64, &str); 10] = [
        (0.5, "0.5\n"),
        (48.0, "48\n"),
        (0.1, "0.1\n"),
        (-2.5, "-2.5\n"),
        (1e-7, "1e-07\n"),
        (123456789.125, "1.234568e+08\n"),
        (1.23456749, "1.234568\n"),
        (2.34567849, "2.345679\n"),
        (0.30000000000000004, "0.3\n"),
        (16777217.0, "1.677722e+07\n"),
    ];

    /// Strings as `defaults write -string` was given them, and as
    /// `defaults read` printed each.
    pub const STRINGS: [(&str, &str); 17] = [
        ("tēnā koe", "t\\u0113n\\u0101 koe\n"),
        ("\u{80}", "\\200\n"),
        ("\u{a0}", "\\240\n"),
        ("ÿ", "\\377\n"),
        ("Ā", "\\u0100\n"),
        ("a\u{7f}b", "a\\177b\n"),
        ("bell\u{7}", "bell\\007\n"),
        ("a\\b", "a\\\\b\n"),
        ("a\\u0113b", "a\\\\u0113b\n"),
        ("say \"hi\"", "say \"hi\"\n"),
        ("grin 😀 end", "grin \\ud83d\\ude00 end\n"),
        ("two\nlines", "two\nlines\n"),
        ("tab\there", "tab\there\n"),
        ("  spaced  ", "  spaced  \n"),
        ("é", "\\351\n"),
        ("it's", "it's\n"),
        ("plain left", "plain left\n"),
    ];

    /// The stderr of a read of a key that is not set.
    pub const NO_KEY: &str = "2026-12-22 16:19:56.738 defaults[21010:51586753] \nThe domain/default pair of (lusid.example, greeting) does not exist\n";

    /// The stderr of a read of a key of the machine's that is not set,
    /// where the domain is told as its file.
    pub const NO_KEY_OF_THE_MACHINE: &str = "2026-12-22 16:19:56.698 defaults[20990:51586707] \nThe domain/default pair of (/Library/Preferences/com.apple.SoftwareUpdate, lusid-example-not-set) does not exist\n";

    /// The stderr of a read of a whole domain that is not there.
    pub const NO_DOMAIN: &str =
        "2026-12-22 16:19:33.303 defaults[20844:51586227] \nDomain lusid.example does not exist\n";
}

#[cfg(test)]
mod reading_tests {
    use super::*;

    fn printed(stdout: &str) -> Ran {
        Ran {
            ok: true,
            stdout: stdout.as_bytes().to_vec(),
            stderr: Vec::new(),
        }
    }

    fn failed(stderr: &str) -> Ran {
        Ran {
            ok: false,
            stdout: Vec::new(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    fn real(number: f64) -> DefaultsValue {
        DefaultsValue::Float(Real::new(number).expect("a number"))
    }

    /// The state of a key whose two reads printed `plist_type` and
    /// `value`.
    fn read(plist_type: &str, value: &str) -> Result<DefaultsState, ReadingError> {
        match TypeRead::read(&printed(plist_type))? {
            TypeRead::Held(held) => read_value(held, &printed(value)),
            TypeRead::Settled(state) => Ok(state),
        }
    }

    /// Each value type's recorded reading parses to its value: a boolean
    /// from `1` and `0`, an integer, a float with and without a fraction,
    /// and a string as it is. A type this type does not hold is a state
    /// of its own, with no value read.
    #[test]
    fn the_recorded_reading_of_each_value_type_parses_to_its_value() {
        use readings::*;
        let set = |value| Ok(DefaultsState::Set(value));
        assert_eq!(read(TYPE_BOOLEAN, TRUE), set(DefaultsValue::Bool(true)));
        assert_eq!(read(TYPE_BOOLEAN, FALSE), set(DefaultsValue::Bool(false)));
        assert_eq!(read(TYPE_INTEGER, AN_INTEGER), set(DefaultsValue::Int(0)));
        assert_eq!(read(TYPE_INTEGER, "36\n"), set(DefaultsValue::Int(36)));
        assert_eq!(read(TYPE_INTEGER, "-1\n"), set(DefaultsValue::Int(-1)));
        assert_eq!(read(TYPE_FLOAT, "0.5\n"), set(real(0.5)));
        assert_eq!(read(TYPE_FLOAT, "48\n"), set(real(48.0)));
        assert_eq!(read(TYPE_FLOAT, "1e-07\n"), set(real(1e-7)));
        assert_eq!(read(TYPE_FLOAT, "1.234568e+08\n"), set(real(123456800.0)));
        assert_eq!(
            read(TYPE_STRING, A_STRING),
            set(DefaultsValue::String("26.6.2 (25G83)".into()))
        );
        assert_eq!(
            read(TYPE_STRING, AN_EMPTY_STRING),
            set(DefaultsValue::String(String::new()))
        );
        // A string is what was printed, less the one line end that closes
        // it: its own spaces and line ends are its own.
        assert_eq!(
            read(TYPE_STRING, " two\nlines \n\n"),
            set(DefaultsValue::String(" two\nlines \n".into()))
        );
        assert_eq!(
            read(TYPE_STRING, "1\n"),
            set(DefaultsValue::String("1".into()))
        );
        for (reading, plist_type) in [(TYPE_ARRAY, "array"), (TYPE_DATE, "date")] {
            assert_eq!(
                TypeRead::read(&printed(reading)),
                Ok(TypeRead::Settled(DefaultsState::SetAs {
                    plist_type: plist_type.into()
                }))
            );
        }
    }

    /// `defaults read` prints a string in ASCII alone: each string a Mac
    /// was given reads back from what it printed, one outside ASCII, one
    /// that holds a `\\` and one whose own text is an escape's among them.
    #[test]
    fn a_string_reads_back_from_the_ascii_a_mac_printed_it_in() {
        for (written, printed_as) in readings::STRINGS {
            assert_eq!(
                read(readings::TYPE_STRING, printed_as),
                Ok(DefaultsState::Set(DefaultsValue::String(written.into()))),
                "{printed_as:?}"
            );
        }
        // Either case of a hex digit, and a character `defaults` did not
        // escape, are read as they are.
        assert_eq!(
            read(readings::TYPE_STRING, "\\u00E9 ē\n"),
            Ok(DefaultsState::Set(DefaultsValue::String("é ē".into())))
        );
    }

    /// A `\\` that starts no escape `defaults` prints, and code units that
    /// are no string, fail the probe by name: neither is a value to
    /// compare.
    #[test]
    fn a_string_that_is_not_as_defaults_prints_one_fails_the_probe() {
        for stdout in [
            "a\\\n",
            "a\\x\n",
            "\\u011\n",
            "\\u011g\n",
            "\\35\n",
            "\\358\n",
            "\\777\n",
            "\\ud83d\n",
            "\\ude00\\ud83d\n",
        ] {
            let error = read_value(Held::String, &printed(stdout)).expect_err(stdout);
            assert_eq!(
                error,
                ReadingError::NotOfItsType {
                    plist_type: "string",
                    printed: stdout.trim_end_matches('\n').to_owned(),
                },
                "{stdout:?}"
            );
        }
    }

    /// A key that is not set is told from a domain that is not there,
    /// and each from a read that failed, by either read verb. A failed
    /// read is the probe's failure, and never a key that is not set.
    #[test]
    fn a_key_that_is_not_set_is_told_from_a_domain_that_is_not_there_and_from_a_failed_read() {
        use readings::*;
        let no_key = failed(NO_KEY);
        let no_domain = failed(NO_DOMAIN);
        assert_eq!(Answer::read(&no_key), Ok(Answer::NoKey));
        assert_eq!(
            Answer::read(&failed(NO_KEY_OF_THE_MACHINE)),
            Ok(Answer::NoKey)
        );
        assert_eq!(Answer::read(&no_domain), Ok(Answer::NoDomain));
        assert_eq!(
            TypeRead::read(&no_key),
            Ok(TypeRead::Settled(DefaultsState::NotSet))
        );
        assert_eq!(
            TypeRead::read(&no_domain),
            Ok(TypeRead::Settled(DefaultsState::NoDomain))
        );
        // A key deleted between the two reads.
        assert_eq!(
            read_value(Held::Boolean, &no_key),
            Ok(DefaultsState::NotSet)
        );
        assert_eq!(
            read_value(Held::Boolean, &no_domain),
            Ok(DefaultsState::NoDomain)
        );
        // The global domain's name in the message is another.
        let global = failed(
            "2012-08-07 09:41:02.123 defaults[512:707] \nThe domain/default pair of (kCFPreferencesAnyApplication, key) does not exist\n",
        );
        assert_eq!(Answer::read(&global), Ok(Answer::NoKey));

        for stderr in [
            "",
            "defaults: command failed\n",
            "2020-05-03 21:38:44.129 defaults[28419:688204] Could not write domain com.apple.dock\n",
            "Something else does not exist\n",
        ] {
            let ran = failed(stderr);
            let error = TypeRead::read(&ran).expect_err(stderr);
            assert!(matches!(error, ReadingError::Failed { .. }), "{stderr:?}");
            let error = DefaultsStateError::from(error);
            assert!(
                error
                    .to_string()
                    .starts_with("`defaults` failed, and not for a key or a domain"),
                "{error}"
            );
            // The probe has failed: it is not one to wait on.
            assert!(!Defaults::cannot_probe_yet(&error), "{stderr:?}");
            assert!(read_value(Held::String, &ran).is_err(), "{stderr:?}");
        }
        // A message on the stdout of a read that exited 0 is a value.
        assert_eq!(
            read_value(Held::String, &printed("Domain x does not exist\n")),
            Ok(DefaultsState::Set(DefaultsValue::String(
                "Domain x does not exist".into()
            )))
        );
    }

    /// What is no reading fails the probe by name: a `read-type` that
    /// names no type, and a value that is not of its type.
    #[test]
    fn a_reading_that_names_no_type_or_a_value_that_is_not_of_its_type_fails_the_probe() {
        for stdout in ["", "boolean\n", "Type is \n", "Type is a boolean\n"] {
            let error = TypeRead::read(&printed(stdout)).expect_err(stdout);
            assert!(matches!(error, ReadingError::NoType { .. }), "{stdout:?}");
        }
        for (held, stdout) in [
            (Held::Boolean, "true\n"),
            (Held::Boolean, "2\n"),
            (Held::Integer, "1.5\n"),
            (Held::Integer, "\n"),
            (Held::Float, "half\n"),
            (Held::Float, "NaN\n"),
        ] {
            let error = read_value(held, &printed(stdout)).expect_err(stdout);
            assert!(
                matches!(error, ReadingError::NotOfItsType { .. }),
                "{stdout:?}"
            );
        }
        let not_text = Ran {
            ok: true,
            stdout: vec![0xff, b'\n'],
            stderr: Vec::new(),
        };
        assert_eq!(
            read_value(Held::String, &not_text),
            Err(ReadingError::NotText)
        );
    }
}

#[cfg(test)]
fn test_setting(domain: &str, key: &str, sudo: bool) -> Setting {
    Setting {
        domain: domain.to_owned(),
        key: key.to_owned(),
        sudo,
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    fn params(domain: &str, key: &str, value: Option<DefaultsValue>, sudo: bool) -> DefaultsParams {
        DefaultsParams {
            domain: domain.to_owned(),
            key: key.to_owned(),
            value,
            sudo,
        }
    }

    /// The key holds the domain and the key's name, so one key name in
    /// two domains is two keys. The user's setting and the machine's are
    /// two keys too, and what the item wants of the key is no part of
    /// it.
    #[test]
    fn a_defaults_atom_s_key_is_its_domain_and_its_key_and_one_key_name_in_two_domains_is_two_keys()
    {
        let on = Some(DefaultsValue::Bool(true));
        let keys =
            |domain, key, value, sudo| written_keys::<Defaults>(params(domain, key, value, sudo));
        let dock = keys("com.apple.dock", "autohide", on.clone(), false);
        assert_eq!(dock, ["defaults@user:com.apple.dock/autohide"]);
        let finder = keys("com.apple.finder", "autohide", on.clone(), false);
        assert_eq!(finder, ["defaults@user:com.apple.finder/autohide"]);
        assert_ne!(dock, finder);

        // What the item wants is no part of the key.
        let off = Some(DefaultsValue::Bool(false));
        assert_eq!(keys("com.apple.dock", "autohide", off, false), dock);
        assert_eq!(keys("com.apple.dock", "autohide", None, false), dock);

        // The machine's setting of the same names is another thing.
        let machine = keys("com.apple.dock", "autohide", on.clone(), true);
        assert_eq!(machine, ["defaults:com.apple.dock/autohide"]);
        assert_eq!(keys("com.apple.dock", "autohide", None, true), machine);

        // A key's name is kept as it is, whatever it holds.
        assert_eq!(
            keys("NSGlobalDomain", "com.apple.mouse/tap: behavior", on, false),
            ["defaults@user:NSGlobalDomain/com.apple.mouse/tap: behavior"]
        );
    }

    #[test]
    fn two_defaults_atoms_of_one_key_agree_where_they_want_one_value_and_differ_where_they_do_not()
    {
        let item =
            |value| ResourceParams::Defaults(params("com.apple.dock", "tilesize", value, false));
        let key = "defaults@user:com.apple.dock/tilesize";
        let int = |number| Some(DefaultsValue::Int(number));
        assert_eq!(
            agreement(item(int(36)), item(int(36))),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(item(int(36)), item(int(48))),
            [format!("{key} differs")]
        );
        // One value as two types differs too.
        let float = Some(DefaultsValue::Float(Real::new(36.0).expect("a number")));
        assert_eq!(
            agreement(item(int(36)), item(float)),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(item(int(36)), item(None)),
            [format!("{key} differs")]
        );
    }
}

#[cfg(test)]
mod word_tests {
    use indexmap::IndexMap;
    use rimu::{Number, SourceId, Span};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn text(value: &str) -> Value {
        Value::String(value.into())
    }

    fn number(value: f64) -> Value {
        Value::Number(Number::from_f64(value).expect("a number"))
    }

    fn parsed(fields: &[(&str, Value)]) -> Result<DefaultsParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        DefaultsParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .map_err(Spanned::into_inner)
    }

    /// An item of `more` beside a domain and a key.
    fn item(more: &[(&str, Value)]) -> Result<DefaultsParams, ParseError> {
        let mut fields = vec![
            ("domain", text("com.apple.dock")),
            ("key", text("tilesize")),
        ];
        fields.extend(more.iter().cloned());
        parsed(&fields)
    }

    fn said(more: &[(&str, Value)]) -> String {
        item(more).expect("the item parses").to_string()
    }

    /// The field an item is refused at, and the refusal's words.
    fn refused_at(more: &[(&str, Value)]) -> (String, String) {
        match item(more).expect_err("the item is refused") {
            ParseError::Field { key, error } => (key, error.into_inner().to_string()),
            ParseError::UnknownDiscriminator { key, .. } => {
                (key.to_owned(), "discriminator".into())
            }
            ParseError::MissingField { key } => (key, "missing".into()),
            other => panic!("{other}"),
        }
    }

    /// The value's type is the one the item writes, never one guessed
    /// from the value: each type takes a value of its own kind and no
    /// other.
    #[test]
    fn a_defaults_item_s_value_is_of_the_type_it_writes_and_never_one_guessed_from_the_value() {
        let of = |word: &str, value: Value| said(&[("type", text(word)), ("value", value)]);
        assert_eq!(
            of("bool", Value::Boolean(true)),
            "Defaults(domain = com.apple.dock, key = tilesize, value = bool true)"
        );
        assert_eq!(
            of("int", number(-36.0)),
            "Defaults(domain = com.apple.dock, key = tilesize, value = int -36)"
        );
        // One number as an int and as a float.
        assert_eq!(
            of("float", number(36.0)),
            "Defaults(domain = com.apple.dock, key = tilesize, value = float 36)"
        );
        assert_eq!(
            of("float", number(0.5)),
            "Defaults(domain = com.apple.dock, key = tilesize, value = float 0.5)"
        );
        // A string that looks like a boolean is a string.
        assert_eq!(
            of("string", text("true")),
            "Defaults(domain = com.apple.dock, key = tilesize, value = string \"true\")"
        );
        for (word, value) in [
            ("bool", text("true")),
            ("bool", number(1.0)),
            ("int", text("36")),
            ("int", number(0.5)),
            ("float", text("0.5")),
            ("string", Value::Boolean(true)),
            ("string", number(1.0)),
        ] {
            let (field, _) = refused_at(&[("type", text(word)), ("value", value)]);
            assert_eq!(field, "value", "{word}");
        }
        // A value with no type has none guessed for it.
        let (field, why) = refused_at(&[("value", Value::Boolean(true))]);
        assert_eq!((field.as_str(), why.as_str()), ("type", "missing"));
        let (field, why) = refused_at(&[("type", text("bool"))]);
        assert_eq!((field.as_str(), why.as_str()), ("value", "missing"));
    }

    /// A value type this type does not hold is refused by name as the
    /// plan is read, with the types it does hold.
    #[test]
    fn a_value_type_the_defaults_type_does_not_hold_is_refused_by_name() {
        for word in ["array", "dict", "data", "date", "boolean", "integer"] {
            let error = item(&[("type", text(word)), ("value", text("x"))]).expect_err(word);
            let ParseError::UnknownDiscriminator { key, expected, .. } = &error else {
                panic!("{word}: {error}");
            };
            assert_eq!(*key, "type");
            assert_eq!(expected, &["bool", "int", "float", "string"]);
            assert!(error.to_string().contains(&format!("{word:?}")), "{error}");
        }
    }

    /// An item whose key is to be not set says `state: "absent"`, and
    /// holds no type and no value.
    #[test]
    fn a_defaults_item_that_wants_its_key_not_set_says_absent_and_holds_no_type_and_no_value() {
        assert_eq!(
            said(&[("state", text("absent"))]),
            "Defaults(domain = com.apple.dock, key = tilesize, state = absent)"
        );
        assert_eq!(
            said(&[("state", text("absent")), ("sudo", Value::Boolean(true))]),
            "Defaults(domain = com.apple.dock, key = tilesize, state = absent, sudo)"
        );
        let typed = [("type", text("int")), ("value", number(36.0))];
        let with = |state: &str| {
            let mut fields = typed.to_vec();
            fields.push(("state", text(state)));
            fields
        };
        assert_eq!(said(&with("present")), said(&typed));
        let (field, _) = refused_at(&with("absent"));
        assert_eq!(field, "state");
        let error = item(&[("state", text("absent")), ("value", number(36.0))])
            .expect_err("an absent key takes no value");
        assert!(
            matches!(&error, ParseError::UnknownField { key, .. } if key == "value"),
            "{error}"
        );
    }

    /// A domain is a name: a path, an option of `defaults` and nothing
    /// are each refused at the domain, and so is the machine's global
    /// domain.
    #[test]
    fn a_defaults_item_s_domain_is_a_name_and_never_a_path_or_an_option() {
        let with_domain = |domain: &str, sudo: bool| {
            parsed(&[
                ("domain", text(domain)),
                ("key", text("k")),
                ("type", text("bool")),
                ("value", Value::Boolean(true)),
                ("sudo", Value::Boolean(sudo)),
            ])
        };
        for domain in [
            "",
            "/Library/Preferences/com.apple.loginwindow",
            "~/Desktop/TestFile",
            "Preferences/com.apple.dock",
            "..",
            ".",
            "-g",
            "-app",
        ] {
            let error = with_domain(domain, false).expect_err(domain);
            assert!(
                matches!(&error, ParseError::Field { key, .. } if key == "domain"),
                "{domain}: {error}"
            );
        }
        assert!(with_domain("NSGlobalDomain", false).is_ok());
        let error = with_domain("NSGlobalDomain", true).expect_err("not held yet");
        assert!(
            error
                .to_string()
                .contains("the machine's global domain is not held yet"),
            "{error}"
        );
        let error = parsed(&[
            ("domain", text("com.apple.dock")),
            ("key", text("")),
            ("state", text("absent")),
        ])
        .expect_err("a key is not empty");
        assert!(
            matches!(&error, ParseError::Field { key, .. } if key == "key"),
            "{error}"
        );
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    fn real(number: f64) -> DefaultsValue {
        DefaultsValue::Float(Real::new(number).expect("a number"))
    }

    fn wants(value: DefaultsValue) -> DefaultsResource {
        DefaultsResource::Present {
            setting: test_setting("com.apple.dock", "tilesize", false),
            value,
        }
    }

    fn gone() -> DefaultsResource {
        DefaultsResource::Absent {
            setting: test_setting("com.apple.dock", "tilesize", false),
        }
    }

    fn operations(change: DefaultsChange) -> Vec<String> {
        let operations = crate::key::leaves(Defaults::operations(change));
        operations.iter().map(Operation::to_string).collect()
    }

    /// Each pair of wanted and found. A wanted value is written where
    /// the key is not set, holds another value or holds another type,
    /// and nothing changes where it holds the value. A key wanted not
    /// set is deleted where it holds anything.
    #[test]
    fn a_defaults_atom_s_change_is_a_write_a_delete_or_none_for_each_pair_of_wanted_and_found() {
        use DefaultsState::{NoDomain, NotSet, Set, SetAs};
        let int = DefaultsValue::Int;
        let array = || SetAs {
            plist_type: "array".into(),
        };
        let wanted = wants(int(36));

        assert!(Defaults::change(&wanted, &Set(int(36))).is_none());
        for (found, kind, said) in [
            (
                NotSet,
                ChangeKind::Added,
                "Defaults::Write(domain = com.apple.dock, key = tilesize, value = int 36)",
            ),
            (
                NoDomain,
                ChangeKind::Added,
                "Defaults::Write(domain = com.apple.dock, key = tilesize, value = int 36)",
            ),
            (
                Set(int(48)),
                ChangeKind::Modified,
                "Defaults::Write(domain = com.apple.dock, key = tilesize, value = int 36, over = int 48)",
            ),
            (
                Set(real(36.0)),
                ChangeKind::Modified,
                "Defaults::Write(domain = com.apple.dock, key = tilesize, value = int 36, over = float 36)",
            ),
            (
                Set(DefaultsValue::String("36".into())),
                ChangeKind::Modified,
                "Defaults::Write(domain = com.apple.dock, key = tilesize, value = int 36, over = string \"36\")",
            ),
            (
                array(),
                ChangeKind::Modified,
                "Defaults::Write(domain = com.apple.dock, key = tilesize, value = int 36, over = array)",
            ),
        ] {
            let change = Defaults::change(&wanted, &found).expect("a write");
            assert_eq!(change.kind(), kind, "{found}");
            assert_eq!(change.to_string(), said, "{found}");
            assert_eq!(
                operations(change),
                ["Defaults::Write(domain = com.apple.dock, key = tilesize, value = int 36)"],
                "{found}"
            );
        }

        for found in [NotSet, NoDomain] {
            assert!(Defaults::change(&gone(), &found).is_none(), "{found}");
        }
        for found in [Set(int(36)), array()] {
            let change = Defaults::change(&gone(), &found).expect("a delete");
            assert_eq!(change.kind(), ChangeKind::Removed, "{found}");
            let said = "Defaults::Delete(domain = com.apple.dock, key = tilesize)";
            assert_eq!(change.to_string(), said, "{found}");
            assert_eq!(operations(change), [said], "{found}");
        }
    }

    /// A value `defaults` prints another way than it was written is no
    /// change: the two are compared as their type. A boolean written as
    /// `true` reads back as `1`, a float written as `48.0` as `48`, a
    /// float in the seven digits its single precision prints as, and a
    /// string outside ASCII in escapes.
    #[test]
    fn a_value_read_back_in_another_spelling_of_the_same_type_is_no_change() {
        use readings::*;
        let found = |plist_type: &str, value: &str| {
            let ran = |stdout: &str| Ran {
                ok: true,
                stdout: stdout.as_bytes().to_vec(),
                stderr: Vec::new(),
            };
            let TypeRead::Held(held) = TypeRead::read(&ran(plist_type)).expect("a type") else {
                panic!("{plist_type}: a type this type holds");
            };
            read_value(held, &ran(value)).expect("a value")
        };
        let unchanged = |wanted: DefaultsValue, plist_type: &str, value: &str| {
            Defaults::change(&wants(wanted), &found(plist_type, value)).is_none()
        };
        assert!(unchanged(DefaultsValue::Bool(true), TYPE_BOOLEAN, TRUE));
        assert!(unchanged(DefaultsValue::Bool(false), TYPE_BOOLEAN, FALSE));
        assert!(!unchanged(DefaultsValue::Bool(true), TYPE_BOOLEAN, FALSE));
        assert!(unchanged(DefaultsValue::Int(0), TYPE_INTEGER, AN_INTEGER));
        // Each float a Mac was given is the one it printed back.
        for (written, printed_as) in FLOATS {
            assert!(
                unchanged(real(written), TYPE_FLOAT, printed_as),
                "{written}"
            );
        }
        assert!(unchanged(real(0.5), TYPE_FLOAT, "0.50\n"));
        assert!(unchanged(real(0.1), TYPE_FLOAT, "0.1000000014901161\n"));
        assert!(!unchanged(real(0.1), TYPE_FLOAT, "0.2\n"));
        assert!(!unchanged(real(1.234567), TYPE_FLOAT, "1.234568\n"));
        assert!(!unchanged(real(-2.5), TYPE_FLOAT, "2.5\n"));
        assert!(unchanged(
            DefaultsValue::String("26.6.2 (25G83)".into()),
            TYPE_STRING,
            A_STRING
        ));
        let (written, printed_as) = STRINGS[0];
        let wanted = DefaultsValue::String(written.into());
        assert!(unchanged(wanted, TYPE_STRING, printed_as), "{written}");

        // The same digits as another type are another value.
        assert!(!unchanged(DefaultsValue::Bool(true), TYPE_INTEGER, "1\n"));
        assert!(!unchanged(DefaultsValue::Int(1), TYPE_BOOLEAN, TRUE));
        assert!(!unchanged(DefaultsValue::Int(48), TYPE_FLOAT, "48\n"));
        assert!(!unchanged(
            DefaultsValue::String("1".into()),
            TYPE_INTEGER,
            "1\n"
        ));
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;
    use crate::{Resource, UnderSudo};

    /// A user's setting starts no `sudo`, for its probe or for its
    /// change, and one with `sudo: true` is read and written under it.
    #[test]
    fn a_user_s_setting_starts_no_sudo_and_one_with_sudo_is_read_and_written_under_it() {
        for sudo in [false, true] {
            let setting = test_setting("com.apple.loginwindow", "DisableFDEAutoLogin", sudo);
            let present = DefaultsResource::Present {
                setting: setting.clone(),
                value: DefaultsValue::Bool(true),
            };
            let absent = DefaultsResource::Absent { setting };
            for (atom, state) in [
                (present, DefaultsState::NotSet),
                (absent, DefaultsState::Set(DefaultsValue::Bool(true))),
            ] {
                let change = Defaults::change(&atom, &state).expect("a change");
                for operation in crate::key::leaves(Defaults::operations(change)) {
                    assert_eq!(operation.under_sudo(), sudo, "{operation}");
                }
                let atom = Resource::Defaults(atom);
                let UnderSudo { probe, change } = atom.under_sudo();
                assert_eq!((probe, change), (sudo, sudo), "{atom}");
                assert!(!atom.never_as_root(), "{atom}");
            }
        }
    }

    #[tokio::test]
    async fn a_defaults_atom_cannot_be_probed_yet_where_defaults_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Defaults::cannot_probe_yet(&error.into()))
            .await;
    }

    fn params(value: Option<DefaultsValue>) -> DefaultsParams {
        DefaultsParams {
            domain: "com.apple.dock".into(),
            key: "autohide".into(),
            value,
            sudo: false,
        }
    }

    #[test]
    fn a_defaults_atom_is_a_plan_error_offline() {
        for value in [Some(DefaultsValue::Bool(true)), None] {
            assert_eq!(
                crate::key::offline_answers::<Defaults>(params(value)),
                [Offline::PlanError]
            );
        }
    }

    #[test]
    fn a_defaults_atom_fetches_nothing() {
        for value in [Some(DefaultsValue::Bool(true)), None] {
            assert_eq!(
                crate::key::fetch_answers::<Defaults>(params(value)),
                [crate::Fetch::Nothing]
            );
        }
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    /// A key that was not set, in a domain that is there or not, reads
    /// as made. One that held another value, or a value of a type that
    /// is not read, reads as changed, and one as wanted as found.
    #[test]
    fn a_key_that_was_not_set_reads_as_made_and_one_that_held_another_value_as_changed() {
        use DefaultsState::{NoDomain, NotSet, Set, SetAs};
        let on = DefaultsValue::Bool(true);
        let setting = test_setting("com.apple.dock", "autohide", false);
        let wanted = DefaultsResource::Present {
            setting: setting.clone(),
            value: on.clone(),
        };
        let array = SetAs {
            plist_type: "array".into(),
        };
        for (state, did) in [
            (NotSet, Did::Made),
            (NoDomain, Did::Made),
            (Set(on.clone()), Did::Found),
            (Set(DefaultsValue::Bool(false)), Did::Changed),
            (array.clone(), Did::Changed),
        ] {
            assert_eq!(
                Defaults::first(&wanted, &state),
                First::Thing(did),
                "{state}"
            );
        }

        // An atom that wants the key not set is never made.
        let gone = DefaultsResource::Absent { setting };
        for (state, did) in [
            (NotSet, Did::Found),
            (NoDomain, Did::Found),
            (Set(on), Did::Changed),
            (array, Did::Changed),
        ] {
            assert_eq!(Defaults::first(&gone, &state), First::Thing(did), "{state}");
        }
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn undo_of(key: &AtomKey, did: Did) -> Undo<DefaultsResource> {
        Defaults::undo(&Made {
            key,
            sudo: key.scope() == Scope::System,
            first: First::Thing(did),
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    /// A key lusid made is deleted by the atom that wants it not set, of
    /// the entry's own key: the user's with no `sudo` and the machine's
    /// under it. A key lusid found or changed has no undo, and neither
    /// has a key with no domain.
    #[test]
    fn the_undo_of_a_key_lusid_made_wants_it_not_set_and_a_key_lusid_changed_has_none() {
        for (written, domain, name, sudo) in [
            (
                "defaults@user:com.apple.dock/autohide",
                "com.apple.dock",
                "autohide",
                false,
            ),
            (
                "defaults:com.apple.loginwindow/DisableFDEAutoLogin",
                "com.apple.loginwindow",
                "DisableFDEAutoLogin",
                true,
            ),
            (
                "defaults@user:NSGlobalDomain/com.apple.mouse/tap: behavior",
                "NSGlobalDomain",
                "com.apple.mouse/tap: behavior",
                false,
            ),
        ] {
            let key: AtomKey = written.parse().expect("a key");
            let Undo::Remove(undo) = undo_of(&key, Did::Made) else {
                panic!("{written}: a key lusid made has an undo");
            };
            let setting = test_setting(domain, name, sudo);
            assert_eq!(undo, DefaultsResource::Absent { setting });
            assert_eq!(Defaults::key(&undo, &""), key);
            assert_eq!(undo.sudo(), sudo);

            let held = DefaultsState::Set(DefaultsValue::Bool(true));
            let change = Defaults::change(&undo, &held).expect("a key that is set goes");
            assert_eq!(change.kind(), ChangeKind::Removed);
            let operations = crate::key::leaves(Defaults::operations(change));
            let [operation] = operations.as_slice() else {
                panic!("{written}: one operation");
            };
            assert!(operation.to_string().starts_with("Defaults::Delete("));
            assert_eq!(operation.under_sudo(), sudo);
            assert!(Defaults::change(&undo, &DefaultsState::NotSet).is_none());

            for did in [Did::Found, Did::Changed] {
                assert_eq!(undo_of(&key, did), Undo::Wait, "{written}");
            }
        }
        let no_domain = AtomKey::new("defaults", "autohide");
        assert_eq!(undo_of(&no_domain, Did::Made), Undo::Wait);
        let aspect = AtomKey::new("defaults", "com.apple.dock/autohide").with_aspect("type");
        assert_eq!(undo_of(&aspect, Did::Made), Undo::Wait);
    }
}
