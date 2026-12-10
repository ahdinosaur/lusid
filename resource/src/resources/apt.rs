use std::fmt::Display;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::apt::{AptOperation, REMOVES_NO_MORE, Simulated, simulation},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

use crate::{AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptParams {
    Package {
        package: String,
    },
    Packages {
        packages: Vec<String>,
    },
    /// An item with `state: "absent"`: each of `packages` is wanted
    /// gone, whichever of `package` and `packages` named it.
    Absent {
        packages: Vec<String>,
    },
}

/// What an item's `state` says where it is left out.
const PRESENT: &str = "present";

/// The word that asks for a package to be removed.
const ABSENT: &str = "absent";

impl DeclaredParams for AptParams {
    const MEANS: &'static str = "Debian packages, installed with apt.";

    const SHAPES: &'static [Shape] = {
        // A param of each shape and no shape's pick: an item names its
        // packages one way or the other whatever its `state`, and most
        // items leave the word out.
        const STATE: Param = Param::new(
            "state",
            Kind::String,
            "`\"present\"` to have each package installed, which it is where the word is left out. `\"absent\"` to have each removed, with what needs it. Its configuration files stay.",
        );
        &[
            Shape::of(
                &[Param::new(
                    "package",
                    Kind::String,
                    "The package to install, or to remove.",
                )],
                &[STATE],
            ),
            Shape::of(
                &[Param::new(
                    "packages",
                    Kind::StringList,
                    "The packages to install, or to remove, each an atom of its own.",
                )],
                &[STATE],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let absent = fields.optional("state", parse_state)?.unwrap_or(false);
        // Untagged dispatch: `packages` (the more specific list form) wins
        // when present; otherwise we read the singular `package` field.
        let packages = if fields.has("packages") {
            fields.required_string_list("packages")?
        } else {
            let package = fields.required_string("package")?;
            return Ok(match absent {
                true => AptParams::Absent {
                    packages: vec![package],
                },
                false => AptParams::Package { package },
            });
        };
        Ok(match absent {
            true => AptParams::Absent { packages },
            false => AptParams::Packages { packages },
        })
    }
}

/// Whether an item's `state` asks for its packages to be gone: one of
/// the two words, and nothing else.
fn parse_state(value: Spanned<Value>) -> Result<bool, Spanned<ParseError>> {
    let (value, span) = value.take();
    match value {
        Value::String(word) if word == PRESENT => Ok(false),
        Value::String(word) if word == ABSENT => Ok(true),
        got => Err(Spanned::new(
            ParseError::InvalidValue {
                reason: "an apt item's `state` is \"present\" or \"absent\"",
                got: QuotedValue::new(got),
            },
            span,
        )),
    }
}

impl Display for AptParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptParams::Package { package } => write!(f, "Apt(package = {package})"),
            AptParams::Packages { packages } => {
                write!(f, "Apt(packages = [{}])", packages.join(", "))
            }
            AptParams::Absent { packages } => {
                write!(
                    f,
                    "Apt(packages = [{}], state = absent)",
                    packages.join(", ")
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AptResource {
    /// The package is installed.
    Present { package: String },

    /// The package is not installed: an item's `state: "absent"`, and
    /// the undo of a package lusid installed.
    ///
    /// `with` are the other packages to take with it where nothing left
    /// needs them: those the install of lusid's added beside it, as a
    /// managed set's entry holds them. An item gives none, since a plan
    /// reads no set.
    Absent { package: String, with: Vec<String> },
}

impl AptResource {
    /// The same atom, taking with its package none of those `kept`
    /// says the machine keeps. Only an atom that wants its package gone
    /// takes any.
    pub fn taking_none_of(mut self, kept: impl Fn(&str) -> bool) -> Self {
        if let AptResource::Absent { with, .. } = &mut self {
            with.retain(|package| !kept(package));
        }
        self
    }

    /// The package the atom is of.
    pub fn package(&self) -> &str {
        match self {
            AptResource::Present { package } | AptResource::Absent { package, .. } => package,
        }
    }
}

impl Display for AptResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptResource::Present { package } => write!(f, "Apt({package})"),
            AptResource::Absent { package, with } if with.is_empty() => {
                write!(f, "Apt::Absent({package})")
            }
            AptResource::Absent { package, with } => {
                write!(f, "Apt::Absent({package}, with = [{}])", with.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AptState {
    /// The package is not installed. `adds` are the packages apt says
    /// an install of it would add, the package itself among them, read
    /// for an atom that wants it installed. Empty where apt could not
    /// say, as before its lists hold the package, and for an atom that
    /// wants the package gone.
    NotInstalled { adds: Vec<String> },

    /// The package is installed, read for an atom that wants it so.
    Installed,

    /// The package is installed, read for an atom that wants it gone.
    /// `packages` are those a removal names: the package, then each of
    /// the atom's `with` that nothing left would need. `takes` is every
    /// package apt says that removal would remove: those, and each
    /// package that needs one of them.
    Removable {
        packages: Vec<String>,
        takes: Vec<String>,
    },
}

impl Display for AptState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptState::NotInstalled { .. } => write!(f, "Apt::NotInstalled"),
            AptState::Installed | AptState::Removable { .. } => write!(f, "Apt::Installed"),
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptChange {
    Install {
        package: String,
    },

    /// Remove `packages` by name, and no package's configuration.
    /// `takes` is every package apt said that would remove, as the
    /// probe's simulation read it: what an approval of the change
    /// covers.
    Remove {
        packages: Vec<String>,
        takes: Vec<String>,
    },
}

impl AptChange {
    /// Every package the change removes: those it names and those apt
    /// takes with them. None for an install.
    pub fn takes(&self) -> impl Iterator<Item = &str> {
        let (packages, takes): (&[String], &[String]) = match self {
            AptChange::Install { .. } => (&[], &[]),
            AptChange::Remove { packages, takes } => (packages, takes),
        };
        let more = takes.iter().filter(|taken| !packages.contains(taken));
        packages.iter().chain(more).map(String::as_str)
    }
}

impl Display for AptChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptChange::Install { package } => write!(f, "Apt::Install({package})"),
            AptChange::Remove { packages, takes } => {
                write!(f, "Apt::Remove({}", packages.join(", "))?;
                let more: Vec<&str> = takes
                    .iter()
                    .filter(|taken| !packages.contains(taken))
                    .map(String::as_str)
                    .collect();
                if !more.is_empty() {
                    write!(f, "; apt takes with them: {}", more.join(", "))?;
                }
                write!(f, ")")
            }
        }
    }
}

impl ResourceChangeTrait for AptChange {
    fn kind(&self) -> ChangeKind {
        match self {
            AptChange::Install { .. } => ChangeKind::Added,
            AptChange::Remove { .. } => ChangeKind::Removed,
        }
    }
}

/// The packages a removal of `package` names: the package, then each of
/// `with` that is among `unneeded`, the packages its package manager
/// says nothing would need once `package` is gone. So a package lusid's
/// install added that something still needs stays, and so does an
/// unused package lusid did not add.
pub(crate) fn named_by_a_removal(
    package: &str,
    with: &[String],
    unneeded: &[String],
) -> Vec<String> {
    let mut named = vec![package.to_owned()];
    for other in with {
        if unneeded.contains(other) && !named.contains(other) {
            named.push(other.clone());
        }
    }
    named
}

/// Whether dpkg holds `package` as installed.
async fn is_installed(package: &str) -> Result<bool, AptStateError> {
    Command::new("dpkg-query")
        .args(["-W", "-f='${Status}'", package])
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
                    "not-installed" => Ok(false),
                    "unpacked" => Ok(false),
                    "half-installed" => Ok(false),
                    "installed" => Ok(true),
                    "config-files" => Ok(false),
                    _ => Err(AptStateError::ParseStatus {
                        status: stdout.to_string(),
                    }),
                }
            },
            |stderr| {
                let stderr = String::from_utf8_lossy(stderr);
                if stderr.contains("no packages found matching") {
                    Ok(Some(false))
                } else {
                    Ok(None)
                }
            },
        )
        .await?
}

/// What a simulated `apt-get` with `args` says it would do.
async fn simulate(args: &[&str]) -> Result<Simulated, CommandError> {
    let stdout = simulation().args(args).run().await?;
    Ok(Simulated::read(&String::from_utf8_lossy(&stdout)))
}

#[derive(Debug, Clone)]
pub struct Apt;

#[async_trait]
impl ResourceType for Apt {
    const ID: &'static str = "apt";

    type Params = AptParams;
    type Resource = AptResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let leaf = |resource| CausalityTree::leaf(CausalityMeta::default(), resource);
        let present = |package| leaf(AptResource::Present { package });
        let absent = |package| {
            let with = Vec::new();
            leaf(AptResource::Absent { package, with })
        };
        match params {
            AptParams::Package { package } => vec![present(package)],
            AptParams::Packages { packages } => packages.into_iter().map(present).collect(),
            AptParams::Absent { packages } => packages.into_iter().map(absent).collect(),
        }
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed.
        let nothing_there = matches!(state, AptState::NotInstalled { .. });
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A package lusid installed is removed, by the atom that wants it
    /// gone, with the packages the entry says its install added beside
    /// it. An entry that holds none, as one written before a set held
    /// them, is of the package alone: the entry says lusid installed
    /// that one, whatever else came with it.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        if !made.first.made() {
            return Undo::Wait;
        }
        let package = made.key.name().to_owned();
        let with = made.added.iter().filter(|added| **added != package);
        Undo::Remove(AptResource::Absent {
            with: with.cloned().collect(),
            package,
        })
    }

    /// The packages an install of the atom's adds, as its probe read
    /// them.
    fn added(resource: &Self::Resource, state: &Self::State) -> Vec<String> {
        match (resource, state) {
            (AptResource::Present { .. }, AptState::NotInstalled { adds }) => adds.clone(),
            _ => Vec::new(),
        }
    }

    /// The package, whether the atom wants it there or gone.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, resource.package())
    }

    type State = AptState;
    type StateError = AptStateError;

    /// The probe starts `dpkg-query`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, AptStateError::Command(error) if error.program_not_found())
    }

    /// Whether dpkg holds the package as installed, and then what apt
    /// says of the change the atom may want, by a simulation, which
    /// writes nothing ([`simulation`]).
    ///
    /// For an atom that wants the package installed and finds it is
    /// not: what an install would add. A simulation that fails says
    /// nothing, and is no failure of the probe: apt knows no package
    /// its lists do not hold, and the install runs `apt-get update`
    /// first.
    ///
    /// For an atom that wants the package gone and finds it installed:
    /// which of `with` nothing would need, read from a simulated
    /// removal that takes every unused package, and then what the
    /// removal lusid would run takes, read from a simulation of that
    /// command. The first is only read: the removal itself names each
    /// package, and never asks apt to take what is unused.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let installed = is_installed(resource.package()).await?;
        match resource {
            AptResource::Present { .. } if installed => Ok(AptState::Installed),
            AptResource::Present { package } => {
                let adds = match simulate(&["install", package]).await {
                    Ok(simulated) => simulated.installs,
                    Err(error) => {
                        debug!(%package, %error, "[apt] a simulated install said nothing");
                        Vec::new()
                    }
                };
                Ok(AptState::NotInstalled { adds })
            }
            AptResource::Absent { .. } if !installed => {
                Ok(AptState::NotInstalled { adds: Vec::new() })
            }
            AptResource::Absent { package, with } => {
                let packages = if with.is_empty() {
                    vec![package.clone()]
                } else {
                    let unneeded = simulate(&["--auto-remove", "--no-purge", "remove", package])
                        .await?
                        .removes;
                    named_by_a_removal(package, with, &unneeded)
                };
                let mut args: Vec<&str> = REMOVES_NO_MORE.to_vec();
                args.push("remove");
                args.extend(packages.iter().map(String::as_str));
                let takes = simulate(&args).await?.removes;
                Ok(AptState::Removable { packages, takes })
            }
        }
    }

    type Change = AptChange;
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (AptResource::Present { .. }, AptState::Installed) => None,
            (AptResource::Present { package }, AptState::NotInstalled { .. }) => {
                Some(AptChange::Install {
                    package: package.clone(),
                })
            }
            (AptResource::Absent { .. }, AptState::NotInstalled { .. }) => None,
            (AptResource::Absent { .. }, AptState::Removable { packages, takes }) => {
                Some(AptChange::Remove {
                    packages: packages.clone(),
                    takes: takes.clone(),
                })
            }
            (AptResource::Present { .. }, AptState::Removable { .. })
            | (AptResource::Absent { .. }, AptState::Installed) => {
                panic!("Unmatched resource and state")
            }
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
            // The command names `packages`, and apt takes the rest of
            // `takes` itself. The operation holds what apt does then to
            // `takes`, which is what was approved.
            AptChange::Remove { packages, takes } => {
                vec![CausalityTree::Leaf {
                    node: Operation::Apt(AptOperation::Remove { packages, takes }),
                    meta: CausalityMeta::default(),
                }]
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
        let atom = AptResource::Present {
            package: "curl".into(),
        };
        let first = |state| Apt::first(&atom, &state);
        let not_installed = || AptState::NotInstalled { adds: Vec::new() };
        assert_eq!(first(not_installed()), First::Thing(Did::Made));
        assert_eq!(first(AptState::Installed), First::Thing(Did::Found));

        // An atom that wants the package gone made nothing: it finds the
        // package gone, or changes what was there.
        let gone = AptResource::Absent {
            package: "curl".into(),
            with: Vec::new(),
        };
        let removable = AptState::Removable {
            packages: vec!["curl".into()],
            takes: vec!["curl".into()],
        };
        assert_eq!(
            Apt::first(&gone, &not_installed()),
            First::Thing(Did::Found)
        );
        assert_eq!(Apt::first(&gone, &removable), First::Thing(Did::Changed));
    }
}

#[cfg(test)]
mod word_tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;
    use crate::key::written_keys;

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn item(fields: &[(&str, Value)]) -> Spanned<Value> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        s(Value::Object(map))
    }

    fn parsed(fields: &[(&str, Value)]) -> Result<AptParams, ParseError> {
        AptParams::parse_params(item(fields), &ParamsContext::new("/project"))
            .map_err(Spanned::into_inner)
    }

    fn word(word: &str) -> (&'static str, Value) {
        ("state", Value::String(word.into()))
    }

    fn atoms(params: AptParams) -> Vec<AptResource> {
        let leaves = Apt::resources(params).into_iter();
        leaves
            .map(|tree| match tree {
                CausalityTree::Leaf { node, .. } => node,
                CausalityTree::Branch { .. } => panic!("an apt item gives leaves"),
            })
            .collect()
    }

    /// `state: "absent"` is the word that asks for a package's removal,
    /// for `package` and for each of `packages`. Left out, and as
    /// `"present"`, the item installs. Any other value is refused.
    #[test]
    fn an_apt_item_s_state_is_present_where_it_is_left_out_and_absent_asks_for_each_package_to_be_gone()
     {
        let curl = ("package", Value::String("curl".into()));
        let both = (
            "packages",
            Value::List(vec![
                s(Value::String("curl".into())),
                s(Value::String("git".into())),
            ]),
        );
        let present = |package: &str| AptResource::Present {
            package: package.into(),
        };
        let absent = |package: &str| AptResource::Absent {
            package: package.into(),
            with: Vec::new(),
        };

        for left_out_or_present in [vec![curl.clone()], vec![curl.clone(), word("present")]] {
            let params = parsed(&left_out_or_present).expect("the item parses");
            assert_eq!(atoms(params), [present("curl")]);
        }
        let gone = parsed(&[curl.clone(), word("absent")]).expect("the item parses");
        assert_eq!(gone.to_string(), "Apt(packages = [curl], state = absent)");
        assert_eq!(atoms(gone), [absent("curl")]);
        let gone = parsed(&[both, word("absent")]).expect("the item parses");
        assert_eq!(atoms(gone.clone()), [absent("curl"), absent("git")]);
        // The key is the package's, whichever the item wants.
        assert_eq!(written_keys::<Apt>(gone), ["apt:curl", "apt:git"]);

        for refused in [word("purged"), ("state", Value::Boolean(false))] {
            let error = parsed(&[curl.clone(), refused]).expect_err("refused");
            let ParseError::Field { key, error } = error else {
                panic!("the error is the field's: {error}");
            };
            assert_eq!(key, "state");
            assert!(
                matches!(error.inner(), ParseError::InvalidValue { .. }),
                "{error}"
            );
        }
    }

    /// The word's atom gives a `removed` change where the package is
    /// installed, which holds the packages the removal names and every
    /// package apt said it takes, and no change where the package is not
    /// installed. Its one operation removes the packages it names.
    #[test]
    fn an_apt_item_with_the_word_gives_a_removed_change_where_the_package_is_installed_and_none_where_it_is_not()
     {
        let params = parsed(&[("package", Value::String("app".into())), word("absent")])
            .expect("the item parses");
        let [atom] = &atoms(params)[..] else {
            panic!("one package, one atom");
        };

        let not_installed = AptState::NotInstalled { adds: Vec::new() };
        assert!(Apt::change(atom, &not_installed).is_none());

        let installed = AptState::Removable {
            packages: vec!["app".into()],
            takes: vec!["plugin".into(), "app".into()],
        };
        let change = Apt::change(atom, &installed).expect("a change");
        assert_eq!(change.kind(), ChangeKind::Removed);
        assert_eq!(
            change.to_string(),
            "Apt::Remove(app; apt takes with them: plugin)"
        );
        assert_eq!(change.takes().collect::<Vec<_>>(), ["app", "plugin"]);
        let operations = Apt::operations(change);
        let [CausalityTree::Leaf { node, .. }] = &operations[..] else {
            panic!("a removal is one operation");
        };
        assert_eq!(node.to_string(), "Apt::Remove(packages = [app])");
    }

    /// An atom that wants the package installed still installs it, and
    /// an install takes nothing.
    #[test]
    fn an_apt_atom_that_wants_its_package_installed_installs_it_and_takes_nothing() {
        let atom = AptResource::Present {
            package: "app".into(),
        };
        let state = AptState::NotInstalled {
            adds: vec!["lib-a".into(), "app".into()],
        };
        let change = Apt::change(&atom, &state).expect("a change");
        assert_eq!(change.kind(), ChangeKind::Added);
        assert_eq!(change.takes().count(), 0);
        assert!(Apt::change(&atom, &AptState::Installed).is_none());
    }
}

#[cfg(test)]
mod simulation_tests {
    use super::*;

    /// A removal names the package and those of the entry's that nothing
    /// would need, in the entry's order: never one something still
    /// needs, and never an unused package the entry does not hold.
    #[test]
    fn a_removal_names_the_package_and_those_its_install_added_that_nothing_left_needs() {
        let with = ["lib-a".to_owned(), "lib-shared".to_owned()];
        let unneeded = ["plugin", "app", "lib-a", "lib-old"].map(str::to_owned);
        assert_eq!(
            named_by_a_removal("app", &with, &unneeded),
            ["app", "lib-a"]
        );
        assert_eq!(named_by_a_removal("app", &with, &[]), ["app"]);
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn made(key: &AtomKey, did: Did, added: &[String]) -> Undo<AptResource> {
        Apt::undo(&Made {
            key,
            sudo: false,
            first: First::Thing(did),
            wrote: None,
            added,
        })
    }

    /// The undo of a package lusid installed is the atom that wants it
    /// gone, with the packages the entry says its install added beside
    /// it. An entry that holds none is of the package alone, and never
    /// of no package. A package lusid found has no undo.
    #[test]
    fn the_undo_of_a_package_lusid_installed_wants_it_gone_with_what_its_install_added() {
        let key = AtomKey::new("apt", "app");
        let added = ["lib-a", "app", "lib-shared"].map(str::to_owned);
        let Undo::Remove(undo) = made(&key, Did::Made, &added) else {
            panic!("an installed package has an undo");
        };
        assert_eq!(
            undo,
            AptResource::Absent {
                package: "app".into(),
                with: vec!["lib-a".into(), "lib-shared".into()],
            }
        );
        assert_eq!(Apt::key(&undo, &""), key);
        assert_eq!(
            undo.to_string(),
            "Apt::Absent(app, with = [lib-a, lib-shared])"
        );

        let Undo::Remove(alone) = made(&key, Did::Made, &[]) else {
            panic!("an entry that holds no package is of its own package");
        };
        assert_eq!(
            alone,
            AptResource::Absent {
                package: "app".into(),
                with: Vec::new(),
            }
        );
        // What an item's word gives: the two are one atom.
        let worded = Apt::resources(AptParams::Absent {
            packages: vec!["app".into()],
        });
        assert!(matches!(&worded[..], [CausalityTree::Leaf { node, .. }] if *node == alone));

        for did in [Did::Found, Did::Changed] {
            assert_eq!(made(&key, did, &added), Undo::Wait);
        }
    }

    /// The change of the undo removes the packages its probe named and
    /// no other, and holds every package apt said that takes.
    #[test]
    fn the_undo_s_change_removes_the_packages_its_probe_named() {
        let undo = AptResource::Absent {
            package: "app".into(),
            with: vec!["lib-a".into(), "lib-shared".into()],
        };
        let state = AptState::Removable {
            packages: vec!["app".into(), "lib-a".into()],
            takes: vec!["app".into(), "lib-a".into()],
        };
        let change = Apt::change(&undo, &state).expect("a change");
        assert_eq!(change.to_string(), "Apt::Remove(app, lib-a)");
        let operations = Apt::operations(change);
        let [CausalityTree::Leaf { node, .. }] = &operations[..] else {
            panic!("a removal is one operation");
        };
        assert_eq!(node.to_string(), "Apt::Remove(packages = [app, lib-a])");
    }
}
