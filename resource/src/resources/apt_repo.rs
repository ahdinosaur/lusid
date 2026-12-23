use std::fmt::Display;
use std::path::PathBuf;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_fs::{self as fs, FsError, SymlinkTarget};
use lusid_operation::{
    Operation,
    openpgp::{Fingerprint, check_holds_exactly},
    operations::{apt_repo::AptRepoOperation, file::FilePath},
};
use lusid_params::{
    DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields, parse_list,
    parse_string,
};
use lusid_system::OsKind;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo, UndoReach,
    WhyLeft, Wrote,
};

const KEYRINGS_DIR: &str = "/etc/apt/keyrings";
const SOURCES_LIST_DIR: &str = "/etc/apt/sources.list.d";

// TODO(cc): accept `String | List<String>` for `uris` / `suites` / `components`.
// Today every list-shaped field requires a list literal; allowing a bare string
// would let single-entry plans skip the brackets. The hand-written parser in
// `ParseParams for AptRepoParams` would gain a `parse_string_or_list(value)` helper.
//
// TODO(cc): validate `name` at param-time with a filesystem-safe regex
// (`^[a-z0-9][a-z0-9._-]*$`). `name` is interpolated into `/etc/apt/keyrings/`
// and `/etc/apt/sources.list.d/`, so a path-traversing value would let a plan
// author write outside those directories, and the `rm` of an item's
// `state: "absent"` delete outside them.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptRepoParams {
    /// An item with no `state`: the repository is wanted there.
    Present(AptRepoPresent),
    /// An item with `state: "absent"`: the repository's two files are
    /// wanted gone.
    Absent { name: String },
}

/// The params of a repository an item wants there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AptRepoPresent {
    /// Filesystem-safe stem reused as the basename of the sources file
    /// (`<name>.sources`) and keyring (`<name>.asc`).
    pub name: String,

    pub uris: Vec<String>,

    pub suites: Vec<String>,

    /// Empty for a flat repository, whose suites are exact paths ending
    /// in `/`.
    pub components: Vec<String>,

    pub key_url: String,

    /// The primary keys the key file is held to. `None` trusts the key
    /// as `key_url` served it.
    pub key_fingerprints: Option<Vec<Fingerprint>>,

    pub types: Option<Vec<String>>,

    pub architectures: Option<Vec<String>>,

    pub enabled: Option<bool>,
}

impl DeclaredParams for AptRepoParams {
    const MEANS: &'static str =
        "A third-party APT repository: its sources file and its signing key.";

    const SHAPES: &'static [Shape] = {
        const NAME: Param = Param::new(
            "name",
            Kind::String,
            "The name of the sources file and the key file, under /etc/apt.",
        );
        const URIS: Param = Param::new("uris", Kind::StringList, "The repository's URIs.");
        const KEY_URL: Param = Param::new(
            "key_url",
            Kind::String,
            "The URL of the signing key, ASCII-armored.",
        );
        const KEY_FINGERPRINTS: Param = Param::new(
            "key_fingerprints",
            Kind::StringList,
            "The fingerprints the key file is held to, each 40 hex digits, or 64 for a version 6 key. Left out, the key is trusted as `key_url` serves it.",
        );
        const TYPES: Param = Param::new(
            "types",
            Kind::StringList,
            "The archive types. `[\"deb\"]` where it is left out.",
        );
        const ARCHITECTURES: Param = Param::new(
            "architectures",
            Kind::StringList,
            "The architectures, as `[\"amd64\"]`.",
        );
        const ENABLED: Param = Param::new(
            "enabled",
            Kind::Boolean,
            "Whether apt reads the repository. True where it is left out.",
        );
        &[
            Shape::of(
                &[
                    NAME,
                    URIS,
                    Param::new(
                        "suites",
                        Kind::StringList,
                        "The suites, as `[\"bookworm\"]`.",
                    ),
                    Param::new(
                        "components",
                        Kind::StringList,
                        "The components, as `[\"main\"]`: at least one.",
                    ),
                    KEY_URL,
                ],
                &[KEY_FINGERPRINTS, TYPES, ARCHITECTURES, ENABLED],
            ),
            Shape::of(
                &[
                    NAME,
                    URIS,
                    Param::new(
                        "suites",
                        Kind::StringList,
                        "For a flat repository: exact paths under the URI, each ending in `/`, as `[\"/\"]`.",
                    ),
                    KEY_URL,
                ],
                &[
                    Param::new(
                        "components",
                        Kind::StringList,
                        "A flat repository takes none: an empty list, or left out.",
                    ),
                    KEY_FINGERPRINTS,
                    TYPES,
                    ARCHITECTURES,
                    ENABLED,
                ],
            ),
            Shape::when(
                "state",
                ABSENT,
                "The repository's sources file and key file are deleted, whatever each holds.",
                &[NAME],
                &[],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        // An item that leaves the word out wants its repository there,
        // and is of one of the two shapes no word picks.
        if fields.has("state") {
            fields.take_discriminator("state", &[ABSENT])?;
            let name = fields.required_string("name")?;
            return Ok(AptRepoParams::Absent { name });
        }
        let name = fields.required_string("name")?;
        let uris = fields.required_string_list("uris")?;
        let suites = fields.required("suites", parse_string_list_spanned)?;
        let components = parse_components(fields, &suites)?;
        let key_url = fields.required_string("key_url")?;
        let key_fingerprints = fields.optional("key_fingerprints", parse_fingerprints)?;
        let types = fields.optional_string_list("types")?;
        let architectures = fields.optional_string_list("architectures")?;
        let enabled = fields.optional_bool("enabled")?;
        let suites = suites.into_inner();
        Ok(AptRepoParams::Present(AptRepoPresent {
            name,
            uris,
            suites,
            components,
            key_url,
            key_fingerprints,
            types,
            architectures,
            enabled,
        }))
    }
}

/// The word that asks for a repository's files to be deleted.
const ABSENT: &str = "absent";

fn parse_string_list_spanned(
    value: Spanned<Value>,
) -> Result<Spanned<Vec<String>>, Spanned<ParseError>> {
    let span = value.span();
    Ok(Spanned::new(parse_list(value, parse_string)?, span))
}

/// Read `components` by the rule of sources.list(5): a suite that ends in
/// `/` is an exact path and takes no component, and any other suite takes
/// at least one. One repository is all of one kind, since its suites share
/// one `Components` line.
///
/// So the two kinds are two shapes: a repository of named suites must hold
/// `components`, and a flat one may hold it only as an empty list.
fn parse_components(
    fields: &mut StructFields,
    suites: &Spanned<Vec<String>>,
) -> Result<Vec<String>, Spanned<ParseError>> {
    let invalid = |reason, got: &Spanned<Vec<String>>| {
        Spanned::new(
            ParseError::InvalidValue {
                reason,
                got: QuotedValue::new(Value::String(got.inner().join(" "))),
            },
            got.span(),
        )
    };
    let flat_count = suites
        .inner()
        .iter()
        .filter(|suite| suite.ends_with('/'))
        .count();

    let flat = flat_count > 0;
    if flat && flat_count < suites.inner().len() {
        return Err(invalid(
            "a suite that ends in `/` is an exact path, and cannot share a repository with a suite that does not",
            suites,
        ));
    }

    if flat {
        match fields.optional("components", parse_string_list_spanned)? {
            Some(components) if !components.inner().is_empty() => Err(invalid(
                "a suite that ends in `/` is an exact path, and its repository takes no components",
                &components,
            )),
            _ => Ok(Vec::new()),
        }
    } else {
        let components = fields.required("components", parse_string_list_spanned)?;
        if components.inner().is_empty() {
            return Err(invalid(
                "`components` needs at least one entry, unless every suite is an exact path ending in `/`",
                &components,
            ));
        }
        Ok(components.into_inner())
    }
}

fn parse_fingerprint(value: Spanned<Value>) -> Result<Fingerprint, Spanned<ParseError>> {
    let span = value.span();
    let text = parse_string(value)?;
    Fingerprint::parse(&text).ok_or_else(|| {
        Spanned::new(
            ParseError::InvalidValue {
                reason: "a key fingerprint is 40 hex digits, or 64 for a version 6 key, with spaces allowed between groups",
                got: QuotedValue::new(Value::String(text)),
            },
            span,
        )
    })
}

/// Parse `key_fingerprints`. An empty list is refused: no key file holds
/// no key, so it could only ever fail at the download.
fn parse_fingerprints(value: Spanned<Value>) -> Result<Vec<Fingerprint>, Spanned<ParseError>> {
    let span = value.span();
    let fingerprints = parse_list(value, parse_fingerprint)?;
    if fingerprints.is_empty() {
        return Err(Spanned::new(
            ParseError::InvalidValue {
                reason: "`key_fingerprints` needs at least one fingerprint: leave the field out to trust the key as downloaded",
                got: QuotedValue::new(Value::List(Vec::new())),
            },
            span,
        ));
    }
    Ok(fingerprints)
}

impl Display for AptRepoParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptRepoParams::Present(present) => present.fmt(f),
            AptRepoParams::Absent { name } => write!(f, "AptRepo(name = {name}, state = absent)"),
        }
    }
}

impl Display for AptRepoPresent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AptRepo(name = {}, uris = [{}], suites = [{}], components = [{}], key_url = {}",
            self.name,
            self.uris.join(", "),
            self.suites.join(", "),
            self.components.join(", "),
            self.key_url
        )?;
        if let Some(fingerprints) = &self.key_fingerprints {
            write!(
                f,
                ", key_fingerprints = [{}]",
                Fingerprint::join(fingerprints)
            )?;
        }
        write!(f, ")")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AptRepoResource {
    /// The repository's sources file holds `sources_content`, and its key
    /// file the key `key_url` serves.
    Present {
        name: String,
        sources_path: FilePath,
        sources_content: String,
        key_url: String,
        key_path: FilePath,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_fingerprints: Option<Vec<Fingerprint>>,
    },

    /// Nothing is at either path: an item's `state: "absent"`, which
    /// deletes whatever is there.
    Absent {
        name: String,
        sources_path: FilePath,
        key_path: FilePath,
    },

    /// The undo of a repository lusid made: its two files are deleted
    /// where each that is there is as lusid last wrote it, the sources
    /// file `wrote` and the key file `key_wrote`, as a managed set's
    /// entry holds them. Where either is not, or the entry holds nothing
    /// of one that is there, both are left.
    Unmade {
        name: String,
        sources_path: FilePath,
        key_path: FilePath,
        wrote: Option<Wrote>,
        key_wrote: Option<Wrote>,
    },
}

impl AptRepoResource {
    /// The repository's name, which names both of its files.
    pub fn name(&self) -> &str {
        let (AptRepoResource::Present { name, .. }
        | AptRepoResource::Absent { name, .. }
        | AptRepoResource::Unmade { name, .. }) = self;
        name
    }

    /// What an apply of the atom leaves written of its sources file, for
    /// a managed set's entry to hold: the bytes of an atom that wants the
    /// repository there. `None` for one that wants it gone.
    pub fn wrote(&self) -> Option<Wrote> {
        match self {
            AptRepoResource::Present {
                sources_content, ..
            } => Some(Wrote::bytes(sources_content.as_bytes())),
            AptRepoResource::Absent { .. } | AptRepoResource::Unmade { .. } => None,
        }
    }

    /// For an undo, whose probe was `state` and gives no change: why the
    /// repository is left. `None` where nothing is there, and for any
    /// other atom.
    pub fn left(&self, state: &AptRepoState) -> Option<WhyLeft> {
        match (self, state) {
            (AptRepoResource::Unmade { .. }, AptRepoState::NotAsWritten) => {
                Some(WhyLeft::NotAsWritten)
            }
            (AptRepoResource::Unmade { .. }, AptRepoState::KeyNotAsWritten) => {
                Some(WhyLeft::KeyFileNotAsWritten)
            }
            (
                AptRepoResource::Unmade { .. },
                AptRepoState::NothingRecorded | AptRepoState::KeyNothingRecorded,
            ) => Some(WhyLeft::NothingRecorded),
            _ => None,
        }
    }
}

impl Display for AptRepoResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptRepoResource::Present {
                name,
                sources_path,
                key_url,
                key_path,
                ..
            } => write!(
                f,
                "AptRepo(name = {name}, sources_path = {sources_path}, key_path = {key_path}, key_url = {key_url})"
            ),
            AptRepoResource::Absent {
                name,
                sources_path,
                key_path,
            } => write!(
                f,
                "AptRepo::Absent(name = {name}, sources_path = {sources_path}, key_path = {key_path})"
            ),
            AptRepoResource::Unmade {
                name,
                sources_path,
                key_path,
                ..
            } => write!(
                f,
                "AptRepo::Unmade(name = {name}, sources_path = {sources_path}, key_path = {key_path})"
            ),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptRepoState {
    /// Nothing is at either path, each read itself: a link there, to
    /// anywhere or to nowhere, is something there.
    Absent,
    /// Of an atom that wants the repository there: something is at one
    /// path or both.
    Present {
        /// The sources file is there and holds what the atom writes.
        sources_matches: bool,
        /// The key file is there and, where the resource holds
        /// fingerprints, holds exactly those primary keys.
        key_matches: bool,
    },
    /// Of an atom that wants the repository gone: what is at each path,
    /// read itself, and something is at one of them at least.
    There {
        /// Something is at the sources file's path.
        sources: bool,
        /// Something is at the key file's path.
        key: bool,
    },
    /// Of an undo: the sources file is there and is not as lusid last
    /// wrote it, or is no regular file. Neither file is read further.
    NotAsWritten,
    /// Of an undo: the sources file is there and the entry holds nothing
    /// of what lusid wrote of it, so nothing says it is lusid's.
    NothingRecorded,
    /// Of an undo: the sources file is gone or as lusid last wrote it,
    /// and the key file is there and is not as lusid last wrote it, or
    /// is no regular file.
    KeyNotAsWritten,
    /// Of an undo: the sources file is gone or as lusid last wrote it,
    /// and the key file is there and the entry holds nothing of what
    /// lusid wrote of it.
    KeyNothingRecorded,
}

impl Display for AptRepoState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptRepoState::Absent => write!(f, "AptRepo::Absent"),
            AptRepoState::Present {
                sources_matches,
                key_matches,
            } => write!(
                f,
                "AptRepo::Present(sources_matches = {sources_matches}, key_matches = {key_matches})"
            ),
            AptRepoState::There { sources, key } => {
                write!(f, "AptRepo::There(sources = {sources}, key = {key})")
            }
            AptRepoState::NotAsWritten => write!(f, "AptRepo::NotAsWritten"),
            AptRepoState::NothingRecorded => write!(f, "AptRepo::NothingRecorded"),
            AptRepoState::KeyNotAsWritten => write!(f, "AptRepo::KeyNotAsWritten"),
            AptRepoState::KeyNothingRecorded => write!(f, "AptRepo::KeyNothingRecorded"),
        }
    }
}

#[derive(Error, Debug)]
pub enum AptRepoStateError {
    #[error(transparent)]
    Fs(#[from] FsError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptRepoChange {
    Install {
        name: String,
        ensure_dir: bool,
        key: Option<(String, FilePath)>,
        /// The fingerprints a downloaded key is held to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_fingerprints: Option<Vec<Fingerprint>>,
        sources: Option<(FilePath, String)>,
    },
    /// Delete the files of `paths`, those of the repository that are
    /// there.
    Remove { name: String, paths: Vec<FilePath> },
}

impl Display for AptRepoChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptRepoChange::Install {
                name,
                ensure_dir,
                key,
                sources,
                ..
            } => write!(
                f,
                "AptRepo::Install(name = {name}, ensure_dir = {ensure_dir}, key = {}, sources = {})",
                key.is_some(),
                sources.is_some()
            ),
            AptRepoChange::Remove { name, paths } => {
                let paths: Vec<String> = paths.iter().map(ToString::to_string).collect();
                write!(
                    f,
                    "AptRepo::Remove(name = {name}, paths = [{}])",
                    paths.join(", ")
                )
            }
        }
    }
}

impl ResourceChangeTrait for AptRepoChange {
    fn kind(&self) -> ChangeKind {
        match self {
            AptRepoChange::Install { .. } => ChangeKind::Added,
            AptRepoChange::Remove { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AptRepo;

#[async_trait]
impl ResourceType for AptRepo {
    const ID: &'static str = "apt-repo";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = AptRepoParams;
    type Resource = AptRepoResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let resource = match params {
            AptRepoParams::Present(present) => present_resource(present),
            AptRepoParams::Absent { name } => AptRepoResource::Absent {
                sources_path: sources_path(&name),
                key_path: key_path(&name),
                name,
            },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), resource)]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    /// The key download is pinned where the item names the key's
    /// fingerprints: the key file is held to them.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            AptRepoResource::Present {
                key_fingerprints: Some(_),
                ..
            } => crate::Fetch::Pinned,
            AptRepoResource::Present {
                key_fingerprints: None,
                ..
            } => crate::Fetch::NotPinned(crate::NotPinned::KeyWithNoFingerprints),
            AptRepoResource::Absent { .. } | AptRepoResource::Unmade { .. } => {
                crate::Fetch::Nothing
            }
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: neither file, each read itself. So made says
        // that lusid made both: a key file that was there makes the
        // reading changed, whether or not lusid wrote over it.
        let nothing_there = matches!(state, AptRepoState::Absent);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A repository lusid made has both its files deleted, where each
    /// that is there is as lusid last wrote it: the atom that wants
    /// nothing at either path, held against what the entry says lusid
    /// wrote of each. A file a person edited or replaced since, or one
    /// the entry holds nothing of, leaves both files ([`WhyLeft`]).
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if !made.first.made() {
            return Undo::Wait;
        }
        let name = made.key.name();
        Undo::Remove(AptRepoResource::Unmade {
            name: name.to_owned(),
            sources_path: sources_path(name),
            key_path: key_path(name),
            wrote: made.wrote.cloned(),
            key_wrote: made.key_file.cloned(),
        })
    }

    /// The removal deletes two files, the sources file and the key beside
    /// it. The thing's key names the repository, and neither path.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    fn wrote(resource: &Self::Resource, _state: &Self::State) -> Option<Wrote> {
        resource.wrote()
    }

    fn left(resource: &Self::Resource, state: &Self::State) -> Option<WhyLeft> {
        resource.left(state)
    }

    /// The repository, whether the atom wants it there or gone.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, resource.name())
    }

    type State = AptRepoState;
    type StateError = AptRepoStateError;

    /// The probe reads the sources file and the key file, and starts no
    /// program. A file that is not there is a state, `Absent`.
    fn cannot_probe_yet(_error: &Self::StateError) -> bool {
        false
    }

    /// Each path is first read itself, with no link followed, so a link
    /// at it is something there. Of an atom that wants the repository
    /// there, a file that is there is then read as apt reads it, through
    /// a link. Of an undo, each file is held against what lusid wrote of
    /// it, and read no further than one byte past that.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        match resource {
            AptRepoResource::Present {
                sources_path,
                sources_content,
                key_path,
                key_fingerprints,
                ..
            } => {
                let sources = sources_path.as_path();
                let key = key_path.as_path();
                if !something_at(sources).await? && !something_at(key).await? {
                    return Ok(AptRepoState::Absent);
                }
                let sources_matches = fs::path_exists(sources).await?
                    && fs::read_file_to_string(sources).await? == *sources_content;
                let key_matches = key_matches(key, key_fingerprints.as_deref()).await?;
                Ok(AptRepoState::Present {
                    sources_matches,
                    key_matches,
                })
            }
            AptRepoResource::Absent {
                sources_path,
                key_path,
                ..
            } => {
                let sources = something_at(sources_path.as_path()).await?;
                let key = something_at(key_path.as_path()).await?;
                Ok(there(sources, key))
            }
            AptRepoResource::Unmade {
                sources_path,
                key_path,
                wrote,
                key_wrote,
                ..
            } => {
                let sources = match held(sources_path, wrote.as_ref()).await? {
                    Held::Missing => false,
                    Held::AsWritten => true,
                    Held::NotAsWritten => return Ok(AptRepoState::NotAsWritten),
                    Held::NothingRecorded => return Ok(AptRepoState::NothingRecorded),
                };
                let key = match held(key_path, key_wrote.as_ref()).await? {
                    Held::Missing => false,
                    Held::AsWritten => true,
                    Held::NotAsWritten => return Ok(AptRepoState::KeyNotAsWritten),
                    Held::NothingRecorded => return Ok(AptRepoState::KeyNothingRecorded),
                };
                Ok(there(sources, key))
            }
        }
    }

    type Change = AptRepoChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        let (sources_matches, key_matches) = match (resource, state) {
            (AptRepoResource::Present { .. }, AptRepoState::Absent) => (false, false),
            (
                AptRepoResource::Present { .. },
                AptRepoState::Present {
                    sources_matches,
                    key_matches,
                },
            ) => (*sources_matches, *key_matches),
            (
                AptRepoResource::Absent { .. } | AptRepoResource::Unmade { .. },
                AptRepoState::Absent
                | AptRepoState::NotAsWritten
                | AptRepoState::NothingRecorded
                | AptRepoState::KeyNotAsWritten
                | AptRepoState::KeyNothingRecorded,
            ) => return None,
            (
                AptRepoResource::Absent {
                    name,
                    sources_path,
                    key_path,
                }
                | AptRepoResource::Unmade {
                    name,
                    sources_path,
                    key_path,
                    ..
                },
                AptRepoState::There { sources, key },
            ) => {
                let paths = [(*sources, sources_path), (*key, key_path)]
                    .into_iter()
                    .filter(|(there, _)| *there)
                    .map(|(_, path)| path.clone())
                    .collect();
                return Some(AptRepoChange::Remove {
                    name: name.clone(),
                    paths,
                });
            }
            (resource, state) => {
                unreachable!("an apt-repo atom's probe gives {state} for no {resource}")
            }
        };

        if sources_matches && key_matches {
            return None;
        }

        let AptRepoResource::Present {
            name,
            sources_path,
            sources_content,
            key_url,
            key_path,
            key_fingerprints,
        } = resource
        else {
            unreachable!("only an atom that wants the repository there installs it");
        };
        let key = if key_matches {
            None
        } else {
            Some((key_url.clone(), key_path.clone()))
        };
        let sources = if sources_matches {
            None
        } else {
            Some((sources_path.clone(), sources_content.clone()))
        };
        let ensure_dir = key.is_some();

        Some(AptRepoChange::Install {
            name: name.clone(),
            ensure_dir,
            key,
            key_fingerprints: key_fingerprints.clone(),
            sources,
        })
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            AptRepoChange::Install {
                name,
                ensure_dir,
                key,
                key_fingerprints,
                sources,
            } => {
                let mut ops: Vec<CausalityTree<Operation>> = Vec::new();

                if ensure_dir {
                    ops.push(CausalityTree::leaf(
                        CausalityMeta::id("keyrings-dir".into()),
                        Operation::AptRepo(AptRepoOperation::EnsureKeyringsDir {
                            path: FilePath::new(KEYRINGS_DIR),
                        }),
                    ));
                }

                let key_emitted = key.is_some();
                if let Some((url, path)) = key {
                    let meta = CausalityMeta {
                        id: Some("key".into()),
                        requires: if ensure_dir {
                            vec!["keyrings-dir".into()]
                        } else {
                            vec![]
                        },
                        ..CausalityMeta::default()
                    };
                    ops.push(CausalityTree::leaf(
                        meta,
                        Operation::AptRepo(AptRepoOperation::DownloadKey {
                            name: name.clone(),
                            url,
                            path,
                            fingerprints: key_fingerprints,
                        }),
                    ));
                }

                if let Some((path, content)) = sources {
                    let meta = if key_emitted {
                        CausalityMeta::requires(vec!["key".into()])
                    } else {
                        CausalityMeta::default()
                    };
                    ops.push(CausalityTree::leaf(
                        meta,
                        Operation::AptRepo(AptRepoOperation::WriteSources {
                            name: name.clone(),
                            path,
                            content,
                        }),
                    ));
                }

                ops
            }
            AptRepoChange::Remove { name, paths } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                Operation::AptRepo(AptRepoOperation::Remove { name, paths }),
            )],
        }
    }
}

/// Where the sources file of the repository `name` is.
pub fn sources_path(name: &str) -> FilePath {
    FilePath::new(format!("{SOURCES_LIST_DIR}/{name}.sources"))
}

/// Where the key file of the repository `name` is.
pub fn key_path(name: &str) -> FilePath {
    FilePath::new(format!("{KEYRINGS_DIR}/{name}.asc"))
}

/// The atom of a repository an item wants there.
fn present_resource(present: AptRepoPresent) -> AptRepoResource {
    let AptRepoPresent {
        name,
        uris,
        suites,
        components,
        key_url,
        key_fingerprints,
        types,
        architectures,
        enabled,
    } = present;

    let sources_path = sources_path(&name);
    let key_path = key_path(&name);

    let empty: Vec<String> = Vec::new();
    let sources_content = render_deb822_content(Deb822Inputs {
        types: types.as_deref().unwrap_or(&empty),
        uris: &uris,
        suites: &suites,
        components: &components,
        signed_by: &key_path,
        architectures: architectures.as_deref().unwrap_or(&empty),
        enabled: enabled.unwrap_or(true),
    });

    AptRepoResource::Present {
        name,
        sources_path,
        sources_content,
        key_url,
        key_path,
        key_fingerprints,
    }
}

/// Whether anything is at `path`, read itself: a link is, wherever it
/// leads.
async fn something_at(path: &std::path::Path) -> Result<bool, FsError> {
    Ok(fs::probe_symlink(path).await? != SymlinkTarget::Missing)
}

/// The state of an atom that wants the repository gone, where `sources`
/// and `key` each say whether that file is there to delete: `Absent`
/// where neither is.
fn there(sources: bool, key: bool) -> AptRepoState {
    match sources || key {
        true => AptRepoState::There { sources, key },
        false => AptRepoState::Absent,
    }
}

/// What an undo's probe finds at one of the repository's two paths, held
/// against what lusid last wrote there.
enum Held {
    /// Nothing is at the path.
    Missing,
    /// A regular file of the bytes lusid wrote.
    AsWritten,
    /// Something else: other bytes, or no regular file.
    NotAsWritten,
    /// Something is there, and the entry holds nothing of what lusid
    /// wrote. It is not read.
    NothingRecorded,
}

/// Hold what is at `path`, read itself, against `wrote`: a file is read no
/// further than one byte past what lusid wrote.
async fn held(path: &FilePath, wrote: Option<&Wrote>) -> Result<Held, FsError> {
    let at = path.as_path();
    Ok(match (fs::probe_symlink(at).await?, wrote) {
        (SymlinkTarget::Missing, _) => Held::Missing,
        (_, None | Some(Wrote::Secret)) => Held::NothingRecorded,
        (SymlinkTarget::NotASymlink, Some(wrote @ Wrote::Bytes { len, .. })) => {
            // The file type bits of a raw `st_mode`, and those of a
            // regular file.
            const TYPE: u32 = 0o170000;
            const REGULAR: u32 = 0o100000;
            let regular = fs::get_mode(at).await? & TYPE == REGULAR;
            let as_written = regular
                && Wrote::bytes(&fs::read_file_start(at, len.saturating_add(1)).await?) == *wrote;
            match as_written {
                true => Held::AsWritten,
                false => Held::NotAsWritten,
            }
        }
        // Lusid writes a regular file there, never a link.
        (SymlinkTarget::Symlink(_) | SymlinkTarget::NotASymlink, Some(_)) => Held::NotAsWritten,
    })
}

struct Deb822Inputs<'a> {
    types: &'a [String],
    uris: &'a [String],
    suites: &'a [String],
    components: &'a [String],
    signed_by: &'a FilePath,
    architectures: &'a [String],
    enabled: bool,
}

/// Render the deb822 sources file body. The output is fed verbatim to
/// `/etc/apt/sources.list.d/<name>.sources`.
///
/// A flat repository, whose suites are exact paths, has no components
/// and so no `Components` line. `parse_components` holds the two to each
/// other when the plan loads.
///
/// Spec reference: <https://manpages.debian.org/bookworm/apt/sources.list.5.en.html>
fn render_deb822_content(inputs: Deb822Inputs<'_>) -> String {
    if inputs.uris.is_empty() {
        panic!("apt-repo: `uris` must contain at least one entry");
    }
    if inputs.suites.is_empty() {
        panic!("apt-repo: `suites` must contain at least one entry");
    }
    debug_assert_eq!(
        inputs.components.is_empty(),
        inputs.suites.iter().all(|suite| suite.ends_with('/')),
        "apt-repo: components go with named suites, and with no exact path"
    );

    let types: Vec<&str> = if inputs.types.is_empty() {
        vec!["deb"]
    } else {
        inputs.types.iter().map(String::as_str).collect()
    };

    let mut out = String::new();
    out.push_str(&format!("Types: {}\n", types.join(" ")));
    out.push_str(&format!("URIs: {}\n", inputs.uris.join(" ")));
    out.push_str(&format!("Suites: {}\n", inputs.suites.join(" ")));
    if !inputs.components.is_empty() {
        out.push_str(&format!("Components: {}\n", inputs.components.join(" ")));
    }
    out.push_str(&format!("Signed-By: {}\n", inputs.signed_by));
    if !inputs.architectures.is_empty() {
        out.push_str(&format!(
            "Architectures: {}\n",
            inputs.architectures.join(" ")
        ));
    }
    if !inputs.enabled {
        out.push_str("Enabled: no\n");
    }
    out
}

/// Whether the key file is the one the resource wants: there and, where
/// the resource holds fingerprints, holding exactly those primary keys.
/// A file that does not read as a key is no match, and the change
/// downloads the key again.
async fn key_matches(
    path: &std::path::Path,
    held: Option<&[Fingerprint]>,
) -> Result<bool, FsError> {
    if !key_file_present(path).await? {
        return Ok(false);
    }
    let Some(held) = held else {
        return Ok(true);
    };
    let key = fs::read_file_to_bytes(path).await?;
    match check_holds_exactly(&key, held) {
        Ok(()) => Ok(true),
        Err(reason) => {
            warn!(path = %path.display(), %reason, "[apt-repo] the key on the target is not the key held");
            Ok(false)
        }
    }
}

async fn key_file_present(path: &std::path::Path) -> Result<bool, FsError> {
    match tokio::fs::metadata(path).await {
        Ok(meta) => Ok(meta.is_file() && meta.len() > 0),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(FsError::Metadata {
            path: PathBuf::from(path),
            source,
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_path() -> FilePath {
        FilePath::new("/etc/apt/keyrings/docker.asc")
    }

    fn sources_path() -> FilePath {
        FilePath::new("/etc/apt/sources.list.d/docker.sources")
    }

    fn minimal_inputs<'a>(
        signed_by: &'a FilePath,
        suites: &'a [String],
        components: &'a [String],
        uris: &'a [String],
    ) -> Deb822Inputs<'a> {
        Deb822Inputs {
            types: &[],
            uris,
            suites,
            components,
            signed_by,
            architectures: &[],
            enabled: true,
        }
    }

    #[test]
    fn renders_minimal_deb822_with_default_type() {
        let key = key_path();
        let uris = vec!["https://download.docker.com/linux/debian".into()];
        let suites = vec!["bookworm".into()];
        let components = vec!["stable".into()];

        let out = render_deb822_content(minimal_inputs(&key, &suites, &components, &uris));

        let expected = "\
Types: deb
URIs: https://download.docker.com/linux/debian
Suites: bookworm
Components: stable
Signed-By: /etc/apt/keyrings/docker.asc
";
        assert_eq!(out, expected);
    }

    #[test]
    fn renders_with_architectures_overridden_types_and_disabled() {
        let key = key_path();
        let uris = vec!["https://example.com/repo".into()];
        let suites = vec!["bookworm".into()];
        let components = vec!["main".into()];
        let types = vec!["deb".to_string(), "deb-src".to_string()];
        let architectures = vec!["amd64".to_string(), "arm64".to_string()];

        let out = render_deb822_content(Deb822Inputs {
            types: &types,
            uris: &uris,
            suites: &suites,
            components: &components,
            signed_by: &key,
            architectures: &architectures,
            enabled: false,
        });

        let expected = "\
Types: deb deb-src
URIs: https://example.com/repo
Suites: bookworm
Components: main
Signed-By: /etc/apt/keyrings/docker.asc
Architectures: amd64 arm64
Enabled: no
";
        assert_eq!(out, expected);
    }

    /// deb822 multi-value fields are space-separated, not comma-separated. This
    /// is an easy regression to make if someone reads `Vec::join` examples.
    #[test]
    fn multiple_suites_are_space_joined() {
        let key = key_path();
        let uris = vec!["https://example.com/repo".into()];
        let suites = vec!["bookworm".into(), "bookworm-backports".into()];
        let components = vec!["main".into(), "contrib".into()];

        let out = render_deb822_content(minimal_inputs(&key, &suites, &components, &uris));

        assert!(out.contains("Suites: bookworm bookworm-backports\n"));
        assert!(out.contains("Components: main contrib\n"));
        assert!(!out.contains(","));
    }

    fn resource_with_content(content: &str) -> AptRepoResource {
        AptRepoResource::Present {
            name: "docker".into(),
            sources_path: sources_path(),
            sources_content: content.to_string(),
            key_url: "https://download.docker.com/linux/debian/gpg".into(),
            key_path: key_path(),
            key_fingerprints: None,
        }
    }

    #[test]
    fn change_returns_none_when_state_matches() {
        let resource = resource_with_content("Types: deb\n");
        let state = AptRepoState::Present {
            sources_matches: true,
            key_matches: true,
        };
        assert!(AptRepo::change(&resource, &state).is_none());
    }

    #[test]
    fn change_for_absent_writes_both_and_ensures_dir() {
        let resource = resource_with_content("Types: deb\n");
        let change = AptRepo::change(&resource, &AptRepoState::Absent).expect("change");
        match change {
            AptRepoChange::Install {
                name: _,
                ensure_dir,
                key,
                sources,
                ..
            } => {
                assert!(ensure_dir);
                assert!(key.is_some());
                assert!(sources.is_some());
            }
            other => panic!("expected an install, got {other}"),
        }
    }

    #[test]
    fn change_for_sources_only_skips_key_and_dir() {
        let resource = resource_with_content("Types: deb\n");
        let state = AptRepoState::Present {
            sources_matches: false,
            key_matches: true,
        };
        let change = AptRepo::change(&resource, &state).expect("change");
        match change {
            AptRepoChange::Install {
                name: _,
                ensure_dir,
                key,
                sources,
                ..
            } => {
                assert!(!ensure_dir);
                assert!(key.is_none());
                assert!(sources.is_some());
            }
            other => panic!("expected an install, got {other}"),
        }
    }

    #[test]
    fn change_for_key_only_skips_sources_and_keeps_dir() {
        let resource = resource_with_content("Types: deb\n");
        let state = AptRepoState::Present {
            sources_matches: true,
            key_matches: false,
        };
        let change = AptRepo::change(&resource, &state).expect("change");
        match change {
            AptRepoChange::Install {
                name: _,
                ensure_dir,
                key,
                sources,
                ..
            } => {
                assert!(ensure_dir);
                assert!(key.is_some());
                assert!(sources.is_none());
            }
            other => panic!("expected an install, got {other}"),
        }
    }

    // The first of the two keys `lusid_operation::openpgp`'s tests read,
    // with its fingerprint and the second key's.
    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    const KEY_ONE: &str = "\
-----BEGIN PGP PUBLIC KEY BLOCK-----

mDMEaw93PhYJKwYBBAHaRw8BAQdAyrtjFgJvOi2btfuO06TKoh2ZVd0Spyt0Px2e
2a6PrxK0Emx1c2lkIHRlc3Qga2V5IG9uZYiQBBMWCAA4FiEEmycqF/urjDNt9Bkt
gBtFa8ImCeoFAmsPdz4CGwMFCwkIBwIGFQoJCAsCBBYCAwECHgECF4AACgkQgBtF
a8ImCepfoAD/YpL9JVMeVbj4T8n76g6+dbZjVuHmPx3Mj8wU41AW2oIBAL6F3mRh
7SSj+40Nf7mLjjxyy/fiAlnbeabacum7r8MO
=Bvgw
-----END PGP PUBLIC KEY BLOCK-----
";
    const ONE: &str = "9B272A17FBAB8C336DF4192D801B456BC22609EA";
    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    const TWO: &str = "E39D74E82B424B81E879A6F03BE97156206FA8E8";

    fn held(fingerprint: &str) -> Option<Vec<Fingerprint>> {
        Some(vec![Fingerprint::parse(fingerprint).unwrap()])
    }

    /// A resource whose two files are under `dir`, its sources file
    /// already as the resource wants it.
    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    async fn resource_in(
        dir: &std::path::Path,
        key_fingerprints: Option<Vec<Fingerprint>>,
    ) -> AptRepoResource {
        let sources = dir.join("repo.sources");
        tokio::fs::write(&sources, "Types: deb\n").await.unwrap();
        AptRepoResource::Present {
            name: "repo".into(),
            sources_path: FilePath::new(sources.to_string_lossy().into_owned()),
            sources_content: "Types: deb\n".into(),
            key_url: "https://example.com/key.asc".into(),
            key_path: FilePath::new(dir.join("repo.asc").to_string_lossy().into_owned()),
            key_fingerprints,
        }
    }

    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    async fn probed_key_matches(resource: &AptRepoResource) -> bool {
        let mut ctx = lusid_ctx::Context::create(std::path::Path::new("/")).unwrap();
        match AptRepo::state(&mut ctx, resource).await.unwrap() {
            AptRepoState::Present { key_matches, .. } => key_matches,
            other => panic!("the sources file is there, and the probe gave {other}"),
        }
    }

    // Rests on a link's probe, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_key_on_the_target_matches_only_where_it_is_the_key_held() {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("repo.asc");

        // No key file yet.
        let holds_one = resource_in(dir.path(), held(ONE)).await;
        assert!(!probed_key_matches(&holds_one).await);

        tokio::fs::write(&key_path, KEY_ONE).await.unwrap();
        assert!(probed_key_matches(&holds_one).await);

        // Another key is held: the file is a change.
        let holds_two = resource_in(dir.path(), held(TWO)).await;
        assert!(!probed_key_matches(&holds_two).await);

        // A file that is no key matches nothing held, and matches where
        // nothing is held, as any file that is there does.
        tokio::fs::write(&key_path, "not a key\n").await.unwrap();
        assert!(!probed_key_matches(&holds_one).await);
        let holds_nothing = resource_in(dir.path(), None).await;
        assert!(probed_key_matches(&holds_nothing).await);
    }

    #[test]
    fn a_key_that_does_not_match_is_downloaded_again_under_its_fingerprints() {
        let mut resource = resource_with_content("Types: deb\n");
        let AptRepoResource::Present {
            key_fingerprints, ..
        } = &mut resource
        else {
            unreachable!("the resource wants the repository there");
        };
        *key_fingerprints = held(ONE);
        let state = AptRepoState::Present {
            sources_matches: true,
            key_matches: false,
        };

        let change = AptRepo::change(&resource, &state).expect("change");
        let operations = AptRepo::operations(change);

        let downloads: Vec<_> = operations
            .iter()
            .filter_map(|tree| match tree {
                lusid_tree::Tree::Leaf {
                    node: Operation::AptRepo(AptRepoOperation::DownloadKey { fingerprints, .. }),
                    ..
                } => Some(fingerprints.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(downloads, [held(ONE)]);
    }
}

#[cfg(test)]
mod parse_tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn list(items: &[&str]) -> Value {
        Value::List(
            items
                .iter()
                .map(|item| s(Value::String(item.to_string())))
                .collect(),
        )
    }

    /// The params of a repository: `fields` over a name, a URI and a
    /// key's URL.
    fn params(fields: Vec<(&str, Value)>) -> Spanned<Value> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        map.insert("name".into(), s(Value::String("repo".into())));
        map.insert("uris".into(), s(list(&["https://example.com/debian13/"])));
        map.insert(
            "key_url".into(),
            s(Value::String("https://example.com/key.asc".into())),
        );
        for (key, value) in fields {
            map.insert(key.to_string(), s(value));
        }
        s(Value::Object(map))
    }

    fn parse_error(fields: Vec<(&str, Value)>) -> ParseError {
        AptRepoParams::parse_params(
            params(fields),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .unwrap_err()
        .into_inner()
    }

    #[test]
    fn a_flat_repository_writes_sources_with_no_components_line() {
        let params = AptRepoParams::parse_params(
            params(vec![("suites", list(&["/"]))]),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .unwrap();

        let resources = AptRepo::resources(params);

        let lusid_tree::Tree::Leaf { node, .. } = &resources[0] else {
            panic!("expected one leaf");
        };
        let expected = "\
Types: deb
URIs: https://example.com/debian13/
Suites: /
Signed-By: /etc/apt/keyrings/repo.asc
";
        let AptRepoResource::Present {
            sources_content, ..
        } = node
        else {
            panic!("an item with no `state` wants the repository there");
        };
        assert_eq!(sources_content, expected);
    }

    #[test]
    fn components_on_a_flat_repository_are_refused() {
        let error = parse_error(vec![
            ("suites", list(&["/"])),
            ("components", list(&["main"])),
        ]);
        assert!(
            matches!(error, ParseError::InvalidValue { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn a_suite_that_is_no_exact_path_needs_a_component() {
        let error = parse_error(vec![("suites", list(&["stable"]))]);
        assert!(
            matches!(&error, ParseError::MissingField { key } if key == "components"),
            "{error:?}"
        );

        let error = parse_error(vec![
            ("suites", list(&["stable"])),
            ("components", list(&[])),
        ]);
        assert!(
            matches!(error, ParseError::InvalidValue { .. }),
            "{error:?}"
        );
    }

    #[test]
    fn an_exact_path_beside_a_named_suite_is_refused() {
        for components in [None, Some(list(&["main"]))] {
            let mut fields = vec![("suites", list(&["stable", "updates/"]))];
            fields.extend(components.map(|components| ("components", components)));
            let error = parse_error(fields);
            assert!(
                matches!(error, ParseError::InvalidValue { .. }),
                "{error:?}"
            );
        }
    }

    #[test]
    fn fingerprints_are_read_as_printed_and_reach_the_resource() {
        let params = AptRepoParams::parse_params(
            params(vec![
                ("suites", list(&["/"])),
                (
                    "key_fingerprints",
                    list(&["0218 2e60 104f cdc2 6eae  1b85 97a5 d4cb 8793 f200"]),
                ),
            ]),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .unwrap();

        let resources = AptRepo::resources(params);

        let lusid_tree::Tree::Leaf { node, .. } = &resources[0] else {
            panic!("expected one leaf");
        };
        let AptRepoResource::Present {
            key_fingerprints, ..
        } = node
        else {
            panic!("an item with no `state` wants the repository there");
        };
        let held: Vec<String> = key_fingerprints
            .iter()
            .flatten()
            .map(ToString::to_string)
            .collect();
        assert_eq!(held, ["02182E60104FCDC26EAE1B8597A5D4CB8793F200"]);
    }

    #[test]
    fn a_key_id_and_an_empty_list_are_refused_when_the_plan_loads() {
        // A key ID names a key too loosely to hold one by, and a list of
        // no fingerprint could never pass.
        for (fingerprints, says) in [
            (list(&["97A5D4CB8793F200"]), "40 hex digits"),
            (list(&[]), "at least one fingerprint"),
        ] {
            let error = parse_error(vec![
                ("suites", list(&["/"])),
                ("key_fingerprints", fingerprints),
            ]);
            let reason = error.to_string();
            assert!(reason.contains(says), "{reason}");
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    #[test]
    fn an_apt_repo_atom_s_key_is_the_repository_s_name() {
        let params = AptRepoParams::Present(AptRepoPresent {
            name: "docker".into(),
            uris: vec!["https://download.docker.com/linux/debian".into()],
            suites: vec!["trixie".into()],
            components: vec!["stable".into()],
            key_url: "https://download.docker.com/linux/debian/gpg".into(),
            key_fingerprints: None,
            types: None,
            architectures: None,
            enabled: None,
        });
        assert_eq!(written_keys::<AptRepo>(params), ["apt-repo:docker"]);
    }

    #[test]
    fn two_apt_repo_atoms_of_one_name_agree_on_one_source_and_one_signing_key() {
        let repo = |suite: &str, key_url: &str| {
            ResourceParams::AptRepo(AptRepoParams::Present(AptRepoPresent {
                name: "docker".into(),
                uris: vec!["https://download.docker.com/linux/debian".into()],
                suites: vec![suite.into()],
                components: vec!["stable".into()],
                key_url: key_url.into(),
                key_fingerprints: None,
                types: None,
                architectures: None,
                enabled: None,
            }))
        };
        let key_url = "https://download.docker.com/linux/debian/gpg";
        let trixie = || repo("trixie", key_url);
        assert_eq!(agreement(trixie(), trixie()), ["apt-repo:docker agrees"]);
        assert_eq!(
            agreement(trixie(), repo("bookworm", key_url)),
            ["apt-repo:docker differs"]
        );
        assert_eq!(
            agreement(trixie(), repo("trixie", "https://example.com/gpg")),
            ["apt-repo:docker differs"]
        );
    }
}

#[cfg(test)]
mod unknown_tests {
    use std::io::{self, ErrorKind};

    use super::*;

    /// The probe starts no program, so none of the errors it can end with,
    /// each a read of the file system that failed, is a program that a
    /// change earlier in the run would install.
    #[test]
    fn no_error_of_an_apt_repo_atom_s_probe_says_it_cannot_be_probed_yet() {
        let path = || PathBuf::from("/etc/apt/sources.list.d/docker.sources");
        for kind in [ErrorKind::NotFound, ErrorKind::PermissionDenied] {
            let errors = [
                FsError::PathExists {
                    path: path(),
                    source: io::Error::from(kind),
                },
                FsError::ReadFile {
                    path: path(),
                    source: io::Error::from(kind),
                },
                FsError::Metadata {
                    path: path(),
                    source: io::Error::from(kind),
                },
            ];
            for error in errors {
                let reason = error.to_string();
                assert!(!AptRepo::cannot_probe_yet(&error.into()), "{reason}");
            }
        }
    }

    #[test]
    fn an_apt_repo_atom_applies_offline_as_on_a_live_machine() {
        let params = AptRepoParams::Present(AptRepoPresent {
            name: "docker".into(),
            uris: vec!["https://download.docker.com/linux/debian".into()],
            suites: vec!["trixie".into()],
            components: vec!["stable".into()],
            key_url: "https://download.docker.com/linux/debian/gpg".into(),
            key_fingerprints: None,
            types: None,
            architectures: None,
            enabled: None,
        });
        assert_eq!(
            crate::key::offline_answers::<AptRepo>(params),
            [Offline::AsLive]
        );
    }

    #[test]
    fn an_apt_repo_atom_s_fetch_is_pinned_where_its_key_has_fingerprints() {
        let fingerprint = Fingerprint::parse("9DC8 5822 9FC7 DD38 854A E2D8 8D81 803C 0EBF CD88")
            .expect("a fingerprint");
        let present = |key_fingerprints: Option<Vec<Fingerprint>>| {
            AptRepoParams::Present(AptRepoPresent {
                name: "docker".into(),
                uris: vec!["https://download.docker.com/linux/debian".into()],
                suites: vec!["trixie".into()],
                components: vec!["stable".into()],
                key_url: "https://download.docker.com/linux/debian/gpg".into(),
                key_fingerprints,
                types: None,
                architectures: None,
                enabled: None,
            })
        };
        assert_eq!(
            crate::key::fetch_answers::<AptRepo>(present(Some(vec![fingerprint]))),
            [crate::Fetch::Pinned]
        );
        assert_eq!(
            crate::key::fetch_answers::<AptRepo>(present(None)),
            [crate::Fetch::NotPinned(
                crate::NotPinned::KeyWithNoFingerprints
            )]
        );
        let gone = AptRepoParams::Absent {
            name: "docker".into(),
        };
        assert_eq!(
            crate::key::fetch_answers::<AptRepo>(gone),
            [crate::Fetch::Nothing]
        );
        let unmade = AptRepoResource::Unmade {
            name: "docker".into(),
            sources_path: sources_path("docker"),
            key_path: key_path("docker"),
            wrote: None,
            key_wrote: None,
        };
        assert_eq!(AptRepo::fetch(&unmade), crate::Fetch::Nothing);
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn an_apt_repo_with_nothing_at_either_path_reads_as_made_and_one_that_differs_as_changed() {
        let atom = AptRepoResource::Present {
            name: "docker".into(),
            sources_path: FilePath::new("/etc/apt/sources.list.d/docker.sources"),
            sources_content: "Types: deb\n".into(),
            key_url: "https://example.org/key.asc".into(),
            key_path: FilePath::new("/etc/apt/keyrings/docker.asc"),
            key_fingerprints: None,
        };
        let there = |sources_matches, key_matches| AptRepoState::Present {
            sources_matches,
            key_matches,
        };
        assert_eq!(
            AptRepo::first(&atom, &AptRepoState::Absent),
            First::Thing(Did::Made)
        );
        assert_eq!(
            AptRepo::first(&atom, &there(false, true)),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            AptRepo::first(&atom, &there(true, false)),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            AptRepo::first(&atom, &there(true, true)),
            First::Thing(Did::Found)
        );
    }
}

#[cfg(test)]
mod undo_tests {
    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    use std::path::Path;

    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    use indexmap::IndexMap;
    // Rests on a link, as the tests that use these do.
    #[cfg(unix)]
    use rimu::{SourceId, Span};

    // Rests on a link, as the tests that use these do.
    #[cfg(unix)]
    use lusid_params::{ParamsContext, ParseParams};

    use super::*;
    use crate::Did;

    const SOURCES: &str = "Types: deb\nURIs: https://example.com/debian\n";
    const KEY: &str = "a key\n";

    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    fn at(dir: &Path, name: &str) -> FilePath {
        FilePath::new(dir.join(name).to_string_lossy().into_owned())
    }

    /// The undo of the repository `repo`, whose two files are in `dir`,
    /// its sources file held against `wrote` and its key file against
    /// [`KEY`].
    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    fn unmade(dir: &Path, wrote: Option<Wrote>) -> AptRepoResource {
        unmade_holding(dir, wrote, Some(Wrote::bytes(KEY.as_bytes())))
    }

    /// The same undo, its key file held against `key_wrote`.
    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    fn unmade_holding(
        dir: &Path,
        wrote: Option<Wrote>,
        key_wrote: Option<Wrote>,
    ) -> AptRepoResource {
        AptRepoResource::Unmade {
            name: "repo".into(),
            sources_path: at(dir, "repo.sources"),
            key_path: at(dir, "repo.asc"),
            wrote,
            key_wrote,
        }
    }

    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    async fn probed(resource: &AptRepoResource) -> AptRepoState {
        let mut ctx = lusid_ctx::Context::create(Path::new("/")).unwrap();
        AptRepo::state(&mut ctx, resource).await.unwrap()
    }

    /// What the probe of `resource` leads to: the operations of its
    /// change, each as it is shown.
    // Rests on a link, as the tests that use it do.
    #[cfg(unix)]
    async fn undone(resource: &AptRepoResource) -> Vec<String> {
        let state = probed(resource).await;
        let Some(change) = AptRepo::change(resource, &state) else {
            return Vec::new();
        };
        assert_eq!(change.kind(), ChangeKind::Removed);
        crate::key::leaves(AptRepo::operations(change))
            .iter()
            .map(Operation::to_string)
            .collect()
    }

    /// The undo of a repository lusid made is the atom that wants both
    /// its files gone, at the places the repository's name gives, held
    /// against what the entry says lusid wrote of each. A repository
    /// lusid found or changed has none.
    #[test]
    fn the_undo_of_an_apt_repo_lusid_made_is_its_two_files_held_against_what_lusid_wrote() {
        let key = AtomKey::new("apt-repo", "docker");
        let wrote = Wrote::bytes(SOURCES.as_bytes());
        let key_wrote = Wrote::bytes(KEY.as_bytes());
        let undo_of = |did| {
            AptRepo::undo(&Made {
                key: &key,
                sudo: false,
                first: First::Thing(did),
                wrote: Some(&wrote),
                key_file: Some(&key_wrote),
                added: &[],
            })
        };
        let Undo::Remove(undo) = undo_of(Did::Made) else {
            panic!("a repository lusid made has an undo");
        };
        assert_eq!(
            undo,
            AptRepoResource::Unmade {
                name: "docker".into(),
                sources_path: FilePath::new("/etc/apt/sources.list.d/docker.sources"),
                key_path: FilePath::new("/etc/apt/keyrings/docker.asc"),
                wrote: Some(wrote.clone()),
                key_wrote: Some(key_wrote.clone()),
            }
        );
        assert_eq!(AptRepo::key(&undo, &""), key);
        for did in [Did::Found, Did::Changed] {
            assert_eq!(undo_of(did), Undo::Wait);
        }
    }

    /// An apply records what lusid writes of the sources file, whatever
    /// its probe found, for the undo to hold the file against.
    #[test]
    fn an_apt_repo_s_entry_holds_the_bytes_of_its_sources_file() {
        let present = AptRepoResource::Present {
            name: "repo".into(),
            sources_path: FilePath::new("/etc/apt/sources.list.d/repo.sources"),
            sources_content: SOURCES.into(),
            key_url: "https://example.com/key.asc".into(),
            key_path: FilePath::new("/etc/apt/keyrings/repo.asc"),
            key_fingerprints: None,
        };
        let found = AptRepoState::Present {
            sources_matches: true,
            key_matches: true,
        };
        for state in [AptRepoState::Absent, found] {
            assert_eq!(
                AptRepo::wrote(&present, &state),
                Some(Wrote::bytes(SOURCES.as_bytes()))
            );
        }
    }

    /// Both files as lusid wrote them are both deleted. A file that is
    /// gone already is no difference: the other is deleted alone.
    // Rests on a link's probe, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_apt_repo_whose_two_files_are_as_lusid_wrote_them_has_both_deleted() {
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("repo.sources"), SOURCES)
            .await
            .unwrap();
        tokio::fs::write(dir.path().join("repo.asc"), KEY)
            .await
            .unwrap();
        let undo = unmade(dir.path(), Some(Wrote::bytes(SOURCES.as_bytes())));

        let sources = at(dir.path(), "repo.sources");
        let key = at(dir.path(), "repo.asc");
        assert_eq!(
            undone(&undo).await,
            [format!(
                "AptRepo::Remove(name = repo, paths = [{sources}, {key}])"
            )]
        );

        // A key file alone, its sources file gone since, is still the
        // repository's to delete.
        tokio::fs::remove_file(sources.as_path()).await.unwrap();
        assert_eq!(
            undone(&undo).await,
            [format!("AptRepo::Remove(name = repo, paths = [{key}])")]
        );

        tokio::fs::remove_file(key.as_path()).await.unwrap();
        assert!(matches!(probed(&undo).await, AptRepoState::Absent));
        assert!(undone(&undo).await.is_empty());

        // A sources file alone, its key file gone since, is deleted too.
        tokio::fs::write(sources.as_path(), SOURCES).await.unwrap();
        assert_eq!(
            undone(&undo).await,
            [format!("AptRepo::Remove(name = repo, paths = [{sources}])")]
        );
    }

    /// A key file that is not as lusid wrote it leaves both files, and
    /// the reason names the key file: one a person replaced, one that has
    /// grown since, a link at its path, and one beside a sources file
    /// that is gone. A key file the entry holds nothing of is left as
    /// one with nothing recorded.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_apt_repo_whose_key_file_was_replaced_since_leaves_both_files_and_names_the_key_file()
     {
        let dir = tempfile::tempdir().unwrap();
        let sources = dir.path().join("repo.sources");
        let key = dir.path().join("repo.asc");
        tokio::fs::write(&sources, SOURCES).await.unwrap();
        let undo = unmade(dir.path(), Some(Wrote::bytes(SOURCES.as_bytes())));
        let left = async |undo: &AptRepoResource, why| {
            let state = probed(undo).await;
            assert!(AptRepo::change(undo, &state).is_none(), "{state}");
            assert_eq!(AptRepo::left(undo, &state), Some(why), "{state}");
            state
        };

        for replaced in ["another key\n", "a ke", &format!("{KEY}and more\n")] {
            tokio::fs::write(&key, replaced).await.unwrap();
            let state = left(&undo, WhyLeft::KeyFileNotAsWritten).await;
            assert!(matches!(state, AptRepoState::KeyNotAsWritten), "{state}");
            assert!(undone(&undo).await.is_empty());
        }

        tokio::fs::remove_file(&key).await.unwrap();
        tokio::fs::symlink(dir.path().join("nowhere"), &key)
            .await
            .unwrap();
        left(&undo, WhyLeft::KeyFileNotAsWritten).await;

        // The sources file gone since: the key file alone is still held.
        tokio::fs::remove_file(&key).await.unwrap();
        tokio::fs::write(&key, "another key\n").await.unwrap();
        tokio::fs::remove_file(&sources).await.unwrap();
        left(&undo, WhyLeft::KeyFileNotAsWritten).await;

        // An entry that holds nothing of the key file, as one of a set
        // before version 7.
        tokio::fs::write(&sources, SOURCES).await.unwrap();
        tokio::fs::write(&key, KEY).await.unwrap();
        let untold = unmade_holding(dir.path(), Some(Wrote::bytes(SOURCES.as_bytes())), None);
        let state = left(&untold, WhyLeft::NothingRecorded).await;
        assert!(matches!(state, AptRepoState::KeyNothingRecorded), "{state}");
        // With no key file there, nothing is left to vouch for.
        tokio::fs::remove_file(&key).await.unwrap();
        assert_eq!(
            undone(&untold).await,
            [format!(
                "AptRepo::Remove(name = repo, paths = [{}])",
                at(dir.path(), "repo.sources")
            )]
        );
    }

    /// A sources file that is not as lusid wrote it leaves both files: one
    /// a person edited, one that has grown since, a link at its path,
    /// to anywhere or to nowhere, and one the entry holds nothing of.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_dropped_apt_repo_whose_sources_file_is_not_as_lusid_wrote_it_is_left() {
        let dir = tempfile::tempdir().unwrap();
        let sources = dir.path().join("repo.sources");
        tokio::fs::write(dir.path().join("repo.asc"), KEY)
            .await
            .unwrap();
        let wrote = || Some(Wrote::bytes(SOURCES.as_bytes()));
        let left = |state: &AptRepoState, why| {
            let undo = unmade(dir.path(), wrote());
            assert!(AptRepo::change(&undo, state).is_none(), "{state}");
            assert_eq!(AptRepo::left(&undo, state), Some(why), "{state}");
        };

        for edited in ["Types: deb\n", &format!("{SOURCES}Enabled: no\n")] {
            tokio::fs::write(&sources, edited).await.unwrap();
            let state = probed(&unmade(dir.path(), wrote())).await;
            assert!(matches!(state, AptRepoState::NotAsWritten), "{state}");
            left(&state, WhyLeft::NotAsWritten);
        }

        tokio::fs::remove_file(&sources).await.unwrap();
        let elsewhere = dir.path().join("elsewhere.sources");
        tokio::fs::write(&elsewhere, SOURCES).await.unwrap();
        for target in [elsewhere, dir.path().join("nowhere")] {
            let _ = tokio::fs::remove_file(&sources).await;
            tokio::fs::symlink(&target, &sources).await.unwrap();
            let state = probed(&unmade(dir.path(), wrote())).await;
            assert!(matches!(state, AptRepoState::NotAsWritten), "{state}");
        }

        tokio::fs::remove_file(&sources).await.unwrap();
        tokio::fs::write(&sources, SOURCES).await.unwrap();
        let untold = unmade(dir.path(), None);
        let state = probed(&untold).await;
        assert!(matches!(state, AptRepoState::NothingRecorded), "{state}");
        assert_eq!(
            AptRepo::left(&untold, &state),
            Some(WhyLeft::NothingRecorded)
        );
        assert!(AptRepo::change(&untold, &state).is_none());
    }

    /// A link at either path is something there: the first probe of an
    /// atom that wants the repository there reads a repository whose
    /// sources file is a link to nowhere, or whose key file alone is
    /// there, as changed and never as made, so no undo deletes either.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_apt_repo_reads_as_made_only_where_nothing_is_at_either_path() {
        let dir = tempfile::tempdir().unwrap();
        let present = AptRepoResource::Present {
            name: "repo".into(),
            sources_path: at(dir.path(), "repo.sources"),
            sources_content: SOURCES.into(),
            key_url: "https://example.com/key.asc".into(),
            key_path: at(dir.path(), "repo.asc"),
            key_fingerprints: None,
        };
        let first = |state: &AptRepoState| AptRepo::first(&present, state);

        let state = probed(&present).await;
        assert_eq!(first(&state), First::Thing(Did::Made));

        tokio::fs::symlink(dir.path().join("nowhere"), dir.path().join("repo.sources"))
            .await
            .unwrap();
        let state = probed(&present).await;
        assert_eq!(first(&state), First::Thing(Did::Changed));
        tokio::fs::remove_file(dir.path().join("repo.sources"))
            .await
            .unwrap();

        tokio::fs::write(dir.path().join("repo.asc"), "a key\n")
            .await
            .unwrap();
        let state = probed(&present).await;
        assert_eq!(first(&state), First::Thing(Did::Changed));
        // Only the sources file is written: the key file is there.
        let change = AptRepo::change(&present, &state).expect("the sources file is missing");
        assert_eq!(
            change.to_string(),
            "AptRepo::Install(name = repo, ensure_dir = false, key = false, sources = true)"
        );
    }

    // Rests on a symlink, as the one test that uses it does.
    #[cfg(unix)]
    fn spanned(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    /// An item with `state: "absent"` names its repository alone, and
    /// wants whatever is at either path gone: its change is a removal.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_apt_repo_item_with_the_word_absent_gives_a_removed_change() {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        map.insert("name".into(), spanned(Value::String("docker".into())));
        map.insert("state".into(), spanned(Value::String("absent".into())));
        let params = AptRepoParams::parse_params(
            spanned(Value::Object(map)),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .unwrap();
        let resources = AptRepo::resources(params);
        let [CausalityTree::Leaf { node, .. }] = &resources[..] else {
            panic!("an item gives one atom");
        };
        assert_eq!(
            *node,
            AptRepoResource::Absent {
                name: "docker".into(),
                sources_path: FilePath::new("/etc/apt/sources.list.d/docker.sources"),
                key_path: FilePath::new("/etc/apt/keyrings/docker.asc"),
            }
        );
        assert_eq!(AptRepo::key(node, &""), AtomKey::new("apt-repo", "docker"));

        // Whatever each file holds, and a link as a link.
        let dir = tempfile::tempdir().unwrap();
        tokio::fs::write(dir.path().join("repo.sources"), "edited\n")
            .await
            .unwrap();
        tokio::fs::symlink(dir.path().join("nowhere"), dir.path().join("repo.asc"))
            .await
            .unwrap();
        let absent = AptRepoResource::Absent {
            name: "repo".into(),
            sources_path: at(dir.path(), "repo.sources"),
            key_path: at(dir.path(), "repo.asc"),
        };
        let (sources, key) = (at(dir.path(), "repo.sources"), at(dir.path(), "repo.asc"));
        assert_eq!(
            undone(&absent).await,
            [format!(
                "AptRepo::Remove(name = repo, paths = [{sources}, {key}])"
            )]
        );
        // An item that wants it gone never reads as made.
        let state = probed(&absent).await;
        assert_eq!(AptRepo::first(&absent, &state), First::Thing(Did::Changed));

        // Any other word is refused.
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        map.insert("name".into(), spanned(Value::String("docker".into())));
        map.insert("state".into(), spanned(Value::String("present".into())));
        assert!(
            AptRepoParams::parse_params(
                spanned(Value::Object(map)),
                &ParamsContext::new("/project", OsKind::Linux)
            )
            .is_err()
        );
    }
}
