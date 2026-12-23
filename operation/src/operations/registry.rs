//! One value of the Windows registry: one name under one key, read and
//! changed by the registry's own calls of `advapi32.dll`, with no program
//! started and no printed table read: `reg query` prints text alone, and
//! PowerShell expands a `REG_EXPAND_SZ` as it reads one.
//!
//! - The probe is `RegOpenKeyExW`, which "does not create the specified
//!   key if the key does not exist in the registry", then
//!   `RegQueryValueExW`, which gives a value's type and its bytes as they
//!   lie. A read makes nothing.
//! - A write is `RegCreateKeyExW`, which "creates all missing keys in the
//!   specified path" and opens a key that is there, then `RegSetValueExW`.
//! - A delete is `RegOpenKeyExW`, then `RegDeleteValueW`. No call here
//!   removes a key.
//!
//! The pages read are Microsoft's, each function's own under
//! `https://learn.microsoft.com/en-us/windows/win32/api/winreg/`, and
//! `registry-value-types`, `registry-element-size-limits` and
//! `structure-of-the-registry` under
//! `https://learn.microsoft.com/en-us/windows/win32/sysinfo/`. What they
//! say that this module rests on:
//!
//! - "Key names cannot include the backslash character (\), but any other
//!   printable character can be used", and "Value names and data can
//!   include the backslash character". "Key names are not case sensitive",
//!   and nor is a value's name.
//! - A string "may not have been stored with the proper terminating null
//!   characters", and a write's size "must include the size of the
//!   terminating null character". So a string is the same with that zero
//!   or without it ([`data_of`]).
//! - `RegQueryValueExW` with no buffer "returns ERROR_SUCCESS and stores
//!   the size of the data, in bytes". Its page does not say that the type
//!   is written where a buffer is too small, so the type and the size are
//!   read first, with no buffer. That the type is written then is a
//!   Windows machine's reading, and no page's.
//! - "Long values (more than 2,048 bytes) should be stored as files", and
//!   a value's size is bounded by memory alone. So a probe reads the bytes
//!   of a value only where they are few ([`read_at_most`]).
//! - "An application cannot create a key that is a direct child of
//!   HKEY_USERS or HKEY_LOCAL_MACHINE."
//!
//! Of a value that is not there the page of `RegQueryValueExW` says: "If
//! the lpValueName registry value does not exist, RegQueryValueEx returns
//! ERROR_FILE_NOT_FOUND". What two machines of Windows 11 gave, in a
//! standard user's session over SSH and in an administrator's, is with
//! the tests: the bytes of each value in this module's `read_on`, and the
//! status of each read in the `read_on` of `lusid-resource`'s `registry`.
//!
//! A 64-bit program reads the registry's 64-bit view, and lusid asks for
//! no other.
//!
//! The calls themselves are in a build for Windows alone. A plain function
//! that only they call is built there and for the tests of every system,
//! and every other one on every system.

use std::{
    fmt::{self, Display},
    pin::Pin,
};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::io::AsyncRead;
use tracing::info;

use lusid_ctx::Context;

use crate::sudo::{empty_stderr, empty_stdout};
use crate::{Offline, OperationType};

/// The status of a call that did what it was asked (`ERROR_SUCCESS`).
#[cfg(any(windows, test))]
const DONE: u32 = 0;

/// The status of a call that names a key that is not there, or a value
/// that is not set (`ERROR_FILE_NOT_FOUND`). The two share it, so the call
/// that gave it is what tells them apart.
pub const NOT_THERE: u32 = 2;

/// The status of a call handed something it does not take
/// (`ERROR_INVALID_PARAMETER`).
pub const NOT_VALID: u32 = 87;

/// What a status of one of the calls says, for a line of an error.
///
/// Each status here but 234 was given by a Windows machine: 87 for a key
/// directly under `HKLM` that an administrator's write was to make. 234
/// is from the page of `RegQueryValueExW`.
pub fn said(status: u32) -> String {
    let words = match status {
        NOT_THERE => "it is not there",
        5 => "access is denied",
        NOT_VALID => "a parameter is not valid",
        // `ERROR_MORE_DATA`: a value that grew between the read of its
        // size and the read of its bytes.
        234 => "the value grew as it was read",
        _ => return format!("Windows's error {status}, which `net helpmsg {status}` names"),
    };
    format!("{words} (Windows's error {status})")
}

/// The two hives a value may lie in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Hive {
    /// `HKEY_CURRENT_USER`: the settings of the account the run is as.
    User,

    /// `HKEY_LOCAL_MACHINE`: the machine's settings, which an
    /// administrator writes.
    Machine,
}

impl Hive {
    /// The hive as a plan writes it, and as a key shows it.
    pub fn word(self) -> &'static str {
        match self {
            Hive::User => "HKCU",
            Hive::Machine => "HKLM",
        }
    }
}

/// Why a text is no key lusid takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoKey {
    /// It does not start with one of the two hives, written `HKCU` or
    /// `HKLM`, and a `\`.
    Hive,

    /// What follows the hive is not one or more key names, each after one
    /// `\`.
    Names,

    /// It holds a zero character, where Windows ends a text.
    Zero,
}

impl NoKey {
    /// The refusal, as a plan's reader says it.
    pub fn words(self) -> &'static str {
        match self {
            NoKey::Hive => {
                "a key starts with `HKCU\\`, the hive of the run's user, or with `HKLM\\`, the machine's, each written so: lusid takes a value of no other hive"
            }
            NoKey::Names => {
                "a key is its hive, then one or more key names, each after one `\\`: no name is empty, and no `\\` ends the key"
            }
            NoKey::Zero => "a key holds no zero character, where Windows ends a text",
        }
    }
}

/// The hive and the key under it that `written` names, as
/// `HKCU\Software\Example`. A key has one spelling: the hive in its short
/// form and in capitals, then each key name after one `\`. The names are
/// kept as written, though Windows reads one in any case.
pub fn key_of(written: &str) -> Result<(Hive, &str), NoKey> {
    if written.contains('\0') {
        return Err(NoKey::Zero);
    }
    let (hive, key) = written.split_once('\\').ok_or(match written {
        "HKCU" | "HKLM" => NoKey::Names,
        _ => NoKey::Hive,
    })?;
    let hive = match hive {
        "HKCU" => Hive::User,
        "HKLM" => Hive::Machine,
        _ => return Err(NoKey::Hive),
    };
    match key.split('\\').any(str::is_empty) {
        true => Err(NoKey::Names),
        false => Ok((hive, key)),
    }
}

/// Where a value lies: its hive, its key under the hive, and its name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    pub hive: Hive,

    /// The key under the hive, as `Software\Example`: one or more names,
    /// joined by one `\`.
    pub key: String,

    /// The value's name, of one or more characters. It may hold a `\`.
    pub name: String,
}

/// What stands between a key and a value's name in [`Place::named`]. A key
/// holds no two `\` together and ends in none, so the first place the two
/// stand is where the key ends, whatever the value's name holds.
const KEY_ENDS: &str = "\\\\";

impl Place {
    /// The key with its hive, as a plan writes it.
    pub fn key_written(&self) -> String {
        format!("{}\\{}", self.hive.word(), self.key)
    }

    /// Whether the value is the machine's, which an administrator's run
    /// applies, and not the run's user's own.
    pub fn is_the_machine_s(&self) -> bool {
        self.hive == Hive::Machine
    }

    /// What names the value on its machine, as one text: the key as a
    /// plan writes it, two `\`, and the value's name.
    pub fn named(&self) -> String {
        format!("{}{KEY_ENDS}{}", self.key_written(), self.name)
    }

    /// The place [`named`](Self::named) gave `named` for. `None` for a
    /// text it gives for no place.
    pub fn of_named(named: &str) -> Option<Self> {
        let (key, name) = named.split_once(KEY_ENDS)?;
        let (hive, key) = key_of(key).ok()?;
        (!name.is_empty() && !name.contains('\0')).then(|| Place {
            hive,
            key: key.to_owned(),
            name: name.to_owned(),
        })
    }
}

impl Display for Place {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "key = {}, name = {}", self.key_written(), self.name)
    }
}

/// The types of a value, as the registry numbers them (`winnt.h`, read in
/// `windows-sys` 0.61.2, `src/Windows/Win32/System/Registry/mod.rs`).
const REG_SZ: u32 = 1;
const REG_EXPAND_SZ: u32 = 2;
const REG_DWORD: u32 = 4;
const REG_QWORD: u32 = 11;

/// The data of a value, of one of the types this type holds. The type is
/// the one the plan wrote.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum RegistryData {
    /// `REG_SZ`: a string.
    Sz(String),

    /// `REG_EXPAND_SZ`: a string in which a program that reads it expands
    /// each `%NAME%`. lusid writes and compares it as written, and expands
    /// nothing.
    ExpandSz(String),

    /// `REG_DWORD`: a number of 32 bits.
    Dword(u32),

    /// `REG_QWORD`: a number of 64 bits.
    Qword(u64),
}

impl RegistryData {
    /// The type as a plan writes it, in an item's `type`: Windows's own
    /// name for it.
    pub fn type_word(&self) -> &'static str {
        match self {
            RegistryData::Sz(_) => "REG_SZ",
            RegistryData::ExpandSz(_) => "REG_EXPAND_SZ",
            RegistryData::Dword(_) => "REG_DWORD",
            RegistryData::Qword(_) => "REG_QWORD",
        }
    }

    /// The type as the registry numbers it.
    #[cfg(any(windows, test))]
    fn type_code(&self) -> u32 {
        match self {
            RegistryData::Sz(_) => REG_SZ,
            RegistryData::ExpandSz(_) => REG_EXPAND_SZ,
            RegistryData::Dword(_) => REG_DWORD,
            RegistryData::Qword(_) => REG_QWORD,
        }
    }

    /// The bytes a write hands the registry: a string in UTF-16 with the
    /// zero at its end, and a number with its low byte first.
    pub fn bytes(&self) -> Vec<u8> {
        match self {
            RegistryData::Sz(text) | RegistryData::ExpandSz(text) => text
                .encode_utf16()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect(),
            RegistryData::Dword(number) => number.to_le_bytes().to_vec(),
            RegistryData::Qword(number) => number.to_le_bytes().to_vec(),
        }
    }
}

impl Display for RegistryData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let word = self.type_word();
        match self {
            RegistryData::Sz(text) | RegistryData::ExpandSz(text) => write!(f, "{word} {text:?}"),
            RegistryData::Dword(number) => write!(f, "{word} {number}"),
            RegistryData::Qword(number) => write!(f, "{word} {number}"),
        }
    }
}

/// The data that `bytes` of the type `value_type` are, where the type is
/// one this type holds and the bytes are a value of it. `None` for any
/// other type, and for bytes that are no value of their type, as a
/// `REG_DWORD` of three bytes: the registry holds no value to its type.
///
/// A string is its UTF-16 text, less the one zero at its end where it was
/// stored with one. A text that holds another zero, half of a pair, or an
/// odd count of bytes is no string here.
pub fn data_of(value_type: u32, bytes: &[u8]) -> Option<RegistryData> {
    let text = || {
        let units: Vec<u16> = bytes
            .chunks(2)
            .map(|pair| <[u8; 2]>::try_from(pair).map(u16::from_le_bytes))
            .collect::<Result<_, _>>()
            .ok()?;
        let units = units.strip_suffix(&[0]).unwrap_or(&units);
        let text = String::from_utf16(units).ok()?;
        (!text.contains('\0')).then_some(text)
    };
    match value_type {
        REG_SZ => text().map(RegistryData::Sz),
        REG_EXPAND_SZ => text().map(RegistryData::ExpandSz),
        REG_DWORD => Some(RegistryData::Dword(u32::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        REG_QWORD => Some(RegistryData::Qword(u64::from_le_bytes(
            bytes.try_into().ok()?,
        ))),
        _ => None,
    }
}

/// A type of a value by Windows's name for it, for a line that shows a
/// value this type does not hold.
pub fn type_name(value_type: u32) -> String {
    let name = match value_type {
        0 => "REG_NONE",
        REG_SZ => "REG_SZ",
        REG_EXPAND_SZ => "REG_EXPAND_SZ",
        3 => "REG_BINARY",
        REG_DWORD => "REG_DWORD",
        5 => "REG_DWORD_BIG_ENDIAN",
        6 => "REG_LINK",
        7 => "REG_MULTI_SZ",
        8 => "REG_RESOURCE_LIST",
        9 => "REG_FULL_RESOURCE_DESCRIPTOR",
        10 => "REG_RESOURCE_REQUIREMENTS_LIST",
        REG_QWORD => "REG_QWORD",
        other => return format!("type {other}"),
    };
    name.to_owned()
}

/// How many bytes of a value a probe reads where no more are wanted: a
/// value up to this size is shown as what it holds, and a longer one by
/// its type and its size alone. Microsoft's pages have a value of more
/// than 2,048 bytes stored in a file.
const SHOWN: u32 = 2048;

/// How many bytes of a value the probe of an atom that wants `wanted`
/// reads: [`SHOWN`], and the bytes of the wanted data where they are
/// more. A value that is the wanted one is never longer than those, so
/// what a probe holds is bounded by the plan, whatever the registry holds.
pub fn read_at_most(wanted: Option<&RegistryData>) -> u32 {
    let wanted = wanted.map_or(0, |data| data.bytes().len());
    SHOWN.max(u32::try_from(wanted).unwrap_or(u32::MAX))
}

/// What the calls of the probe gave for one place.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reading {
    /// `RegOpenKeyExW` gave this status, and no key.
    NoKey(u32),

    /// The key opened, and `RegQueryValueExW` gave this status, and no
    /// value.
    NoValue(u32),

    /// The value.
    Value {
        /// Its type, as the registry numbers it.
        value_type: u32,

        /// How many bytes its data is.
        size: u32,

        /// The data, where it is no more bytes than the probe reads.
        data: Option<Vec<u8>>,
    },
}

/// A read of a value that failed, so nothing says whether the value is
/// set. The cause is the machine's.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum ReadError {
    /// `RegOpenKeyExW` gave a status that is neither the key nor "not
    /// there".
    #[error("could not open the key `{key}` to read it: {}", said(*.status))]
    Key { key: String, status: u32 },

    /// `RegQueryValueExW` gave a status that is neither the value nor
    /// "not there".
    #[error("could not read the value `{name}` of the key `{key}`: {}", said(*.status))]
    Value {
        key: String,
        name: String,
        status: u32,
    },

    /// The build is for another system, where no plan reaches the
    /// registry.
    #[error("the registry is read in a build for Windows alone")]
    NotBuiltForWindows,
}

/// What the machine holds at `place`: the calls of the probe, which make
/// and change nothing. The data is read where it is `at_most` bytes or
/// fewer.
#[cfg(windows)]
pub fn read(place: &Place, at_most: u32) -> Result<Reading, ReadError> {
    Ok(calls::read(place, at_most))
}

/// Every other system's case: refused, by name.
#[cfg(not(windows))]
pub fn read(_place: &Place, _at_most: u32) -> Result<Reading, ReadError> {
    Err(ReadError::NotBuiltForWindows)
}

/// Operations against the registry, each over one value. Neither restarts
/// a program: one that is running may not read a new value until it
/// starts again.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RegistryOperation {
    /// Write `data` as the value, of the data's own type, in a key that
    /// is made where it is not there, with each key above it.
    Write { place: Place, data: RegistryData },

    /// Delete the value, and nothing else: its key stays.
    Delete { place: Place },
}

impl RegistryOperation {
    fn place(&self) -> &Place {
        let (RegistryOperation::Write { place, .. } | RegistryOperation::Delete { place }) = self;
        place
    }

    /// Whether the operation is the machine's side's: where its value
    /// lies in the machine's hive. It starts no `sudo` on Windows, where
    /// an administrator's worker holds the rights from its start.
    pub fn under_sudo(&self) -> bool {
        self.place().is_the_machine_s()
    }
}

impl Display for RegistryOperation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RegistryOperation::Write { place, data } => {
                write!(f, "Registry::Write({place}, data = {data})")
            }
            RegistryOperation::Delete { place } => write!(f, "Registry::Delete({place})"),
        }
    }
}

/// What the calls of a write or of a delete gave: the status of the call
/// that opens the key, and of the call on the value where the key opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg(any(windows, test))]
struct Took {
    key: u32,
    value: Option<u32>,
}

#[derive(Error, Debug, PartialEq, Eq)]
pub enum RegistryApplyError {
    /// Windows refused to open the key, or to make it. A status of 5 is a
    /// run with no right to the key, as a standard user's under `HKLM`.
    #[error("could not open the key `{key}` to change it: {}", said(*.status))]
    Key { key: String, status: u32 },

    /// Windows refused the write or the delete of the value.
    #[error("could not change the value `{name}` of the key `{key}`: {}", said(*.status))]
    Value {
        key: String,
        name: String,
        status: u32,
    },

    /// The build is for another system, where no plan reaches the
    /// registry.
    #[error("the registry is changed in a build for Windows alone")]
    NotBuiltForWindows,
}

/// What became of a write whose calls gave `took`.
#[cfg(any(windows, test))]
fn written(place: &Place, took: Took) -> Result<(), RegistryApplyError> {
    match took {
        Took {
            key: DONE,
            value: Some(DONE),
        } => Ok(()),
        took => Err(refused(place, took)),
    }
}

/// What became of a delete whose calls gave `took`. A key that is not
/// there holds no value, and a value that is not set is deleted: each is
/// the end the delete was for.
#[cfg(any(windows, test))]
fn deleted(place: &Place, took: Took) -> Result<(), RegistryApplyError> {
    match took {
        Took {
            key: NOT_THERE,
            value: None,
        }
        | Took {
            key: DONE,
            value: Some(DONE | NOT_THERE),
        } => Ok(()),
        took => Err(refused(place, took)),
    }
}

/// The error of calls that gave `took`, by the call that failed.
#[cfg(any(windows, test))]
fn refused(place: &Place, took: Took) -> RegistryApplyError {
    let key = place.key_written();
    match took.value {
        Some(status) if took.key == DONE => RegistryApplyError::Value {
            key,
            name: place.name.clone(),
            status,
        },
        _ => RegistryApplyError::Key {
            key,
            status: took.key,
        },
    }
}

/// Make the calls of `operation`.
#[cfg(windows)]
fn take(operation: &RegistryOperation) -> Result<(), RegistryApplyError> {
    match operation {
        RegistryOperation::Write { place, data } => written(place, calls::write(place, data)),
        RegistryOperation::Delete { place } => deleted(place, calls::delete(place)),
    }
}

/// Every other system's case: refused, by name.
#[cfg(not(windows))]
fn take(_operation: &RegistryOperation) -> Result<(), RegistryApplyError> {
    Err(RegistryApplyError::NotBuiltForWindows)
}

#[derive(Debug, Clone)]
pub struct Registry;

#[async_trait]
impl OperationType for Registry {
    type Operation = RegistryOperation;

    /// The registry of a machine that is not booted is a file no call
    /// here reads.
    fn offline(_operation: &Self::Operation) -> Offline {
        Offline::PlanError
    }

    /// Each operation is one value's, so there is nothing to merge.
    fn merge(operations: Vec<Self::Operation>) -> Vec<Self::Operation> {
        operations
    }

    type ApplyOutput = Pin<Box<dyn Future<Output = Result<(), Self::ApplyError>> + Send + 'static>>;
    type ApplyError = RegistryApplyError;
    type ApplyStdout = Pin<Box<dyn AsyncRead + Send + 'static>>;
    type ApplyStderr = Pin<Box<dyn AsyncRead + Send + 'static>>;

    /// The worker's own calls, with no program started: an
    /// administrator's worker holds the rights from its start, and any
    /// other is refused a key of the machine's by Windows.
    async fn apply(
        _ctx: &mut Context,
        operation: &Self::Operation,
    ) -> Result<(Self::ApplyOutput, Self::ApplyStdout, Self::ApplyStderr), Self::ApplyError> {
        info!("[registry] {operation}");
        let operation = operation.clone();
        Ok((
            Box::pin(async move { take(&operation) }),
            empty_stdout(),
            empty_stderr(),
        ))
    }
}

/// The calls themselves, each kept thin: what is decided from what one
/// gave is a plain function above.
#[cfg(windows)]
mod calls {
    use std::ptr;

    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_QUERY_VALUE, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW,
        RegQueryValueExW, RegSetValueExW,
    };

    use super::{DONE, Hive, NOT_VALID, Place, Reading, RegistryData, Took};
    use crate::operations::wide;

    fn hive(hive: Hive) -> HKEY {
        match hive {
            Hive::User => HKEY_CURRENT_USER,
            Hive::Machine => HKEY_LOCAL_MACHINE,
        }
    }

    /// A key a call opened, closed as it is dropped.
    struct Opened(HKEY);

    impl Drop for Opened {
        fn drop(&mut self) {
            // SAFETY: the handle is one a call of this module opened, and
            // nothing uses it after.
            unsafe { RegCloseKey(self.0) };
        }
    }

    /// The key of `place`, opened with `rights` and never made, or the
    /// status `RegOpenKeyExW` gave in its place. A key that holds a zero
    /// is answered as Windows answers what it does not take, with no call
    /// made of the text before the zero, which may name another key.
    fn open(place: &Place, rights: u32) -> Result<Opened, u32> {
        let key = wide(&place.key).ok_or(NOT_VALID)?;
        let mut opened: HKEY = ptr::null_mut();
        // SAFETY: the hive is a predefined key, `key` ends in a zero and
        // lives through the call, and `opened` is where the call writes
        // the handle.
        let status =
            unsafe { RegOpenKeyExW(hive(place.hive), key.as_ptr(), 0, rights, &raw mut opened) };
        match status {
            DONE => Ok(Opened(opened)),
            status => Err(status),
        }
    }

    /// [`super::read`]. A name that holds a zero is answered as a key that
    /// does is ([`open`]), since the text before the zero may name
    /// another value.
    pub fn read(place: &Place, at_most: u32) -> Reading {
        let Some(name) = wide(&place.name) else {
            return Reading::NoKey(NOT_VALID);
        };
        let opened = match open(place, KEY_QUERY_VALUE) {
            Ok(opened) => opened,
            Err(status) => return Reading::NoKey(status),
        };

        let (mut value_type, mut size) = (0u32, 0u32);
        // SAFETY: the key is open, `name` ends in a zero and lives
        // through the call, and with no buffer the call writes the type
        // and the size alone.
        let status = unsafe {
            RegQueryValueExW(
                opened.0,
                name.as_ptr(),
                ptr::null(),
                &raw mut value_type,
                ptr::null_mut(),
                &raw mut size,
            )
        };
        if status != DONE {
            return Reading::NoValue(status);
        }
        if size > at_most {
            return Reading::Value {
                value_type,
                size,
                data: None,
            };
        }

        let mut data = vec![0u8; size as usize];
        let mut read = size;
        // SAFETY: as above, and `data` is `read` bytes long, which is what
        // the call is told it may write.
        let status = unsafe {
            RegQueryValueExW(
                opened.0,
                name.as_ptr(),
                ptr::null(),
                &raw mut value_type,
                data.as_mut_ptr(),
                &raw mut read,
            )
        };
        match status {
            DONE => {
                data.truncate(read as usize);
                Reading::Value {
                    value_type,
                    size: read,
                    data: Some(data),
                }
            }
            status => Reading::NoValue(status),
        }
    }

    /// The calls of a write: the key opened, or made with each key above
    /// it, then the value set.
    pub fn write(place: &Place, data: &RegistryData) -> Took {
        let (Some(key), Some(name)) = (wide(&place.key), wide(&place.name)) else {
            return Took {
                key: NOT_VALID,
                value: None,
            };
        };
        let mut opened: HKEY = ptr::null_mut();
        // SAFETY: the hive is a predefined key, `key` ends in a zero and
        // lives through the call, and `opened` is where the call writes
        // the handle. No class, no security of its own and no word of
        // whether the key was made is asked for.
        let status = unsafe {
            RegCreateKeyExW(
                hive(place.hive),
                key.as_ptr(),
                0,
                ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                ptr::null(),
                &raw mut opened,
                ptr::null_mut(),
            )
        };
        if status != DONE {
            return Took {
                key: status,
                value: None,
            };
        }
        let opened = Opened(opened);
        let bytes = data.bytes();
        let Ok(size) = u32::try_from(bytes.len()) else {
            return Took {
                key: DONE,
                value: Some(NOT_VALID),
            };
        };
        // SAFETY: the key is open, `name` ends in a zero, and `bytes` is
        // `size` bytes long. Both live through the call.
        let status = unsafe {
            RegSetValueExW(
                opened.0,
                name.as_ptr(),
                0,
                data.type_code(),
                bytes.as_ptr(),
                size,
            )
        };
        Took {
            key: DONE,
            value: Some(status),
        }
    }

    /// The calls of a delete: the key opened, and never made, then the
    /// value deleted.
    pub fn delete(place: &Place) -> Took {
        let Some(name) = wide(&place.name) else {
            return Took {
                key: NOT_VALID,
                value: None,
            };
        };
        let opened = match open(place, KEY_SET_VALUE) {
            Ok(opened) => opened,
            Err(status) => {
                return Took {
                    key: status,
                    value: None,
                };
            }
        };
        // SAFETY: the key is open, and `name` ends in a zero and lives
        // through the call.
        let status = unsafe { RegDeleteValueW(opened.0, name.as_ptr()) };
        Took {
            key: DONE,
            value: Some(status),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(key: &str, name: &str) -> Place {
        Place {
            hive: Hive::User,
            key: key.into(),
            name: name.into(),
        }
    }

    fn machine(key: &str, name: &str) -> Place {
        Place {
            hive: Hive::Machine,
            ..user(key, name)
        }
    }

    /// What a machine of Windows 11 read back of each value, in a
    /// standard user's session over SSH: the type as the registry numbers
    /// it, and the bytes. Each but the last two of the first group was
    /// written by [`calls::write`] under a key named as lusid's test, in
    /// the user's own hive. The second group was written by
    /// `RegSetValueExW` with bytes of the test's own, as another program
    /// may.
    mod read_on {
        /// `REG_SZ`, `kia ora`.
        pub const SZ: (u32, &[u8]) = (
            1,
            &[107, 0, 105, 0, 97, 0, 32, 0, 111, 0, 114, 0, 97, 0, 0, 0],
        );

        /// `REG_SZ`, `tēnā koe 😀`: a character outside ASCII as one unit,
        /// and one outside the basic plane as two.
        pub const SZ_BEYOND_ASCII: (u32, &[u8]) = (
            1,
            &[
                116, 0, 19, 1, 110, 0, 1, 1, 32, 0, 107, 0, 111, 0, 101, 0, 32, 0, 61, 216, 0, 222,
                0, 0,
            ],
        );

        /// `REG_SZ`, the empty string.
        pub const SZ_EMPTY: (u32, &[u8]) = (1, &[0, 0]);

        /// `REG_EXPAND_SZ`, `%USERPROFILE%\lusid`, as written: nothing
        /// is expanded.
        pub const EXPAND_SZ: (u32, &[u8]) = (
            2,
            &[
                37, 0, 85, 0, 83, 0, 69, 0, 82, 0, 80, 0, 82, 0, 79, 0, 70, 0, 73, 0, 76, 0, 69, 0,
                37, 0, 92, 0, 108, 0, 117, 0, 115, 0, 105, 0, 100, 0, 0, 0,
            ],
        );

        /// `REG_DWORD`, 2.
        pub const DWORD: (u32, &[u8]) = (4, &[2, 0, 0, 0]);

        /// `REG_QWORD`, 0x0102030405060708.
        pub const QWORD: (u32, &[u8]) = (11, &[8, 7, 6, 5, 4, 3, 2, 1]);

        /// `REG_SZ`, `26300`: `CurrentBuild` of Windows's own
        /// `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion`.
        pub const SZ_OF_WINDOWS: (u32, &[u8]) = (1, &[50, 0, 54, 0, 51, 0, 48, 0, 48, 0, 0, 0]);

        /// `REG_EXPAND_SZ`, `%USERPROFILE%\AppData\Local\Temp`: `TEMP` of
        /// the user's own `HKCU\Environment`.
        pub const EXPAND_SZ_OF_WINDOWS: (u32, &[u8]) = (
            2,
            &[
                37, 0, 85, 0, 83, 0, 69, 0, 82, 0, 80, 0, 82, 0, 79, 0, 70, 0, 73, 0, 76, 0, 69, 0,
                37, 0, 92, 0, 65, 0, 112, 0, 112, 0, 68, 0, 97, 0, 116, 0, 97, 0, 92, 0, 76, 0,
                111, 0, 99, 0, 97, 0, 108, 0, 92, 0, 84, 0, 101, 0, 109, 0, 112, 0, 0, 0,
            ],
        );

        /// `REG_SZ`, `kia ora` stored with no zero at its end.
        pub const SZ_WITH_NO_ZERO: (u32, &[u8]) =
            (1, &[107, 0, 105, 0, 97, 0, 32, 0, 111, 0, 114, 0, 97, 0]);

        /// `REG_SZ`, `kia ora` stored with two zeros at its end.
        pub const SZ_WITH_TWO_ZEROS: (u32, &[u8]) = (
            1,
            &[
                107, 0, 105, 0, 97, 0, 32, 0, 111, 0, 114, 0, 97, 0, 0, 0, 0, 0,
            ],
        );

        /// `REG_SZ`, `kia`, a zero, `ora` and a zero.
        pub const SZ_WITH_A_ZERO_INSIDE: (u32, &[u8]) = (
            1,
            &[107, 0, 105, 0, 97, 0, 0, 0, 111, 0, 114, 0, 97, 0, 0, 0],
        );

        /// `REG_SZ` of three bytes: the registry kept them.
        pub const SZ_OF_THREE_BYTES: (u32, &[u8]) = (1, &[97, 0, 98]);

        /// `REG_DWORD` of three bytes: the registry kept them.
        pub const DWORD_OF_THREE_BYTES: (u32, &[u8]) = (4, &[1, 2, 3]);

        /// `REG_BINARY`.
        pub const BINARY: (u32, &[u8]) = (3, &[1, 2, 3, 4, 5]);

        /// `REG_MULTI_SZ`, `one` and `two`.
        pub const MULTI_SZ: (u32, &[u8]) = (
            7,
            &[
                111, 0, 110, 0, 101, 0, 0, 0, 116, 0, 119, 0, 111, 0, 0, 0, 0, 0,
            ],
        );

        /// `REG_NONE`, of no bytes.
        pub const NONE: (u32, &[u8]) = (0, &[]);
    }

    fn data(read: (u32, &[u8])) -> Option<RegistryData> {
        data_of(read.0, read.1)
    }

    /// The bytes lusid writes for each type are the bytes the machine
    /// read back, and they parse to the data that was written.
    #[test]
    fn the_bytes_of_each_value_type_are_what_a_windows_machine_read_back_and_they_parse_to_the_data()
     {
        use read_on::*;
        let sz = |text: &str| RegistryData::Sz(text.into());
        let expand_sz = |text: &str| RegistryData::ExpandSz(text.into());
        for (written, read) in [
            (sz("kia ora"), SZ),
            (sz("tēnā koe 😀"), SZ_BEYOND_ASCII),
            (sz(""), SZ_EMPTY),
            (expand_sz("%USERPROFILE%\\lusid"), EXPAND_SZ),
            (RegistryData::Dword(2), DWORD),
            (RegistryData::Qword(0x0102030405060708), QWORD),
        ] {
            assert_eq!(written.type_code(), read.0, "{written}");
            assert_eq!(written.bytes(), read.1, "{written}");
            assert_eq!(data(read), Some(written));
        }
        assert_eq!(data(SZ_OF_WINDOWS), Some(sz("26300")));
        assert_eq!(
            data(EXPAND_SZ_OF_WINDOWS),
            Some(expand_sz("%USERPROFILE%\\AppData\\Local\\Temp"))
        );
        // The same bytes as another type are another value.
        assert_eq!(data((2, SZ.1)), Some(expand_sz("kia ora")));
        assert_eq!(data((11, DWORD.1)), None);
    }

    /// A string stored with no zero at its end is the string all the
    /// same. Bytes that are no value of their type, and a type this type
    /// does not hold, are no data: never a value to compare.
    #[test]
    fn a_string_stored_with_no_zero_at_its_end_is_the_same_string_and_bytes_that_are_no_value_of_their_type_are_no_data()
     {
        use read_on::*;
        assert_eq!(data(SZ_WITH_NO_ZERO), data(SZ));
        for (read, type_name_of) in [
            (SZ_WITH_TWO_ZEROS, "REG_SZ"),
            (SZ_WITH_A_ZERO_INSIDE, "REG_SZ"),
            (SZ_OF_THREE_BYTES, "REG_SZ"),
            (DWORD_OF_THREE_BYTES, "REG_DWORD"),
            (BINARY, "REG_BINARY"),
            (MULTI_SZ, "REG_MULTI_SZ"),
            (NONE, "REG_NONE"),
        ] {
            assert_eq!(data(read), None, "{read:?}");
            assert_eq!(type_name(read.0), type_name_of);
        }
        // Half of a pair is no text.
        assert_eq!(data((1, &[61, 216, 0, 0])), None);
        assert_eq!(data((4, &[1, 2, 3, 4, 5])), None);
        assert_eq!(data((11, &[1, 2, 3, 4])), None);
        assert_eq!(type_name(11), "REG_QWORD");
        assert_eq!(type_name(5), "REG_DWORD_BIG_ENDIAN");
        assert_eq!(type_name(12), "type 12");
    }

    /// A key has one spelling: the hive in its short form, then one or
    /// more names, each after one `\`.
    #[test]
    fn a_key_is_one_of_two_hives_in_its_short_form_then_names_each_after_one_backslash() {
        assert_eq!(
            key_of("HKCU\\Software\\Example"),
            Ok((Hive::User, "Software\\Example"))
        );
        assert_eq!(
            key_of("HKLM\\SOFTWARE\\Policies\\Microsoft\\Windows\\WindowsUpdate\\AU"),
            Ok((
                Hive::Machine,
                "SOFTWARE\\Policies\\Microsoft\\Windows\\WindowsUpdate\\AU"
            ))
        );
        // A key's name holds any character but a `\`.
        assert_eq!(
            key_of("HKCU\\Software\\a/b: c"),
            Ok((Hive::User, "Software\\a/b: c"))
        );
        assert_eq!(key_of("HKCU\\Environment"), Ok((Hive::User, "Environment")));

        for written in [
            "HKEY_CURRENT_USER\\Software\\Example",
            "HKEY_LOCAL_MACHINE\\SOFTWARE\\Example",
            "hkcu\\Software\\Example",
            "HKCR\\.txt",
            "HKU\\.DEFAULT\\Software",
            "HKCC\\System",
            "HKEY_USERS\\S-1-5-18",
            "HKCU:\\Software\\Example",
            "HKCU/Software/Example",
            "Software\\Example",
            "\\HKCU\\Software",
            "",
        ] {
            assert_eq!(key_of(written), Err(NoKey::Hive), "{written:?}");
        }
        for written in [
            "HKCU",
            "HKLM",
            "HKCU\\",
            "HKCU\\Software\\",
            "HKCU\\\\Software",
            "HKLM\\SOFTWARE\\\\Example",
        ] {
            assert_eq!(key_of(written), Err(NoKey::Names), "{written:?}");
        }
        assert_eq!(key_of("HKCU\\Soft\0ware"), Err(NoKey::Zero));
    }

    /// What names a value reads back to its place, whatever the value's
    /// name holds: a key holds no two `\` together.
    #[test]
    fn a_value_is_named_by_its_key_two_backslashes_and_its_name_which_reads_back_whatever_the_name_holds()
     {
        let named = user("Software\\Example", "greeting").named();
        assert_eq!(named, "HKCU\\Software\\Example\\\\greeting");
        for place in [
            user("Software\\Example", "greeting"),
            machine("SOFTWARE\\Example", "greeting"),
            user("Environment", "Path"),
            // A value's name may hold a `\`, start with one and hold two.
            user("Software\\Example", "C:\\Program Files\\app.exe"),
            user("Software\\Example", "\\leading"),
            user("Software\\Example", "a\\\\b"),
            user("Software\\Example", "\\\\"),
            user("Software\\a/b: c", "x/y"),
        ] {
            assert_eq!(Place::of_named(&place.named()), Some(place.clone()));
        }
        // One name under two keys is two things, and so is one key in
        // the two hives.
        assert_ne!(
            user("Software\\One", "greeting").named(),
            user("Software\\Two", "greeting").named()
        );
        assert_ne!(
            user("Software\\One", "greeting").named(),
            machine("Software\\One", "greeting").named()
        );
        for named in [
            "HKCU\\Software\\Example",
            "HKCU\\Software\\Example\\\\",
            "HKCR\\.txt\\\\x",
            "greeting",
            "",
        ] {
            assert_eq!(Place::of_named(named), None, "{named:?}");
        }
        assert_eq!(
            user("Software\\Example", "greeting").to_string(),
            "key = HKCU\\Software\\Example, name = greeting"
        );
        assert!(!user("Software\\Example", "x").is_the_machine_s());
        assert!(machine("SOFTWARE\\Example", "x").is_the_machine_s());
    }

    /// A probe reads the bytes of a value up to what it shows, and up to
    /// the wanted data where that is more.
    #[test]
    fn a_probe_reads_no_more_bytes_of_a_value_than_it_shows_or_than_the_wanted_data_is() {
        assert_eq!(read_at_most(None), 2048);
        assert_eq!(read_at_most(Some(&RegistryData::Dword(2))), 2048);
        assert_eq!(
            read_at_most(Some(&RegistryData::Sz("kia ora".into()))),
            2048
        );
        // 3000 characters and the zero at their end, two bytes each.
        let long = RegistryData::Sz("x".repeat(3000));
        assert_eq!(read_at_most(Some(&long)), 6002);
    }

    /// What became of a write and of a delete. The statuses of the first
    /// two groups are a Windows machine's: a standard user's in the
    /// user's own hive, and the same user's under `HKLM`, where the key
    /// did not open. The last three are made up, to hold each line.
    #[test]
    fn a_write_and_a_delete_end_well_or_name_the_call_windows_refused() {
        let place = user("Software\\lusid-test", "greeting");
        let took = |key, value| Took { key, value };

        assert_eq!(written(&place, took(0, Some(0))), Ok(()));
        assert_eq!(deleted(&place, took(0, Some(0))), Ok(()));
        // A value that is not set, and a key that is not there, are each
        // deleted already.
        assert_eq!(deleted(&place, took(0, Some(2))), Ok(()));
        assert_eq!(deleted(&place, took(2, None)), Ok(()));

        let of_the_machine = machine("SOFTWARE\\lusid-test", "greeting");
        for refused in [
            written(&of_the_machine, took(5, None)),
            deleted(&of_the_machine, took(5, None)),
        ] {
            let error = refused.expect_err("the key did not open");
            assert_eq!(
                error.to_string(),
                "could not open the key `HKLM\\SOFTWARE\\lusid-test` to change it: access is denied (Windows's error 5)"
            );
        }
        // Made up from here on: no machine gave these. A key that is not
        // there is no end of a write, which makes one.
        assert_eq!(
            written(&place, took(2, None)),
            Err(RegistryApplyError::Key {
                key: "HKCU\\Software\\lusid-test".into(),
                status: 2
            })
        );
        let error = written(&place, took(0, Some(87))).expect_err("the value was refused");
        assert_eq!(
            error.to_string(),
            "could not change the value `greeting` of the key `HKCU\\Software\\lusid-test`: a parameter is not valid (Windows's error 87)"
        );
        let error = deleted(&place, took(0, Some(1018))).expect_err("the value was refused");
        assert_eq!(
            error.to_string(),
            "could not change the value `greeting` of the key `HKCU\\Software\\lusid-test`: Windows's error 1018, which `net helpmsg 1018` names"
        );
    }

    /// A value under `HKLM` is the machine's side's, and one under
    /// `HKCU` the user's.
    #[test]
    fn each_registry_operation_says_what_it_does_and_a_value_of_the_machine_s_hive_is_the_machine_s_side_s()
     {
        let write = |place| RegistryOperation::Write {
            place,
            data: RegistryData::Dword(2),
        };
        let own = user("Software\\Example", "level");
        let of_the_machine = machine("SOFTWARE\\Policies\\Example", "level");
        assert_eq!(
            write(own.clone()).to_string(),
            "Registry::Write(key = HKCU\\Software\\Example, name = level, data = REG_DWORD 2)"
        );
        let delete = RegistryOperation::Delete {
            place: of_the_machine.clone(),
        };
        assert_eq!(
            delete.to_string(),
            "Registry::Delete(key = HKLM\\SOFTWARE\\Policies\\Example, name = level)"
        );
        assert!(!write(own.clone()).under_sudo());
        assert!(!RegistryOperation::Delete { place: own }.under_sudo());
        assert!(write(of_the_machine).under_sudo());
        assert!(delete.under_sudo());
        assert_eq!(
            RegistryData::Sz("a \"b\"".into()).to_string(),
            "REG_SZ \"a \\\"b\\\"\""
        );
        assert_eq!(
            RegistryData::ExpandSz("%TEMP%".into()).to_string(),
            "REG_EXPAND_SZ \"%TEMP%\""
        );
        assert_eq!(
            RegistryData::Qword(u64::MAX).to_string(),
            "REG_QWORD 18446744073709551615"
        );
    }

    /// The numbers this module holds for the types are Windows's own.
    // Rests on the Windows API's own constants.
    #[cfg(windows)]
    #[test]
    fn the_value_types_are_numbered_as_windows_numbers_them() {
        use windows_sys::Win32::System::Registry as windows;

        assert_eq!(REG_SZ, windows::REG_SZ);
        assert_eq!(REG_EXPAND_SZ, windows::REG_EXPAND_SZ);
        assert_eq!(REG_DWORD, windows::REG_DWORD);
        assert_eq!(REG_QWORD, windows::REG_QWORD);
    }

    /// The reads the probe makes, made for real on the machine the suite
    /// runs on, over a value every Windows holds and a key lusid never
    /// makes. Nothing is made and nothing is changed.
    // Rests on Windows's own registry.
    #[cfg(windows)]
    #[test]
    fn this_machine_s_registry_reads_a_value_of_windows_s_own_and_tells_a_value_not_set_from_a_key_not_there()
     {
        let version = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion";
        let build = machine(version, "CurrentBuild");
        let reading = read(&build, 2048).expect("a build for Windows");
        let Reading::Value {
            value_type,
            size,
            data: Some(bytes),
        } = &reading
        else {
            panic!("{reading:?}");
        };
        assert_eq!(*size as usize, bytes.len(), "{reading:?}");
        let Some(RegistryData::Sz(digits)) = data_of(*value_type, bytes) else {
            panic!("{reading:?}");
        };
        assert!(digits.parse::<u32>().is_ok(), "{digits:?}");

        // A key and a value's name are read in any case.
        let shouted = machine(&version.to_uppercase(), "CURRENTBUILD");
        assert_eq!(read(&shouted, 2048), Ok(reading.clone()));

        // A value longer than the probe reads is its type and its size.
        let cut = read(&build, 1).expect("a build for Windows");
        assert_eq!(
            cut,
            Reading::Value {
                value_type: *value_type,
                size: *size,
                data: None
            }
        );

        let not_set = machine(version, "lusid-no-such-value");
        assert_eq!(read(&not_set, 2048), Ok(Reading::NoValue(NOT_THERE)));

        // A read makes no key: the second finds none either.
        for hive in [Hive::User, Hive::Machine] {
            let no_key = Place {
                hive,
                key: "Software\\lusid-no-such-key\\below".into(),
                name: "x".into(),
            };
            for _ in 0..2 {
                assert_eq!(read(&no_key, 2048), Ok(Reading::NoKey(NOT_THERE)));
            }
        }

        // A text that holds a zero is never read as the text before it.
        let zero = machine(version, "CurrentBuild\0x");
        assert_eq!(read(&zero, 2048), Ok(Reading::NoKey(NOT_VALID)));
    }
}
