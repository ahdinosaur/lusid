use std::fmt::Display;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_operation::{Operation, operations::pacman::PacmanOperation};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanParams {
    Package { package: String },
    Packages { packages: Vec<String> },
}

impl DeclaredParams for PacmanParams {
    const MEANS: &'static str = "Arch Linux packages, installed with pacman.";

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
        Ok(if fields.has("packages") {
            PacmanParams::Packages {
                packages: fields.required_string_list("packages")?,
            }
        } else {
            PacmanParams::Package {
                package: fields.required_string("package")?,
            }
        })
    }
}

impl Display for PacmanParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanParams::Package { package } => write!(f, "Pacman(package = {package})"),
            PacmanParams::Packages { packages } => {
                write!(f, "Pacman(packages = [{}])", packages.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PacmanResource {
    pub package: String,
}

impl Display for PacmanResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { package } = self;
        write!(f, "Pacman({package})")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanState {
    NotInstalled,
    Installed,
}

impl Display for PacmanState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanState::NotInstalled => write!(f, "Pacman::NotInstalled"),
            PacmanState::Installed => write!(f, "Pacman::Installed"),
        }
    }
}

#[derive(Error, Debug)]
pub enum PacmanStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error("failed to determine package status: {output}")]
    ParseStatus { output: String },
}

// TODO(cc): add an `Uninstall` variant - mirror image of the apt resource. A declared
// package cannot currently be retracted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanChange {
    Install { package: String },
}

impl Display for PacmanChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanChange::Install { package } => write!(f, "Pacman::Install({package})"),
        }
    }
}

impl ResourceChangeTrait for PacmanChange {
    fn kind(&self) -> ChangeKind {
        match self {
            PacmanChange::Install { .. } => ChangeKind::Added,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Pacman;

#[async_trait]
impl ResourceType for Pacman {
    const ID: &'static str = "pacman";

    type Params = PacmanParams;
    type Resource = PacmanResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        match params {
            PacmanParams::Package { package } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                PacmanResource { package },
            )],
            PacmanParams::Packages { packages } => packages
                .into_iter()
                .map(|package| {
                    CausalityTree::leaf(CausalityMeta::default(), PacmanResource { package })
                })
                .collect(),
        }
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed.
        let nothing_there = matches!(state, PacmanState::NotInstalled);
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

    type State = PacmanState;
    type StateError = PacmanStateError;

    /// The probe starts `pacman`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, PacmanStateError::Command(error) if error.program_not_found())
    }

    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        Command::new("pacman")
            .args(["-Q", &resource.package])
            .handle(
                |stdout| {
                    let stdout = String::from_utf8_lossy(stdout);
                    if stdout.trim().is_empty() {
                        Err(PacmanStateError::ParseStatus {
                            output: stdout.to_string(),
                        })
                    } else {
                        Ok(PacmanState::Installed)
                    }
                },
                |stderr| {
                    let stderr = String::from_utf8_lossy(stderr);
                    if stderr.contains("was not found") {
                        Ok(Some(PacmanState::NotInstalled))
                    } else {
                        Ok(None)
                    }
                },
            )
            .await?
    }

    type Change = PacmanChange;
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match state {
            PacmanState::Installed => None,
            PacmanState::NotInstalled => Some(PacmanChange::Install {
                package: resource.package.clone(),
            }),
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            PacmanChange::Install { package } => {
                vec![
                    CausalityTree::Leaf {
                        node: Operation::Pacman(PacmanOperation::Upgrade),
                        meta: CausalityMeta::id("upgrade".into()),
                    },
                    CausalityTree::Leaf {
                        node: Operation::Pacman(PacmanOperation::Install {
                            packages: vec![package],
                        }),
                        meta: CausalityMeta::requires(vec!["upgrade".into()]),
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
    fn a_pacman_atom_s_key_is_its_package() {
        let package = PacmanParams::Package {
            package: "curl".into(),
        };
        assert_eq!(written_keys::<Pacman>(package), ["pacman:curl"]);

        let packages = PacmanParams::Packages {
            packages: vec!["curl".into(), "git".into()],
        };
        assert_eq!(
            written_keys::<Pacman>(packages),
            ["pacman:curl", "pacman:git"]
        );
    }

    /// A pacman atom is its package and nothing more, so two of one key
    /// are always equal.
    #[test]
    fn two_pacman_atoms_of_one_package_always_agree() {
        let one = ResourceParams::Pacman(PacmanParams::Package {
            package: "curl".into(),
        });
        let other = ResourceParams::Pacman(PacmanParams::Packages {
            packages: vec!["git".into(), "curl".into()],
        });
        assert_eq!(agreement(one, other), ["pacman:curl agrees"]);
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_pacman_atom_cannot_be_probed_yet_where_pacman_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Pacman::cannot_probe_yet(&error.into())).await;
    }

    #[test]
    fn a_pacman_atom_is_a_plan_error_offline() {
        let params = PacmanParams::Package {
            package: "curl".into(),
        };
        assert_eq!(
            crate::key::offline_answers::<Pacman>(params),
            [Offline::PlanError]
        );
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_pacman_package_that_is_not_installed_reads_as_made_and_one_installed_as_found() {
        let atom = PacmanResource {
            package: "curl".into(),
        };
        let first = |state| Pacman::first(&atom, &state);
        assert_eq!(first(PacmanState::NotInstalled), First::Thing(Did::Made));
        assert_eq!(first(PacmanState::Installed), First::Thing(Did::Found));
    }
}
