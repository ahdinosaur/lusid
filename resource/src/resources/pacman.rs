use std::fmt::Display;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::pacman::{PacmanOperation, print, printed},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use lusid_system::OsKind;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::debug;

use super::apt::named_by_a_removal;
use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo, UndoReach,
    versions::{PackageManager, Versions, VersionsError, listed as listed_by},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanParams {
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

/// The `state` of an item of a package pacman holds, a `pacman` item's
/// and an `aur` item's: a param of each shape and no shape's pick, since
/// an item names its packages one way or the other whatever its `state`,
/// and most items leave the word out.
pub(crate) const STATE: Param = Param::new(
    "state",
    Kind::String,
    "`\"present\"` to have each package installed, which it is where the word is left out. `\"absent\"` to have each removed, with what needs it. A configuration file that was changed is kept, as `<file>.pacsave`.",
);

/// Whether such an item's `state` asks for its packages to be gone: one
/// of the two words, and nothing else.
pub(crate) fn parse_state(value: Spanned<Value>) -> Result<bool, Spanned<ParseError>> {
    let (value, span) = value.take();
    match value {
        Value::String(word) if word == "present" => Ok(false),
        Value::String(word) if word == "absent" => Ok(true),
        got => Err(Spanned::new(
            ParseError::InvalidValue {
                reason: "a package's `state` is \"present\" or \"absent\"",
                got: QuotedValue::new(got),
            },
            span,
        )),
    }
}

/// The packages such an item names, by `packages` where it is there and
/// by `package` where it is not, and whether its `state` wants them
/// gone.
pub(crate) fn parse_packages(
    fields: &mut StructFields,
) -> Result<(Vec<String>, bool), Spanned<ParseError>> {
    let absent = fields.optional("state", parse_state)?.unwrap_or(false);
    let packages = if fields.has("packages") {
        fields.required_string_list("packages")?
    } else {
        vec![fields.required_string("package")?]
    };
    Ok((packages, absent))
}

impl DeclaredParams for PacmanParams {
    const MEANS: &'static str = "Arch Linux packages, installed with pacman.";

    const SHAPES: &'static [Shape] = &[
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
    ];

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let one = !fields.has("packages");
        let (mut packages, absent) = parse_packages(fields)?;
        Ok(match (absent, one) {
            (true, _) => PacmanParams::Absent { packages },
            (false, true) => PacmanParams::Package {
                package: packages.remove(0),
            },
            (false, false) => PacmanParams::Packages { packages },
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
            PacmanParams::Absent { packages } => {
                write!(
                    f,
                    "Pacman(packages = [{}], state = absent)",
                    packages.join(", ")
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PacmanResource {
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

impl PacmanResource {
    /// The same atom, taking with its package none of those `kept`
    /// says the machine keeps. Only an atom that wants its package gone
    /// takes any.
    pub fn taking_none_of(mut self, kept: impl Fn(&str) -> bool) -> Self {
        if let PacmanResource::Absent { with, .. } = &mut self {
            with.retain(|package| !kept(package));
        }
        self
    }

    /// The package the atom is of.
    pub fn package(&self) -> &str {
        match self {
            PacmanResource::Present { package } | PacmanResource::Absent { package, .. } => package,
        }
    }
}

impl Display for PacmanResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanResource::Present { package } => write!(f, "Pacman({package})"),
            PacmanResource::Absent { package, with } if with.is_empty() => {
                write!(f, "Pacman::Absent({package})")
            }
            PacmanResource::Absent { package, with } => {
                write!(f, "Pacman::Absent({package}, with = [{}])", with.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PacmanState {
    /// The package is not installed. `adds` are the packages pacman
    /// says an install of it would add, the package itself among them,
    /// read for an atom that wants it installed. Empty where pacman
    /// could not say, as before its databases hold the package, and for
    /// an atom that wants the package gone.
    NotInstalled { adds: Vec<String> },

    /// The package is installed, read for an atom that wants it so.
    Installed,

    /// The package is installed, read for an atom that wants it gone:
    /// the removal pacman was read to make ([`Removal`]).
    Removable(Removal),
}

/// The removal of a package pacman holds, as a probe read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    /// The packages lusid asks to have removed: the package, then each
    /// of the atom's `with` that nothing left would need.
    pub packages: Vec<String>,
    /// Every package that removal takes: those, and each package that
    /// requires one of them, which cannot stay without it.
    pub takes: Vec<String>,
}

impl Removal {
    /// Every package the removal takes, each once: those it names, then
    /// those that go with them.
    pub fn every_package(&self) -> impl Iterator<Item = &str> {
        let Removal { packages, takes } = self;
        let more = takes.iter().filter(|taken| !packages.contains(taken));
        packages.iter().chain(more).map(String::as_str)
    }

    /// The one operation that makes the removal: a remove that names
    /// every package it takes, so that pacman takes no other.
    pub(crate) fn operations(&self) -> Vec<CausalityTree<Operation>> {
        vec![CausalityTree::Leaf {
            node: Operation::Pacman(PacmanOperation::Remove {
                packages: self.every_package().map(str::to_owned).collect(),
            }),
            meta: CausalityMeta::default(),
        }]
    }

    /// Read from pacman the removal of `package`, which is installed,
    /// with those of `with` that nothing left would need. Both readings
    /// only print, and change nothing ([`print`]).
    ///
    /// The first, where there is a `with`, prints a removal that also
    /// takes each dependency no other package requires and that was not
    /// installed explicitly. It is only read: of what it prints, the
    /// removal names those `with` holds, so never a package lusid did
    /// not add. The second prints what the removal of those names
    /// takes: each, and every package that requires one.
    pub(crate) async fn read(package: &str, with: &[String]) -> Result<Self, CommandError> {
        let package = package.to_owned();
        let packages = if with.is_empty() {
            vec![package]
        } else {
            let alone = std::slice::from_ref(&package);
            let unneeded = read_print(&["-R", "--cascade", "--recursive"], alone).await?;
            named_by_a_removal(&package, with, &unneeded)
        };
        let takes = read_print(&["-R", "--cascade"], &packages).await?;
        Ok(Removal { packages, takes })
    }
}

/// The removal as a change says it, after the change's name:
/// `(app, lib-a; pacman takes with them: plugin)`.
impl Display for Removal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let named = self.packages.len();
        write!(f, "({}", self.packages.join(", "))?;
        let more: Vec<&str> = self.every_package().skip(named).collect();
        if !more.is_empty() {
            write!(f, "; pacman takes with them: {}", more.join(", "))?;
        }
        write!(f, ")")
    }
}

/// What a `pacman` that only prints names, by [`print`].
async fn read_print(words: &[&str], packages: &[String]) -> Result<Vec<String>, CommandError> {
    let stdout = print(words, packages).run().await?;
    Ok(printed(&String::from_utf8_lossy(&stdout)))
}

impl Display for PacmanState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanState::NotInstalled { .. } => write!(f, "Pacman::NotInstalled"),
            PacmanState::Installed | PacmanState::Removable(_) => write!(f, "Pacman::Installed"),
        }
    }
}

#[derive(Error, Debug)]
pub enum PacmanStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error("failed to determine package status: {output}")]
    ParseStatus { output: String },

    /// A line of pacman's list of packages is not a name and a version.
    #[error("failed to parse a line of pacman's packages: {line:?}")]
    ParseInstalled { line: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanChange {
    Install {
        package: String,
    },

    /// Remove the packages the probe read: what an approval of the
    /// change covers.
    Remove(Removal),
}

impl Display for PacmanChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanChange::Install { package } => write!(f, "Pacman::Install({package})"),
            PacmanChange::Remove(removal) => write!(f, "Pacman::Remove{removal}"),
        }
    }
}

impl PacmanChange {
    /// Every package the change removes. None for an install.
    pub fn takes(&self) -> Vec<&str> {
        match self {
            PacmanChange::Install { .. } => Vec::new(),
            PacmanChange::Remove(removal) => removal.every_package().collect(),
        }
    }
}

impl ResourceChangeTrait for PacmanChange {
    fn kind(&self) -> ChangeKind {
        match self {
            PacmanChange::Install { .. } => ChangeKind::Added,
            PacmanChange::Remove(_) => ChangeKind::Removed,
        }
    }
}

/// Whether pacman's database of this machine holds `package` as
/// installed. A package an AUR helper built is held there too.
pub(crate) async fn is_installed(package: &str) -> Result<bool, PacmanStateError> {
    Command::new("pacman")
        .args(["-Q", package])
        .handle(
            |stdout| {
                let stdout = String::from_utf8_lossy(stdout);
                if stdout.trim().is_empty() {
                    Err(PacmanStateError::ParseStatus {
                        output: stdout.to_string(),
                    })
                } else {
                    Ok(true)
                }
            },
            |stderr| {
                let stderr = String::from_utf8_lossy(stderr);
                if stderr.contains("was not found") {
                    Ok(Some(false))
                } else {
                    Ok(None)
                }
            },
        )
        .await?
}

/// pacman's version list: every package its database holds as installed
/// with its version, a package an AUR helper built among them. `pacman
/// -Q` reads the database and writes nothing.
pub(crate) async fn versions() -> Result<Versions, VersionsError> {
    let mut command = Command::new("pacman");
    command.arg("-Q");
    let failed = |error: CommandError| VersionsError::Pacman(error.into());
    let outcome = command.outcome().await.map_err(failed)?;
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    match listing(outcome.status.success(), &stdout, &stderr) {
        Some(listed) => read_versions(listed),
        None => Err(failed(CommandError::Failure {
            command: command.to_string(),
            stderr: stderr.into_owned(),
        })),
    }
}

/// What `pacman -Q` listed, from how it exited and what it wrote, and
/// `None` where it failed. pacman 7.0.0, run over a database that holds
/// no package, wrote nothing to either stream and exited 1: that is a
/// list of no package, and no failure.
fn listing<'a>(succeeded: bool, stdout: &'a str, stderr: &str) -> Option<&'a str> {
    match (succeeded, stdout.is_empty() && stderr.is_empty()) {
        (true, _) | (false, true) => Some(stdout),
        (false, false) => None,
    }
}

/// Read what `pacman -Q` wrote: a line for each package, its name and
/// its version with a space between.
fn read_versions(listed: &str) -> Result<Versions, VersionsError> {
    let packages = listed
        .lines()
        .map(|line| {
            let fields: Vec<&str> = line.split(' ').collect();
            match fields[..] {
                [package, version] if !package.is_empty() && !version.is_empty() => {
                    Ok((package.to_owned(), version.to_owned()))
                }
                _ => Err(VersionsError::Pacman(PacmanStateError::ParseInstalled {
                    line: line.to_owned(),
                })),
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    listed_by(PackageManager::Pacman, packages)
}

/// The undo of a package pacman holds that lusid installed: its key's
/// package, and beside it the packages the entry says the install
/// added. `None` for a package lusid did not install.
pub(crate) fn undone(made: &Made<'_>) -> Option<(String, Vec<String>)> {
    if !made.first.made() {
        return None;
    }
    let package = made.key.name().to_owned();
    let with = made.added.iter().filter(|added| **added != package);
    Some((package.clone(), with.cloned().collect()))
}

#[derive(Debug, Clone)]
pub struct Pacman;

#[async_trait]
impl ResourceType for Pacman {
    const ID: &'static str = "pacman";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = PacmanParams;
    type Resource = PacmanResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let leaf = |resource| CausalityTree::leaf(CausalityMeta::default(), resource);
        let present = |package| leaf(PacmanResource::Present { package });
        let absent = |package| {
            let with = Vec::new();
            leaf(PacmanResource::Absent { package, with })
        };
        match params {
            PacmanParams::Package { package } => vec![present(package)],
            PacmanParams::Packages { packages } => packages.into_iter().map(present).collect(),
            PacmanParams::Absent { packages } => packages.into_iter().map(absent).collect(),
        }
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// No lock holds a pacman package yet, so an install is never
    /// pinned.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            PacmanResource::Present { .. } => {
                crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
            }
            PacmanResource::Absent { .. } => crate::Fetch::Nothing,
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed.
        let nothing_there = matches!(state, PacmanState::NotInstalled { .. });
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A package lusid installed is removed, by the atom that wants it
    /// gone, with the packages the entry says its install added beside
    /// it. An entry that holds none is of the package alone.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        match undone(made) {
            Some((package, with)) => Undo::Remove(PacmanResource::Absent { package, with }),
            None => Undo::Wait,
        }
    }

    /// `pacman -R` deletes each file the package shipped, and runs its
    /// hooks.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The packages an install of the atom's adds, as its probe read
    /// them.
    fn added(resource: &Self::Resource, state: &Self::State) -> Vec<String> {
        match (resource, state) {
            (PacmanResource::Present { .. }, PacmanState::NotInstalled { adds }) => adds.clone(),
            _ => Vec::new(),
        }
    }

    /// The package, whether the atom wants it there or gone.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, resource.package())
    }

    type State = PacmanState;
    type StateError = PacmanStateError;

    /// The probe starts `pacman`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, PacmanStateError::Command(error) if error.program_not_found())
    }

    /// Whether pacman holds the package as installed, and then what it
    /// says of the change the atom may want, by a print, which changes
    /// nothing ([`print`]).
    ///
    /// For an atom that wants the package installed and finds it is
    /// not: what an install would add. A print that fails says nothing,
    /// and is no failure of the probe: pacman knows no package its
    /// databases do not hold, and the install refreshes them first.
    ///
    /// For an atom that wants the package gone and finds it installed:
    /// the removal ([`Removal::read`]).
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let installed = is_installed(resource.package()).await?;
        match resource {
            PacmanResource::Present { .. } if installed => Ok(PacmanState::Installed),
            PacmanResource::Present { package } => {
                let adds = match read_print(&["-S"], std::slice::from_ref(package)).await {
                    Ok(adds) => adds,
                    Err(error) => {
                        debug!(%package, %error, "[pacman] a printed install said nothing");
                        Vec::new()
                    }
                };
                Ok(PacmanState::NotInstalled { adds })
            }
            PacmanResource::Absent { .. } if !installed => {
                Ok(PacmanState::NotInstalled { adds: Vec::new() })
            }
            PacmanResource::Absent { package, with } => {
                Ok(PacmanState::Removable(Removal::read(package, with).await?))
            }
        }
    }

    type Change = PacmanChange;
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (PacmanResource::Present { .. }, PacmanState::Installed) => None,
            (PacmanResource::Present { package }, PacmanState::NotInstalled { .. }) => {
                Some(PacmanChange::Install {
                    package: package.clone(),
                })
            }
            (PacmanResource::Absent { .. }, PacmanState::NotInstalled { .. }) => None,
            (PacmanResource::Absent { .. }, PacmanState::Removable(removal)) => {
                Some(PacmanChange::Remove(removal.clone()))
            }
            (PacmanResource::Present { .. }, PacmanState::Removable(_))
            | (PacmanResource::Absent { .. }, PacmanState::Installed) => {
                panic!("Unmatched resource and state")
            }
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
            PacmanChange::Remove(removal) => removal.operations(),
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

    /// A pacman atom is its package and whether it is wanted there: two of
    /// one key that want it installed agree, and one that wants it gone
    /// agrees with neither.
    #[test]
    fn two_pacman_atoms_of_one_package_agree_where_both_want_it_installed_and_differ_where_one_wants_it_gone()
     {
        let one = || {
            ResourceParams::Pacman(PacmanParams::Package {
                package: "curl".into(),
            })
        };
        let other = ResourceParams::Pacman(PacmanParams::Packages {
            packages: vec!["git".into(), "curl".into()],
        });
        let gone = ResourceParams::Pacman(PacmanParams::Absent {
            packages: vec!["curl".into()],
        });

        assert_eq!(agreement(one(), other), ["pacman:curl agrees"]);
        assert_eq!(agreement(one(), gone), ["pacman:curl differs"]);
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

    #[test]
    fn a_pacman_atom_s_fetch_is_not_pinned_and_one_that_wants_its_package_gone_fetches_nothing() {
        let present = PacmanResource::Present {
            package: "curl".into(),
        };
        assert_eq!(
            Pacman::fetch(&present),
            crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
        );
        let gone = PacmanResource::Absent {
            package: "curl".into(),
            with: Vec::new(),
        };
        assert_eq!(Pacman::fetch(&gone), crate::Fetch::Nothing);
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_pacman_package_that_is_not_installed_reads_as_made_and_one_installed_as_found() {
        let atom = PacmanResource::Present {
            package: "curl".into(),
        };
        let first = |state| Pacman::first(&atom, &state);
        assert_eq!(
            first(PacmanState::NotInstalled { adds: Vec::new() }),
            First::Thing(Did::Made)
        );
        assert_eq!(first(PacmanState::Installed), First::Thing(Did::Found));

        // An atom that wants the package gone made nothing: it finds the
        // package gone, or changes what was there.
        let gone = PacmanResource::Absent {
            package: "curl".into(),
            with: Vec::new(),
        };
        let removable = PacmanState::Removable(Removal {
            packages: vec!["curl".into()],
            takes: vec!["curl".into()],
        });
        assert_eq!(
            Pacman::first(&gone, &PacmanState::NotInstalled { adds: Vec::new() }),
            First::Thing(Did::Found)
        );
        assert_eq!(Pacman::first(&gone, &removable), First::Thing(Did::Changed));
    }
}

#[cfg(test)]
mod word_tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span, Value};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;
    use crate::key::written_keys;

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn parsed(fields: &[(&str, Value)]) -> Result<PacmanParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        PacmanParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .map_err(Spanned::into_inner)
    }

    fn word(word: &str) -> (&'static str, Value) {
        ("state", Value::String(word.into()))
    }

    fn atoms(params: PacmanParams) -> Vec<PacmanResource> {
        let leaves = Pacman::resources(params).into_iter();
        leaves
            .map(|tree| match tree {
                CausalityTree::Leaf { node, .. } => node,
                CausalityTree::Branch { .. } => panic!("the item gives leaves"),
            })
            .collect()
    }

    /// `state: "absent"` is the word that asks for a package's removal,
    /// for `package` and for each of `packages`. Left out, and as
    /// `"present"`, the item installs. Any other value is refused.
    #[test]
    fn a_pacman_item_s_state_is_present_where_it_is_left_out_and_absent_asks_for_each_package_to_be_gone()
     {
        let app = ("package", Value::String("app".into()));
        let both = (
            "packages",
            Value::List(vec![
                s(Value::String("app".into())),
                s(Value::String("git".into())),
            ]),
        );
        let present = |package: &str| PacmanResource::Present {
            package: package.into(),
        };
        let absent = |package: &str| PacmanResource::Absent {
            package: package.into(),
            with: Vec::new(),
        };

        for left_out_or_present in [vec![app.clone()], vec![app.clone(), word("present")]] {
            let params = parsed(&left_out_or_present).expect("the item parses");
            assert_eq!(params.to_string(), "Pacman(package = app)");
            assert_eq!(atoms(params), [present("app")]);
        }
        let installed = parsed(std::slice::from_ref(&both)).expect("the item parses");
        assert_eq!(atoms(installed), [present("app"), present("git")]);
        let gone = parsed(&[app.clone(), word("absent")]).expect("the item parses");
        assert_eq!(gone.to_string(), "Pacman(packages = [app], state = absent)");
        assert_eq!(atoms(gone), [absent("app")]);
        let gone = parsed(&[both, word("absent")]).expect("the item parses");
        assert_eq!(atoms(gone.clone()), [absent("app"), absent("git")]);
        // The key is the package's, whichever the item wants.
        assert_eq!(written_keys::<Pacman>(gone), ["pacman:app", "pacman:git"]);

        for refused in [word("purged"), ("state", Value::Boolean(false))] {
            let error = parsed(&[app.clone(), refused]).expect_err("refused");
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
    /// package pacman was read to take with them, and no change where
    /// the package is not installed. Its one operation is pacman's
    /// removal, and names every one of them.
    #[test]
    fn a_pacman_item_with_the_word_gives_a_removed_change_where_the_package_is_installed_and_none_where_it_is_not()
     {
        let params = parsed(&[("package", Value::String("app".into())), word("absent")])
            .expect("the item parses");
        let [atom] = &atoms(params)[..] else {
            panic!("one package, one atom");
        };

        assert!(Pacman::change(atom, &PacmanState::NotInstalled { adds: Vec::new() }).is_none());

        let installed = PacmanState::Removable(Removal {
            packages: vec!["app".into()],
            takes: vec!["plugin".into(), "app".into()],
        });
        let change = Pacman::change(atom, &installed).expect("a change");
        assert_eq!(change.kind(), ChangeKind::Removed);
        assert_eq!(
            change.to_string(),
            "Pacman::Remove(app; pacman takes with them: plugin)"
        );
        assert_eq!(change.takes(), ["app", "plugin"]);
        let operations = Pacman::operations(change);
        let [CausalityTree::Leaf { node, .. }] = &operations[..] else {
            panic!("a removal is one operation");
        };
        assert_eq!(node.to_string(), "Pacman::Remove(packages = [app, plugin])");
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn made(key: &AtomKey, did: Did, added: &[String]) -> Undo<PacmanResource> {
        Pacman::undo(&Made {
            key,
            sudo: false,
            first: First::Thing(did),
            wrote: None,
            key_file: None,
            added,
        })
    }

    /// The undo of a package lusid installed is the atom that wants it
    /// gone, with the packages the entry says its install added beside
    /// it. An entry that holds none is of the package alone, and never
    /// of no package. A package lusid found has no undo.
    #[test]
    fn the_undo_of_a_pacman_package_lusid_installed_wants_it_gone_with_what_its_install_added() {
        let key = AtomKey::new("pacman", "app");
        let added = ["lib-a", "app", "lib-shared"].map(str::to_owned);
        let Undo::Remove(undo) = made(&key, Did::Made, &added) else {
            panic!("an installed package has an undo");
        };
        assert_eq!(
            undo,
            PacmanResource::Absent {
                package: "app".into(),
                with: vec!["lib-a".into(), "lib-shared".into()],
            }
        );
        assert_eq!(Pacman::key(&undo, &""), key);
        assert_eq!(
            undo.to_string(),
            "Pacman::Absent(app, with = [lib-a, lib-shared])"
        );
        // It takes none of those the machine keeps.
        let kept = undo.taking_none_of(|package| package == "lib-shared");
        assert_eq!(kept.to_string(), "Pacman::Absent(app, with = [lib-a])");

        let Undo::Remove(alone) = made(&key, Did::Made, &[]) else {
            panic!("an entry that holds no package is of its own package");
        };
        // What an item's word gives: the two are one atom.
        let worded = Pacman::resources(PacmanParams::Absent {
            packages: vec!["app".into()],
        });
        assert!(matches!(&worded[..], [CausalityTree::Leaf { node, .. }] if *node == alone));

        for did in [Did::Found, Did::Changed] {
            assert_eq!(made(&key, did, &added), Undo::Wait);
        }
    }

    /// What the set's entry holds of a package: the packages its
    /// install adds, as the probe read them from pacman. An atom that
    /// finds the package installed, and one that wants it gone, add
    /// none.
    #[test]
    fn a_pacman_atom_s_install_adds_the_packages_its_probe_read() {
        let wanted = PacmanResource::Present {
            package: "app".into(),
        };
        let adds = ["lib-a", "lib-shared", "app"].map(str::to_owned).to_vec();
        let not_installed = PacmanState::NotInstalled { adds: adds.clone() };
        assert_eq!(Pacman::added(&wanted, &not_installed), adds);
        assert!(Pacman::added(&wanted, &PacmanState::Installed).is_empty());
        let gone = PacmanResource::Absent {
            package: "app".into(),
            with: Vec::new(),
        };
        assert!(Pacman::added(&gone, &not_installed).is_empty());
    }
}

#[cfg(test)]
mod removal_tests {
    use super::*;

    /// Of what pacman prints for a remove with `--cascade --recursive`,
    /// a removal names the package and those the entry holds: never a
    /// dependency lusid did not add, and never one of the entry's that
    /// pacman left out, since something left needs it.
    #[test]
    fn a_pacman_removal_names_no_dependency_lusid_did_not_add_and_none_something_left_needs() {
        let with = ["lib-a".to_owned(), "lib-shared".to_owned()];
        let unneeded = printed("app\nlib-a\nlib-by-hand\n");

        assert_eq!(
            named_by_a_removal("app", &with, &unneeded),
            ["app", "lib-a"]
        );
    }
}

#[cfg(test)]
mod versions_tests {
    use super::*;

    /// What `pacman -Q` printed, with pacman 7.0.0 run as a user over a
    /// scratch root whose database holds these four packages, reads as
    /// a version list: each package with its version, an epoch and a
    /// release among it, and a package an AUR helper built as any other.
    #[test]
    fn a_recorded_pacman_list_reads_as_a_version_list_and_a_line_that_is_no_package_and_version_fails_the_reading_by_name()
     {
        let recorded = "acl 2.3.2-1\n\
                        gcc-libs 15.2.1+r22+gc4e96a094636-1\n\
                        paru 2.1.0-1\n\
                        vi 1:070224-6\n";

        let versions = read_versions(recorded).expect("the list reads");

        let held: Vec<(&str, &str)> = versions
            .iter()
            .map(|(package, version)| (package.as_str(), version.as_str()))
            .collect();
        assert_eq!(
            held,
            [
                ("acl", "2.3.2-1"),
                ("gcc-libs", "15.2.1+r22+gc4e96a094636-1"),
                ("paru", "2.1.0-1"),
                ("vi", "1:070224-6"),
            ]
        );

        // Over a database that holds no package that pacman wrote
        // nothing and exited 1, which reads as a list of no package. A
        // failure that says why is one.
        let nothing = listing(false, "", "").expect("a list of no package");
        assert!(read_versions(nothing).expect("it reads").is_empty());
        assert_eq!(listing(true, recorded, ""), Some(recorded));
        assert_eq!(
            listing(false, "", "error: failed to initialize alpm library"),
            None
        );
        assert_eq!(listing(false, recorded, ""), None);

        // A name with no version, a line of three words and pacman's own
        // warning: each fails the reading, by pacman's name and with the
        // line.
        for line in [
            "acl",
            "acl 2.3.2-1 [installed]",
            "warning: database file for 'core' does not exist",
        ] {
            let error =
                read_versions(&format!("vi 1:070224-6\n{line}\n")).expect_err("the reading fails");
            assert_eq!(
                error.to_string(),
                format!(
                    "pacman's list of installed packages could not be read: \
                     failed to parse a line of pacman's packages: {line:?}"
                )
            );
        }
    }
}
