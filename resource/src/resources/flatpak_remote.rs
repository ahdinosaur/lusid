use std::fmt::Display;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_operation::{Operation, operations::flatpak::FlatpakOperation};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::OsKind;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Scope, Undo,
    UndoReach, WhyLeft,
};

/// Plan-level parameters for the `@core/flatpak-remote` resource.
///
/// Tagged by `state: "present" | "absent"`. URL is the only mutable field
/// today: titles, gpg keys, and collection-ids are not surfaced.
///
/// TODO(cc): surface title / gpg-key / collection-id. Title and gpg-key
/// are straight additions (extend the Present variant + diff/apply); the
/// `collection-id` interaction noted below in the `.flatpakrepo` Note is
/// the hard part - any drift detection has to either resolve the
/// `.flatpakrepo` and compare, or document that `Modify` won't catch it.
///
/// Note(cc): `flatpak remote-modify --url` refuses when the new repo's
/// `collection-id` differs from the configured one; the stderr will surface
/// the issue, and operators wanting a full re-add should declare
/// `state: "absent"` then `state: "present"`.
///
/// Note(cc): `.flatpakrepo` URLs are interpreted by flatpak as pointers to a
/// metadata file; the URL stored in `flatpak remotes` is the canonical repo
/// URL parsed out of the `.flatpakrepo`, not the declared `.flatpakrepo` URL.
/// We can't compare those for drift, so a `.flatpakrepo`-declared `Present`
/// remote is `Add`-only: once added, we never re-emit `Modify`. Operators
/// who want URL-level drift detection should declare the canonical repo URL
/// directly.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FlatpakRemoteParams {
    Present {
        name: String,
        url: String,
        user: Option<bool>,
    },
    Absent {
        name: String,
        user: Option<bool>,
    },
}

impl DeclaredParams for FlatpakRemoteParams {
    const MEANS: &'static str =
        "A Flatpak remote, which applications are installed from. Experimental.";

    const SHAPES: &'static [Shape] = {
        const NAME: Param = Param::new("name", Kind::String, "The remote's name, as `flathub`.");
        const USER: Param = Param::new(
            "user",
            Kind::Boolean,
            "True for the user's own installation, false for the machine's. False where it is left out.",
        );
        &[
            Shape::when(
                "state",
                "present",
                "The remote is set up.",
                &[
                    NAME,
                    Param::new(
                        "url",
                        Kind::String,
                        "The remote's URL, of a repository or of a `.flatpakrepo` file.",
                    ),
                ],
                &[USER],
            ),
            Shape::when(
                "state",
                "absent",
                "The remote is not set up.",
                &[NAME],
                &[USER],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let state = fields.take_discriminator("state", &["present", "absent"])?;
        Ok(match state {
            "present" => FlatpakRemoteParams::Present {
                name: fields.required_string("name")?,
                url: fields.required_string("url")?,
                user: fields.optional_bool("user")?,
            },
            "absent" => FlatpakRemoteParams::Absent {
                name: fields.required_string("name")?,
                user: fields.optional_bool("user")?,
            },
            _ => unreachable!(),
        })
    }
}

impl Display for FlatpakRemoteParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlatpakRemoteParams::Present { name, url, user } => write!(
                f,
                "FlatpakRemote::Present(name = {name}, url = {url}, user = {user:?})"
            ),
            FlatpakRemoteParams::Absent { name, user } => {
                write!(f, "FlatpakRemote::Absent(name = {name}, user = {user:?})")
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlatpakRemoteResource {
    Present {
        name: String,
        url: String,
        user: bool,
    },
    Absent {
        name: String,
        user: bool,
    },
    /// The undo of a remote lusid added: the remote gone, where it is
    /// lusid's to delete and nothing installed comes from it. A system
    /// remote a file of a `remotes.d` names is left, as the package's
    /// ([`FlatpakRemoteState::ShippedThere`]), and one that an
    /// application or a runtime comes from waits
    /// ([`FlatpakRemoteState::InUse`]).
    Unmade {
        name: String,
        user: bool,
    },
}

impl FlatpakRemoteResource {
    fn name_and_user(&self) -> (&str, bool) {
        match self {
            FlatpakRemoteResource::Present { name, user, .. }
            | FlatpakRemoteResource::Absent { name, user }
            | FlatpakRemoteResource::Unmade { name, user } => (name, *user),
        }
    }
}

impl Display for FlatpakRemoteResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlatpakRemoteResource::Present { name, url, user } => write!(
                f,
                "FlatpakRemote::Present(name = {name}, url = {url}, user = {user})"
            ),
            FlatpakRemoteResource::Absent { name, user } => {
                write!(f, "FlatpakRemote::Absent(name = {name}, user = {user})")
            }
            FlatpakRemoteResource::Unmade { name, user } => {
                write!(f, "FlatpakRemote::Unmade(name = {name}, user = {user})")
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FlatpakRemoteState {
    Absent,
    /// No remote has the name, and a file of a `remotes.d` names it: a
    /// system remote a package ships, which flatpak adds as it opens the
    /// installation where it can set it up, unless it added it once
    /// before. lusid does not read which, so it never reads the remote
    /// as one it made.
    Shipped,
    Present {
        url: String,
    },
    /// For an undo: the remote is there, and a file of a `remotes.d`
    /// names it, so it may be the package's and not lusid's.
    ShippedThere {
        url: String,
    },
    /// For an undo: the remote is there, and flatpak lists `refs`
    /// applications and runtimes, one or more, as installed from it.
    InUse {
        url: String,
        refs: usize,
    },
}

impl FlatpakRemoteState {
    /// The URL of the remote of the name, where one is there.
    fn url(&self) -> Option<&str> {
        match self {
            FlatpakRemoteState::Absent | FlatpakRemoteState::Shipped => None,
            FlatpakRemoteState::Present { url }
            | FlatpakRemoteState::ShippedThere { url }
            | FlatpakRemoteState::InUse { url, .. } => Some(url),
        }
    }
}

impl Display for FlatpakRemoteState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlatpakRemoteState::Absent => write!(f, "FlatpakRemote::Absent"),
            FlatpakRemoteState::Shipped => write!(f, "FlatpakRemote::Shipped"),
            FlatpakRemoteState::Present { url } => {
                write!(f, "FlatpakRemote::Present(url = {url})")
            }
            FlatpakRemoteState::ShippedThere { url } => {
                write!(f, "FlatpakRemote::ShippedThere(url = {url})")
            }
            FlatpakRemoteState::InUse { url, refs } => {
                write!(f, "FlatpakRemote::InUse(url = {url}, refs = {refs})")
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum FlatpakRemoteStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// A file of a `remotes.d` could not be read for a reason other than
    /// that nothing is there, as a directory the worker may not read. The
    /// probe fails, since reading no file would read a package's remote
    /// as made: make the path readable to the worker's user.
    #[error("unable to read {path}: {source}")]
    RemotesD {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FlatpakRemoteChange {
    Add {
        name: String,
        url: String,
        user: bool,
    },
    Modify {
        name: String,
        url: String,
        user: bool,
    },
    Remove {
        name: String,
        user: bool,
    },
}

impl Display for FlatpakRemoteChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlatpakRemoteChange::Add { name, url, user } => write!(
                f,
                "FlatpakRemote::Add(name = {name}, url = {url}, user = {user})"
            ),
            FlatpakRemoteChange::Modify { name, url, user } => write!(
                f,
                "FlatpakRemote::Modify(name = {name}, url = {url}, user = {user})"
            ),
            FlatpakRemoteChange::Remove { name, user } => {
                write!(f, "FlatpakRemote::Remove(name = {name}, user = {user})")
            }
        }
    }
}

impl ResourceChangeTrait for FlatpakRemoteChange {
    fn kind(&self) -> ChangeKind {
        match self {
            FlatpakRemoteChange::Add { .. } => ChangeKind::Added,
            FlatpakRemoteChange::Modify { .. } => ChangeKind::Modified,
            FlatpakRemoteChange::Remove { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct FlatpakRemote;

#[async_trait]
impl ResourceType for FlatpakRemote {
    const ID: &'static str = "flatpak-remote";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = FlatpakRemoteParams;
    type Resource = FlatpakRemoteResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let resource = match params {
            FlatpakRemoteParams::Present { name, url, user } => FlatpakRemoteResource::Present {
                name,
                url,
                user: user.unwrap_or(false),
            },
            FlatpakRemoteParams::Absent { name, user } => FlatpakRemoteResource::Absent {
                name,
                user: user.unwrap_or(false),
            },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), resource)]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// A remote is added from what its `url` serves, and no lock
    /// refuses it yet.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            FlatpakRemoteResource::Present { .. } => crate::Fetch::Floats,
            FlatpakRemoteResource::Absent { .. } | FlatpakRemoteResource::Unmade { .. } => {
                crate::Fetch::Nothing
            }
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: no remote of the name, and none a package ships
        // that flatpak adds as it sets the installation up.
        let nothing_there = matches!(state, FlatpakRemoteState::Absent);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A remote lusid added is deleted by the type's own delete, with no
    /// `--force`, where its probe finds it lusid's and finds nothing
    /// installed from it ([`FlatpakRemoteResource::Unmade`]).
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if !made.first.made() {
            return Undo::Wait;
        }
        Undo::Remove(FlatpakRemoteResource::Unmade {
            name: made.key.name().to_owned(),
            user: made.key.scope() == Scope::User,
        })
    }

    /// `flatpak remote-delete` rewrites the installation's own files.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// A system remote a file of a `remotes.d` names may be the
    /// package's, so its undo leaves it.
    fn left(resource: &Self::Resource, state: &Self::State) -> Option<WhyLeft> {
        match (resource, state) {
            (FlatpakRemoteResource::Unmade { .. }, FlatpakRemoteState::ShippedThere { .. }) => {
                Some(WhyLeft::Shipped)
            }
            _ => None,
        }
    }

    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let (name, user) = resource.name_and_user();
        AtomKey::new(Self::ID, name).in_scope(Scope::of_user(user))
    }

    type State = FlatpakRemoteState;
    type StateError = FlatpakRemoteStateError;

    /// The probe starts `flatpak`. An installation that is not set up is no
    /// such case: the probe answers `Absent` or `Shipped` for it.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, FlatpakRemoteStateError::Command(error) if error.program_not_found())
    }

    /// Probe via `flatpak remotes [--user|--system] --columns=name,url`.
    /// Output is tab-separated, no header when stdout is non-tty (which is
    /// always our case under `Command`). We parse line-by-line and look for
    /// our `name`; absent means the row isn't there, present yields the URL.
    ///
    /// `--columns=name,url` keeps the output stable across flatpak versions
    /// (default columns include localised headers and richer formatting that
    /// can shift). We do not need `LANG=C` - `--columns` produces
    /// machine-friendly output independent of locale.
    ///
    /// We deliberately do not call `flatpak remote-info`: that contacts the
    /// remote over the network, which is slow and irrelevant to local state.
    ///
    /// Fresh-install corner case: the OSTree repo backing this scope
    /// (`/var/lib/flatpak/repo` for `--system`, `$XDG_DATA_HOME/flatpak/repo`
    /// for `--user`) isn't created until the first write (e.g.
    /// `remote-add`). Before then flatpak 1.18.6 on Arch lists nothing and
    /// exits 0. A flatpak that fails there instead, with libostree's
    /// open-repo error, is read as Absent too ([`is_uninitialized_install_error`]);
    /// other non-zero exits surface as probe failures. We do not fall back
    /// to "any non-zero exit = Absent" because flatpak's other failure
    /// modes - GPG trust problems, bad scope flags, broken sudo - carry
    /// information operators need.
    ///
    /// Either way `flatpak remotes` does not list a remote a package ships
    /// under `remotes.d` (`/usr/share/flatpak/remotes.d/flathub.flatpakrepo`
    /// in Arch's `flatpak`) where the listing cannot set the installation
    /// up, as for a user outside an active session, whom polkit refuses:
    /// flatpak adds it as it sets the installation up or opens one that
    /// is, unless it added it once before or a remote of the name is
    /// there. So a system remote the listing lacks is looked
    /// for there too ([`shipped`]), and one a file names reads as
    /// [`FlatpakRemoteState::Shipped`]: an add of it is a change, never a
    /// make. The add is `--if-not-exists`, so a shipped remote keeps the
    /// package's URL, which the next apply holds to the item's as for any
    /// remote (never, where the item names a `.flatpakrepo`).
    ///
    /// An undo's probe reads two things more of a remote that is there:
    /// whether a file of a `remotes.d` names it, and what flatpak lists
    /// as installed from it, by `flatpak list --all --columns=ref,origin`
    /// ([`installed_from`]), which is what `remote-delete` refuses on.
    ///
    /// Note(cc): no test holds that `flatpak remotes` and `flatpak list`
    /// leave what they read byte for byte as it was ("A probe writes
    /// nothing a plan manages"): the suite's machine has no `flatpak`, so
    /// their outputs are tested as strings. And they may not: flatpak
    /// 1.18.6 sets an installation up as it opens it where it can, as
    /// root or through its system helper, applying the `remotes.d` files.
    /// Trigger: a test machine or a scratch root that holds `flatpak`.
    ///
    /// Note(cc): an alternative signal would be `tokio::fs::metadata` on
    /// the repo path. That's a more durable check than libostree's error
    /// wording, but requires resolving the user installation root
    /// (`XDG_DATA_HOME` ?? `$HOME/.local/share`) ourselves. Worth a switch
    /// if libostree ever rephrases the open-repo error.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let (name, user) = resource.name_and_user();
        // A user's own installation takes no remote from a `remotes.d`.
        let is_shipped = || async move {
            if user {
                return Ok(false);
            }
            shipped(name, &remotes_d_dirs()).await
        };
        let Some(url) = remote_url(name, user).await? else {
            return Ok(match is_shipped().await? {
                true => FlatpakRemoteState::Shipped,
                false => FlatpakRemoteState::Absent,
            });
        };
        if !matches!(resource, FlatpakRemoteResource::Unmade { .. }) {
            return Ok(FlatpakRemoteState::Present { url });
        }
        if is_shipped().await? {
            return Ok(FlatpakRemoteState::ShippedThere { url });
        }
        let mut cmd = Command::new("flatpak");
        cmd.arg(if user { "--user" } else { "--system" }).args([
            "list",
            "--all",
            "--columns=ref,origin",
        ]);
        let listing = cmd.run().await?;
        let listing = String::from_utf8_lossy(&listing);
        Ok(match installed_from(&listing, name).len() {
            0 => FlatpakRemoteState::Present { url },
            refs => FlatpakRemoteState::InUse { url, refs },
        })
    }

    type Change = FlatpakRemoteChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        // The undo deletes only a remote that is lusid's and that nothing
        // installed comes from: `remote-delete` with no `--force` refuses
        // one in use, so its delete would fail.
        if let FlatpakRemoteResource::Unmade { name, user } = resource {
            return match state {
                FlatpakRemoteState::Present { .. } => Some(FlatpakRemoteChange::Remove {
                    name: name.clone(),
                    user: *user,
                }),
                _ => None,
            };
        }
        match (resource, state.url()) {
            (FlatpakRemoteResource::Absent { .. }, None) => None,
            (FlatpakRemoteResource::Absent { name, user }, Some(_)) => {
                Some(FlatpakRemoteChange::Remove {
                    name: name.clone(),
                    user: *user,
                })
            }
            // Answered above.
            (FlatpakRemoteResource::Unmade { .. }, _) => None,
            (FlatpakRemoteResource::Present { name, url, user }, None) => {
                Some(FlatpakRemoteChange::Add {
                    name: name.clone(),
                    url: url.clone(),
                    user: *user,
                })
            }
            (FlatpakRemoteResource::Present { name, url, user }, Some(current_url)) => {
                if url == current_url {
                    return None;
                }
                // `.flatpakrepo` URLs get normalised to the canonical repo
                // URL on first add - declared URL will never match stored
                // URL, so suppress the (otherwise spurious) `Modify`.
                if declared_url_is_flatpakrepo(url) {
                    return None;
                }
                Some(FlatpakRemoteChange::Modify {
                    name: name.clone(),
                    url: url.clone(),
                    user: *user,
                })
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let op = match change {
            FlatpakRemoteChange::Add { name, url, user } => {
                Operation::Flatpak(FlatpakOperation::AddRemote { name, url, user })
            }
            FlatpakRemoteChange::Modify { name, url, user } => {
                Operation::Flatpak(FlatpakOperation::ModifyRemote { name, url, user })
            }
            FlatpakRemoteChange::Remove { name, user } => {
                Operation::Flatpak(FlatpakOperation::RemoveRemote { name, user })
            }
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), op)]
    }
}

/// Split a `flatpak remotes --columns=name,url` line into `(name, url)`.
/// flatpak emits tab-separated output. Lines without a tab yield `None` -
/// callers (currently only [`FlatpakRemote::state`]) skip those rather than
/// erroring, so a stray header or banner doesn't crash the probe.
fn parse_remotes_line(line: &str) -> Option<(&str, &str)> {
    line.split_once('\t')
}

/// The URL of the remote `name` in the installation `user` picks, by
/// `flatpak remotes`, or `None` where it lists none of the name.
async fn remote_url(name: &str, user: bool) -> Result<Option<String>, FlatpakRemoteStateError> {
    let mut cmd = Command::new("flatpak");
    cmd.arg(if user { "--user" } else { "--system" })
        .arg("remotes")
        .arg("--columns=name,url");
    let outcome = cmd.outcome().await?;

    if !outcome.status.success() {
        let stderr = String::from_utf8_lossy(&outcome.stderr);
        if is_uninitialized_install_error(&stderr) {
            return Ok(None);
        }
        return Err(FlatpakRemoteStateError::Command(CommandError::Failure {
            command: cmd.to_string(),
            stderr: stderr.into_owned(),
        }));
    }

    let stdout = String::from_utf8_lossy(&outcome.stdout);

    // Defensive parsing: skip blank lines and lines without a tab. The
    // current `flatpak remotes --columns=name,url` invocation in pipe
    // mode emits no header, but older or future builds might - we'd
    // rather treat an unexpected header line as "doesn't match my name"
    // than crash the probe.
    for line in stdout.lines() {
        let trimmed = line.trim_end();
        if trimmed.is_empty() {
            continue;
        }
        let Some((row_name, row_url)) = parse_remotes_line(trimmed) else {
            continue;
        };
        if row_name == name {
            return Ok(Some(row_url.to_string()));
        }
    }
    Ok(None)
}

/// The refs a `flatpak list --all --columns=ref,origin` listing names as
/// installed from the remote `name`: each row is a ref and its origin,
/// split by a tab. These are the refs `flatpak remote-delete` with no
/// `--force` refuses on: applications and runtimes, a runtime's locale
/// and debug extensions among them (`flatpak-builtins-remote-delete.c`,
/// flatpak 1.18.6).
fn installed_from<'a>(listing: &'a str, name: &str) -> Vec<&'a str> {
    listing
        .lines()
        .filter_map(|line| line.trim_end().split_once('\t'))
        .filter(|(_, origin)| *origin == name)
        .map(|(installed, _)| installed)
        .collect()
}

/// The directories whose `remotes.d` flatpak reads the remotes a package
/// ships from, as flatpak picks them: `FLATPAK_CONFIG_DIR` and
/// `FLATPAK_DATA_DIR` where set, and else `/etc/flatpak` and
/// `/usr/share/flatpak`, as flatpak is built (`flatpak-dir.c`, flatpak
/// 1.18.6, `_flatpak_dir_find_new_flatpakrepos`).
///
/// They are read from the environment, and not from the run's own
/// directories, since they are flatpak's: the `flatpak` the probe starts
/// reads the same variables.
fn remotes_d_dirs() -> [PathBuf; 2] {
    let dir = |var: &str, built: &str| {
        std::env::var_os(var).map_or_else(|| PathBuf::from(built), PathBuf::from)
    };
    [
        dir("FLATPAK_CONFIG_DIR", "/etc/flatpak"),
        dir("FLATPAK_DATA_DIR", "/usr/share/flatpak"),
    ]
}

/// Whether a file of the `remotes.d` of one of `dirs` names the remote
/// `name`: a regular file, or a link to one, `<name>.flatpakrepo`, as
/// flatpak reads it. A name that holds a `/` names no file there. A
/// read that fails for any reason but that nothing is there fails the
/// probe: reading it as no file would read a package's remote as made.
async fn shipped(name: &str, dirs: &[PathBuf]) -> Result<bool, FlatpakRemoteStateError> {
    if name.is_empty() || name.contains('/') {
        return Ok(false);
    }
    for dir in dirs {
        let path = remotes_d_file(dir, name);
        match tokio::fs::metadata(&path).await {
            Ok(meta) if meta.is_file() => return Ok(true),
            Ok(_) => {}
            Err(error)
                if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {}
            Err(source) => return Err(FlatpakRemoteStateError::RemotesD { path, source }),
        }
    }
    Ok(false)
}

fn remotes_d_file(dir: &Path, name: &str) -> PathBuf {
    dir.join("remotes.d").join(format!("{name}.flatpakrepo"))
}

/// Whether `url` points at a `.flatpakrepo` metadata file rather than at a
/// raw repo. We strip `?query` and `#fragment` before testing so URLs like
/// `https://example.com/foo.flatpakrepo?v=2` are recognised.
fn declared_url_is_flatpakrepo(url: &str) -> bool {
    let url = url.split_once('#').map_or(url, |(p, _)| p);
    let url = url.split_once('?').map_or(url, |(p, _)| p);
    url.to_ascii_lowercase().ends_with(".flatpakrepo")
}

/// Whether a `flatpak remotes` stderr indicates that the OSTree repo backing
/// this scope hasn't been initialised yet. flatpak surfaces this from
/// libostree as `error: While opening repository <repo>: opening repo:
/// opendir(<repo>): No such file or directory`. The `opening repo: opendir(`
/// substring is distinctive to libostree's open-repo failure path
/// (`ostree_repo_open` -> `glnx_throw_errno_prefix`); libc's ENOENT string
/// is the second half. Both pieces are required so an unrelated ENOENT
/// mentioning the word "opendir" elsewhere in flatpak output cannot be
/// misread as a fresh-install signal.
///
/// Note(cc): pathological stderr containing two unrelated errors - one with
/// `opening repo: opendir(` and another with `No such file or directory` -
/// would yield a false positive. The two pieces only co-occur in
/// libostree's open-repo path in practice, but a strict regex would tighten
/// the contract if this ever fires.
fn is_uninitialized_install_error(stderr: &str) -> bool {
    stderr.contains("opening repo: opendir(") && stderr.contains("No such file or directory")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn present(name: &str, url: &str, user: bool) -> FlatpakRemoteResource {
        FlatpakRemoteResource::Present {
            name: name.into(),
            url: url.into(),
            user,
        }
    }

    fn absent(name: &str, user: bool) -> FlatpakRemoteResource {
        FlatpakRemoteResource::Absent {
            name: name.into(),
            user,
        }
    }

    fn state_present(url: &str) -> FlatpakRemoteState {
        FlatpakRemoteState::Present { url: url.into() }
    }

    #[test]
    fn no_change_when_absent_and_absent() {
        let resource = absent("flathub", false);
        assert!(FlatpakRemote::change(&resource, &FlatpakRemoteState::Absent).is_none());
    }

    #[test]
    fn remove_when_absent_but_present() {
        let resource = absent("flathub", false);
        let change =
            FlatpakRemote::change(&resource, &state_present("https://dl.flathub.org/repo/"))
                .expect("change");
        assert!(matches!(change, FlatpakRemoteChange::Remove { .. }));
    }

    #[test]
    fn add_when_present_but_absent() {
        let resource = present("flathub", "https://dl.flathub.org/repo/", false);
        let change = FlatpakRemote::change(&resource, &FlatpakRemoteState::Absent).expect("change");
        match change {
            FlatpakRemoteChange::Add { name, url, user } => {
                assert_eq!(name, "flathub");
                assert_eq!(url, "https://dl.flathub.org/repo/");
                assert!(!user);
            }
            other => panic!("expected Add, got {other:?}"),
        }
    }

    #[test]
    fn no_change_when_url_matches() {
        let resource = present("flathub", "https://dl.flathub.org/repo/", false);
        assert!(
            FlatpakRemote::change(&resource, &state_present("https://dl.flathub.org/repo/"))
                .is_none()
        );
    }

    #[test]
    fn modify_when_url_differs() {
        let resource = present("flathub", "https://example.com/new-repo/", false);
        let change =
            FlatpakRemote::change(&resource, &state_present("https://dl.flathub.org/repo/"))
                .expect("change");
        assert!(matches!(change, FlatpakRemoteChange::Modify { .. }));
    }

    #[test]
    fn suppress_modify_when_declared_url_is_flatpakrepo() {
        // `.flatpakrepo` URLs always look like drift because flatpak normalises
        // them on first add. Keep `Add` working but never re-emit Modify.
        let resource = present(
            "flathub",
            "https://flathub.org/repo/flathub.flatpakrepo",
            false,
        );
        assert!(
            FlatpakRemote::change(&resource, &state_present("https://dl.flathub.org/repo/"))
                .is_none()
        );
    }

    #[test]
    fn add_still_fires_for_flatpakrepo_when_absent() {
        let resource = present(
            "flathub",
            "https://flathub.org/repo/flathub.flatpakrepo",
            false,
        );
        let change = FlatpakRemote::change(&resource, &FlatpakRemoteState::Absent).expect("change");
        assert!(matches!(change, FlatpakRemoteChange::Add { .. }));
    }

    #[test]
    fn flatpakrepo_detection_handles_query_and_fragment() {
        assert!(declared_url_is_flatpakrepo(
            "https://example.com/foo.flatpakrepo"
        ));
        assert!(declared_url_is_flatpakrepo(
            "https://example.com/foo.flatpakrepo?v=2"
        ));
        assert!(declared_url_is_flatpakrepo(
            "https://example.com/foo.flatpakrepo#section"
        ));
        assert!(declared_url_is_flatpakrepo(
            "https://example.com/FOO.FLATPAKREPO"
        ));
        assert!(!declared_url_is_flatpakrepo("https://example.com/repo/"));
        assert!(!declared_url_is_flatpakrepo("https://example.com/repo"));
    }

    #[test]
    fn parse_remotes_line_splits_on_tab() {
        assert_eq!(
            parse_remotes_line("flathub\thttps://dl.flathub.org/repo/"),
            Some(("flathub", "https://dl.flathub.org/repo/"))
        );
    }

    #[test]
    fn parse_remotes_line_rejects_no_tab() {
        assert!(parse_remotes_line("flathub").is_none());
    }

    #[test]
    fn uninitialized_system_install_error_recognised() {
        let stderr = "error: While opening repository /var/lib/flatpak/repo: opening repo: opendir(/var/lib/flatpak/repo): No such file or directory\n";
        assert!(is_uninitialized_install_error(stderr));
    }

    #[test]
    fn uninitialized_user_install_error_recognised() {
        let stderr = "error: While opening repository /home/alice/.local/share/flatpak/repo: opening repo: opendir(/home/alice/.local/share/flatpak/repo): No such file or directory\n";
        assert!(is_uninitialized_install_error(stderr));
    }

    #[test]
    fn unrelated_error_not_treated_as_uninitialized() {
        assert!(!is_uninitialized_install_error(
            "error: GPG signatures found, but none are in trusted keyring\n"
        ));
        assert!(!is_uninitialized_install_error(""));
        // ENOENT mentioned outside the libostree open-repo path does not
        // count - both halves of the pair must be present.
        assert!(!is_uninitialized_install_error(
            "error: No such file or directory\n"
        ));
        assert!(!is_uninitialized_install_error("opening repo: opendir(\n"));
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    #[test]
    fn a_flatpak_remote_atom_s_key_is_the_remote_s_name_in_its_installation() {
        let present = |user| FlatpakRemoteParams::Present {
            name: "flathub".into(),
            url: "https://flathub.org/repo/flathub.flatpakrepo".into(),
            user,
        };
        let absent = |user| FlatpakRemoteParams::Absent {
            name: "flathub".into(),
            user,
        };
        let system = ["flatpak-remote:flathub"];
        let user = ["flatpak-remote@user:flathub"];
        assert_eq!(written_keys::<FlatpakRemote>(present(None)), system);
        assert_eq!(written_keys::<FlatpakRemote>(absent(Some(false))), system);
        assert_eq!(written_keys::<FlatpakRemote>(present(Some(true))), user);
        assert_eq!(written_keys::<FlatpakRemote>(absent(Some(true))), user);
    }

    #[test]
    fn two_flatpak_remote_atoms_of_one_key_agree_on_one_state_and_one_url() {
        let present = |url: &str| {
            ResourceParams::FlatpakRemote(FlatpakRemoteParams::Present {
                name: "flathub".into(),
                url: url.into(),
                user: None,
            })
        };
        let absent = || {
            ResourceParams::FlatpakRemote(FlatpakRemoteParams::Absent {
                name: "flathub".into(),
                user: None,
            })
        };
        let url = "https://flathub.org/repo/flathub.flatpakrepo";
        let key = "flatpak-remote:flathub";
        assert_eq!(
            agreement(present(url), present(url)),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(present(url), present("https://example.com/repo")),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(present(url), absent()),
            [format!("{key} differs")]
        );
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_flatpak_remote_atom_cannot_be_probed_yet_where_flatpak_is_not_there() {
        cannot_probe_yet_without_its_program(|error| {
            FlatpakRemote::cannot_probe_yet(&error.into())
        })
        .await;
    }

    #[test]
    fn a_flatpak_remote_atom_is_a_plan_error_offline() {
        let params = FlatpakRemoteParams::Absent {
            name: "flathub".into(),
            user: None,
        };
        assert_eq!(
            crate::key::offline_answers::<FlatpakRemote>(params),
            [Offline::PlanError]
        );
    }

    #[test]
    fn a_flatpak_remote_atom_s_fetch_floats_and_one_that_wants_its_remote_gone_fetches_nothing() {
        let present = FlatpakRemoteResource::Present {
            name: "flathub".into(),
            url: "https://dl.flathub.org/repo/flathub.flatpakrepo".into(),
            user: false,
        };
        assert_eq!(FlatpakRemote::fetch(&present), crate::Fetch::Floats);
        for gone in [
            FlatpakRemoteResource::Absent {
                name: "flathub".into(),
                user: false,
            },
            FlatpakRemoteResource::Unmade {
                name: "flathub".into(),
                user: false,
            },
        ] {
            assert_eq!(FlatpakRemote::fetch(&gone), crate::Fetch::Nothing);
        }
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_flatpak_remote_that_is_not_there_reads_as_made_and_one_of_another_url_as_changed() {
        let present = FlatpakRemoteResource::Present {
            name: "flathub".into(),
            url: "https://dl.flathub.org/repo/".into(),
            user: false,
        };
        let first = |state| FlatpakRemote::first(&present, &state);
        assert_eq!(first(FlatpakRemoteState::Absent), First::Thing(Did::Made));
        assert_eq!(
            first(FlatpakRemoteState::Present {
                url: "https://example.org/repo/".into()
            }),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            first(FlatpakRemoteState::Present {
                url: "https://dl.flathub.org/repo/".into()
            }),
            First::Thing(Did::Found)
        );

        // An atom that wants the remote gone is never made.
        let absent = FlatpakRemoteResource::Absent {
            name: "flathub".into(),
            user: false,
        };
        assert_eq!(
            FlatpakRemote::first(
                &absent,
                &FlatpakRemoteState::Present {
                    url: "https://dl.flathub.org/repo/".into()
                }
            ),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            FlatpakRemote::first(&absent, &FlatpakRemoteState::Absent),
            First::Thing(Did::Found)
        );
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::{Did, Resource, ResourceState};

    fn made(key: &AtomKey) -> Made<'_> {
        Made {
            key,
            sudo: false,
            first: First::Thing(Did::Made),
            wrote: None,
            key_file: None,
            added: &[],
        }
    }

    fn unmade(user: bool) -> FlatpakRemoteResource {
        FlatpakRemoteResource::Unmade {
            name: "custom".into(),
            user,
        }
    }

    const URL: &str = "https://example.org/repo/";

    /// A remote lusid made is deleted by the type's own delete, the
    /// operation an item's `state: "absent"` lowers to, in the
    /// installation its key names. The delete is never forced: that is
    /// `remote_delete_args` in `lusid-operation`.
    #[test]
    fn a_dropped_flatpak_remote_lusid_made_lowers_to_the_type_s_own_delete_with_no_force() {
        for user in [false, true] {
            let key = AtomKey::new("flatpak-remote", "custom").in_scope(Scope::of_user(user));
            let Undo::Remove(undo) = FlatpakRemote::undo(&made(&key)) else {
                panic!("a remote lusid made is removed: {key}");
            };
            assert_eq!(undo, unmade(user));
            assert_eq!(FlatpakRemote::key(&undo, &""), key);

            let there = FlatpakRemoteState::Present { url: URL.into() };
            let change = FlatpakRemote::change(&undo, &there).expect("a change");
            assert_eq!(change.kind(), ChangeKind::Removed);
            let absent = FlatpakRemoteResource::Absent {
                name: "custom".into(),
                user,
            };
            let item_s = FlatpakRemote::change(&absent, &there).expect("a change");
            let ops = |change| {
                FlatpakRemote::operations(change)
                    .into_iter()
                    .map(|tree| format!("{tree:?}"))
                    .collect::<Vec<_>>()
            };
            assert_eq!(ops(change.clone()), ops(item_s));
            let [lusid_tree::Tree::Leaf { node, .. }] = &FlatpakRemote::operations(change)[..]
            else {
                panic!("one operation");
            };
            assert!(
                matches!(
                    node,
                    Operation::Flatpak(FlatpakOperation::RemoveRemote { name, user: scope })
                        if name == "custom" && *scope == user
                ),
                "{node:?}"
            );

            // Nothing there is nothing to do, and nothing left.
            for state in [FlatpakRemoteState::Absent, FlatpakRemoteState::Shipped] {
                assert!(FlatpakRemote::change(&undo, &state).is_none(), "{state}");
                assert_eq!(FlatpakRemote::left(&undo, &state), None, "{state}");
            }
        }

        // A remote lusid found or changed has no undo.
        let key = AtomKey::new("flatpak-remote", "custom");
        let found = Made {
            first: First::Thing(Did::Found),
            ..made(&key)
        };
        assert_eq!(FlatpakRemote::undo(&found), Undo::Wait);
    }

    /// A remote an application or a runtime still comes from is not
    /// deleted, since `remote-delete` would refuse it: its removal waits,
    /// with no change and its entry kept, until nothing comes from it.
    /// A system remote a package ships is left as the package's, and its
    /// entry dropped.
    #[test]
    fn a_dropped_flatpak_remote_something_still_comes_from_waits_and_one_a_package_ships_is_left() {
        let undo = unmade(false);
        let in_use = FlatpakRemoteState::InUse {
            url: URL.into(),
            refs: 1,
        };
        assert!(FlatpakRemote::change(&undo, &in_use).is_none());
        assert_eq!(FlatpakRemote::left(&undo, &in_use), None);
        let atom = Resource::FlatpakRemote(undo.clone());
        assert!(atom.waits(&ResourceState::FlatpakRemote(in_use.clone())));

        let shipped = FlatpakRemoteState::ShippedThere { url: URL.into() };
        assert!(FlatpakRemote::change(&undo, &shipped).is_none());
        assert_eq!(FlatpakRemote::left(&undo, &shipped), Some(WhyLeft::Shipped));
        assert!(!atom.waits(&ResourceState::FlatpakRemote(shipped)));

        let there = FlatpakRemoteState::Present { url: URL.into() };
        assert!(!atom.waits(&ResourceState::FlatpakRemote(there)));

        // An item that wants the remote gone never waits: its delete
        // fails where something comes from the remote, as it always has.
        let absent = Resource::FlatpakRemote(FlatpakRemoteResource::Absent {
            name: "custom".into(),
            user: false,
        });
        assert!(!absent.waits(&ResourceState::FlatpakRemote(in_use)));
    }

    /// What comes from a remote is each row of flatpak's listing whose
    /// origin is the remote's name, whole: an application, a runtime and
    /// a runtime's extension, and no row of another remote whose name
    /// the name begins.
    #[test]
    fn what_comes_from_a_remote_is_each_ref_flatpak_lists_with_it_as_origin() {
        let listing = "org.example.App/x86_64/stable\tcustom\n\
                       org.example.Platform/x86_64/1\tcustom\n\
                       org.example.Platform.Locale/x86_64/1\tcustom\n\
                       org.other.App/x86_64/stable\tflathub\n\
                       org.beta.App/x86_64/beta\tcustom-beta\n\
                       \n\
                       a line with no tab\n";
        assert_eq!(
            installed_from(listing, "custom"),
            [
                "org.example.App/x86_64/stable",
                "org.example.Platform/x86_64/1",
                "org.example.Platform.Locale/x86_64/1",
            ]
        );
        assert_eq!(
            installed_from(listing, "flathub"),
            ["org.other.App/x86_64/stable"]
        );
        assert!(installed_from(listing, "gone").is_empty());
        assert!(installed_from("", "custom").is_empty());
    }
}

#[cfg(test)]
mod shipped_tests {
    use super::*;
    use crate::Did;

    /// A system remote a package ships, which `flatpak remotes` does not
    /// list where it cannot set the installation up, reads as changed by the
    /// add that meets it, never as made: lusid did not make it.
    #[test]
    fn a_system_remote_a_package_ships_reads_as_changed_never_made() {
        let present = FlatpakRemoteResource::Present {
            name: "flathub".into(),
            url: "https://dl.flathub.org/repo/flathub.flatpakrepo".into(),
            user: false,
        };
        let shipped = FlatpakRemoteState::Shipped;
        assert!(matches!(
            FlatpakRemote::change(&present, &shipped),
            Some(FlatpakRemoteChange::Add { .. })
        ));
        assert_eq!(
            FlatpakRemote::first(&present, &shipped),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            FlatpakRemote::first(&present, &FlatpakRemoteState::Absent),
            First::Thing(Did::Made)
        );

        // An item that wants it gone finds nothing there to delete.
        let absent = FlatpakRemoteResource::Absent {
            name: "flathub".into(),
            user: false,
        };
        assert!(FlatpakRemote::change(&absent, &shipped).is_none());
        assert_eq!(
            FlatpakRemote::first(&absent, &shipped),
            First::Thing(Did::Found)
        );
    }

    /// A remote is shipped where a regular file, or a link to one, of
    /// either directory's `remotes.d` is named for it, as flatpak reads
    /// them. A directory of the name, a link that leads nowhere, a file
    /// of another name and a name with a `/` are none.
    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_remote_is_shipped_where_a_file_of_a_remotes_d_names_it() {
        let root = tempfile::tempdir().unwrap();
        let config = root.path().join("etc");
        let data = root.path().join("share");
        let dirs = [config.clone(), data.clone()];
        for dir in &dirs {
            tokio::fs::create_dir_all(dir.join("remotes.d"))
                .await
                .unwrap();
        }
        tokio::fs::write(remotes_d_file(&data, "flathub"), "[Flatpak Repo]\n")
            .await
            .unwrap();
        std::os::unix::fs::symlink(
            remotes_d_file(&data, "flathub"),
            remotes_d_file(&config, "linked"),
        )
        .unwrap();
        std::os::unix::fs::symlink(
            root.path().join("nowhere"),
            remotes_d_file(&config, "dangling"),
        )
        .unwrap();
        tokio::fs::create_dir(remotes_d_file(&config, "dir"))
            .await
            .unwrap();

        for (name, is) in [
            ("flathub", true),
            ("linked", true),
            ("dangling", false),
            ("dir", false),
            ("gone", false),
            ("", false),
            ("../share/remotes.d/flathub", false),
        ] {
            assert_eq!(shipped(name, &dirs).await.unwrap(), is, "{name:?}");
        }

        // No `remotes.d`, or no directory at all, ships nothing.
        let missing = [root.path().join("missing")];
        assert!(!shipped("flathub", &missing).await.unwrap());
        let file = root.path().join("file");
        tokio::fs::write(&file, "").await.unwrap();
        assert!(!shipped("flathub", &[file]).await.unwrap());
    }
}
