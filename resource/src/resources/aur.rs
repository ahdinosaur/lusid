use std::fmt::Display;

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::CommandError;
use lusid_ctx::Context;
use lusid_operation::{Operation, operations::aur::AurOperation};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::OsKind;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::pacman::{
    PROBING, Pacman, PacmanStateError, Removal, STATE, is_installed, parse_packages, undone,
};
use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo, UndoReach,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AurParams {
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

impl DeclaredParams for AurParams {
    const MEANS: &'static str =
        "Arch User Repository packages, installed with paru, which must be on the machine.";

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
            (true, _) => AurParams::Absent { packages },
            (false, true) => AurParams::Package {
                package: packages.remove(0),
            },
            (false, false) => AurParams::Packages { packages },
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
            AurParams::Absent { packages } => {
                write!(
                    f,
                    "Aur(packages = [{}], state = absent)",
                    packages.join(", ")
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AurResource {
    /// The package is installed.
    Present { package: String },

    /// The package is not installed: an item's `state: "absent"`, and
    /// the undo of a package lusid installed. `with` are the other
    /// packages to take with it where nothing left needs them, as a
    /// pacman atom's are.
    Absent { package: String, with: Vec<String> },
}

impl AurResource {
    /// The same atom, taking with its package none of those `kept`
    /// says the machine keeps.
    pub fn taking_none_of(mut self, kept: impl Fn(&str) -> bool) -> Self {
        if let AurResource::Absent { with, .. } = &mut self {
            with.retain(|package| !kept(package));
        }
        self
    }

    /// The package the atom is of.
    pub fn package(&self) -> &str {
        match self {
            AurResource::Present { package } | AurResource::Absent { package, .. } => package,
        }
    }
}

impl Display for AurResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AurResource::Present { package } => write!(f, "Aur({package})"),
            AurResource::Absent { package, with } if with.is_empty() => {
                write!(f, "Aur::Absent({package})")
            }
            AurResource::Absent { package, with } => {
                write!(f, "Aur::Absent({package}, with = [{}])", with.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AurState {
    NotInstalled,

    /// The package is installed, read for an atom that wants it so.
    Installed,

    /// The package is installed, read for an atom that wants it gone:
    /// the removal pacman was read to make.
    Removable(Removal),
}

impl Display for AurState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AurState::NotInstalled => write!(f, "Aur::NotInstalled"),
            AurState::Installed | AurState::Removable(_) => write!(f, "Aur::Installed"),
        }
    }
}

/// The probe of an aur atom is pacman's, and fails as it does.
#[derive(Error, Debug)]
#[error(transparent)]
pub struct AurStateError(#[from] PacmanStateError);

impl From<CommandError> for AurStateError {
    fn from(error: CommandError) -> Self {
        AurStateError(error.into())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AurChange {
    Install {
        package: String,
    },

    /// Remove the packages the probe read: what an approval of the
    /// change covers.
    Remove(Removal),
}

impl AurChange {
    /// Every package the change removes. None for an install.
    pub fn takes(&self) -> Vec<&str> {
        match self {
            AurChange::Install { .. } => Vec::new(),
            AurChange::Remove(removal) => removal.every_package().collect(),
        }
    }
}

impl Display for AurChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AurChange::Install { package } => write!(f, "Aur::Install({package})"),
            AurChange::Remove(removal) => write!(f, "Aur::Remove{removal}"),
        }
    }
}

impl ResourceChangeTrait for AurChange {
    fn kind(&self) -> ChangeKind {
        match self {
            AurChange::Install { .. } => ChangeKind::Added,
            AurChange::Remove(_) => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Aur;

#[async_trait]
impl ResourceType for Aur {
    const ID: &'static str = "aur";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = AurParams;
    type Resource = AurResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let leaf = |resource| CausalityTree::leaf(CausalityMeta::default(), resource);
        let present = |package| leaf(AurResource::Present { package });
        let absent = |package| {
            let with = Vec::new();
            leaf(AurResource::Absent { package, with })
        };
        match params {
            AurParams::Package { package } => vec![present(package)],
            AurParams::Packages { packages } => packages.into_iter().map(present).collect(),
            AurParams::Absent { packages } => packages.into_iter().map(absent).collect(),
        }
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// No lock holds an AUR package yet, so an install is never pinned.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            AurResource::Present { .. } => {
                crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
            }
            AurResource::Absent { .. } => crate::Fetch::Nothing,
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed.
        let nothing_there = matches!(state, AurState::NotInstalled);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A package lusid installed is removed, by the atom that wants it
    /// gone, as a pacman package is: pacman holds what the helper built.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        match undone(made) {
            Some((package, with)) => Undo::Remove(AurResource::Absent { package, with }),
            None => Undo::Wait,
        }
    }

    /// `pacman -R` deletes each file the package shipped, and runs its
    /// hooks.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The package alone. What the helper installs to build and to run
    /// it is not read: pacman's databases hold no AUR package, so pacman
    /// cannot say, and the helper is not asked. A removal of the package
    /// then takes none of them.
    ///
    /// Note(cc): one reading, of pacman's, serves the two types. A
    /// helper that prints what an install would add gives the entry
    /// those packages here.
    fn added(resource: &Self::Resource, state: &Self::State) -> Vec<String> {
        match (resource, state) {
            (AurResource::Present { package }, AurState::NotInstalled) => vec![package.clone()],
            _ => Vec::new(),
        }
    }

    /// The package, whether the atom wants it there or gone.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, resource.package())
    }

    type State = AurState;
    type StateError = AurStateError;

    /// The probe starts `pacman`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        Pacman::cannot_probe_yet(&error.0)
    }

    /// Whether pacman holds the package as installed, by its own name
    /// ([`is_installed`]): what an AUR helper builds it hands to
    /// pacman, so the helper is not asked. For an atom that wants the
    /// package gone and finds it installed, the removal too, read from
    /// pacman ([`Removal::read`]). One probe is at work at a time, of
    /// this type's and the `pacman` type's together ([`PROBING`]).
    ///
    /// Note(cc): where another installed package only provides the
    /// name, the install is offered with nothing read of what the
    /// helper would do for it, where a `pacman` atom reads pacman's
    /// print. And an undo there reads nothing there, so its entry is
    /// forgotten: an aur entry holds the name alone, so nothing says
    /// which package the helper installed for it. Trigger: a reading of
    /// the helper, as a print of `paru`'s made on an Arch machine.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let _at_work = PROBING.lock().await;
        let installed = is_installed(resource.package()).await?;
        Ok(match (resource, installed) {
            (_, false) => AurState::NotInstalled,
            (AurResource::Present { .. }, true) => AurState::Installed,
            (AurResource::Absent { package, with }, true) => {
                AurState::Removable(Removal::read(package, with).await?)
            }
        })
    }

    type Change = AurChange;
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (AurResource::Present { .. }, AurState::Installed) => None,
            (AurResource::Present { package }, AurState::NotInstalled) => {
                Some(AurChange::Install {
                    package: package.clone(),
                })
            }
            (AurResource::Absent { .. }, AurState::NotInstalled) => None,
            (AurResource::Absent { .. }, AurState::Removable(removal)) => {
                Some(AurChange::Remove(removal.clone()))
            }
            (AurResource::Present { .. }, AurState::Removable(_))
            | (AurResource::Absent { .. }, AurState::Installed) => {
                panic!("Unmatched resource and state")
            }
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
            // pacman's own removal, under `sudo`: the helper builds and
            // installs, and is not needed to remove.
            AurChange::Remove(removal) => removal.operations(),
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

    /// An aur atom is its package and whether it is wanted there: two of
    /// one key that want it installed agree, and one that wants it gone
    /// agrees with neither.
    #[test]
    fn two_aur_atoms_of_one_package_agree_where_both_want_it_installed_and_differ_where_one_wants_it_gone()
     {
        let one = || {
            ResourceParams::Aur(AurParams::Package {
                package: "curl".into(),
            })
        };
        let other = ResourceParams::Aur(AurParams::Packages {
            packages: vec!["git".into(), "curl".into()],
        });
        let gone = ResourceParams::Aur(AurParams::Absent {
            packages: vec!["curl".into()],
        });

        assert_eq!(agreement(one(), other), ["aur:curl agrees"]);
        assert_eq!(agreement(one(), gone), ["aur:curl differs"]);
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

    #[test]
    fn an_aur_atom_s_fetch_is_not_pinned_and_one_that_wants_its_package_gone_fetches_nothing() {
        let present = AurResource::Present {
            package: "paru".into(),
        };
        assert_eq!(
            Aur::fetch(&present),
            crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
        );
        let gone = AurResource::Absent {
            package: "paru".into(),
            with: Vec::new(),
        };
        assert_eq!(Aur::fetch(&gone), crate::Fetch::Nothing);
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn an_aur_package_that_is_not_installed_reads_as_made_and_one_installed_as_found() {
        let atom = AurResource::Present {
            package: "curl".into(),
        };
        let first = |state| Aur::first(&atom, &state);
        assert_eq!(first(AurState::NotInstalled), First::Thing(Did::Made));
        assert_eq!(first(AurState::Installed), First::Thing(Did::Found));

        // An atom that wants the package gone made nothing: it finds the
        // package gone, or changes what was there.
        let gone = AurResource::Absent {
            package: "curl".into(),
            with: Vec::new(),
        };
        let removable = AurState::Removable(Removal {
            packages: vec!["curl".into()],
            takes: vec!["curl".into()],
        });
        assert_eq!(
            Aur::first(&gone, &AurState::NotInstalled),
            First::Thing(Did::Found)
        );
        assert_eq!(Aur::first(&gone, &removable), First::Thing(Did::Changed));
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

    fn parsed(fields: &[(&str, Value)]) -> Result<AurParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        AurParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .map_err(Spanned::into_inner)
    }

    fn word(word: &str) -> (&'static str, Value) {
        ("state", Value::String(word.into()))
    }

    fn atoms(params: AurParams) -> Vec<AurResource> {
        let leaves = Aur::resources(params).into_iter();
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
    fn an_aur_item_s_state_is_present_where_it_is_left_out_and_absent_asks_for_each_package_to_be_gone()
     {
        let app = ("package", Value::String("app".into()));
        let both = (
            "packages",
            Value::List(vec![
                s(Value::String("app".into())),
                s(Value::String("git".into())),
            ]),
        );
        let present = |package: &str| AurResource::Present {
            package: package.into(),
        };
        let absent = |package: &str| AurResource::Absent {
            package: package.into(),
            with: Vec::new(),
        };

        for left_out_or_present in [vec![app.clone()], vec![app.clone(), word("present")]] {
            let params = parsed(&left_out_or_present).expect("the item parses");
            assert_eq!(params.to_string(), "Aur(package = app)");
            assert_eq!(atoms(params), [present("app")]);
        }
        let installed = parsed(std::slice::from_ref(&both)).expect("the item parses");
        assert_eq!(atoms(installed), [present("app"), present("git")]);
        let gone = parsed(&[app.clone(), word("absent")]).expect("the item parses");
        assert_eq!(gone.to_string(), "Aur(packages = [app], state = absent)");
        assert_eq!(atoms(gone), [absent("app")]);
        let gone = parsed(&[both, word("absent")]).expect("the item parses");
        assert_eq!(atoms(gone.clone()), [absent("app"), absent("git")]);
        // The key is the package's, whichever the item wants.
        assert_eq!(written_keys::<Aur>(gone), ["aur:app", "aur:git"]);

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
    fn an_aur_item_with_the_word_gives_a_removed_change_where_the_package_is_installed_and_none_where_it_is_not()
     {
        let params = parsed(&[("package", Value::String("app".into())), word("absent")])
            .expect("the item parses");
        let [atom] = &atoms(params)[..] else {
            panic!("one package, one atom");
        };

        assert!(Aur::change(atom, &AurState::NotInstalled).is_none());

        let installed = AurState::Removable(Removal {
            packages: vec!["app".into()],
            takes: vec!["plugin".into(), "app".into()],
        });
        let change = Aur::change(atom, &installed).expect("a change");
        assert_eq!(change.kind(), ChangeKind::Removed);
        assert_eq!(
            change.to_string(),
            "Aur::Remove(app; pacman takes with them: plugin)"
        );
        assert_eq!(change.takes(), ["app", "plugin"]);
        let operations = Aur::operations(change);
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

    fn made(key: &AtomKey, did: Did, added: &[String]) -> Undo<AurResource> {
        Aur::undo(&Made {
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
    fn the_undo_of_an_aur_package_lusid_installed_wants_it_gone_with_what_its_install_added() {
        let key = AtomKey::new("aur", "app");
        let added = ["lib-a", "app", "lib-shared"].map(str::to_owned);
        let Undo::Remove(undo) = made(&key, Did::Made, &added) else {
            panic!("an installed package has an undo");
        };
        assert_eq!(
            undo,
            AurResource::Absent {
                package: "app".into(),
                with: vec!["lib-a".into(), "lib-shared".into()],
            }
        );
        assert_eq!(Aur::key(&undo, &""), key);
        assert_eq!(
            undo.to_string(),
            "Aur::Absent(app, with = [lib-a, lib-shared])"
        );
        // It takes none of those the machine keeps.
        let kept = undo.taking_none_of(|package| package == "lib-shared");
        assert_eq!(kept.to_string(), "Aur::Absent(app, with = [lib-a])");

        let Undo::Remove(alone) = made(&key, Did::Made, &[]) else {
            panic!("an entry that holds no package is of its own package");
        };
        // What an item's word gives: the two are one atom.
        let worded = Aur::resources(AurParams::Absent {
            packages: vec!["app".into()],
        });
        assert!(matches!(&worded[..], [CausalityTree::Leaf { node, .. }] if *node == alone));

        for did in [Did::Found, Did::Changed] {
            assert_eq!(made(&key, did, &added), Undo::Wait);
        }
    }

    /// What the set's entry holds of an AUR package: the package alone,
    /// since what the helper installs with it is not read. An atom that
    /// finds the package installed, and one that wants it gone, add
    /// none.
    #[test]
    fn an_aur_atom_s_install_adds_the_package_alone() {
        let wanted = AurResource::Present {
            package: "app".into(),
        };
        assert_eq!(Aur::added(&wanted, &AurState::NotInstalled), ["app"]);
        assert!(Aur::added(&wanted, &AurState::Installed).is_empty());
        let gone = AurResource::Absent {
            package: "app".into(),
            with: Vec::new(),
        };
        assert!(Aur::added(&gone, &AurState::NotInstalled).is_empty());
    }
}
