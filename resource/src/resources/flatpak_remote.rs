use std::fmt::Display;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_operation::{Operation, operations::flatpak::FlatpakOperation};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Scope, Undo,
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
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FlatpakRemoteState {
    Absent,
    Present { url: String },
}

impl Display for FlatpakRemoteState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlatpakRemoteState::Absent => write!(f, "FlatpakRemote::Absent"),
            FlatpakRemoteState::Present { url } => {
                write!(f, "FlatpakRemote::Present(url = {url})")
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum FlatpakRemoteStateError {
    #[error(transparent)]
    Command(#[from] CommandError),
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

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: no remote of the name.
        let nothing_there = matches!(state, FlatpakRemoteState::Absent);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// No undo is built for the type: a remote lusid added stays, and its
    /// entry waits.
    ///
    /// Note(cc): the remove a remote's item already has is not its undo.
    /// The probe cannot see a system remote a package ships before the
    /// installation is set up, so such a remote reads as made, and its
    /// delete would take the package's remote. And `remote-delete` with no
    /// `--force` refuses a remote a runtime still comes from, which an
    /// application's uninstall leaves, so the removal would fail every
    /// apply. Trigger: a reading of made that sees a shipped remote, and a
    /// removal that knows what still comes from the remote.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Wait
    }

    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let (FlatpakRemoteResource::Present { name, user, .. }
        | FlatpakRemoteResource::Absent { name, user }) = resource;
        AtomKey::new(Self::ID, name).in_scope(Scope::of_user(*user))
    }

    type State = FlatpakRemoteState;
    type StateError = FlatpakRemoteStateError;

    /// The probe starts `flatpak`. An installation that is not set up is no
    /// such case: the probe answers `Absent` for it.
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
    /// Either way the probe cannot see a remote a package ships under
    /// `remotes.d` (`/usr/share/flatpak/remotes.d/flathub.flatpakrepo` in
    /// Arch's `flatpak`), which flatpak applies only as it sets the
    /// installation up. So the add the probe leads to is `--if-not-exists`,
    /// a shipped remote keeps the package's URL, which the next apply holds
    /// to the item's as for any remote (never, where the item names a
    /// `.flatpakrepo`), and its first reading is made.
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
        let (name, user) = match resource {
            FlatpakRemoteResource::Present { name, user, .. }
            | FlatpakRemoteResource::Absent { name, user } => (name, *user),
        };

        let mut cmd = Command::new("flatpak");
        cmd.arg(if user { "--user" } else { "--system" })
            .arg("remotes")
            .arg("--columns=name,url");
        let outcome = cmd.outcome().await?;

        if !outcome.status.success() {
            let stderr = String::from_utf8_lossy(&outcome.stderr);
            if is_uninitialized_install_error(&stderr) {
                return Ok(FlatpakRemoteState::Absent);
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
                return Ok(FlatpakRemoteState::Present {
                    url: row_url.to_string(),
                });
            }
        }
        Ok(FlatpakRemoteState::Absent)
    }

    type Change = FlatpakRemoteChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (FlatpakRemoteResource::Absent { .. }, FlatpakRemoteState::Absent) => None,
            (FlatpakRemoteResource::Absent { name, user }, FlatpakRemoteState::Present { .. }) => {
                Some(FlatpakRemoteChange::Remove {
                    name: name.clone(),
                    user: *user,
                })
            }
            (FlatpakRemoteResource::Present { name, url, user }, FlatpakRemoteState::Absent) => {
                Some(FlatpakRemoteChange::Add {
                    name: name.clone(),
                    url: url.clone(),
                    user: *user,
                })
            }
            (
                FlatpakRemoteResource::Present { name, url, user },
                FlatpakRemoteState::Present { url: current_url },
            ) => {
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
    use crate::Did;

    /// A remote lusid added waits: its delete could take a remote a
    /// package shipped, and fails while a runtime comes from it.
    #[test]
    fn a_dropped_flatpak_remote_lusid_made_waits() {
        for key in [
            AtomKey::new("flatpak-remote", "flathub"),
            AtomKey::new("flatpak-remote", "flathub").in_scope(Scope::User),
        ] {
            let undo = FlatpakRemote::undo(&Made {
                key: &key,
                sudo: false,
                first: First::Thing(Did::Made),
                wrote: None,
                added: &[],
            });
            assert_eq!(undo, Undo::Wait, "{key}");
        }
    }
}
