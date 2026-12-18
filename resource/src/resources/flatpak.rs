use std::fmt::Display;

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
    UndoReach,
};

/// Default remote name used when a `state: "present"` declaration omits `remote`.
/// `flathub` is by far the dominant flatpak remote; explicit other remotes
/// should be paired with a `@core/flatpak-remote` item in the same plan.
const DEFAULT_REMOTE: &str = "flathub";

/// Plan-level parameters for the `@core/flatpak` resource.
///
/// Tagged by `state: "present" | "absent"`. Apps only - `--app` is passed
/// to flatpak so a runtime ref will surface a clear "no matching app"
/// error instead of half-succeeding.
///
/// TODO(cc): runtime support. Add `kind: "app" | "runtime"` to both
/// variants and switch the `--app` / `--runtime` flag on it; the
/// `flatpak install` / `flatpak uninstall` call shapes stay identical.
///
/// Note(cc): cross-scope dupes. Declaring `org.x` as `--user` when the same
/// app is already installed `--system` (or vice versa) does NOT trigger a
/// re-install - we probe the declared scope only. Operators who want a
/// single-scope guarantee should declare `state: "absent"` for the
/// off-scope copy alongside the desired `state: "present"`.
///
/// Note(cc): refs that ship a EULA (Steam, some proprietary apps) need a
/// one-time interactive token acceptance that survives `-y --noninteractive`.
/// First-apply for those will fail with a clear flatpak error; operators
/// must install once manually, then re-apply will be idempotent.
///
/// Note(cc): bare names without reverse-DNS dotting (`firefox` instead of
/// `org.mozilla.firefox`) confuse `flatpak install` under `-y` (multiple
/// refs match; flatpak errors). We don't validate the shape - flatpak's
/// error message is clear enough.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FlatpakParams {
    Present {
        name: String,
        remote: Option<String>,
        user: Option<bool>,
    },
    Absent {
        name: String,
        user: Option<bool>,
        delete_data: Option<bool>,
    },
}

impl DeclaredParams for FlatpakParams {
    const MEANS: &'static str = "A Flatpak application. Experimental.";

    const SHAPES: &'static [Shape] = {
        const NAME: Param = Param::new(
            "name",
            Kind::String,
            "The application's id, as `org.signal.Signal`.",
        );
        const USER: Param = Param::new(
            "user",
            Kind::Boolean,
            "True for the user's own installation, false for the machine's. False where it is left out.",
        );
        &[
            Shape::when(
                "state",
                "present",
                "The application is installed.",
                &[NAME],
                &[
                    Param::new(
                        "remote",
                        Kind::String,
                        "The remote to install from. `flathub` where it is left out.",
                    ),
                    USER,
                ],
            ),
            Shape::when(
                "state",
                "absent",
                "The application is not installed.",
                &[NAME],
                &[
                    USER,
                    Param::new(
                        "delete_data",
                        Kind::Boolean,
                        "True to delete the application's data too. False where it is left out.",
                    ),
                ],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let state = fields.take_discriminator("state", &["present", "absent"])?;
        Ok(match state {
            "present" => FlatpakParams::Present {
                name: fields.required_string("name")?,
                remote: fields.optional_string("remote")?,
                user: fields.optional_bool("user")?,
            },
            "absent" => FlatpakParams::Absent {
                name: fields.required_string("name")?,
                user: fields.optional_bool("user")?,
                delete_data: fields.optional_bool("delete_data")?,
            },
            _ => unreachable!(),
        })
    }
}

impl Display for FlatpakParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlatpakParams::Present {
                name, remote, user, ..
            } => write!(
                f,
                "Flatpak::Present(name = {name}, remote = {remote:?}, user = {user:?})"
            ),
            FlatpakParams::Absent {
                name,
                user,
                delete_data,
            } => write!(
                f,
                "Flatpak::Absent(name = {name}, user = {user:?}, delete_data = {delete_data:?})"
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FlatpakResource {
    Present {
        name: String,
        remote: String,
        user: bool,
    },
    Absent {
        name: String,
        user: bool,
        delete_data: bool,
    },
}

impl Display for FlatpakResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlatpakResource::Present { name, remote, user } => write!(
                f,
                "Flatpak::Present(name = {name}, remote = {remote}, user = {user})"
            ),
            FlatpakResource::Absent {
                name,
                user,
                delete_data,
            } => write!(
                f,
                "Flatpak::Absent(name = {name}, user = {user}, delete_data = {delete_data})"
            ),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FlatpakState {
    NotInstalled,
    Installed,
}

impl Display for FlatpakState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlatpakState::NotInstalled => write!(f, "Flatpak::NotInstalled"),
            FlatpakState::Installed => write!(f, "Flatpak::Installed"),
        }
    }
}

#[derive(Error, Debug)]
pub enum FlatpakStateError {
    #[error(transparent)]
    Command(#[from] CommandError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FlatpakChange {
    Install {
        name: String,
        remote: String,
        user: bool,
    },
    Uninstall {
        name: String,
        user: bool,
        delete_data: bool,
    },
}

impl Display for FlatpakChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FlatpakChange::Install { name, remote, user } => write!(
                f,
                "Flatpak::Install(name = {name}, remote = {remote}, user = {user})"
            ),
            FlatpakChange::Uninstall {
                name,
                user,
                delete_data,
            } => write!(
                f,
                "Flatpak::Uninstall(name = {name}, user = {user}, delete_data = {delete_data})"
            ),
        }
    }
}

impl ResourceChangeTrait for FlatpakChange {
    fn kind(&self) -> ChangeKind {
        match self {
            FlatpakChange::Install { .. } => ChangeKind::Added,
            FlatpakChange::Uninstall { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Flatpak;

#[async_trait]
impl ResourceType for Flatpak {
    const ID: &'static str = "flatpak";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = FlatpakParams;
    type Resource = FlatpakResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let resource = match params {
            FlatpakParams::Present { name, remote, user } => FlatpakResource::Present {
                name,
                remote: remote.unwrap_or_else(|| DEFAULT_REMOTE.to_string()),
                user: user.unwrap_or(false),
            },
            FlatpakParams::Absent {
                name,
                user,
                delete_data,
            } => FlatpakResource::Absent {
                name,
                user: user.unwrap_or(false),
                delete_data: delete_data.unwrap_or(false),
            },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), resource)]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// An install takes whatever its remote serves, and no lock refuses
    /// it yet.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            FlatpakResource::Present { .. } => crate::Fetch::Floats,
            FlatpakResource::Absent { .. } => crate::Fetch::Nothing,
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the application is not installed.
        let nothing_there = matches!(state, FlatpakState::NotInstalled);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// An application lusid installed is uninstalled, by the atom that
    /// wants it gone, in its own installation. Its data is kept, as an
    /// item that wants it gone keeps it unless it says `delete_data`: a
    /// removal never deletes data lusid did not write.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if !made.first.made() {
            return Undo::Wait;
        }
        Undo::Remove(FlatpakResource::Absent {
            name: made.key.name().to_owned(),
            user: made.key.scope() == Scope::User,
            delete_data: false,
        })
    }

    /// `flatpak uninstall` deletes each file the application shipped.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let (FlatpakResource::Present { name, user, .. }
        | FlatpakResource::Absent { name, user, .. }) = resource;
        AtomKey::new(Self::ID, name).in_scope(Scope::of_user(*user))
    }

    type State = FlatpakState;
    type StateError = FlatpakStateError;

    /// The probe starts `flatpak`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, FlatpakStateError::Command(error) if error.program_not_found())
    }

    /// Probe via `flatpak info [--user|--system] <name>`:
    /// - exit 0: stdout has metadata - package is installed.
    /// - exit non-zero + stderr contains `"not installed"`: package is absent.
    /// - exit non-zero + other stderr: surface as `CommandError::Failure`.
    ///
    /// Note(cc): `flatpak info` has no `--app` filter (unlike `flatpak
    /// install`), so a runtime ref declared in `@core/flatpak` reads as
    /// `Installed` if the runtime happens to be installed. We treat that as
    /// a configuration error to surface at install time - the install op
    /// passes `--app`, so flatpak refuses to install a runtime ref and
    /// emits a clear error.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let (name, user) = match resource {
            FlatpakResource::Present { name, user, .. }
            | FlatpakResource::Absent { name, user, .. } => (name, *user),
        };

        let mut cmd = Command::new("flatpak");
        cmd.arg(if user { "--user" } else { "--system" })
            .arg("info")
            .arg("--")
            .arg(name);
        cmd.handle(
            |_stdout| Ok(FlatpakState::Installed),
            |stderr| {
                let stderr = String::from_utf8_lossy(stderr);
                // flatpak emits e.g. `error: org.x/.../... not installed`
                // on absent refs. Other stderr (daemon errors, malformed
                // names) returns `None` so the outer command failure path
                // surfaces them.
                if stderr.contains("not installed") {
                    Ok(Some(FlatpakState::NotInstalled))
                } else {
                    Ok(None)
                }
            },
        )
        .await?
    }

    type Change = FlatpakChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (FlatpakResource::Absent { .. }, FlatpakState::NotInstalled) => None,

            (
                FlatpakResource::Absent {
                    name,
                    user,
                    delete_data,
                },
                FlatpakState::Installed,
            ) => Some(FlatpakChange::Uninstall {
                name: name.clone(),
                user: *user,
                delete_data: *delete_data,
            }),

            (FlatpakResource::Present { name, remote, user }, FlatpakState::NotInstalled) => {
                Some(FlatpakChange::Install {
                    name: name.clone(),
                    remote: remote.clone(),
                    user: *user,
                })
            }

            (FlatpakResource::Present { .. }, FlatpakState::Installed) => None,
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let op = match change {
            FlatpakChange::Install { name, remote, user } => {
                Operation::Flatpak(FlatpakOperation::Install {
                    remote,
                    names: vec![name],
                    user,
                })
            }
            FlatpakChange::Uninstall {
                name,
                user,
                delete_data,
            } => Operation::Flatpak(FlatpakOperation::Uninstall {
                names: vec![name],
                user,
                delete_data,
            }),
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), op)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn present(name: &str, remote: &str, user: bool) -> FlatpakResource {
        FlatpakResource::Present {
            name: name.into(),
            remote: remote.into(),
            user,
        }
    }

    fn absent(name: &str, user: bool, delete_data: bool) -> FlatpakResource {
        FlatpakResource::Absent {
            name: name.into(),
            user,
            delete_data,
        }
    }

    #[test]
    fn no_change_when_present_and_installed() {
        let resource = present("org.x", "flathub", false);
        assert!(Flatpak::change(&resource, &FlatpakState::Installed).is_none());
    }

    #[test]
    fn install_when_present_and_not_installed() {
        let resource = present("org.x", "flathub", false);
        let change = Flatpak::change(&resource, &FlatpakState::NotInstalled).expect("change");
        match change {
            FlatpakChange::Install { name, remote, user } => {
                assert_eq!(name, "org.x");
                assert_eq!(remote, "flathub");
                assert!(!user);
            }
            other => panic!("expected Install, got {other:?}"),
        }
    }

    #[test]
    fn no_change_when_absent_and_not_installed() {
        let resource = absent("org.x", false, false);
        assert!(Flatpak::change(&resource, &FlatpakState::NotInstalled).is_none());
    }

    #[test]
    fn uninstall_when_absent_and_installed() {
        let resource = absent("org.x", false, true);
        let change = Flatpak::change(&resource, &FlatpakState::Installed).expect("change");
        match change {
            FlatpakChange::Uninstall {
                name,
                user,
                delete_data,
            } => {
                assert_eq!(name, "org.x");
                assert!(!user);
                assert!(delete_data);
            }
            other => panic!("expected Uninstall, got {other:?}"),
        }
    }

    fn leaf_resource(tree: &CausalityTree<FlatpakResource>) -> &FlatpakResource {
        match tree {
            CausalityTree::Leaf { node, .. } => node,
            _ => panic!("expected leaf"),
        }
    }

    #[test]
    fn resources_apply_default_remote_when_absent() {
        let params = FlatpakParams::Present {
            name: "org.x".into(),
            remote: None,
            user: None,
        };
        let trees = Flatpak::resources(params);
        assert_eq!(trees.len(), 1);
        match leaf_resource(&trees[0]) {
            FlatpakResource::Present { remote, user, .. } => {
                assert_eq!(remote, "flathub");
                assert!(!user);
            }
            other => panic!("expected Present, got {other:?}"),
        }
    }

    #[test]
    fn resources_keep_explicit_remote() {
        let params = FlatpakParams::Present {
            name: "org.x".into(),
            remote: Some("flathub-beta".into()),
            user: Some(true),
        };
        let trees = Flatpak::resources(params);
        match leaf_resource(&trees[0]) {
            FlatpakResource::Present { remote, user, .. } => {
                assert_eq!(remote, "flathub-beta");
                assert!(*user);
            }
            other => panic!("expected Present, got {other:?}"),
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    /// The system's installation and the user's are two sets of apps, so
    /// one name in each is two keys.
    #[test]
    fn a_flatpak_atom_s_key_is_the_app_s_name_in_its_installation() {
        let present = |user| FlatpakParams::Present {
            name: "org.signal.Signal".into(),
            remote: None,
            user,
        };
        let absent = |user| FlatpakParams::Absent {
            name: "org.signal.Signal".into(),
            user,
            delete_data: Some(true),
        };
        let system = ["flatpak:org.signal.Signal"];
        let user = ["flatpak@user:org.signal.Signal"];
        assert_eq!(written_keys::<Flatpak>(present(None)), system);
        assert_eq!(written_keys::<Flatpak>(present(Some(false))), system);
        assert_eq!(written_keys::<Flatpak>(absent(None)), system);
        assert_eq!(written_keys::<Flatpak>(present(Some(true))), user);
        assert_eq!(written_keys::<Flatpak>(absent(Some(true))), user);
    }

    #[test]
    fn two_flatpak_atoms_of_one_key_agree_on_one_state_and_one_remote() {
        let present = |remote: Option<&str>| {
            ResourceParams::Flatpak(FlatpakParams::Present {
                name: "org.signal.Signal".into(),
                remote: remote.map(Into::into),
                user: None,
            })
        };
        let absent = |delete_data| {
            ResourceParams::Flatpak(FlatpakParams::Absent {
                name: "org.signal.Signal".into(),
                user: None,
                delete_data,
            })
        };
        let key = "flatpak:org.signal.Signal";
        // A field left out is the default written out.
        assert_eq!(
            agreement(present(None), present(Some(DEFAULT_REMOTE))),
            [format!("{key} agrees")]
        );
        assert_eq!(
            agreement(present(None), present(Some("flathub-beta"))),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(present(None), absent(None)),
            [format!("{key} differs")]
        );
        assert_eq!(
            agreement(absent(None), absent(Some(true))),
            [format!("{key} differs")]
        );
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_flatpak_atom_cannot_be_probed_yet_where_flatpak_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Flatpak::cannot_probe_yet(&error.into()))
            .await;
    }

    #[test]
    fn a_flatpak_atom_is_a_plan_error_offline() {
        let params = FlatpakParams::Absent {
            name: "org.signal.Signal".into(),
            user: None,
            delete_data: None,
        };
        assert_eq!(
            crate::key::offline_answers::<Flatpak>(params),
            [Offline::PlanError]
        );
    }

    #[test]
    fn a_flatpak_atom_s_fetch_floats_and_one_that_wants_its_app_gone_fetches_nothing() {
        let present = FlatpakResource::Present {
            name: "org.signal.Signal".into(),
            remote: "flathub".into(),
            user: false,
        };
        assert_eq!(Flatpak::fetch(&present), crate::Fetch::Floats);
        let gone = FlatpakResource::Absent {
            name: "org.signal.Signal".into(),
            user: false,
            delete_data: false,
        };
        assert_eq!(Flatpak::fetch(&gone), crate::Fetch::Nothing);
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_flatpak_that_is_not_installed_reads_as_made_and_one_wanted_gone_as_changed() {
        let present = FlatpakResource::Present {
            name: "org.gnome.Maps".into(),
            remote: "flathub".into(),
            user: false,
        };
        assert_eq!(
            Flatpak::first(&present, &FlatpakState::NotInstalled),
            First::Thing(Did::Made)
        );
        assert_eq!(
            Flatpak::first(&present, &FlatpakState::Installed),
            First::Thing(Did::Found)
        );

        // An atom that wants the application gone is never made.
        let absent = FlatpakResource::Absent {
            name: "org.gnome.Maps".into(),
            user: false,
            delete_data: false,
        };
        assert_eq!(
            Flatpak::first(&absent, &FlatpakState::Installed),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Flatpak::first(&absent, &FlatpakState::NotInstalled),
            First::Thing(Did::Found)
        );
    }
}

#[cfg(test)]
mod undo_tests {
    use lusid_operation::operations::flatpak::FlatpakOperation;

    use super::*;
    use crate::Did;

    /// An application lusid installed lowers to the type's own uninstall,
    /// in its own installation, and keeps the application's data.
    #[test]
    fn a_dropped_flatpak_lusid_made_lowers_to_the_type_s_uninstall_and_keeps_its_data() {
        for (key, user) in [
            (AtomKey::new("flatpak", "org.gnome.Maps"), false),
            (
                AtomKey::new("flatpak", "org.gnome.Maps").in_scope(Scope::User),
                true,
            ),
        ] {
            let undo_of = |did| {
                Flatpak::undo(&Made {
                    key: &key,
                    sudo: false,
                    first: First::Thing(did),
                    wrote: None,
                    key_file: None,
                    added: &[],
                })
            };
            let Undo::Remove(undo) = undo_of(Did::Made) else {
                panic!("an application lusid installed has an undo");
            };
            assert_eq!(
                undo,
                FlatpakResource::Absent {
                    name: "org.gnome.Maps".into(),
                    user,
                    delete_data: false,
                }
            );
            assert_eq!(Flatpak::key(&undo, &""), key);
            let change =
                Flatpak::change(&undo, &FlatpakState::Installed).expect("an installed one goes");
            let operations = crate::key::leaves(Flatpak::operations(change));
            let [
                Operation::Flatpak(FlatpakOperation::Uninstall {
                    names,
                    user: scope,
                    delete_data,
                }),
            ] = &operations[..]
            else {
                panic!("the undo lowers to one uninstall, got {operations:?}");
            };
            assert_eq!(
                (&names[..], *scope, *delete_data),
                (&["org.gnome.Maps".to_owned()][..], user, false)
            );
            assert!(Flatpak::change(&undo, &FlatpakState::NotInstalled).is_none());
            for did in [Did::Found, Did::Changed] {
                assert_eq!(undo_of(did), Undo::Wait);
            }
        }
    }
}
