use std::fmt::Display;

use async_trait::async_trait;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::registry::{
        Hive, NOT_THERE, Place, ReadError, Reading, RegistryData, RegistryOperation, data_of,
        key_of, read, read_at_most, type_name,
    },
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use lusid_system::OsKind;

use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Scope, Undo,
    UndoReach,
};

/// The value types an item's `type` names, each by Windows's own name
/// for it. A type that is not here, as `REG_MULTI_SZ`, `REG_BINARY` or
/// `REG_NONE`, is refused by name as the plan is read.
const TYPES: [&str; 4] = ["REG_SZ", "REG_EXPAND_SZ", "REG_DWORD", "REG_QWORD"];

/// The params of a `registry` item: one named value of one key, at one
/// type and data, or not set.
///
/// Note(cc): a key's unnamed value, its "(Default)", is not held: a
/// `name` is one or more characters. Trigger: a setting a description
/// needs that lies in one.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RegistryParams {
    pub place: Place,

    /// The data the value is to hold, or `None` for a value that is to
    /// be not set.
    pub data: Option<RegistryData>,
}

impl DeclaredParams for RegistryParams {
    const MEANS: &'static str = "One value of the Windows registry: one named value of one key, at one type and data. A key that is not there is made to hold it, and no key is ever removed.";

    const SHAPES: &'static [Shape] = {
        const KEY: Param = Param::new(
            "key",
            Kind::String,
            "The key, from its hive: `HKCU\\\\...`, the hive of the run's user, or `HKLM\\\\...`, the machine's, as a plan's string writes a `\\`. No other hive, and no other spelling of the two.",
        );
        const NAME: Param = Param::new(
            "name",
            Kind::String,
            "The value's name within the key. One name under two keys is two values.",
        );
        const STATE: Param = Param::new(
            "state",
            Kind::String,
            "`\"present\"`, which it is where the word is left out: the value holds the data.",
        );
        const SUDO: Param = Param::new(
            "sudo",
            Kind::Boolean,
            "True for a value under `HKLM`, which is the machine's and an administrator's run applies, and which is refused without it. False, or left out, for a value under `HKCU`, which is refused with it.",
        );
        &[
            Shape::when(
                "type",
                "REG_SZ",
                "The value holds a string.",
                &[
                    KEY,
                    NAME,
                    Param::new("data", Kind::String, "The string the value is to hold."),
                ],
                &[STATE, SUDO],
            ),
            Shape::when(
                "type",
                "REG_EXPAND_SZ",
                "The value holds a string in which a program that reads it expands each `%NAME%`.",
                &[
                    KEY,
                    NAME,
                    Param::new(
                        "data",
                        Kind::String,
                        "The string the value is to hold, as written: lusid expands nothing in it.",
                    ),
                ],
                &[STATE, SUDO],
            ),
            Shape::when(
                "type",
                "REG_DWORD",
                "The value holds a number of 32 bits.",
                &[
                    KEY,
                    NAME,
                    Param::new(
                        "data",
                        Kind::Number,
                        "The number the value is to hold: a whole number from 0 to 4294967295.",
                    ),
                ],
                &[STATE, SUDO],
            ),
            Shape::when(
                "type",
                "REG_QWORD",
                "The value holds a number of 64 bits.",
                &[
                    KEY,
                    NAME,
                    Param::new(
                        "data",
                        Kind::Number,
                        "The number the value is to hold: a whole number from 0 to 18446744073709551615.",
                    ),
                ],
                &[STATE, SUDO],
            ),
            Shape::when(
                "state",
                "absent",
                "The value is not set. Such an item holds no `type` and no `data`. Its key stays.",
                &[KEY, NAME],
                &[SUDO],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let ((hive, key), key_as_written) = fields.required("key", |value| {
            let as_written = value.clone();
            Ok((parse_key(value)?, as_written))
        })?;
        let name = fields.required("name", parse_name)?;
        // An item with a `type` holds data. One with neither a `type`
        // nor a `state` lacks its `type`.
        let data = if fields.has("type") || !fields.has("state") {
            let data = match fields.take_discriminator("type", &TYPES)? {
                "REG_SZ" => RegistryData::Sz(fields.required("data", parse_text)?),
                "REG_EXPAND_SZ" => RegistryData::ExpandSz(fields.required("data", parse_text)?),
                "REG_DWORD" => RegistryData::Dword(fields.required("data", parse_dword)?),
                _ => RegistryData::Qword(fields.required("data", parse_qword)?),
            };
            fields.optional("state", parse_present)?;
            Some(data)
        } else {
            fields.take_discriminator("state", &["absent"])?;
            None
        };
        // The hive says whose the value is, and a run's side is read from
        // it. The mark is held to the hive, so that a plan's reader sees
        // an administrator's item, and is not kept.
        let place = Place { hive, key, name };
        let is_the_machine_s = place.is_the_machine_s();
        let marked = fields.optional("sudo", |value| {
            let span = value.span().clone();
            match lusid_params::parse_bool(value)? {
                true if !is_the_machine_s => Err(refused(
                    "a value under `HKCU` is the run's user's own, which an administrator's run does not apply: take `sudo: true` off the item",
                    Value::Boolean(true),
                    span,
                )),
                marked => Ok(marked),
            }
        })?;
        if is_the_machine_s && marked != Some(true) {
            let (written, span) = key_as_written.take();
            return Err(refused(
                "a value under `HKLM` is the machine's, which an administrator's run applies: mark the item `sudo: true`",
                written,
                span,
            ));
        }
        Ok(RegistryParams { place, data })
    }
}

fn refused(reason: &'static str, got: Value, span: rimu::Span) -> Spanned<ParseError> {
    let got = QuotedValue::new(got);
    Spanned::new(ParseError::InvalidValue { reason, got }, span)
}

/// A key: one of the two hives lusid takes, then the key under it
/// ([`key_of`]).
fn parse_key(value: Spanned<Value>) -> Result<(Hive, String), Spanned<ParseError>> {
    let span = value.span().clone();
    let written = lusid_params::parse_string(value)?;
    match key_of(&written) {
        Ok((hive, key)) => Ok((hive, key.to_owned())),
        Err(no_key) => Err(refused(no_key.words(), Value::String(written), span)),
    }
}

/// A text Windows takes whole: one that holds no zero character, where
/// a call there ends a text.
fn parse_text(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span().clone();
    let text = lusid_params::parse_string(value)?;
    match text.contains('\0') {
        true => Err(refused(
            "a text of the registry holds no zero character, where Windows ends a text",
            Value::String(text),
            span,
        )),
        false => Ok(text),
    }
}

fn parse_name(value: Spanned<Value>) -> Result<String, Spanned<ParseError>> {
    let span = value.span().clone();
    let name = parse_text(value)?;
    match name.is_empty() {
        true => Err(refused(
            "a value's name is one or more characters: a key's unnamed value is not held yet",
            Value::String(name),
            span,
        )),
        false => Ok(name),
    }
}

/// The `state` of an item that holds data: `"present"` and no other.
fn parse_present(value: Spanned<Value>) -> Result<(), Spanned<ParseError>> {
    let span = value.span().clone();
    let state = lusid_params::parse_string(value)?;
    match state.as_str() {
        "present" => Ok(()),
        _ => Err(refused(
            "an item with a `type` and `data` is `\"present\"`: one whose value is to be not set says `state: \"absent\"` and holds neither",
            Value::String(state),
            span,
        )),
    }
}

/// A whole number that is none below zero and fits in 64 bits.
fn parse_qword(value: Spanned<Value>) -> Result<u64, Spanned<ParseError>> {
    let span = value.span().clone();
    let number = lusid_params::parse_number(value)?;
    let whole = number.fract().is_zero().then(|| number.to_u64()).flatten();
    whole.ok_or_else(|| {
        refused(
            "a `REG_QWORD` is a whole number from 0 to 18446744073709551615",
            Value::Number(number),
            span,
        )
    })
}

/// A whole number that is none below zero and fits in 32 bits.
fn parse_dword(value: Spanned<Value>) -> Result<u32, Spanned<ParseError>> {
    let span = value.span().clone();
    let number = lusid_params::parse_number(value)?;
    let whole = number.fract().is_zero().then(|| number.to_u32()).flatten();
    whole.ok_or_else(|| {
        refused(
            "a `REG_DWORD` is a whole number from 0 to 4294967295",
            Value::Number(number),
            span,
        )
    })
}

impl Display for RegistryParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let RegistryParams { place, data } = self;
        write!(f, "Registry({place}")?;
        match data {
            Some(data) => write!(f, ", data = {data})"),
            None => write!(f, ", state = absent)"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegistryResource {
    /// The value holds the data, as the data's type.
    Present { place: Place, data: RegistryData },

    /// The value is not set: an item's `state: "absent"`, and the undo
    /// of a value lusid made.
    Absent { place: Place },
}

impl RegistryResource {
    pub fn place(&self) -> &Place {
        let (RegistryResource::Present { place, .. } | RegistryResource::Absent { place }) = self;
        place
    }

    /// Whether the atom is the machine's side's, which an item marks
    /// with `sudo: true`: where its value lies under `HKLM`.
    pub fn sudo(&self) -> bool {
        self.place().is_the_machine_s()
    }
}

impl Display for RegistryResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryResource::Present { place, data } => {
                write!(f, "Registry({place}, data = {data})")
            }
            RegistryResource::Absent { place } => write!(f, "Registry::Absent({place})"),
        }
    }
}

/// What a probe found of a value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegistryState {
    /// The key is not there, so no value of it is set.
    NoKey,

    /// The key is there, and the value is not set.
    NotSet,

    /// The value holds this data, of one of the types this type holds.
    Set(RegistryData),

    /// The value holds something this type does not read as data: a
    /// value of another type, bytes that are no value of their type, or
    /// more bytes than the probe reads.
    SetAs {
        /// The value's type, as the registry numbers it.
        value_type: u32,

        /// How many bytes the value's data is.
        bytes: u32,
    },
}

impl RegistryState {
    /// Whether nothing is there: the value is not set.
    fn nothing_there(&self) -> bool {
        matches!(self, RegistryState::NoKey | RegistryState::NotSet)
    }

    /// What a write replaces of this: the value, or a value not set,
    /// whether its key is there or not.
    ///
    /// A change says nothing of the key. An item earlier in a run may
    /// make the key another value of it lies in, so a write approved
    /// ahead of that item finds the key there, and is the change that was
    /// approved all the same: an apply held to a change set compares the
    /// two as they are written.
    fn replaced(&self) -> RegistryState {
        match self {
            RegistryState::NoKey => RegistryState::NotSet,
            other => other.clone(),
        }
    }
}

impl Display for RegistryState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryState::NoKey => write!(f, "Registry::NoKey"),
            RegistryState::NotSet => write!(f, "Registry::NotSet"),
            RegistryState::Set(data) => write!(f, "Registry::Set({data})"),
            RegistryState::SetAs { value_type, bytes } => {
                write!(f, "Registry::SetAs({})", other(*value_type, *bytes))
            }
        }
    }
}

/// A value this type does not read as data, in words: its type and its
/// size.
fn other(value_type: u32, bytes: u32) -> String {
    format!("{} of {bytes} byte(s)", type_name(value_type))
}

/// The state of the value at `place` that `reading` gives. "Not there"
/// from the call that opens the key is a key that is not there, and from
/// the call that reads the value a value that is not set: the two share
/// one status, so the call is what tells. Any other status of either is
/// a read that failed, and gives no state.
pub fn state_of(place: &Place, reading: Reading) -> Result<RegistryState, ReadError> {
    match reading {
        Reading::NoKey(NOT_THERE) => Ok(RegistryState::NoKey),
        Reading::NoKey(status) => Err(ReadError::Key {
            key: place.key_written(),
            status,
        }),
        Reading::NoValue(NOT_THERE) => Ok(RegistryState::NotSet),
        Reading::NoValue(status) => Err(ReadError::Value {
            key: place.key_written(),
            name: place.name.clone(),
            status,
        }),
        Reading::Value {
            value_type,
            size,
            data,
        } => Ok(match data.and_then(|bytes| data_of(value_type, &bytes)) {
            Some(data) => RegistryState::Set(data),
            None => RegistryState::SetAs {
                value_type,
                bytes: size,
            },
        }),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RegistryChange {
    /// Write the data. `over` is what the probe found of the value,
    /// which the write replaces ([`RegistryState::replaced`]): never
    /// that its key is not there.
    Write {
        place: Place,
        data: RegistryData,
        over: RegistryState,
    },

    /// Delete the value. Its key stays.
    Delete { place: Place },
}

impl Display for RegistryChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RegistryChange::Write { place, data, over } => {
                write!(f, "Registry::Write({place}, data = {data}")?;
                match over {
                    RegistryState::NoKey | RegistryState::NotSet => {}
                    RegistryState::Set(found) => write!(f, ", over = {found}")?,
                    RegistryState::SetAs { value_type, bytes } => {
                        write!(f, ", over = {}", other(*value_type, *bytes))?
                    }
                }
                write!(f, ")")
            }
            RegistryChange::Delete { place } => write!(f, "Registry::Delete({place})"),
        }
    }
}

impl ResourceChangeTrait for RegistryChange {
    fn kind(&self) -> ChangeKind {
        match self {
            RegistryChange::Write { over, .. } if over.nothing_there() => ChangeKind::Added,
            RegistryChange::Write { .. } => ChangeKind::Modified,
            RegistryChange::Delete { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Registry;

#[async_trait]
impl ResourceType for Registry {
    const ID: &'static str = "registry";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Windows];

    type Params = RegistryParams;
    type Resource = RegistryResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let RegistryParams { place, data } = params;
        let atom = match data {
            Some(data) => RegistryResource::Present { place, data },
            None => RegistryResource::Absent { place },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), atom)]
    }

    /// The registry of a machine that is not booted is a file, which the
    /// probe's calls do not read.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// A value is made from the plan alone.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        First::thing(
            Self::change(resource, state).is_none(),
            state.nothing_there(),
        )
    }

    /// A value lusid made is deleted, by the atom that wants it not set,
    /// whatever it holds by then, and its key stays: nothing says whether
    /// lusid made the key, and a key may hold what lusid did not write.
    /// One lusid changed is never asked for: its data of before is not
    /// kept, so the value stays as it is.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        let is_a_value_s = made.key.aspect().is_none() && made.key.scope() == Scope::System;
        if !is_a_value_s || !made.first.made() {
            return Undo::Wait;
        }
        match Place::of_named(made.key.name()) {
            Some(place) => Undo::Remove(RegistryResource::Absent { place }),
            None => Undo::Wait,
        }
    }

    /// The removal deletes a value of the registry, which is no path a
    /// key of lusid's names.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The key as a plan writes it, two `\`, and the value's name
    /// ([`Place::named`]): one name under two keys is two keys, and so is
    /// one key in the two hives. The hive says whose the value is, so the
    /// key takes no scope.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, resource.place().named())
    }

    type State = RegistryState;
    type StateError = ReadError;

    /// The probe starts no program, and answers for a key that is not
    /// there. So no error of it says the atom cannot be probed yet.
    fn cannot_probe_yet(_error: &Self::StateError) -> bool {
        false
    }

    /// Read the value with the registry's own calls, which make nothing:
    /// its type and its size, then its bytes where they are no more than
    /// the probe shows, or than the wanted data is.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let wanted = match resource {
            RegistryResource::Present { data, .. } => Some(data),
            RegistryResource::Absent { .. } => None,
        };
        let place = resource.place();
        state_of(place, read(place, read_at_most(wanted))?)
    }

    type Change = RegistryChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match resource {
            RegistryResource::Present { place, data } => match state {
                RegistryState::Set(found) if found == data => None,
                _ => Some(RegistryChange::Write {
                    place: place.clone(),
                    data: data.clone(),
                    over: state.replaced(),
                }),
            },
            RegistryResource::Absent { place } => match state.nothing_there() {
                true => None,
                false => Some(RegistryChange::Delete {
                    place: place.clone(),
                }),
            },
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let operation = match change {
            RegistryChange::Write { place, data, .. } => RegistryOperation::Write { place, data },
            RegistryChange::Delete { place } => RegistryOperation::Delete { place },
        };
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Registry(operation),
        )]
    }
}

/// What the probe's read gave on two machines of Windows 11, each as
/// the machine printed it: one in a standard user's session over SSH,
/// under a key named as lusid's test in that user's own hive, and one in
/// an administrator's, under such a key in the machine's.
#[cfg(test)]
mod read_on {
    use super::*;

    fn value(value_type: u32, bytes: &[u8]) -> Reading {
        Reading::Value {
            value_type,
            size: bytes.len() as u32,
            data: Some(bytes.to_vec()),
        }
    }

    /// `REG_SZ`, `kia ora`, as lusid's write left it in either hive.
    pub fn sz() -> Reading {
        value(
            1,
            &[107, 0, 105, 0, 97, 0, 32, 0, 111, 0, 114, 0, 97, 0, 0, 0],
        )
    }

    /// The same string as another program left it, with no zero at its
    /// end.
    pub fn sz_with_no_zero() -> Reading {
        value(1, &[107, 0, 105, 0, 97, 0, 32, 0, 111, 0, 114, 0, 97, 0])
    }

    /// `REG_EXPAND_SZ`, `%USERPROFILE%\lusid`.
    pub fn expand_sz() -> Reading {
        value(
            2,
            &[
                37, 0, 85, 0, 83, 0, 69, 0, 82, 0, 80, 0, 82, 0, 79, 0, 70, 0, 73, 0, 76, 0, 69, 0,
                37, 0, 92, 0, 108, 0, 117, 0, 115, 0, 105, 0, 100, 0, 0, 0,
            ],
        )
    }

    /// `REG_DWORD`, 2, in either hive.
    pub fn dword() -> Reading {
        value(4, &[2, 0, 0, 0])
    }

    /// `REG_QWORD`, 0x0102030405060708.
    pub fn qword() -> Reading {
        value(11, &[8, 7, 6, 5, 4, 3, 2, 1])
    }

    /// `REG_DWORD` of three bytes, which the registry kept as given.
    pub fn dword_of_three_bytes() -> Reading {
        value(4, &[1, 2, 3])
    }

    /// `REG_BINARY` of five bytes.
    pub fn binary() -> Reading {
        value(3, &[1, 2, 3, 4, 5])
    }

    /// `REG_MULTI_SZ`, `one` and `two`.
    pub fn multi_sz() -> Reading {
        value(
            7,
            &[
                111, 0, 110, 0, 101, 0, 0, 0, 116, 0, 119, 0, 111, 0, 0, 0, 0, 0,
            ],
        )
    }

    /// `REG_SZ` of 3000 characters, read with a bound of 2048 bytes.
    pub fn sz_longer_than_the_probe_reads() -> Reading {
        Reading::Value {
            value_type: 1,
            size: 6002,
            data: None,
        }
    }

    /// A key that is not there, in either hive and either session.
    pub fn no_key() -> Reading {
        Reading::NoKey(2)
    }

    /// A value that is not set, in a key that is there.
    pub fn not_set() -> Reading {
        Reading::NoValue(2)
    }

    /// A standard user's read of `HKLM\SAM\SAM`, which only the system
    /// reads.
    pub fn a_key_the_session_may_not_read() -> Reading {
        Reading::NoKey(5)
    }
}

#[cfg(test)]
fn test_place(key: &str, name: &str) -> Place {
    let (hive, key) = key_of(key).expect("a key");
    Place {
        hive,
        key: key.to_owned(),
        name: name.to_owned(),
    }
}

#[cfg(test)]
mod reading_tests {
    use super::*;

    /// Each recorded reading of a value parses to its data, as its type.
    /// A value not set is told from a key not there by the call that
    /// said "not there", and a read that failed is neither: it gives no
    /// state.
    #[test]
    fn the_recorded_reading_of_each_value_type_parses_to_its_data_and_a_value_not_set_is_told_from_a_key_not_there_and_from_a_failed_read()
     {
        let place = test_place("HKCU\\Software\\lusid-test", "greeting");
        let state = |reading| state_of(&place, reading).expect("the read answers");
        let set = |reading| match state(reading) {
            RegistryState::Set(data) => data,
            other => panic!("{other}"),
        };
        assert_eq!(set(read_on::sz()), RegistryData::Sz("kia ora".into()));
        assert_eq!(
            set(read_on::sz_with_no_zero()),
            RegistryData::Sz("kia ora".into())
        );
        assert_eq!(
            set(read_on::expand_sz()),
            RegistryData::ExpandSz("%USERPROFILE%\\lusid".into())
        );
        assert_eq!(set(read_on::dword()), RegistryData::Dword(2));
        assert_eq!(
            set(read_on::qword()),
            RegistryData::Qword(0x0102030405060708)
        );

        assert_eq!(state(read_on::no_key()), RegistryState::NoKey);
        assert_eq!(state(read_on::not_set()), RegistryState::NotSet);
        assert_eq!(state(read_on::no_key()).to_string(), "Registry::NoKey");
        assert_eq!(state(read_on::not_set()).to_string(), "Registry::NotSet");

        // What this type does not read as data is a value all the same:
        // never a value that is not set.
        for (reading, said) in [
            (
                read_on::binary(),
                "Registry::SetAs(REG_BINARY of 5 byte(s))",
            ),
            (
                read_on::multi_sz(),
                "Registry::SetAs(REG_MULTI_SZ of 18 byte(s))",
            ),
            (
                read_on::dword_of_three_bytes(),
                "Registry::SetAs(REG_DWORD of 3 byte(s))",
            ),
            (
                read_on::sz_longer_than_the_probe_reads(),
                "Registry::SetAs(REG_SZ of 6002 byte(s))",
            ),
        ] {
            let state = state(reading);
            assert!(!state.nothing_there(), "{state}");
            assert_eq!(state.to_string(), said);
        }

        // A read that failed is no answer.
        let failed = state_of(&place, read_on::a_key_the_session_may_not_read());
        assert_eq!(
            failed,
            Err(ReadError::Key {
                key: "HKCU\\Software\\lusid-test".into(),
                status: 5
            })
        );
        assert_eq!(
            failed.expect_err("no state").to_string(),
            "could not open the key `HKCU\\Software\\lusid-test` to read it: access is denied (Windows's error 5)"
        );
        // No machine gave this one: a status of the value's read that is
        // not the one for a value not set, made up to hold the line.
        let failed = state_of(&place, Reading::NoValue(5)).expect_err("no state");
        assert_eq!(
            failed.to_string(),
            "could not read the value `greeting` of the key `HKCU\\Software\\lusid-test`: access is denied (Windows's error 5)"
        );
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    fn params(key: &str, name: &str, data: Option<RegistryData>) -> RegistryParams {
        RegistryParams {
            place: test_place(key, name),
            data,
        }
    }

    /// The key holds the registry key and the value's name, so one value
    /// name under two keys is two keys, and so is one registry key in
    /// the two hives. What the item wants of the value is no part of it.
    #[test]
    fn a_registry_atom_s_key_is_its_key_and_its_value_s_name_and_one_value_name_under_two_keys_is_two_keys()
     {
        let two = Some(RegistryData::Dword(2));
        let keys = |key, name, data| written_keys::<Registry>(params(key, name, data));
        let one = keys("HKCU\\Software\\One", "level", two.clone());
        assert_eq!(one, ["registry:HKCU\\Software\\One\\\\level"]);
        let other = keys("HKCU\\Software\\Two", "level", two.clone());
        assert_eq!(other, ["registry:HKCU\\Software\\Two\\\\level"]);
        assert_ne!(one, other);

        // What the item wants is no part of the key.
        let three = Some(RegistryData::Dword(3));
        assert_eq!(keys("HKCU\\Software\\One", "level", three), one);
        let text = Some(RegistryData::Sz("2".into()));
        assert_eq!(keys("HKCU\\Software\\One", "level", text), one);
        assert_eq!(keys("HKCU\\Software\\One", "level", None), one);

        // The machine's value of the same names is another thing.
        let machine = keys("HKLM\\Software\\One", "level", two.clone());
        assert_eq!(machine, ["registry:HKLM\\Software\\One\\\\level"]);

        // A value's name is kept as it is, whatever it holds.
        assert_eq!(
            keys("HKCU\\Software\\One", "C:\\Program Files\\app.exe", two),
            ["registry:HKCU\\Software\\One\\\\C:\\Program Files\\app.exe"]
        );
    }

    #[test]
    fn two_registry_atoms_of_one_key_agree_where_they_want_one_type_and_data_and_differ_where_they_do_not()
     {
        let item = |data| ResourceParams::Registry(params("HKCU\\Software\\One", "level", data));
        let key = "registry:HKCU\\Software\\One\\\\level";
        let dword = |number| Some(RegistryData::Dword(number));
        assert_eq!(
            agreement(item(dword(2)), item(dword(2))),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(item(dword(2)), item(dword(3))),
            [format!("{key} differs")]
        );
        // One number as two types differs too, and so does one string.
        assert_eq!(
            agreement(item(dword(2)), item(Some(RegistryData::Qword(2)))),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(
                item(Some(RegistryData::Sz("x".into()))),
                item(Some(RegistryData::ExpandSz("x".into())))
            ),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(item(dword(2)), item(None)),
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

    fn parsed(fields: &[(&str, Value)]) -> Result<RegistryParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        RegistryParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("C:\\project", OsKind::Windows),
        )
        .map_err(Spanned::into_inner)
    }

    /// An item of `more` beside a key of the user's own hive and a name.
    fn item(more: &[(&str, Value)]) -> Result<RegistryParams, ParseError> {
        let mut fields = vec![
            ("key", text("HKCU\\Software\\Example")),
            ("name", text("level")),
        ];
        fields.extend(more.iter().cloned());
        parsed(&fields)
    }

    fn said(more: &[(&str, Value)]) -> String {
        item(more).expect("the item parses").to_string()
    }

    /// The field an item is refused at, and the refusal's words.
    fn refused_at(result: Result<RegistryParams, ParseError>) -> (String, String) {
        match result.expect_err("the item is refused") {
            ParseError::Field { key, error } => (key, error.into_inner().to_string()),
            ParseError::MissingField { key } => (key, "missing".into()),
            other => panic!("{other}"),
        }
    }

    /// The data's type is the one the item writes, never one guessed
    /// from the data: each type takes data of its own kind and no other.
    #[test]
    fn a_registry_item_s_data_is_of_the_type_it_writes_and_never_one_guessed_from_the_data() {
        let of = |word: &str, data: Value| said(&[("type", text(word)), ("data", data)]);
        assert_eq!(
            of("REG_SZ", text("kia ora")),
            "Registry(key = HKCU\\Software\\Example, name = level, data = REG_SZ \"kia ora\")"
        );
        assert_eq!(
            of("REG_EXPAND_SZ", text("%USERPROFILE%\\bin")),
            "Registry(key = HKCU\\Software\\Example, name = level, data = REG_EXPAND_SZ \"%USERPROFILE%\\\\bin\")"
        );
        assert_eq!(
            of("REG_DWORD", number(2.0)),
            "Registry(key = HKCU\\Software\\Example, name = level, data = REG_DWORD 2)"
        );
        assert_eq!(
            of("REG_DWORD", number(4294967295.0)),
            "Registry(key = HKCU\\Software\\Example, name = level, data = REG_DWORD 4294967295)"
        );
        // One number as a number of 32 bits and of 64.
        assert_eq!(
            of("REG_QWORD", number(2.0)),
            "Registry(key = HKCU\\Software\\Example, name = level, data = REG_QWORD 2)"
        );
        assert_eq!(
            of("REG_QWORD", number(4294967296.0)),
            "Registry(key = HKCU\\Software\\Example, name = level, data = REG_QWORD 4294967296)"
        );
        // The largest number of 64 bits, which no float holds.
        let largest = Number::from(u64::MAX);
        assert_eq!(
            of("REG_QWORD", Value::Number(largest)),
            "Registry(key = HKCU\\Software\\Example, name = level, data = REG_QWORD 18446744073709551615)"
        );
        // A string that looks like a number is a string.
        assert_eq!(
            of("REG_SZ", text("2")),
            "Registry(key = HKCU\\Software\\Example, name = level, data = REG_SZ \"2\")"
        );
        for (word, data) in [
            ("REG_SZ", number(2.0)),
            ("REG_SZ", Value::Boolean(true)),
            ("REG_SZ", text("a\0b")),
            ("REG_EXPAND_SZ", number(2.0)),
            ("REG_DWORD", text("2")),
            ("REG_DWORD", number(0.5)),
            ("REG_DWORD", number(-1.0)),
            ("REG_DWORD", number(4294967296.0)),
            ("REG_QWORD", text("2")),
            ("REG_QWORD", number(0.5)),
            ("REG_QWORD", number(-1.0)),
            ("REG_QWORD", Value::Number(largest + Number::from(1u8))),
        ] {
            let (field, _) = refused_at(item(&[("type", text(word)), ("data", data)]));
            assert_eq!(field, "data", "{word}");
        }
        // Data with no type has none guessed for it.
        let (field, why) = refused_at(item(&[("data", number(2.0))]));
        assert_eq!((field.as_str(), why.as_str()), ("type", "missing"));
        let (field, why) = refused_at(item(&[("type", text("REG_DWORD"))]));
        assert_eq!((field.as_str(), why.as_str()), ("data", "missing"));
    }

    /// A value type this type does not hold is refused by name as the
    /// plan is read, with the types it does hold.
    #[test]
    fn a_value_type_the_registry_type_does_not_hold_is_refused_by_name() {
        for word in [
            "REG_MULTI_SZ",
            "REG_BINARY",
            "REG_NONE",
            "REG_DWORD_BIG_ENDIAN",
            "REG_LINK",
            "dword",
            "string",
        ] {
            let error = item(&[("type", text(word)), ("data", text("x"))]).expect_err(word);
            let ParseError::UnknownDiscriminator { key, expected, .. } = &error else {
                panic!("{word}: {error}");
            };
            assert_eq!(*key, "type");
            assert_eq!(
                expected,
                &["REG_SZ", "REG_EXPAND_SZ", "REG_DWORD", "REG_QWORD"]
            );
            assert!(error.to_string().contains(&format!("{word:?}")), "{error}");
        }
    }

    /// An item whose value is to be not set says `state: "absent"`, and
    /// holds no type and no data.
    #[test]
    fn a_registry_item_that_wants_its_value_not_set_says_absent_and_holds_no_type_and_no_data() {
        assert_eq!(
            said(&[("state", text("absent"))]),
            "Registry(key = HKCU\\Software\\Example, name = level, state = absent)"
        );
        let typed = [("type", text("REG_DWORD")), ("data", number(2.0))];
        let with = |state: &str| {
            let mut fields = typed.to_vec();
            fields.push(("state", text(state)));
            fields
        };
        assert_eq!(said(&with("present")), said(&typed));
        let (field, _) = refused_at(item(&with("absent")));
        assert_eq!(field, "state");
        let error = item(&[("state", text("absent")), ("data", number(2.0))])
            .expect_err("a value not set takes no data");
        assert!(
            matches!(&error, ParseError::UnknownField { key, .. } if key == "data"),
            "{error}"
        );
    }

    /// A key is one of the two hives lusid takes, in its one spelling,
    /// and a name is one or more characters: each other is refused at
    /// its param.
    #[test]
    fn a_registry_item_s_key_is_of_the_user_s_hive_or_the_machine_s_and_of_no_other() {
        let with_key = |key: &str| {
            parsed(&[
                ("key", text(key)),
                ("name", text("level")),
                ("state", text("absent")),
            ])
        };
        assert!(with_key("HKCU\\Software\\Example").is_ok());
        assert!(with_key("HKCU\\Environment").is_ok());
        for key in [
            "HKEY_CURRENT_USER\\Software\\Example",
            "HKCR\\.txt",
            "HKU\\.DEFAULT\\Software\\Example",
            "HKCC\\System",
            "hkcu\\Software\\Example",
            "HKCU:\\Software\\Example",
            "Software\\Example",
        ] {
            let (field, why) = refused_at(with_key(key));
            assert_eq!(field, "key", "{key}");
            assert!(
                why.contains("lusid takes a value of no other hive"),
                "{why}"
            );
            assert!(why.contains(&format!("{key:?}")), "{why}");
        }
        for key in ["HKCU", "HKCU\\", "HKCU\\Software\\\\Example", "HKCU\\a\\"] {
            let (field, why) = refused_at(with_key(key));
            assert_eq!(field, "key", "{key}");
            assert!(why.contains("one or more key names"), "{why}");
        }
        let (field, why) = refused_at(with_key("HKCU\\Soft\0ware"));
        assert_eq!(field, "key");
        assert!(why.contains("a key holds no zero character"), "{why}");

        for name in ["", "le\0vel"] {
            let (field, _) = refused_at(parsed(&[
                ("key", text("HKCU\\Software\\Example")),
                ("name", text(name)),
                ("state", text("absent")),
            ]));
            assert_eq!(field, "name", "{name:?}");
        }
    }

    /// A value under `HKLM` is marked `sudo: true`, and one under `HKCU`
    /// is not: a hive and a mark that disagree are refused, the first at
    /// its key and the second at its mark.
    #[test]
    fn a_registry_item_whose_hive_and_mark_disagree_is_refused() {
        let with = |key: &str, sudo: Option<bool>| {
            let mut fields = vec![
                ("key", text(key)),
                ("name", text("level")),
                ("type", text("REG_DWORD")),
                ("data", number(2.0)),
            ];
            fields.extend(sudo.map(|sudo| ("sudo", Value::Boolean(sudo))));
            parsed(&fields)
        };
        let machine = "HKLM\\SOFTWARE\\Policies\\Example";
        let own = "HKCU\\Software\\Example";

        let marked = with(machine, Some(true)).expect("the machine's value, marked");
        assert!(marked.place.is_the_machine_s());
        for sudo in [None, Some(false)] {
            let unmarked = with(own, sudo).expect("the user's value, not marked");
            assert!(!unmarked.place.is_the_machine_s());
        }

        for sudo in [None, Some(false)] {
            let error = with(machine, sudo).expect_err("the machine's value, not marked");
            let ParseError::InvalidValue { reason, got } = &error else {
                panic!("{error}");
            };
            assert!(reason.contains("mark the item `sudo: true`"), "{reason}");
            assert!(got.to_string().contains("HKLM"), "{got}");
        }
        let (field, why) = refused_at(with(own, Some(true)));
        assert_eq!(field, "sudo");
        assert!(why.contains("take `sudo: true` off the item"), "{why}");

        // A value to be not set is held to the same.
        let gone = |key: &str, sudo: bool| {
            parsed(&[
                ("key", text(key)),
                ("name", text("level")),
                ("state", text("absent")),
                ("sudo", Value::Boolean(sudo)),
            ])
        };
        assert!(gone(machine, true).is_ok());
        assert!(gone(machine, false).is_err());
        assert!(gone(own, true).is_err());
    }
}

#[cfg(test)]
mod change_tests {
    use super::*;

    fn place() -> Place {
        test_place("HKCU\\Software\\Example", "level")
    }

    fn wants(data: RegistryData) -> RegistryResource {
        RegistryResource::Present {
            place: place(),
            data,
        }
    }

    fn gone() -> RegistryResource {
        RegistryResource::Absent { place: place() }
    }

    fn operations(change: RegistryChange) -> Vec<String> {
        let operations = crate::key::leaves(Registry::operations(change));
        operations.iter().map(Operation::to_string).collect()
    }

    /// Each pair of wanted and found. Wanted data is written where the
    /// key is not there, the value is not set, or it holds other data or
    /// another type, and nothing changes where it holds the data. A
    /// value wanted not set is deleted where it holds anything.
    #[test]
    fn a_registry_atom_s_change_is_a_write_a_delete_or_none_for_each_pair_of_wanted_and_found() {
        use RegistryState::{NoKey, NotSet, Set, SetAs};
        let dword = RegistryData::Dword;
        let binary = || SetAs {
            value_type: 3,
            bytes: 5,
        };
        let wanted = wants(dword(2));
        let write =
            "Registry::Write(key = HKCU\\Software\\Example, name = level, data = REG_DWORD 2";

        assert!(Registry::change(&wanted, &Set(dword(2))).is_none());
        for (found, kind, said) in [
            (NotSet, ChangeKind::Added, format!("{write})")),
            (NoKey, ChangeKind::Added, format!("{write})")),
            (
                Set(dword(3)),
                ChangeKind::Modified,
                format!("{write}, over = REG_DWORD 3)"),
            ),
            (
                Set(RegistryData::Qword(2)),
                ChangeKind::Modified,
                format!("{write}, over = REG_QWORD 2)"),
            ),
            (
                Set(RegistryData::Sz("2".into())),
                ChangeKind::Modified,
                format!("{write}, over = REG_SZ \"2\")"),
            ),
            (
                binary(),
                ChangeKind::Modified,
                format!("{write}, over = REG_BINARY of 5 byte(s))"),
            ),
            (
                SetAs {
                    value_type: 4,
                    bytes: 3,
                },
                ChangeKind::Modified,
                format!("{write}, over = REG_DWORD of 3 byte(s))"),
            ),
        ] {
            let change = Registry::change(&wanted, &found).expect("a write");
            assert_eq!(change.kind(), kind, "{found}");
            assert_eq!(change.to_string(), said, "{found}");
            assert_eq!(operations(change), [format!("{write})")], "{found}");
        }

        for found in [NotSet, NoKey] {
            assert!(Registry::change(&gone(), &found).is_none(), "{found}");
        }

        // A write into a key that is not there is written as one into a
        // key that is: an earlier item of a run may make the key, and the
        // write approved ahead of it is still the change the run finds.
        let written = |found| {
            let change = Registry::change(&wanted, &found).expect("a write");
            serde_json::to_value(change).expect("a change is written")
        };
        assert_eq!(written(NoKey), written(NotSet));
        assert_ne!(written(NoKey), written(Set(dword(3))));
        for found in [Set(dword(2)), binary()] {
            let change = Registry::change(&gone(), &found).expect("a delete");
            assert_eq!(change.kind(), ChangeKind::Removed, "{found}");
            let said = "Registry::Delete(key = HKCU\\Software\\Example, name = level)";
            assert_eq!(change.to_string(), said, "{found}");
            assert_eq!(operations(change), [said], "{found}");
        }
    }

    /// Data the registry gives back another way than lusid writes it is
    /// no change: the two are compared as their type. A string another
    /// program stored with no zero at its end is the string. The same
    /// text or number as another type is other data.
    #[test]
    fn data_read_back_in_another_spelling_of_its_type_is_no_change() {
        let found = |reading| state_of(&place(), reading).expect("the read answers");
        let unchanged = |wanted: RegistryData, reading: Reading| {
            Registry::change(&wants(wanted), &found(reading)).is_none()
        };
        let sz = |text: &str| RegistryData::Sz(text.into());
        let expand_sz = |text: &str| RegistryData::ExpandSz(text.into());

        assert!(unchanged(sz("kia ora"), read_on::sz()));
        assert!(unchanged(sz("kia ora"), read_on::sz_with_no_zero()));
        assert!(!unchanged(sz("kia"), read_on::sz()));
        assert!(unchanged(
            expand_sz("%USERPROFILE%\\lusid"),
            read_on::expand_sz()
        ));
        assert!(unchanged(RegistryData::Dword(2), read_on::dword()));
        assert!(!unchanged(RegistryData::Dword(3), read_on::dword()));
        assert!(unchanged(
            RegistryData::Qword(0x0102030405060708),
            read_on::qword()
        ));

        // The same text or number as another type is other data.
        assert!(!unchanged(expand_sz("kia ora"), read_on::sz()));
        assert!(!unchanged(sz("%USERPROFILE%\\lusid"), read_on::expand_sz()));
        assert!(!unchanged(RegistryData::Qword(2), read_on::dword()));
        assert!(!unchanged(sz("2"), read_on::dword()));
        // What is no value of its type is never the wanted data.
        assert!(!unchanged(
            RegistryData::Dword(197121),
            read_on::dword_of_three_bytes()
        ));
        assert!(!unchanged(
            sz(&"x".repeat(3000)),
            read_on::sz_longer_than_the_probe_reads()
        ));
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::{Resource, UnderSudo};

    /// A value under `HKCU` is the user's side's, for its probe and for
    /// its change, and one under `HKLM` is the machine's.
    #[test]
    fn a_value_of_the_user_s_hive_is_the_user_s_side_s_and_one_of_the_machine_s_hive_the_machine_s()
    {
        for (key, sudo) in [
            ("HKCU\\Software\\Example", false),
            ("HKLM\\SOFTWARE\\Example", true),
        ] {
            let place = test_place(key, "level");
            let present = RegistryResource::Present {
                place: place.clone(),
                data: RegistryData::Dword(2),
            };
            let absent = RegistryResource::Absent { place };
            for (atom, state) in [
                (present, RegistryState::NotSet),
                (absent, RegistryState::Set(RegistryData::Dword(2))),
            ] {
                let change = Registry::change(&atom, &state).expect("a change");
                for operation in crate::key::leaves(Registry::operations(change)) {
                    assert_eq!(operation.under_sudo(), sudo, "{operation}");
                }
                let atom = Resource::Registry(atom);
                let UnderSudo { probe, change } = atom.under_sudo();
                assert_eq!((probe, change), (sudo, sudo), "{atom}");
                assert!(!atom.never_as_root(), "{atom}");
            }
        }
    }

    /// The probe starts no program and answers for a key that is not
    /// there, so no error of it says the atom cannot be probed yet: each
    /// is a read that failed.
    #[test]
    fn no_error_of_a_registry_probe_says_the_atom_cannot_be_probed_yet() {
        for error in [
            ReadError::Key {
                key: "HKLM\\SAM\\SAM".into(),
                status: 5,
            },
            ReadError::Value {
                key: "HKCU\\Software\\Example".into(),
                name: "level".into(),
                status: 5,
            },
            ReadError::NotBuiltForWindows,
        ] {
            assert!(!Registry::cannot_probe_yet(&error), "{error}");
        }
    }

    fn params(data: Option<RegistryData>) -> RegistryParams {
        RegistryParams {
            place: test_place("HKCU\\Software\\Example", "level"),
            data,
        }
    }

    #[test]
    fn a_registry_atom_is_a_plan_error_offline() {
        for data in [Some(RegistryData::Dword(2)), None] {
            assert_eq!(
                crate::key::offline_answers::<Registry>(params(data)),
                [Offline::PlanError]
            );
        }
    }

    #[test]
    fn a_registry_atom_fetches_nothing() {
        for data in [Some(RegistryData::Dword(2)), None] {
            assert_eq!(
                crate::key::fetch_answers::<Registry>(params(data)),
                [crate::Fetch::Nothing]
            );
        }
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    /// A value that was not set, in a key that is there or not, reads as
    /// made. One that held other data, or what is not read as data,
    /// reads as changed, and one as wanted as found.
    #[test]
    fn a_value_that_was_not_set_reads_as_made_and_one_that_held_other_data_as_changed() {
        use RegistryState::{NoKey, NotSet, Set, SetAs};
        let two = RegistryData::Dword(2);
        let place = test_place("HKCU\\Software\\Example", "level");
        let wanted = RegistryResource::Present {
            place: place.clone(),
            data: two.clone(),
        };
        let binary = SetAs {
            value_type: 3,
            bytes: 5,
        };
        for (state, did) in [
            (NotSet, Did::Made),
            (NoKey, Did::Made),
            (Set(two.clone()), Did::Found),
            (Set(RegistryData::Dword(3)), Did::Changed),
            (binary.clone(), Did::Changed),
        ] {
            assert_eq!(
                Registry::first(&wanted, &state),
                First::Thing(did),
                "{state}"
            );
        }

        // An atom that wants the value not set is never made.
        let gone = RegistryResource::Absent { place };
        for (state, did) in [
            (NotSet, Did::Found),
            (NoKey, Did::Found),
            (Set(two), Did::Changed),
            (binary, Did::Changed),
        ] {
            assert_eq!(Registry::first(&gone, &state), First::Thing(did), "{state}");
        }
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn undo_of(key: &AtomKey, sudo: bool, did: Did) -> Undo<RegistryResource> {
        Registry::undo(&Made {
            key,
            sudo,
            first: First::Thing(did),
            wrote: None,
            key_file: None,
            added: &[],
        })
    }

    /// A value lusid made is deleted by the atom that wants it not set,
    /// of the entry's own key: the user's as the user's side's and the
    /// machine's as the machine's. Its registry key stays, since the
    /// delete is of the value alone. A value lusid found or changed has
    /// no undo, and neither has a key that names no value.
    #[test]
    fn the_undo_of_a_value_lusid_made_wants_it_not_set_and_leaves_its_key_and_a_value_lusid_changed_has_none()
     {
        for (written, key, name, sudo) in [
            (
                "registry:HKCU\\Software\\Example\\\\level",
                "HKCU\\Software\\Example",
                "level",
                false,
            ),
            (
                "registry:HKLM\\SOFTWARE\\Policies\\Example\\\\level",
                "HKLM\\SOFTWARE\\Policies\\Example",
                "level",
                true,
            ),
            (
                "registry:HKCU\\Software\\Example\\\\C:\\Program Files\\\\app.exe",
                "HKCU\\Software\\Example",
                "C:\\Program Files\\\\app.exe",
                false,
            ),
        ] {
            let atom_key: AtomKey = written.parse().expect("a key");
            let Undo::Remove(undo) = undo_of(&atom_key, sudo, Did::Made) else {
                panic!("{written}: a value lusid made has an undo");
            };
            let place = test_place(key, name);
            assert_eq!(undo, RegistryResource::Absent { place });
            assert_eq!(Registry::key(&undo, &""), atom_key);
            assert_eq!(undo.sudo(), sudo);

            let held = RegistryState::Set(RegistryData::Dword(2));
            let change = Registry::change(&undo, &held).expect("a value that is set goes");
            assert_eq!(change.kind(), ChangeKind::Removed);
            let operations = crate::key::leaves(Registry::operations(change));
            let [operation] = operations.as_slice() else {
                panic!("{written}: one operation");
            };
            assert!(operation.to_string().starts_with("Registry::Delete("));
            assert_eq!(operation.under_sudo(), sudo);
            for nothing in [RegistryState::NotSet, RegistryState::NoKey] {
                assert!(Registry::change(&undo, &nothing).is_none());
            }

            for did in [Did::Found, Did::Changed] {
                assert_eq!(undo_of(&atom_key, sudo, did), Undo::Wait, "{written}");
            }
        }
        for never_made in [
            AtomKey::new("registry", "HKCU\\Software\\Example"),
            AtomKey::new("registry", "HKCR\\.txt\\\\level"),
            AtomKey::new("registry", "HKCU\\Software\\Example\\\\level").with_aspect("type"),
            AtomKey::new("registry", "HKCU\\Software\\Example\\\\level").in_scope(Scope::User),
        ] {
            assert_eq!(undo_of(&never_made, false, Did::Made), Undo::Wait);
        }
    }
}
