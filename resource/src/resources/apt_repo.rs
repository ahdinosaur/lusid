use std::fmt::Display;
use std::path::PathBuf;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_fs::{self as fs, FsError};
use lusid_operation::{
    Operation,
    openpgp::{Fingerprint, check_holds_exactly},
    operations::{apt_repo::AptRepoOperation, file::FilePath},
};
use lusid_params::{
    DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields, parse_list,
    parse_string,
};
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::warn;

use crate::{AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo};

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
// author write outside those directories.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AptRepoParams {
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
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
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
        Ok(AptRepoParams {
            name,
            uris,
            suites,
            components,
            key_url,
            key_fingerprints,
            types,
            architectures,
            enabled,
        })
    }
}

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
pub struct AptRepoResource {
    pub name: String,
    pub sources_path: FilePath,
    pub sources_content: String,
    pub key_url: String,
    pub key_path: FilePath,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_fingerprints: Option<Vec<Fingerprint>>,
}

impl Display for AptRepoResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AptRepo(name = {}, sources_path = {}, key_path = {}, key_url = {})",
            self.name, self.sources_path, self.key_path, self.key_url
        )
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptRepoState {
    Absent,
    Present {
        sources_matches: bool,
        /// The key file is there and, where the resource holds
        /// fingerprints, holds exactly those primary keys.
        key_matches: bool,
    },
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
        }
    }
}

#[derive(Error, Debug)]
pub enum AptRepoStateError {
    #[error(transparent)]
    Fs(#[from] FsError),
}

// TODO(cc): add a `Remove` variant mirroring the note on `AptChange`. Today
// removing an apt-repo from the plan leaves both files on the target.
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
        }
    }
}

impl ResourceChangeTrait for AptRepoChange {
    fn kind(&self) -> ChangeKind {
        match self {
            AptRepoChange::Install { .. } => ChangeKind::Added,
        }
    }
}

#[derive(Debug, Clone)]
pub struct AptRepo;

#[async_trait]
impl ResourceType for AptRepo {
    const ID: &'static str = "apt-repo";

    type Params = AptRepoParams;
    type Resource = AptRepoResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let AptRepoParams {
            name,
            uris,
            suites,
            components,
            key_url,
            key_fingerprints,
            types,
            architectures,
            enabled,
        } = params;

        let sources_path = FilePath::new(format!("{SOURCES_LIST_DIR}/{name}.sources"));
        let key_path = FilePath::new(format!("{KEYRINGS_DIR}/{name}.asc"));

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

        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            AptRepoResource {
                name,
                sources_path,
                sources_content,
                key_url,
                key_path,
                key_fingerprints,
            },
        )]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: no sources file. The probe reads no key file
        // then, so the reading is of the sources file alone, and made
        // does not say that lusid made the key file.
        let nothing_there = matches!(state, AptRepoState::Absent);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// No undo is built for the type: a thing of it that lusid made stays,
    /// and its entry waits.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Wait
    }

    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, &resource.name)
    }

    type State = AptRepoState;
    type StateError = AptRepoStateError;

    /// The probe reads the sources file and the key file, and starts no
    /// program. A file that is not there is a state, `Absent`.
    fn cannot_probe_yet(_error: &Self::StateError) -> bool {
        false
    }

    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        if !fs::path_exists(resource.sources_path.as_path()).await? {
            return Ok(AptRepoState::Absent);
        }

        let on_disk = fs::read_file_to_string(resource.sources_path.as_path()).await?;
        let sources_matches = on_disk == resource.sources_content;

        let key_matches = key_matches(
            resource.key_path.as_path(),
            resource.key_fingerprints.as_deref(),
        )
        .await?;

        Ok(AptRepoState::Present {
            sources_matches,
            key_matches,
        })
    }

    type Change = AptRepoChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        let (sources_matches, key_matches) = match state {
            AptRepoState::Absent => (false, false),
            AptRepoState::Present {
                sources_matches,
                key_matches,
            } => (*sources_matches, *key_matches),
        };

        if sources_matches && key_matches {
            return None;
        }

        let key = if key_matches {
            None
        } else {
            Some((resource.key_url.clone(), resource.key_path.clone()))
        };
        let sources = if sources_matches {
            None
        } else {
            Some((
                resource.sources_path.clone(),
                resource.sources_content.clone(),
            ))
        };
        let ensure_dir = key.is_some();

        Some(AptRepoChange::Install {
            name: resource.name.clone(),
            ensure_dir,
            key,
            key_fingerprints: resource.key_fingerprints.clone(),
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
        }
    }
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
        AptRepoResource {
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
        }
    }

    // The first of the two keys `lusid_operation::openpgp`'s tests read,
    // with its fingerprint and the second key's.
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
    const TWO: &str = "E39D74E82B424B81E879A6F03BE97156206FA8E8";

    fn held(fingerprint: &str) -> Option<Vec<Fingerprint>> {
        Some(vec![Fingerprint::parse(fingerprint).unwrap()])
    }

    /// A resource whose two files are under `dir`, its sources file
    /// already as the resource wants it.
    async fn resource_in(
        dir: &std::path::Path,
        key_fingerprints: Option<Vec<Fingerprint>>,
    ) -> AptRepoResource {
        let sources = dir.join("repo.sources");
        tokio::fs::write(&sources, "Types: deb\n").await.unwrap();
        AptRepoResource {
            name: "repo".into(),
            sources_path: FilePath::new(sources.to_string_lossy().into_owned()),
            sources_content: "Types: deb\n".into(),
            key_url: "https://example.com/key.asc".into(),
            key_path: FilePath::new(dir.join("repo.asc").to_string_lossy().into_owned()),
            key_fingerprints,
        }
    }

    async fn probed_key_matches(resource: &AptRepoResource) -> bool {
        let mut ctx = lusid_ctx::Context::create(std::path::Path::new("/")).unwrap();
        match AptRepo::state(&mut ctx, resource).await.unwrap() {
            AptRepoState::Present { key_matches, .. } => key_matches,
            AptRepoState::Absent => panic!("the sources file is there"),
        }
    }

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
        resource.key_fingerprints = held(ONE);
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
        AptRepoParams::parse_params(params(fields), &ParamsContext::new("/project"))
            .unwrap_err()
            .into_inner()
    }

    #[test]
    fn a_flat_repository_writes_sources_with_no_components_line() {
        let params = AptRepoParams::parse_params(
            params(vec![("suites", list(&["/"]))]),
            &ParamsContext::new("/project"),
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
        assert_eq!(node.sources_content, expected);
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
            &ParamsContext::new("/project"),
        )
        .unwrap();

        let resources = AptRepo::resources(params);

        let lusid_tree::Tree::Leaf { node, .. } = &resources[0] else {
            panic!("expected one leaf");
        };
        let held: Vec<String> = node
            .key_fingerprints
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
        let params = AptRepoParams {
            name: "docker".into(),
            uris: vec!["https://download.docker.com/linux/debian".into()],
            suites: vec!["trixie".into()],
            components: vec!["stable".into()],
            key_url: "https://download.docker.com/linux/debian/gpg".into(),
            key_fingerprints: None,
            types: None,
            architectures: None,
            enabled: None,
        };
        assert_eq!(written_keys::<AptRepo>(params), ["apt-repo:docker"]);
    }

    #[test]
    fn two_apt_repo_atoms_of_one_name_agree_on_one_source_and_one_signing_key() {
        let repo = |suite: &str, key_url: &str| {
            ResourceParams::AptRepo(AptRepoParams {
                name: "docker".into(),
                uris: vec!["https://download.docker.com/linux/debian".into()],
                suites: vec![suite.into()],
                components: vec!["stable".into()],
                key_url: key_url.into(),
                key_fingerprints: None,
                types: None,
                architectures: None,
                enabled: None,
            })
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
        let params = AptRepoParams {
            name: "docker".into(),
            uris: vec!["https://download.docker.com/linux/debian".into()],
            suites: vec!["trixie".into()],
            components: vec!["stable".into()],
            key_url: "https://download.docker.com/linux/debian/gpg".into(),
            key_fingerprints: None,
            types: None,
            architectures: None,
            enabled: None,
        };
        assert_eq!(
            crate::key::offline_answers::<AptRepo>(params),
            [Offline::AsLive]
        );
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn an_apt_repo_with_no_sources_file_reads_as_made_and_one_that_differs_as_changed() {
        let atom = AptRepoResource {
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
