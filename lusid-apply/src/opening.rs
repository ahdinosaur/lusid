//! The opening of a session: what a worker started with `--session` reads
//! from its stdin before anything of a run or of a read begins. See the
//! crate README, "A session".
//!
//! A box that takes sessions alone starts its own worker under sshd's
//! forced command, so no word of a sender's reaches the worker's command
//! line, and nothing is staged by the sender. Everything a start is
//! handed comes on its stdin, in four parts and this order:
//!
//! ```text
//! {"version":<the stream's version>}
//! {"put":"request.json","mode":"0600","bytes":412}
//! <412 bytes>
//! {"put":"project/plans/web.lusid","mode":"0644","bytes":1093}
//! <1093 bytes>
//! {"begin":true}
//! ```
//!
//! The version is first, so nothing is read from a sender of another. The
//! request is ahead of the files, so a request the worker refuses takes no
//! file. The line that begins is last, so a session that is cut short
//! begins nothing. After that line, stdin is the answers' road.
//!
//! The worker holds one line at a time, of [`LINE_MAX`] bytes at most, and
//! copies a file's bytes through to its file. The request is the one file
//! it then holds whole: it is read from its file once that has landed, so
//! the file system in memory it landed on bounds it, as it bounds every
//! file. What a session costs is bounded by where its files land
//! ([`Landed`](crate::Landed)), and nothing here refuses a session for
//! its size.
//!
//! Nothing here reads past the line that begins: each line is read a byte
//! at a time, and a file's bytes by their count, so the first answer is
//! still on the stdin for whoever reads it after.

#[cfg(unix)]
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::{
    fs, io,
    path::{Path, PathBuf},
    str::FromStr,
};
#[cfg(unix)]
use std::{
    fs::{DirBuilder, OpenOptions, Permissions},
    io::Read as _,
};

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use thiserror::Error;

use lusid_apply_stdio::{LINE_MAX, RunName, STREAM_VERSION, SessionPart};
use lusid_ctx::{Paths, PathsError};
use lusid_plan::SelectionName;
use lusid_system::System;

use crate::{
    ApplyOptions, Approval, Hold, Mode, PlanInProjectError, Project, Read, SetName, plan_in_project,
};

/// The request's name among a session's files: the first of them.
pub const REQUEST_FILE: &str = "request.json";

/// The directory of a session's files that holds the project's, each at
/// its place in the project: the run's `--root`.
pub const PROJECT_DIR: &str = "project";

/// The directory of a session's files that holds the run's secrets, each
/// re-encrypted for the box's host key.
pub const SECRETS_DIR: &str = "secrets";

/// The change set's name among a session's files.
pub const CHANGE_SET_FILE: &str = "change-set.json";

/// The key a box decrypts a session's secrets with: its own host key. A
/// request has no key for it.
pub const HOST_KEY: &str = "/etc/ssh/ssh_host_ed25519_key";

/// Why a session is refused in its opening. Nothing after the part it
/// names was read.
#[derive(Error, Debug)]
pub enum OpeningError {
    /// The sender's lusid writes another version of the stream than this
    /// worker's. An exact match asks for no promise that a session stays
    /// compatible between versions.
    #[error(
        "the sender's lusid speaks version {sender} of the stream, and this box's worker speaks version {worker}: a session takes a sender of the worker's own version alone, so nothing more of it was read and nothing was changed. Reach this box with a lusid of version {worker}"
    )]
    OtherVersion {
        /// The version the session opened with.
        sender: u32,

        /// This worker's own.
        worker: u32,
    },

    /// The session's first line is no version.
    #[error(
        "the session does not open with the sender's version of the stream, as {{\"version\":{worker}}}: its first line is {found}. Nothing more of it was read"
    )]
    NoVersion {
        /// The line, cut to what a message holds, or that there was none.
        found: String,

        /// This worker's own version.
        worker: u32,
    },

    /// A line of the opening is longer than a line can be, or the stdin
    /// failed.
    #[error("the session's opening cannot be read: {source}")]
    Line {
        /// The part that was being read.
        part: SessionPart,

        /// The system's words, or that the line is too long.
        #[source]
        source: io::Error,
    },

    /// The first file is not the request.
    #[error(
        "the session's first file is not its request, {REQUEST_FILE}, with a count of bytes: after the version comes {found}. Nothing more of it was read"
    )]
    NotARequest {
        /// The line that stood where the request's header would, or that
        /// the session ended there.
        found: String,
    },

    /// The request is refused: no file after it was read.
    #[error("{0}: no file after the request was read, and no run begins")]
    Request(#[source] RequestError),

    /// A line after the request is neither a file's header nor the line
    /// that begins.
    #[error(
        "a line of the session is neither a file's header, as {{\"put\":\"project/plan.lusid\",\"mode\":\"0644\",\"bytes\":12}}, nor the line that begins, {{\"begin\":true}}: {why}. No file was written after it, and no run begins"
    )]
    Header {
        /// Why the line reads as neither.
        why: String,
    },

    /// A file's name is no place under the run's directory.
    #[error(
        "the session sends a file as {name:?}, which is no place under the run's directory: {why}. No file was written after it, and no run begins"
    )]
    Name {
        /// The name as the header gave it.
        name: String,

        /// Which rule it breaks.
        why: &'static str,
    },

    /// A session whose request is a read sends a file.
    #[error(
        "the session sends the file {name:?} after a request that reads the records, which takes none: it was not written"
    )]
    TakesNoFile {
        /// The name as the header gave it.
        name: String,
    },

    /// A file could not be written where it lands: the system's own
    /// error, as where the file system in memory is full.
    #[error("the session's file {name:?} cannot be written: {source}. No run begins")]
    Write {
        /// The file's name.
        name: String,

        /// Whether the file is the request or one after it.
        part: SessionPart,

        /// What the system said.
        #[source]
        source: io::Error,
    },

    /// The session ended before the line that begins.
    #[error(
        "the session ended before the line that begins, {{\"begin\":true}}{}: no run begins, and what it sent is removed",
        match within { Some(name) => format!(", inside the file {name:?}"), None => String::new() }
    )]
    NoBegin {
        /// The file the session ended inside, if it ended in one.
        within: Option<String>,
    },
}

impl OpeningError {
    /// The part of the opening that was refused.
    pub fn part(&self) -> SessionPart {
        match self {
            OpeningError::OtherVersion { .. } | OpeningError::NoVersion { .. } => {
                SessionPart::Version
            }
            OpeningError::Line { part, .. } | OpeningError::Write { part, .. } => *part,
            OpeningError::NotARequest { .. } | OpeningError::Request(_) => SessionPart::Request,
            OpeningError::Header { .. }
            | OpeningError::Name { .. }
            | OpeningError::TakesNoFile { .. } => SessionPart::Files,
            OpeningError::NoBegin { .. } => SessionPart::Begin,
        }
    }
}

/// The most of a line that a message holds.
const SHOWN: usize = 120;

/// `line` as a message shows it: as text, cut to [`SHOWN`] characters.
fn shown(line: &[u8]) -> String {
    let text = String::from_utf8_lossy(line);
    let cut: String = text.chars().take(SHOWN).collect();
    match cut.len() < text.len() {
        true => format!("{cut:?}, cut"),
        false => format!("{cut:?}"),
    }
}

/// The next line of `input`, without its newline, and `None` where the
/// input ended first: a line with no newline is a session that was cut.
/// Read a byte at a time, so nothing after the newline is taken.
fn read_line(input: &mut impl io::Read) -> io::Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    let mut byte = [0];
    loop {
        match input.read(&mut byte) {
            Ok(0) => return Ok(None),
            Ok(_) if byte[0] == b'\n' => return Ok(Some(line)),
            // The newline is one of the bytes a line holds.
            Ok(_) if line.len() + 1 >= LINE_MAX => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("a line of it is longer than {LINE_MAX} bytes, the most a line holds"),
                ));
            }
            Ok(_) => line.push(byte[0]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

/// The line a session opens with.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionLine {
    version: u32,
}

/// Read the session's first line from `input`, and hold it to this
/// worker's version of the stream. Nothing after the line is read.
pub fn read_version(input: &mut impl io::Read) -> Result<(), OpeningError> {
    let worker = STREAM_VERSION;
    let line = read_line(input).map_err(|source| OpeningError::Line {
        part: SessionPart::Version,
        source,
    })?;
    let Some(line) = line else {
        return Err(OpeningError::NoVersion {
            found: "missing: the session ended first".to_owned(),
            worker,
        });
    };
    match serde_json::from_slice::<VersionLine>(&line) {
        Ok(VersionLine { version }) if version == worker => Ok(()),
        Ok(VersionLine { version }) => Err(OpeningError::OtherVersion {
            sender: version,
            worker,
        }),
        Err(_) => Err(OpeningError::NoVersion {
            found: shown(&line),
            worker,
        }),
    }
}

/// A line of the opening after the version: a file's header, or the line
/// that begins.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Header {
    /// A file follows, of `bytes` bytes, or a directory, with none.
    Put {
        /// The file's name: its place under the run's directory. One
        /// that ends in `/` is a directory.
        name: String,

        /// The nine permission bits.
        mode: u32,

        /// The count of the file's bytes, and `None` for a directory.
        bytes: Option<u64>,
    },

    /// The opening is over, and the run or the read begins.
    Begin,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutLine {
    put: String,
    mode: String,
    bytes: Option<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BeginLine {
    begin: bool,
}

impl Header {
    /// Read `line` as a header: why it is none, in words. A header holds
    /// a name, a mode and a count of bytes, and nothing else: no owner,
    /// and no setuid, setgid or sticky bit.
    pub fn parse(line: &[u8]) -> Result<Self, String> {
        let value: Value = serde_json::from_slice(line)
            .map_err(|error| format!("{} is no JSON ({error})", shown(line)))?;
        if value.get("begin").is_some() {
            return match serde_json::from_value::<BeginLine>(value) {
                Ok(BeginLine { begin: true }) => Ok(Header::Begin),
                Ok(BeginLine { begin: false }) => Err("its `begin` is not true".to_owned()),
                Err(error) => Err(format!("{} does not read ({error})", shown(line))),
            };
        }
        let put: PutLine = serde_json::from_value(value)
            .map_err(|error| format!("{} does not read ({error})", shown(line)))?;
        let mode = mode_of(&put.mode).ok_or_else(|| {
            format!(
                "the mode {:?} of {:?} is not the nine permission bits in octal, as \"0644\"",
                put.mode, put.put
            )
        })?;
        Ok(Header::Put {
            name: put.put,
            mode,
            bytes: put.bytes,
        })
    }
}

/// The nine permission bits `text` writes in octal, and `None` for a text
/// that is no octal number or holds a bit beyond them.
fn mode_of(text: &str) -> Option<u32> {
    if text.is_empty() || text.len() > 4 || !text.bytes().all(|byte| (b'0'..=b'7').contains(&byte))
    {
        return None;
    }
    let mode = u32::from_str_radix(text, 8).ok()?;
    (mode <= 0o777).then_some(mode)
}

/// The place `name` is under a directory, where it is one: relative, with
/// no `..`, no `.` and no empty part. Why it is none, in words.
fn relative_place(name: &str) -> Result<PathBuf, &'static str> {
    if name.is_empty() {
        return Err("it is empty");
    }
    if name.contains('\0') {
        return Err("it holds a NUL byte");
    }
    let mut place = PathBuf::new();
    for part in name.split('/') {
        match part {
            "" if name.starts_with('/') => return Err("it is no relative name"),
            "" => return Err("it holds an empty part"),
            "." | ".." => return Err("it holds a `.` or a `..`"),
            part => place.push(part),
        }
    }
    Ok(place)
}

/// Where a file of a session lands under the run's directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// The place, relative to the run's directory.
    pub path: PathBuf,

    /// Whether the name is a directory's: it ended in `/`.
    pub directory: bool,
}

impl Place {
    /// The place the file a header names `name` lands at: under
    /// [`PROJECT_DIR`] or [`SECRETS_DIR`], or the change set's own. Why
    /// the name is no such place, in words.
    pub fn of(name: &str) -> Result<Self, &'static str> {
        let (name, directory) = match name.strip_suffix('/') {
            Some(name) => (name, true),
            None => (name, false),
        };
        let path = relative_place(name)?;
        let first = path.iter().next().and_then(|part| part.to_str());
        let below = path.iter().count() > 1;
        match first {
            Some(PROJECT_DIR | SECRETS_DIR) if below || directory => {}
            Some(CHANGE_SET_FILE) if !below && !directory => {}
            _ => {
                return Err(
                    "a file is the change set, change-set.json, or lies under project/ or secrets/",
                );
            }
        }
        Ok(Place { path, directory })
    }
}

/// Why a request is refused. Each names the key it is about.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub enum RequestError {
    /// The request's file is no JSON object.
    #[error("the session's request does not read as one JSON object: {0}")]
    NotAnObject(String),

    /// The request does not say what it is, or says a thing the worker
    /// does not know.
    #[error(
        "the session's request says under `request` that it is {said}, and a request is one of \"apply\", \"preview\", \"write-lock\", \"parse\", \"list\", \"show\" and \"cancel\""
    )]
    UnknownRequest {
        /// What stood under `request`, as JSON, or that nothing did.
        said: String,
    },

    /// The request holds a key the worker does not know for a request of
    /// its kind. A request has no key for a place on the box, for the key
    /// that decrypts the secrets, for where the sets lie or for a run
    /// that is offline.
    #[error(
        "the session's request holds the key {key:?}, which a request for {request} does not know"
    )]
    UnknownKey {
        /// The key.
        key: String,

        /// What the request is for, in words.
        request: &'static str,
    },

    /// The request lacks a key every request of its kind holds.
    #[error("the session's request holds no {key:?}, which a request for {request} takes")]
    Missing {
        /// The key.
        key: &'static str,

        /// What the request is for, in words.
        request: &'static str,
    },

    /// A key's value does not read, or does not hold beside another.
    #[error("the session's request holds a {key:?} that does not read: {why}")]
    Value {
        /// The key.
        key: &'static str,

        /// Why its value is refused.
        why: String,
    },
}

/// What a session asks of the worker: the one JSON document that stands
/// where the command line stood, less every word that names a place on
/// the box.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    /// Run a plan, over the files the session sends.
    Run(Box<RunRequest>),

    /// Read the records, and run no plan: the session sends no file.
    Read {
        /// What is read.
        read: Read,

        /// The log level, where the request gives one.
        log: Option<String>,
    },
}

/// A request to run a plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    /// How far the run goes, and what approves it.
    pub what: What,

    /// The plan file, by its place in the project.
    pub plan: PathBuf,

    /// The declared facts: what the plan reads as `system`.
    pub system: System,

    /// The name of the managed set the run keeps.
    pub set: SetName,

    /// The params, as the JSON of an object.
    pub params: Option<String>,

    /// Whether whoever opened the session answers the run's asks on it,
    /// after the line that begins.
    pub answers: bool,

    /// Whether the machine's entry says the machine is listed.
    pub listed: bool,

    /// The kinds the machine's entry takes, as the JSON of an array.
    pub kinds: Option<String>,

    /// The lock, by its place in the project.
    pub lock: Option<PathBuf>,

    /// The project's secrets directory, by its place in the project.
    pub secrets: Option<PathBuf>,

    /// The log level, where the request gives one.
    pub log: Option<String>,
}

/// What a requested run is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum What {
    /// An apply, and what approves it.
    Apply(RequestedApproval),

    /// A preview of the part `selection` names, or of the whole plan.
    Preview {
        /// The names of the part to cover, and empty for the whole plan.
        selection: Vec<SelectionName>,
    },

    /// The preview that writes the machine's lock.
    WriteLock,

    /// A parse.
    Parse,
}

/// What approves a requested apply, as [`Approval`] has each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RequestedApproval {
    /// An answer for each epoch.
    Asked {
        /// The names of the part to cover, and empty for the whole plan.
        selection: Vec<SelectionName>,
    },

    /// Each epoch, unseen.
    Yes {
        /// The names of the part to cover, and empty for the whole plan.
        selection: Vec<SelectionName>,
    },

    /// The change set among the session's files, [`CHANGE_SET_FILE`], and
    /// what whoever handed it over calls it.
    ChangeSet {
        /// What whoever handed the change set over calls it.
        name: Option<String>,
    },
}

/// What a request says it is, under `request`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Apply,
    Preview,
    WriteLock,
    Parse,
    List,
    Show,
    Cancel,
}

impl Kind {
    /// The kind the word `said` names.
    fn of(said: &str) -> Option<Self> {
        Some(match said {
            "apply" => Kind::Apply,
            "preview" => Kind::Preview,
            "write-lock" => Kind::WriteLock,
            "parse" => Kind::Parse,
            "list" => Kind::List,
            "show" => Kind::Show,
            "cancel" => Kind::Cancel,
            _ => return None,
        })
    }

    /// What a request of this kind is for, in words, for a refusal.
    fn words(self) -> &'static str {
        match self {
            Kind::Apply => "an apply",
            Kind::Preview => "a preview",
            Kind::WriteLock => "a preview that writes a lock",
            Kind::Parse => "a parse",
            Kind::List => "the listing of the runs",
            Kind::Show => "a run's record",
            Kind::Cancel => "a cancel",
        }
    }
}

/// The keys of a request that are not yet read.
struct Keys {
    /// What the request is for, in words, for a refusal.
    request: &'static str,
    left: Map<String, Value>,
}

impl Keys {
    /// The value under `key`, read as a `T`, and `None` where the request
    /// holds no such key.
    fn take<T: DeserializeOwned>(&mut self, key: &'static str) -> Result<Option<T>, RequestError> {
        match self.left.remove(key) {
            None => Ok(None),
            Some(value) => {
                serde_json::from_value(value)
                    .map(Some)
                    .map_err(|error| RequestError::Value {
                        key,
                        why: error.to_string(),
                    })
            }
        }
    }

    /// The value under `key`, which the request has to hold.
    fn need<T: DeserializeOwned>(&mut self, key: &'static str) -> Result<T, RequestError> {
        self.take(key)?.ok_or(RequestError::Missing {
            key,
            request: self.request,
        })
    }

    /// Whether the request says `key`: `false` where it holds no such
    /// key.
    fn flag(&mut self, key: &'static str) -> Result<bool, RequestError> {
        Ok(self.take(key)?.unwrap_or(false))
    }

    /// The text under `key`, read as a `T` by the rule its type holds a
    /// text to.
    fn parsed<T>(&mut self, key: &'static str) -> Result<Option<T>, RequestError>
    where
        T: FromStr,
        T::Err: std::fmt::Display,
    {
        let Some(text) = self.take::<String>(key)? else {
            return Ok(None);
        };
        text.parse()
            .map(Some)
            .map_err(|error: T::Err| RequestError::Value {
                key,
                why: error.to_string(),
            })
    }

    /// The place in the project under `key`: a relative name, so that no
    /// key names a place on the box.
    fn place(&mut self, key: &'static str) -> Result<Option<PathBuf>, RequestError> {
        let Some(name) = self.take::<String>(key)? else {
            return Ok(None);
        };
        relative_place(&name)
            .map(Some)
            .map_err(|why| RequestError::Value {
                key,
                why: format!("{name:?} is no place in the project: {why}"),
            })
    }

    /// The names under `select`.
    fn selection(&mut self) -> Result<Vec<SelectionName>, RequestError> {
        let names: Vec<String> = self.take("select")?.unwrap_or_default();
        names
            .iter()
            .map(|name| {
                name.parse().map_err(
                    |error: <SelectionName as FromStr>::Err| RequestError::Value {
                        key: "select",
                        why: error.to_string(),
                    },
                )
            })
            .collect()
    }

    /// Refuse the first key that was not read: one the worker does not
    /// know for this request.
    fn done(self) -> Result<(), RequestError> {
        match self.left.into_iter().next() {
            None => Ok(()),
            Some((key, _)) => Err(RequestError::UnknownKey {
                key,
                request: self.request,
            }),
        }
    }
}

impl Request {
    /// Read a request from the bytes of its file. A function of the bytes
    /// alone.
    pub fn parse(bytes: &[u8]) -> Result<Self, RequestError> {
        let mut left: Map<String, Value> = serde_json::from_slice(bytes)
            .map_err(|error| RequestError::NotAnObject(error.to_string()))?;
        let said = left.remove("request");
        let Some(kind) = said.as_ref().and_then(Value::as_str).and_then(Kind::of) else {
            return Err(RequestError::UnknownRequest {
                said: match &said {
                    Some(said) => said.to_string(),
                    None => "nothing".to_owned(),
                },
            });
        };
        let request = kind.words();
        let mut keys = Keys { request, left };
        let log = keys.take("log")?;
        let read = match kind {
            Kind::List => Some(Read::List),
            Kind::Cancel => Some(Read::Cancel {
                run: keys
                    .parsed::<RunName>("run")?
                    .ok_or(RequestError::Missing {
                        key: "run",
                        request,
                    })?,
            }),
            Kind::Show => Some(show(&mut keys)?),
            Kind::Apply | Kind::Preview | Kind::WriteLock | Kind::Parse => None,
        };
        if let Some(read) = read {
            keys.done()?;
            return Ok(Request::Read { read, log });
        }

        let plan = keys.place("plan")?.ok_or(RequestError::Missing {
            key: "plan",
            request,
        })?;
        let system = keys.need("system")?;
        let set = keys.parsed("set")?.ok_or(RequestError::Missing {
            key: "set",
            request,
        })?;
        let params = keys
            .take::<Map<String, Value>>("params")?
            .map(|params| Value::Object(params).to_string());
        let listed = keys.flag("listed")?;
        let kinds = keys
            .take::<Vec<Value>>("kinds")?
            .map(|kinds| Value::Array(kinds).to_string());
        let secrets = keys.place("secrets")?;
        // What a run's command line refuses beside each other is a key
        // the request of that kind does not know: a lock beside the
        // preview that writes one, and an answer to a parse, which asks
        // nothing.
        let (what, takes_a_lock, may_ask) = match kind {
            Kind::Parse => (What::Parse, true, false),
            Kind::WriteLock => (What::WriteLock, false, true),
            Kind::Preview => {
                let selection = keys.selection()?;
                (What::Preview { selection }, true, true)
            }
            Kind::List | Kind::Show | Kind::Cancel => {
                unreachable!("a request that reads the records returned above")
            }
            Kind::Apply => {
                let approval: String = keys.need("approval")?;
                let approved = match approval.as_str() {
                    "asked" => RequestedApproval::Asked {
                        selection: keys.selection()?,
                    },
                    "yes" => RequestedApproval::Yes {
                        selection: keys.selection()?,
                    },
                    // It holds the selection of its own preview, and
                    // takes none.
                    "change-set" => {
                        keys.request = "an apply held to a change set";
                        RequestedApproval::ChangeSet {
                            name: keys.take("change_set_name")?,
                        }
                    }
                    other => {
                        return Err(RequestError::Value {
                            key: "approval",
                            why: format!(
                                "{other:?} is not one of \"asked\", \"yes\" and \"change-set\""
                            ),
                        });
                    }
                };
                (What::Apply(approved), true, true)
            }
        };
        let lock = match takes_a_lock {
            true => keys.place("lock")?,
            false => None,
        };
        let answers = may_ask && keys.flag("answers")?;
        keys.done()?;
        Ok(Request::Run(Box::new(RunRequest {
            what,
            plan,
            system,
            set,
            params,
            answers,
            listed,
            kinds,
            lock,
            secrets,
            log,
        })))
    }
}

/// The read of one run's record a request asks for, held to what the
/// command line holds such a read to.
fn show(keys: &mut Keys) -> Result<Read, RequestError> {
    let run = keys
        .parsed::<RunName>("run")?
        .ok_or(RequestError::Missing {
            key: "run",
            request: keys.request,
        })?;
    let from: Option<u64> = keys.take("from")?;
    let within: Option<u64> = keys.take("within")?;
    let follow = keys.flag("follow")?;
    let answers = keys.flag("answers")?;
    let refused = |key, why: &str| {
        Err(RequestError::Value {
            key,
            why: why.to_owned(),
        })
    };
    if answers && !follow {
        return refused(
            "answers",
            "it takes `follow`: a read that returns at once is there for no ask",
        );
    }
    if answers && from.is_some() {
        return refused(
            "answers",
            "it is refused beside `from`: a front end that has not read a run from its start has not seen what a yes would approve",
        );
    }
    if within.is_some() && (follow || answers) {
        return refused(
            "within",
            "it is refused beside `follow` and `answers`: a part has an end",
        );
    }
    Ok(Read::Show {
        run,
        from: from.unwrap_or(0),
        within,
        follow,
        answers,
    })
}

impl RunRequest {
    /// What the run is handed, over the session's files in `dir`: the
    /// project at [`PROJECT_DIR`] there as its root, a copy that goes at
    /// the run's end. `sets` and `hold` are a test's doors, as the
    /// command line and the environment hand them, and `paths` this
    /// user's directories.
    ///
    /// The run always carries on, with no word for it, and is never told
    /// it is offline: it reads the box's list wherever it is there. Its
    /// secrets are the ones the session sent, where it sent any, and are
    /// decrypted with [`HOST_KEY`].
    pub fn options(
        self,
        dir: &Path,
        sets: Option<PathBuf>,
        hold: Option<Hold>,
        paths: Result<Paths, PathsError>,
    ) -> Result<ApplyOptions, PlanInProjectError> {
        let project = dir.join(PROJECT_DIR);
        let (root_path, plan_id) = plan_in_project(&project, &project.join(&self.plan))?;
        let secrets_dir = dir.join(SECRETS_DIR);
        let sent_secrets = fs::symlink_metadata(&secrets_dir).is_ok_and(|found| found.is_dir());
        let mode = match self.what {
            What::Parse => Mode::ParseOnly,
            What::WriteLock => Mode::WriteLock,
            What::Preview { selection } => Mode::Preview { selection },
            What::Apply(approved) => Mode::Apply {
                approval: match approved {
                    RequestedApproval::Asked { selection } => Approval::Asked { selection },
                    RequestedApproval::Yes { selection } => Approval::Yes { selection },
                    RequestedApproval::ChangeSet { name } => Approval::ChangeSet {
                        path: dir.join(CHANGE_SET_FILE),
                        name,
                    },
                },
            },
        };
        Ok(ApplyOptions {
            carry_on: true,
            answers: self.answers,
            hold,
            paths,
            project: Project::StagedForOneRun,
            plan_id,
            params_json: self.params,
            identity_path: sent_secrets.then(|| PathBuf::from(HOST_KEY)),
            secrets_dir: sent_secrets.then_some(secrets_dir),
            project_secrets_dir: self.secrets.map(|place| root_path.join(place)),
            guest_mode: sent_secrets,
            system: self.system,
            offline: false,
            set: self.set,
            sets,
            // A test's door of a worker built for Windows, which takes
            // no session.
            rights: None,
            // A session's worker is root, whose run is the machine's.
            side: None,
            lock: self.lock.map(|place| root_path.join(place)),
            listed: self.listed,
            kinds: self.kinds,
            mode,
            root_path,
        })
    }
}

/// Write the file `place` under `dir`, of `bytes` bytes of `input`, with
/// the mode `mode`: `Ok(false)` where the input ended inside it. A name
/// that is taken is refused, so no file of a session is written twice.
#[cfg(unix)]
fn land(
    input: &mut impl io::Read,
    dir: &Path,
    place: &Path,
    mode: u32,
    bytes: u64,
) -> io::Result<bool> {
    let path = dir.join(place);
    if let Some(parent) = path.parent() {
        DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(parent)?;
    }
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let copied = io::copy(&mut input.take(bytes), &mut file)?;
    // Set last, and whatever the worker's umask is.
    file.set_permissions(Permissions::from_mode(mode))?;
    Ok(copied == bytes)
}

/// Make the directory `place` under `dir`, with the mode `mode`. One that
/// is there, as a file in it made it, is given the mode: so a directory's
/// header may come after the files in it, and a directory its own user
/// cannot write still takes them.
#[cfg(unix)]
fn land_directory(dir: &Path, place: &Path, mode: u32) -> io::Result<()> {
    let path = dir.join(place);
    DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(&path)?;
    fs::set_permissions(&path, Permissions::from_mode(mode))
}

/// What a build for Windows refuses a session's file with: each lands at
/// a mode, in a directory made at one.
#[cfg(windows)]
fn no_landing() -> io::Error {
    io::Error::from(lusid_system::NoWindowsCase {
        piece: "a session's file landed at its mode",
    })
}

/// Windows's case: refused, by name, before anything is read or made.
#[cfg(windows)]
fn land(
    _input: &mut impl io::Read,
    _dir: &Path,
    _place: &Path,
    _mode: u32,
    _bytes: u64,
) -> io::Result<bool> {
    Err(no_landing())
}

/// Windows's case: refused, by name.
#[cfg(windows)]
fn land_directory(_dir: &Path, _place: &Path, _mode: u32) -> io::Result<()> {
    Err(no_landing())
}

/// Read the rest of a session's opening from `input`, once its version is
/// read: the request, each file, and the line that begins. Each file is
/// written under `dir`, the session's own directory, and the request is
/// read from its file once that has landed.
///
/// It returns at the line that begins, and has read nothing after it.
pub fn read_rest(input: &mut impl io::Read, dir: &Path) -> Result<Request, OpeningError> {
    let line_of = |part| move |source| OpeningError::Line { part, source };

    let first = read_line(input).map_err(line_of(SessionPart::Request))?;
    let (mode, bytes) = match first.as_deref().map(Header::parse) {
        Some(Ok(Header::Put {
            name,
            mode,
            bytes: Some(bytes),
        })) if name == REQUEST_FILE => (mode, bytes),
        Some(_) => {
            return Err(OpeningError::NotARequest {
                found: shown(first.as_deref().unwrap_or_default()),
            });
        }
        None => {
            return Err(OpeningError::NotARequest {
                found: "nothing: the session ended there".to_owned(),
            });
        }
    };
    let request_file = Path::new(REQUEST_FILE);
    let written = |name: &str, part| {
        let name = name.to_owned();
        move |source| OpeningError::Write { name, part, source }
    };
    if !land(input, dir, request_file, mode, bytes)
        .map_err(written(REQUEST_FILE, SessionPart::Request))?
    {
        return Err(OpeningError::NoBegin {
            within: Some(REQUEST_FILE.to_owned()),
        });
    }
    let text =
        fs::read(dir.join(request_file)).map_err(written(REQUEST_FILE, SessionPart::Request))?;
    let request = Request::parse(&text).map_err(OpeningError::Request)?;

    loop {
        let Some(line) = read_line(input).map_err(line_of(SessionPart::Files))? else {
            return Err(OpeningError::NoBegin { within: None });
        };
        let (name, mode, bytes) = match Header::parse(&line) {
            Ok(Header::Begin) => return Ok(request),
            Ok(Header::Put { name, mode, bytes }) => (name, mode, bytes),
            Err(why) => return Err(OpeningError::Header { why }),
        };
        if matches!(request, Request::Read { .. }) {
            return Err(OpeningError::TakesNoFile { name });
        }
        let refused = |why| OpeningError::Name {
            name: name.clone(),
            why,
        };
        let place = Place::of(&name).map_err(refused)?;
        match (place.directory, bytes) {
            (true, None) => land_directory(dir, &place.path, mode)
                .map_err(written(&name, SessionPart::Files))?,
            (true, Some(_)) => return Err(refused("a directory, which ends in `/`, has no bytes")),
            (false, None) => return Err(refused("a file has a count of bytes")),
            (false, Some(bytes)) => {
                if !land(input, dir, &place.path, mode, bytes)
                    .map_err(written(&name, SessionPart::Files))?
                {
                    return Err(OpeningError::NoBegin { within: Some(name) });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    use std::os::unix::fs::MetadataExt;

    use serde_json::json;

    use super::*;

    /// The facts a request declares.
    fn system() -> Value {
        json!({
            "hostname": "web",
            "arch": "x86-64",
            "os": { "type": "linux", "linux": "debian", "debian": 13 },
        })
    }

    /// A request for an apply under a yes, with `more` keys beside the
    /// ones every run holds.
    fn apply_with(more: Value) -> Vec<u8> {
        let mut request = json!({
            "request": "apply",
            "approval": "yes",
            "plan": "plans/web.lusid",
            "system": system(),
            "set": "web",
        });
        for (key, value) in more.as_object().expect("an object") {
            request[key] = value.clone();
        }
        request.to_string().into_bytes()
    }

    /// An opening after its version: the request, then `files`, each a
    /// name, a mode and its bytes, then the line that begins. A name that
    /// ends in `/` is a directory's.
    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    fn opening(request: &[u8], files: &[(&str, &str, &[u8])]) -> Vec<u8> {
        let mut bytes = Vec::new();
        let files = [&[(REQUEST_FILE, "0600", request)], files].concat();
        for (name, mode, content) in files {
            // A directory's header holds no count of bytes.
            let header = match name.ends_with('/') {
                true => json!({ "put": name, "mode": mode }),
                false => json!({ "put": name, "mode": mode, "bytes": content.len() }),
            };
            bytes.extend(format!("{header}\n").into_bytes());
            bytes.extend(content);
        }
        bytes.extend(b"{\"begin\":true}\n");
        bytes
    }

    fn scratch() -> tempfile::TempDir {
        tempfile::TempDir::new().expect("create the temp dir")
    }

    /// Every file under `dir`, by its place there, sorted.
    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    fn files_under(dir: &Path) -> Vec<String> {
        fn walk(dir: &Path, under: &Path, found: &mut Vec<String>) {
            for entry in fs::read_dir(dir).expect("read a directory") {
                let path = entry.expect("read an entry").path();
                let place = path
                    .strip_prefix(under)
                    .expect("a place under the directory");
                match path.is_dir() {
                    true => {
                        found.push(format!("{}/", place.display()));
                        walk(&path, under, found);
                    }
                    false => found.push(place.display().to_string()),
                }
            }
        }
        let mut found = Vec::new();
        walk(dir, dir, &mut found);
        found.sort();
        found
    }

    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_session_of_the_worker_s_own_version_is_taken_and_nothing_after_its_first_line_is_read() {
        let text = format!("{{\"version\":{STREAM_VERSION}}}\nthe request");
        let mut input = text.as_bytes();

        read_version(&mut input).expect("the worker's own version is taken");

        let mut rest = String::new();
        input.read_to_string(&mut rest).expect("read the rest");
        assert_eq!(rest, "the request");
    }

    #[test]
    fn a_session_of_another_version_is_refused_with_both_numbers_and_nothing_after_it_is_read() {
        let other = STREAM_VERSION - 1;
        let text = format!("{{\"version\":{other}}}\nthe request");
        let mut input = text.as_bytes();

        let error = read_version(&mut input).expect_err("another version is refused");

        assert!(
            matches!(error, OpeningError::OtherVersion { sender, worker } if sender == other && worker == STREAM_VERSION),
            "{error:?}"
        );
        assert_eq!(error.part(), SessionPart::Version);
        let message = error.to_string();
        assert!(
            message.contains(&format!("version {other} of the stream")),
            "{message}"
        );
        assert!(
            message.contains(&format!("speaks version {STREAM_VERSION}")),
            "{message}"
        );
        assert_eq!(input, b"the request", "nothing after the line was read");
    }

    #[test]
    fn a_session_that_opens_with_no_version_is_refused_as_its_version() {
        for first in [
            "",
            "sudo -n mkdir -p /var/lib/lusid\n",
            "{\"version\":\"66\"}\n",
            "{\"version\":66,\"offline\":true}\n",
            "{\"version\":66}",
        ] {
            let error = read_version(&mut first.as_bytes()).expect_err("no version is refused");
            assert!(
                matches!(error, OpeningError::NoVersion { .. }),
                "{first:?}: {error:?}"
            );
            assert_eq!(error.part(), SessionPart::Version);
        }
        let long = "x".repeat(LINE_MAX);
        let error = read_version(&mut long.as_bytes()).expect_err("a long line is refused");
        assert!(matches!(error, OpeningError::Line { .. }), "{error:?}");
        assert_eq!(error.part(), SessionPart::Version);
    }

    #[test]
    fn a_header_holds_a_name_the_nine_permission_bits_and_a_count_of_bytes_and_nothing_else() {
        assert_eq!(
            Header::parse(br#"{"put":"project/run.sh","mode":"0755","bytes":12}"#),
            Ok(Header::Put {
                name: "project/run.sh".to_owned(),
                mode: 0o755,
                bytes: Some(12),
            })
        );
        assert_eq!(
            Header::parse(br#"{"put":"project/empty/","mode":"700"}"#),
            Ok(Header::Put {
                name: "project/empty/".to_owned(),
                mode: 0o700,
                bytes: None,
            })
        );
        assert_eq!(Header::parse(br#"{"begin":true}"#), Ok(Header::Begin));
        for refused in [
            // A setuid, a setgid and a sticky bit.
            r#"{"put":"project/a","mode":"4755","bytes":1}"#,
            r#"{"put":"project/a","mode":"2755","bytes":1}"#,
            r#"{"put":"project/a","mode":"1777","bytes":1}"#,
            r#"{"put":"project/a","mode":"0o644","bytes":1}"#,
            r#"{"put":"project/a","mode":"rw-r--r--","bytes":1}"#,
            r#"{"put":"project/a","mode":"","bytes":1}"#,
            r#"{"put":"project/a","mode":420,"bytes":1}"#,
            r#"{"put":"project/a","bytes":1}"#,
            r#"{"put":"project/a","mode":"0644","bytes":-1}"#,
            r#"{"put":"project/a","mode":"0644","bytes":1,"owner":"root"}"#,
            r#"{"begin":false}"#,
            r#"{"begin":true,"offline":true}"#,
            r#"{}"#,
            "not json",
        ] {
            assert!(Header::parse(refused.as_bytes()).is_err(), "{refused}");
        }
    }

    #[test]
    fn a_file_s_name_is_a_place_under_the_run_s_directory_or_is_refused() {
        let place = |path: &str, directory| {
            Ok(Place {
                path: PathBuf::from(path),
                directory,
            })
        };
        assert_eq!(
            Place::of("project/plans/web.lusid"),
            place("project/plans/web.lusid", false)
        );
        assert_eq!(Place::of("project/"), place("project", true));
        assert_eq!(Place::of("project/empty/"), place("project/empty", true));
        assert_eq!(
            Place::of("secrets/api_token.age"),
            place("secrets/api_token.age", false)
        );
        assert_eq!(
            Place::of("change-set.json"),
            place("change-set.json", false)
        );
        for refused in [
            "",
            "/",
            "/etc/passwd",
            "project/../../etc/passwd",
            "project/..",
            "..",
            "project/./a",
            "project//a",
            "project/a//",
            "project/a\0b",
            // No place of a session's files: the request is written once,
            // and nothing lands beside the three.
            "request.json",
            "project",
            "secrets",
            "change-set.json/",
            "change-set.json/a",
            "etc/passwd",
            "state/lusid/runs/a",
        ] {
            assert!(Place::of(refused).is_err(), "{refused:?}");
        }
    }

    #[test]
    fn a_request_reads_each_word_a_run_is_handed_and_no_place_on_the_box() {
        let request = Request::parse(&apply_with(json!({
            "select": ["apt:curl", "web/nginx"],
            "params": { "greeting": "hello" },
            "answers": true,
            "listed": true,
            "kinds": [{ "key": "apt:curl", "change": "added" }],
            "lock": "lusid.lock",
            "secrets": "secrets",
            "log": "debug",
        })))
        .expect("the request reads");

        let Request::Run(run) = request else {
            panic!("a request for an apply is a run");
        };
        let selection = vec![
            "apt:curl".parse().expect("a key"),
            "web/nginx".parse().expect("a path"),
        ];
        assert_eq!(run.what, What::Apply(RequestedApproval::Yes { selection }));
        assert_eq!(run.plan, Path::new("plans/web.lusid"));
        assert_eq!(run.set.to_string(), "web");
        assert_eq!(run.params.as_deref(), Some(r#"{"greeting":"hello"}"#));
        assert!(run.answers && run.listed);
        assert_eq!(
            run.kinds.as_deref(),
            Some(r#"[{"change":"added","key":"apt:curl"}]"#)
        );
        assert_eq!(run.lock.as_deref(), Some(Path::new("lusid.lock")));
        assert_eq!(run.secrets.as_deref(), Some(Path::new("secrets")));
        assert_eq!(run.log.as_deref(), Some("debug"));

        let held = Request::parse(&apply_with(json!({
            "approval": "change-set",
            "change_set_name": "web.change-set.json",
        })))
        .expect("the request reads");
        assert!(matches!(
            held,
            Request::Run(run) if run.what == What::Apply(RequestedApproval::ChangeSet {
                name: Some("web.change-set.json".to_owned()),
            })
        ));
    }

    #[test]
    fn a_request_refuses_by_name_a_key_it_does_not_know_and_a_run_that_is_offline_among_them() {
        let unknown = |key: &str, more: Value| {
            let error = Request::parse(&apply_with(more)).expect_err("the key is refused");
            assert!(
                matches!(&error, RequestError::UnknownKey { key: refused, .. } if refused == key),
                "{key}: {error:?}"
            );
            assert!(
                error.to_string().contains(&format!("the key {key:?}")),
                "{error}"
            );
        };
        unknown("offline", json!({ "offline": true }));
        // A place on the box, the key that decrypts the secrets, and
        // where the sets lie.
        unknown("root", json!({ "root": "/srv/project" }));
        unknown(
            "identity",
            json!({ "identity": "/etc/ssh/ssh_host_ed25519_key" }),
        );
        unknown("sets", json!({ "sets": "/tmp/sets" }));
        unknown("carry_on", json!({ "carry_on": false }));
        // A key of another request.
        unknown("follow", json!({ "follow": true }));
        unknown(
            "select",
            json!({ "approval": "change-set", "select": ["apt:curl"] }),
        );
        unknown("change_set_name", json!({ "change_set_name": "a" }));

        let read = |request: Value| Request::parse(request.to_string().as_bytes());
        let run = "20261206-023643-123-apply";
        for (key, request) in [
            (
                "select",
                json!({ "request": "list", "select": ["apt:curl"] }),
            ),
            (
                "answers",
                json!({ "request": "cancel", "run": run, "answers": true }),
            ),
            (
                "lock",
                json!({
                    "request": "write-lock", "plan": "plan.lusid", "system": system(),
                    "set": "web", "lock": "lusid.lock",
                }),
            ),
            (
                "answers",
                json!({
                    "request": "parse", "plan": "plan.lusid", "system": system(),
                    "set": "web", "answers": true,
                }),
            ),
        ] {
            let error = read(request).expect_err("the key is refused");
            assert!(
                matches!(&error, RequestError::UnknownKey { key: refused, .. } if refused == key),
                "{key}: {error:?}"
            );
        }
    }

    #[test]
    fn a_request_refuses_what_does_not_read_a_place_outside_the_project_among_it() {
        let refused = |key: &str, more: Value| {
            let error = Request::parse(&apply_with(more)).expect_err("the value is refused");
            assert!(
                matches!(&error, RequestError::Value { key: of, .. } if *of == key),
                "{key}: {error:?}"
            );
        };
        refused("plan", json!({ "plan": "/srv/project/plan.lusid" }));
        refused("plan", json!({ "plan": "../plan.lusid" }));
        refused("lock", json!({ "lock": "/etc/lusid.lock" }));
        refused("secrets", json!({ "secrets": "a/../../secrets" }));
        refused("set", json!({ "set": "Not A Set" }));
        refused("approval", json!({ "approval": "always" }));
        refused("answers", json!({ "answers": "yes" }));
        refused("params", json!({ "params": "{}" }));
        refused("system", json!({ "system": { "hostname": "web" } }));

        let read = |request: Value| Request::parse(request.to_string().as_bytes());
        assert_eq!(
            read(
                json!({ "request": "apply", "approval": "yes", "system": system(), "set": "web" })
            ),
            Err(RequestError::Missing {
                key: "plan",
                request: "an apply"
            })
        );
        assert_eq!(
            read(
                json!({ "request": "apply", "plan": "p.lusid", "system": system(), "set": "web" })
            ),
            Err(RequestError::Missing {
                key: "approval",
                request: "an apply"
            })
        );
        assert!(matches!(
            read(json!({})),
            Err(RequestError::UnknownRequest { .. })
        ));
        assert!(matches!(
            read(json!({ "request": "shell" })),
            Err(RequestError::UnknownRequest { .. })
        ));
        assert!(matches!(
            Request::parse(b"[]"),
            Err(RequestError::NotAnObject(_))
        ));
    }

    #[test]
    fn a_request_that_is_a_read_is_held_to_what_a_read_s_command_line_is_held_to() {
        let read = |request: Value| Request::parse(request.to_string().as_bytes());
        let run = "20261206-023643-123-apply";
        let name: RunName = run.parse().expect("a run's name");

        assert_eq!(
            read(json!({ "request": "list" })),
            Ok(Request::Read {
                read: Read::List,
                log: None
            })
        );
        assert_eq!(
            read(json!({ "request": "cancel", "run": run, "log": "warn" })),
            Ok(Request::Read {
                read: Read::Cancel { run: name.clone() },
                log: Some("warn".to_owned()),
            })
        );
        assert_eq!(
            read(json!({ "request": "show", "run": run, "follow": true, "answers": true })),
            Ok(Request::Read {
                read: Read::Show {
                    run: name.clone(),
                    from: 0,
                    within: None,
                    follow: true,
                    answers: true,
                },
                log: None,
            })
        );
        assert_eq!(
            read(json!({ "request": "show", "run": run, "from": 7, "within": 4096 })),
            Ok(Request::Read {
                read: Read::Show {
                    run: name,
                    from: 7,
                    within: Some(4096),
                    follow: false,
                    answers: false,
                },
                log: None,
            })
        );
        for refused in [
            json!({ "request": "show" }),
            json!({ "request": "show", "run": "../../etc/passwd" }),
            json!({ "request": "show", "run": run, "answers": true }),
            json!({ "request": "show", "run": run, "follow": true, "answers": true, "from": 3 }),
            json!({ "request": "show", "run": run, "follow": true, "within": 10 }),
            json!({ "request": "cancel" }),
        ] {
            assert!(read(refused.clone()).is_err(), "{refused}");
        }
    }

    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn an_opening_lands_each_file_at_its_place_with_its_mode_and_reads_nothing_past_the_line_that_begins()
     {
        let scratch = scratch();
        let mut bytes = opening(
            &apply_with(json!({})),
            &[
                ("project/plans/web.lusid", "0644", b"name: \"web\"\n"),
                ("project/files/run.sh", "0755", b"#!/bin/sh\n"),
                ("project/empty/", "0750", b""),
                ("secrets/api_token.age", "0600", b"sealed"),
                ("change-set.json", "0600", b"{}"),
            ],
        );
        bytes.extend(b"{\"action\":\"cancel\"}\n");
        let mut input = bytes.as_slice();

        let request = read_rest(&mut input, scratch.path()).expect("the opening reads");

        assert!(matches!(request, Request::Run(_)));
        assert_eq!(
            input, b"{\"action\":\"cancel\"}\n",
            "the first answer is not read"
        );
        assert_eq!(
            files_under(scratch.path()),
            [
                "change-set.json",
                "project/",
                "project/empty/",
                "project/files/",
                "project/files/run.sh",
                "project/plans/",
                "project/plans/web.lusid",
                "request.json",
                "secrets/",
                "secrets/api_token.age",
            ]
        );
        let mode = |place: &str| {
            let found = fs::metadata(scratch.path().join(place)).expect("the file is there");
            found.mode() & 0o7777
        };
        assert_eq!(
            mode("project/files/run.sh"),
            0o755,
            "a script keeps its execute bit"
        );
        assert_eq!(mode("project/plans/web.lusid"), 0o644);
        assert_eq!(mode("project/empty"), 0o750);
        assert_eq!(mode("secrets/api_token.age"), 0o600);
        assert_eq!(
            fs::read(scratch.path().join("project/files/run.sh")).expect("read the script"),
            b"#!/bin/sh\n"
        );
    }

    /// What is under `dir` once `bytes`, an opening after its version, is
    /// refused, and the refusal.
    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    fn refused(bytes: &[u8]) -> (OpeningError, Vec<String>) {
        let scratch = scratch();
        let error = read_rest(&mut &*bytes, scratch.path()).expect_err("the opening is refused");
        (error, files_under(scratch.path()))
    }

    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_request_with_a_key_the_worker_does_not_know_is_refused_by_name_and_no_file_is_written_after_it()
     {
        let after: &[(&str, &str, &[u8])] = &[("project/plan.lusid", "0644", b"name: \"web\"\n")];
        let (error, files) = refused(&opening(&apply_with(json!({ "offline": true })), after));

        assert!(
            matches!(
                &error,
                OpeningError::Request(RequestError::UnknownKey { key, .. }) if key == "offline"
            ),
            "{error:?}"
        );
        assert_eq!(error.part(), SessionPart::Request);
        assert!(error.to_string().contains("the key \"offline\""), "{error}");
        assert_eq!(
            files,
            ["request.json"],
            "no file after the request is written"
        );
    }

    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_file_whose_name_is_no_place_under_the_run_s_directory_is_refused_by_name_and_no_file_is_written_after_it()
     {
        for name in [
            "../escaped",
            "/tmp/escaped",
            "project/../../escaped",
            "elsewhere/a",
        ] {
            let (error, files) = refused(&opening(
                &apply_with(json!({})),
                &[
                    ("project/plan.lusid", "0644", b"name: \"web\"\n"),
                    (name, "0644", b"escaped"),
                    ("project/after", "0644", b"after"),
                ],
            ));

            assert!(
                matches!(&error, OpeningError::Name { name: refused, .. } if refused == name),
                "{name}: {error:?}"
            );
            assert_eq!(error.part(), SessionPart::Files);
            assert!(error.to_string().contains(&format!("{name:?}")), "{error}");
            assert_eq!(
                files,
                ["project/", "project/plan.lusid", "request.json"],
                "{name}: the file and each after it is not written"
            );
        }
    }

    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn an_opening_that_is_cut_before_the_line_that_begins_is_refused_as_one_that_never_began() {
        let whole = opening(
            &apply_with(json!({})),
            &[("project/plan.lusid", "0644", b"name: \"web\"\n")],
        );
        let begin = b"{\"begin\":true}\n".len();
        // Before the line that begins, inside it, and inside a file.
        for cut in [
            whole.len() - begin,
            whole.len() - 1,
            whole.len() - begin - 3,
        ] {
            let (error, _) = refused(&whole[..cut]);
            assert!(
                matches!(error, OpeningError::NoBegin { .. }),
                "{cut}: {error:?}"
            );
            assert_eq!(error.part(), SessionPart::Begin);
        }
        // With no request at all, it is the request that is missing.
        let (error, files) = refused(b"");
        assert!(
            matches!(error, OpeningError::NotARequest { .. }),
            "{error:?}"
        );
        assert!(files.is_empty());
    }

    // Rests on a file landed at its mode, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn an_opening_whose_first_file_is_not_the_request_or_that_writes_a_file_twice_is_refused() {
        let plan: (&str, &str, &[u8]) = ("project/plan.lusid", "0644", b"name: \"web\"\n");
        let mut not_first = Vec::new();
        not_first.extend(br#"{"put":"project/plan.lusid","mode":"0644","bytes":3}"#);
        not_first.extend(b"\nabc{\"begin\":true}\n");
        let (error, files) = refused(&not_first);
        assert!(
            matches!(error, OpeningError::NotARequest { .. }),
            "{error:?}"
        );
        assert_eq!(error.part(), SessionPart::Request);
        assert!(files.is_empty(), "nothing is written ahead of the request");

        let (error, _) = refused(&opening(&apply_with(json!({})), &[plan, plan]));
        assert!(matches!(error, OpeningError::Write { .. }), "{error:?}");
        assert_eq!(error.part(), SessionPart::Files);

        let (error, files) = refused(&opening(br#"{"request":"list"}"#, &[plan]));
        assert!(
            matches!(error, OpeningError::TakesNoFile { .. }),
            "{error:?}"
        );
        assert_eq!(files, ["request.json"], "a read takes no file");
    }

    #[test]
    fn a_requested_run_reads_its_project_its_lock_and_its_change_set_in_the_session_s_directory_carries_on_and_is_never_offline()
     {
        let scratch = scratch();
        let dir = scratch.path();
        fs::create_dir_all(dir.join("project/plans")).expect("make the project");
        fs::write(dir.join("project/plans/web.lusid"), "").expect("write the plan");
        let Ok(Request::Run(run)) = Request::parse(&apply_with(json!({
            "approval": "change-set",
            "lock": "lusid.lock",
            "secrets": "secrets",
        }))) else {
            panic!("the request reads as a run");
        };

        let options = run
            .options(dir, None, None, Paths::create())
            .expect("the plan lies in the project");

        assert_eq!(options.root_path, dir.join("project"));
        assert_eq!(options.plan_id.name(), "plans/web.lusid");
        assert_eq!(options.project, Project::StagedForOneRun);
        assert!(options.carry_on, "a run of a session always carries on");
        assert!(!options.offline, "and is never told it is offline");
        assert_eq!(options.sets, None);
        assert_eq!(options.lock, Some(dir.join("project/lusid.lock")));
        assert_eq!(
            options.project_secrets_dir,
            Some(dir.join("project/secrets"))
        );
        assert_eq!(
            options.mode,
            Mode::Apply {
                approval: Approval::ChangeSet {
                    path: dir.join("change-set.json"),
                    name: None,
                },
            }
        );
        // No secret was sent, so none is decrypted.
        assert_eq!((options.identity_path, options.secrets_dir), (None, None));
        assert!(!options.guest_mode);
    }

    #[test]
    fn a_requested_run_decrypts_the_secrets_its_session_sent_with_the_box_s_host_key() {
        let scratch = scratch();
        let dir = scratch.path();
        fs::create_dir_all(dir.join("project")).expect("make the project");
        fs::create_dir(dir.join("secrets")).expect("make the secrets");
        let Ok(Request::Run(run)) = Request::parse(&apply_with(json!({}))) else {
            panic!("the request reads as a run");
        };

        let options = run
            .options(dir, None, None, Paths::create())
            .expect("the plan lies in the project");

        assert_eq!(options.identity_path.as_deref(), Some(Path::new(HOST_KEY)));
        assert_eq!(options.secrets_dir, Some(dir.join("secrets")));
        assert!(options.guest_mode);
    }
}
