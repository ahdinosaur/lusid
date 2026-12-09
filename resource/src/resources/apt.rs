use std::fmt::Display;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_operation::{Operation, operations::apt::AptOperation};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptParams {
    Package { package: String },
    Packages { packages: Vec<String> },
}

impl DeclaredParams for AptParams {
    const MEANS: &'static str = "Debian packages, installed with apt.";

    const SHAPES: &'static [Shape] = &[
        Shape::of(
            &[Param::new(
                "package",
                Kind::String,
                "The package to install.",
            )],
            &[],
        ),
        Shape::of(
            &[Param::new(
                "packages",
                Kind::StringList,
                "The packages to install, each an atom of its own.",
            )],
            &[],
        ),
    ];

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        // Untagged dispatch: `packages` (the more specific list form) wins
        // when present; otherwise we read the singular `package` field.
        Ok(if fields.has("packages") {
            AptParams::Packages {
                packages: fields.required_string_list("packages")?,
            }
        } else {
            AptParams::Package {
                package: fields.required_string("package")?,
            }
        })
    }
}

impl Display for AptParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptParams::Package { package } => write!(f, "Apt(package = {package})"),
            AptParams::Packages { packages } => {
                write!(f, "Apt(packages = [{}])", packages.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AptResource {
    pub package: String,
}

impl Display for AptResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { package } = self;
        write!(f, "Apt({package})")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptState {
    NotInstalled,
    Installed,
}

impl Display for AptState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptState::NotInstalled => write!(f, "Apt::NotInstalled"),
            AptState::Installed => write!(f, "Apt::Installed"),
        }
    }
}

#[derive(Error, Debug)]
pub enum AptStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error("failed to parse status: {status}")]
    ParseStatus { status: String },
}

// TODO(cc): add an `Uninstall` variant. Today a package can be declared but not
// retracted - removing it from the plan leaves it installed on the machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptChange {
    Install { package: String },
}

impl Display for AptChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptChange::Install { package } => write!(f, "Apt::Install({package})"),
        }
    }
}

impl ResourceChangeTrait for AptChange {
    fn kind(&self) -> ChangeKind {
        match self {
            AptChange::Install { .. } => ChangeKind::Added,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Apt;

#[async_trait]
impl ResourceType for Apt {
    const ID: &'static str = "apt";

    type Params = AptParams;
    type Resource = AptResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        match params {
            AptParams::Package { package } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                AptResource { package },
            )],
            AptParams::Packages { packages } => packages
                .into_iter()
                .map(|package| {
                    CausalityTree::leaf(CausalityMeta::default(), AptResource { package })
                })
                .collect(),
        }
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed.
        let nothing_there = matches!(state, AptState::NotInstalled);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// No undo is built for the type: a thing of it that lusid made stays,
    /// and its entry waits.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Wait
    }

    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, &resource.package)
    }

    type State = AptState;
    type StateError = AptStateError;

    /// The probe starts `dpkg-query`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, AptStateError::Command(error) if error.program_not_found())
    }

    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        Command::new("dpkg-query")
            .args(["-W", "-f='${Status}'", &resource.package])
            .handle(
                |stdout| {
                    let stdout = String::from_utf8_lossy(stdout);
                    let status_parts: Vec<_> = stdout.trim_matches('\'').split(" ").collect();
                    let Some(status) = status_parts.get(2) else {
                        return Err(AptStateError::ParseStatus {
                            status: stdout.to_string(),
                        });
                    };
                    match *status {
                        "not-installed" => Ok(AptState::NotInstalled),
                        "unpacked" => Ok(AptState::NotInstalled),
                        "half-installed" => Ok(AptState::NotInstalled),
                        "installed" => Ok(AptState::Installed),
                        "config-files" => Ok(AptState::NotInstalled),
                        _ => Err(AptStateError::ParseStatus {
                            status: stdout.to_string(),
                        }),
                    }
                },
                |stderr| {
                    let stderr = String::from_utf8_lossy(stderr);
                    if stderr.contains("no packages found matching") {
                        Ok(Some(AptState::NotInstalled))
                    } else {
                        Ok(None)
                    }
                },
            )
            .await?
    }

    type Change = AptChange;
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match state {
            AptState::Installed => None,
            AptState::NotInstalled => Some(AptChange::Install {
                package: resource.package.clone(),
            }),
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            AptChange::Install { package } => {
                vec![
                    CausalityTree::Leaf {
                        node: Operation::Apt(AptOperation::Update),
                        meta: CausalityMeta::id("update".into()),
                    },
                    CausalityTree::Leaf {
                        node: Operation::Apt(AptOperation::Install {
                            packages: vec![package],
                        }),
                        meta: CausalityMeta::requires(vec!["update".into()]),
                    },
                ]
            }
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    #[test]
    fn an_apt_atom_s_key_is_its_package() {
        let package = AptParams::Package {
            package: "curl".into(),
        };
        assert_eq!(written_keys::<Apt>(package), ["apt:curl"]);

        let packages = AptParams::Packages {
            packages: vec!["curl".into(), "git".into()],
        };
        assert_eq!(written_keys::<Apt>(packages), ["apt:curl", "apt:git"]);
    }

    /// An apt atom is its package and nothing more, so two of one key are
    /// always equal.
    #[test]
    fn two_apt_atoms_of_one_package_always_agree() {
        let one = ResourceParams::Apt(AptParams::Package {
            package: "curl".into(),
        });
        let other = ResourceParams::Apt(AptParams::Packages {
            packages: vec!["git".into(), "curl".into()],
        });
        assert_eq!(agreement(one, other), ["apt:curl agrees"]);
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn an_apt_atom_cannot_be_probed_yet_where_dpkg_query_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Apt::cannot_probe_yet(&error.into())).await;
    }

    #[test]
    fn an_apt_atom_applies_offline_as_on_a_live_machine() {
        let params = AptParams::Package {
            package: "curl".into(),
        };
        assert_eq!(
            crate::key::offline_answers::<Apt>(params),
            [Offline::AsLive]
        );
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn an_apt_package_that_is_not_installed_reads_as_made_and_one_installed_as_found() {
        let atom = AptResource {
            package: "curl".into(),
        };
        let first = |state| Apt::first(&atom, &state);
        assert_eq!(first(AptState::NotInstalled), First::Thing(Did::Made));
        assert_eq!(first(AptState::Installed), First::Thing(Did::Found));
    }
}
