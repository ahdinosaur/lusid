use std::fmt::Display;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_operation::{Operation, operations::aur::AurOperation};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AurParams {
    Package { package: String },
    Packages { packages: Vec<String> },
}

impl DeclaredParams for AurParams {
    const MEANS: &'static str =
        "Arch User Repository packages, installed with paru, which must be on the machine.";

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
            AurParams::Packages {
                packages: fields.required_string_list("packages")?,
            }
        } else {
            AurParams::Package {
                package: fields.required_string("package")?,
            }
        })
    }
}

impl Display for AurParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AurParams::Package { package } => write!(f, "Aur(package = {package})"),
            AurParams::Packages { packages } => {
                write!(f, "Aur(packages = [{}])", packages.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AurResource {
    pub package: String,
}

impl Display for AurResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self { package } = self;
        write!(f, "Aur({package})")
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AurState {
    NotInstalled,
    Installed,
}

impl Display for AurState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AurState::NotInstalled => write!(f, "Aur::NotInstalled"),
            AurState::Installed => write!(f, "Aur::Installed"),
        }
    }
}

#[derive(Error, Debug)]
pub enum AurStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error("failed to determine package status: {output}")]
    ParseStatus { output: String },
}

// TODO(cc): add an `Uninstall` variant - mirror image of the apt resource. A declared
// package cannot currently be retracted.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AurChange {
    Install { package: String },
}

impl Display for AurChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AurChange::Install { package } => write!(f, "Aur::Install({package})"),
        }
    }
}

impl ResourceChangeTrait for AurChange {
    fn kind(&self) -> ChangeKind {
        match self {
            AurChange::Install { .. } => ChangeKind::Added,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Aur;

#[async_trait]
impl ResourceType for Aur {
    const ID: &'static str = "aur";

    type Params = AurParams;
    type Resource = AurResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        match params {
            AurParams::Package { package } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                AurResource { package },
            )],
            AurParams::Packages { packages } => packages
                .into_iter()
                .map(|package| {
                    CausalityTree::leaf(CausalityMeta::default(), AurResource { package })
                })
                .collect(),
        }
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed.
        let nothing_there = matches!(state, AurState::NotInstalled);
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

    type State = AurState;
    type StateError = AurStateError;

    /// The probe starts `pacman`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, AurStateError::Command(error) if error.program_not_found())
    }

    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        // AUR-installed packages register in the local pacman database
        // (the AUR helper builds via makepkg, then hands the resulting
        // package off to pacman -U), so `pacman -Q` is the canonical
        // idempotency probe - no need to invoke the AUR helper just to
        // ask "is this package present?".
        Command::new("pacman")
            .args(["-Q", &resource.package])
            .handle(
                |stdout| {
                    let stdout = String::from_utf8_lossy(stdout);
                    if stdout.trim().is_empty() {
                        Err(AurStateError::ParseStatus {
                            output: stdout.to_string(),
                        })
                    } else {
                        Ok(AurState::Installed)
                    }
                },
                |stderr| {
                    let stderr = String::from_utf8_lossy(stderr);
                    if stderr.contains("was not found") {
                        Ok(Some(AurState::NotInstalled))
                    } else {
                        Ok(None)
                    }
                },
            )
            .await?
    }

    type Change = AurChange;
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match state {
            AurState::Installed => None,
            AurState::NotInstalled => Some(AurChange::Install {
                package: resource.package.clone(),
            }),
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        // Note(cc): unlike `@resource/pacman` we do not emit a system-upgrade
        // step before the install - paru's `-S` already runs `pacman -Sy`
        // internally to refresh the package db before any build, and a
        // sibling `@resource/pacman` resource (if present in the same plan)
        // is responsible for the `-Syu` itself. Emitting one here would
        // just double that work.
        //
        // Note(cc): in plans that mix `@resource/aur` with `@resource/pacman`,
        // the AUR install's epoch is independent of pacman's `-Syu`.
        // Operations within an epoch run serially (see
        // `lusid-apply/src/run.rs`), so there's no `db.lck` contention.
        // But `Operation::merge` chains families in a fixed order
        // (`Apt → AptRepo → Aur → Pacman → …`), which means a shared
        // epoch consistently runs `paru -S` *before* `pacman -Syu` - the
        // wrong way round for ABI safety: an AUR package can end up
        // linked against a library version that `-Syu` then replaces,
        // requiring a rebuild. Operators who care should flip the order
        // via plan-level `requires` / `required_by` (e.g. give the
        // `@resource/pacman` item an `id` and have the `@resource/aur` item
        // require it).
        match change {
            AurChange::Install { package } => vec![CausalityTree::Leaf {
                node: Operation::Aur(AurOperation::Install {
                    packages: vec![package],
                }),
                meta: CausalityMeta::default(),
            }],
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    #[test]
    fn an_aur_atom_s_key_is_its_package() {
        let package = AurParams::Package {
            package: "curl".into(),
        };
        assert_eq!(written_keys::<Aur>(package), ["aur:curl"]);

        let packages = AurParams::Packages {
            packages: vec!["curl".into(), "git".into()],
        };
        assert_eq!(written_keys::<Aur>(packages), ["aur:curl", "aur:git"]);
    }

    /// An aur atom is its package and nothing more, so two of one key are
    /// always equal.
    #[test]
    fn two_aur_atoms_of_one_package_always_agree() {
        let one = ResourceParams::Aur(AurParams::Package {
            package: "curl".into(),
        });
        let other = ResourceParams::Aur(AurParams::Packages {
            packages: vec!["git".into(), "curl".into()],
        });
        assert_eq!(agreement(one, other), ["aur:curl agrees"]);
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn an_aur_atom_cannot_be_probed_yet_where_pacman_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Aur::cannot_probe_yet(&error.into())).await;
    }

    #[test]
    fn an_aur_atom_is_a_plan_error_offline() {
        let params = AurParams::Package {
            package: "paru".into(),
        };
        assert_eq!(
            crate::key::offline_answers::<Aur>(params),
            [Offline::PlanError]
        );
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn an_aur_package_that_is_not_installed_reads_as_made_and_one_installed_as_found() {
        let atom = AurResource {
            package: "curl".into(),
        };
        let first = |state| Aur::first(&atom, &state);
        assert_eq!(first(AurState::NotInstalled), First::Thing(Did::Made));
        assert_eq!(first(AurState::Installed), First::Thing(Did::Found));
    }
}
