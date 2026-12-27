//! A refresh of Homebrew, as one item of a plan for a Mac.
//!
//! The item names nothing: it is one atom, `brew-refresh:homebrew`,
//! whose change is a `brew update`. That fetches the newest version of
//! Homebrew itself and of each tap beside the package data an upgrade
//! reads, so the atom is named for Homebrew and not for a list.
//! `operation/src/operations/brew.rs` has the command, what Homebrew
//! does beside fetching and what was read of it.
//!
//! It is a change on every run. Nothing says what a refresh would bring
//! without refreshing, and Homebrew does not tell when it was last
//! refreshed, so the probe starts no `brew` and the atom is never as
//! wanted. A preview shows the change and makes none.

use std::fmt::Display;

use async_trait::async_trait;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_operation::{Operation, operations::brew::BrewOperation};
use lusid_params::{DeclaredParams, ParseError, Shape, StructFields};
use lusid_system::OsKind;

use crate::{
    AtomKey, ChangeKind, Fetch, First, Made, NotPinned, Offline, ResourceChangeTrait, ResourceType,
    Undo, UndoReach, versions::Refreshed,
};

/// The params of a `brew-refresh` item: none. The item acts on Homebrew
/// whole: itself, each tap and its package data.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrewRefreshParams {}

impl DeclaredParams for BrewRefreshParams {
    const MEANS: &'static str = "Homebrew on a Mac, refreshed with `brew update` as the run's user: Homebrew itself is brought to its newest version, with each tap and the package data an upgrade reads. It is a change on every run, since Homebrew does not tell when it was last refreshed. It names no package, and Homebrew may migrate one it renamed or moved as it refreshes.";

    const SHAPES: &'static [Shape] = &[Shape::of(&[], &[])];

    fn parse_fields(_fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        Ok(BrewRefreshParams {})
    }
}

impl Display for BrewRefreshParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BrewRefresh")
    }
}

/// The one atom of a `brew-refresh` item: Homebrew is refreshed. It
/// holds nothing, so two of them always agree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrewRefreshResource {}

impl Display for BrewRefreshResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BrewRefresh")
    }
}

/// What the probe knows of Homebrew: how old it and its package data
/// are, which Homebrew does not tell. It holds nothing of what a
/// refresh would bring, and not the version Homebrew is at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BrewRefreshState {
    /// When Homebrew was last refreshed.
    pub refreshed: Refreshed,
}

impl Display for BrewRefreshState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.refreshed {
            Refreshed::CannotTell => write!(
                f,
                "BrewRefresh::CannotTell(Homebrew does not tell when it was last refreshed)"
            ),
            Refreshed::ByTheReading => write!(
                f,
                "BrewRefresh::ByTheReading(this reading refreshed Homebrew itself)"
            ),
        }
    }
}

/// The probe starts no command and reads nothing, so it never fails.
#[derive(Error, Debug)]
pub enum BrewRefreshStateError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum BrewRefreshChange {
    /// Refresh Homebrew: itself, each tap and its package data.
    Refresh,
}

/// The line a preview shows. It names no version: nothing says which
/// Homebrew comes to before the refresh has fetched it. It says that
/// Homebrew may migrate a package, since `brew update` asks nobody, and
/// `docs/reference/resources.md` lists what else a refresh does.
impl Display for BrewRefreshChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let BrewRefreshChange::Refresh = self;
        write!(
            f,
            "BrewRefresh::Refresh(Homebrew itself to its newest version, with each tap and its \
             package data; Homebrew may migrate a package it renamed or moved)"
        )
    }
}

impl ResourceChangeTrait for BrewRefreshChange {
    fn kind(&self) -> ChangeKind {
        ChangeKind::Modified
    }
}

/// What names the atom: Homebrew, which a refresh moves whole. apt's
/// refresh is named for its lists, and Homebrew holds none: `brew
/// update` moves Homebrew's own code and each tap beside its package
/// data.
const NAME: &str = "homebrew";

#[derive(Debug, Clone)]
pub struct BrewRefresh;

#[async_trait]
impl ResourceType for BrewRefresh {
    const ID: &'static str = "brew-refresh";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Macos];

    type Params = BrewRefreshParams;
    type Resource = BrewRefreshResource;

    fn resources(_params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            BrewRefreshResource {},
        )]
    }

    /// As a `brew` atom: `brew` runs on a booted Mac, as a user who is
    /// signed in to it.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// A refresh fetches Homebrew and its package data as they are
    /// served that day, and no lock holds a package of Homebrew's: a
    /// locked machine refuses the item as it refuses a `brew` install
    /// and a `brew-upgrade` item.
    fn fetch(_resource: &Self::Resource) -> Fetch {
        Fetch::NotPinned(NotPinned::PackageOfNoLock)
    }

    /// Homebrew is there before lusid, and every run changes it: the
    /// atom never reads as found, and never as made.
    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        First::thing(Self::change(resource, state).is_none(), false)
    }

    /// Nothing undoes a refresh: Homebrew goes back to no older version
    /// of itself or of its package data, and the atom is never made.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Wait
    }

    /// No removal comes of the type.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// One key for the run's user: a Mac's Homebrew is one.
    fn key(_resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, NAME)
    }

    type State = BrewRefreshState;
    type StateError = BrewRefreshStateError;

    /// The probe has no error to read.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        match *error {}
    }

    /// No `brew` is started, nothing is read off the machine and
    /// nothing is fetched: the one way to learn what a refresh would
    /// bring is to refresh, which is the change. The state says that
    /// Homebrew does not tell how old it is. So a preview of the item
    /// needs no Homebrew, and names no version of it.
    async fn state(
        _ctx: &mut Context,
        _resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        Ok(Self::found())
    }

    type Change = BrewRefreshChange;

    /// A change on every run.
    ///
    /// Note(cc): no age makes it as wanted, since Homebrew gives no
    /// reading of its last refresh as data ([`Refreshed`]). The trigger
    /// for an item that names an age is such a reading, or a decision
    /// on a stamp of lusid's own.
    fn change(_resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match state.refreshed {
            Refreshed::CannotTell | Refreshed::ByTheReading => Some(BrewRefreshChange::Refresh),
        }
    }

    /// One operation of Homebrew's, [`BrewOperation::Refresh`], so a run
    /// takes Homebrew's version list before it and after: a package
    /// Homebrew renamed or installed as it refreshed is in the two.
    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let BrewRefreshChange::Refresh = change;
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Brew(BrewOperation::Refresh),
        )]
    }
}

impl BrewRefresh {
    /// What every probe finds, with no read: the probe's whole answer,
    /// as a plain function, so that a test holds that it starts
    /// nothing.
    fn found() -> BrewRefreshState {
        BrewRefreshState {
            refreshed: Refreshed::CannotTell,
        }
    }
}

#[cfg(test)]
mod tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span, Value};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;
    use crate::key::{agreement, fetch_answers, leaves, offline_answers, written_keys};
    use crate::{Did, PackageManager, Resource, ResourceParams, UnderSudo};

    fn parsed(fields: &[(&str, Value)]) -> Result<BrewRefreshParams, ParseError> {
        let spanned = |value| Spanned::new(value, Span::new(SourceId::empty(), 0, 0));
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), spanned(value.clone()));
        }
        let project = ParamsContext::new("/project", OsKind::Macos);
        BrewRefreshParams::parse_params(spanned(Value::Object(map)), &project)
            .map_err(Spanned::into_inner)
    }

    /// The item takes no param and makes one atom. Its key names
    /// Homebrew, which a refresh moves whole, with no scope and no
    /// aspect.
    #[test]
    fn a_brew_refresh_item_takes_no_param_and_makes_one_atom_of_the_key_brew_refresh_homebrew() {
        let params = parsed(&[]).expect("an item with no param reads");
        assert_eq!(params.to_string(), "BrewRefresh");
        assert_eq!(
            written_keys::<BrewRefresh>(params),
            ["brew-refresh:homebrew"]
        );

        // No age, no tap and no version of Homebrew is named.
        for named in ["older_than", "tap", "version", "force"] {
            let error = parsed(&[(named, Value::String("1d".into()))]).expect_err("refused");
            assert!(
                matches!(&error, ParseError::UnknownField { key, .. } if key == named),
                "{error}"
            );
        }
    }

    /// Two items are one atom: they always agree.
    #[test]
    fn two_brew_refresh_atoms_always_agree() {
        let item = || ResourceParams::BrewRefresh(BrewRefreshParams {});
        assert_eq!(agreement(item(), item()), ["brew-refresh:homebrew agrees"]);
    }

    /// The atom is a change on every run, whatever the Mac holds: its
    /// state says only that Homebrew does not tell how old it is, and
    /// holds no version of it.
    #[test]
    fn a_refresh_of_homebrew_is_a_change_on_every_run() {
        let state = BrewRefresh::found();
        assert_eq!(
            state.to_string(),
            "BrewRefresh::CannotTell(Homebrew does not tell when it was last refreshed)"
        );
        assert_eq!(
            serde_json::to_value(&state).expect("encode"),
            serde_json::json!({ "refreshed": "CannotTell" })
        );
        let atom = BrewRefreshResource {};
        let change = BrewRefresh::change(&atom, &state).expect("a change, always");

        assert_eq!(change.kind(), ChangeKind::Modified);
        assert_eq!(
            change.to_string(),
            "BrewRefresh::Refresh(Homebrew itself to its newest version, with each tap and its \
             package data; Homebrew may migrate a package it renamed or moved)"
        );
        let on_the_wire = crate::ResourceChange::BrewRefresh(change);
        assert_eq!(
            serde_json::to_value(&on_the_wire).expect("encode"),
            serde_json::json!({ "BrewRefresh": "Refresh" })
        );
        // It names no package and no version: an apply held to a change
        // set holds it to being a refresh, and to nothing it brings.
        assert_eq!(on_the_wire.upgrades(), None);
    }

    /// The probe as a run makes it gives its one answer, and cannot
    /// fail: its error has no value.
    #[tokio::test]
    async fn the_probe_of_a_brew_refresh_atom_gives_its_one_answer() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let under = |name: &str| scratch.path().join(name);
        let paths = lusid_ctx::Paths::new(
            under("data"),
            under("cache"),
            under("runtime"),
            under("state"),
        );
        let mut ctx = Context::with_paths(scratch.path(), paths);
        let state = BrewRefresh::state(&mut ctx, &BrewRefreshResource {}).await;
        let Ok(state) = state;
        assert_eq!(state, BrewRefresh::found());
    }

    /// The probe starts no `brew`. The probe's own test is run again in
    /// a process whose `PATH` holds one program, a `brew` that leaves a
    /// mark where it is started: the probe answers there, and the mark
    /// is not made. Started by hand, that `brew` makes it.
    // Rests on `sh`, which a Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_probe_of_a_brew_refresh_atom_starts_no_brew() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::Command;

        let scratch = tempfile::tempdir().expect("a scratch directory");
        let brew = scratch.path().join("brew");
        let mark = scratch.path().join("started");
        let script = format!("#!/bin/sh\n: > '{}'\n", mark.display());
        std::fs::write(&brew, script).expect("the stand-in");
        let runs = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&brew, runs).expect("it may be started");

        let probed = Command::new(std::env::current_exe().expect("this test program"))
            .args(["--exact", PROBE_S_TEST])
            .env("PATH", scratch.path())
            .output()
            .expect("the test program starts again");
        assert!(probed.status.success(), "{probed:?}");
        let said = String::from_utf8_lossy(&probed.stdout);
        assert!(said.contains("1 passed"), "the probe's test ran: {said}");
        assert!(!mark.exists(), "the probe started `brew`");

        let started = Command::new(&brew).status().expect("the stand-in starts");
        assert!(started.success());
        assert!(mark.exists(), "the stand-in leaves its mark");
    }

    /// The test of the probe, as the test program names it.
    // Used by a test that rests on Unix alone.
    #[cfg(unix)]
    const PROBE_S_TEST: &str =
        "resources::brew_refresh::tests::the_probe_of_a_brew_refresh_atom_gives_its_one_answer";

    /// The change lowers to the one refresh of Homebrew's, whose
    /// commands the operation's own tests hold. It is of Homebrew's
    /// family, so a run takes Homebrew's version list around it.
    #[test]
    fn a_refresh_of_homebrew_lowers_to_the_one_refresh_of_homebrew_s_family() {
        let operations = leaves(BrewRefresh::operations(BrewRefreshChange::Refresh));
        let [Operation::Brew(BrewOperation::Refresh)] = &operations[..] else {
            panic!("a refresh is one refresh of Homebrew's: {operations:?}");
        };
        assert_eq!(
            PackageManager::of(&operations[0]),
            Some(PackageManager::Brew)
        );
    }

    /// The atom starts no `sudo`, for its probe or for its change, and
    /// neither does its operation: Homebrew refuses root. So it is the
    /// user's side, and a worker that is root never touches it.
    #[test]
    fn a_brew_refresh_atom_starts_no_sudo_is_the_user_s_side_and_is_never_a_root_worker_s() {
        let atom = BrewRefreshResource {};
        for operation in leaves(BrewRefresh::operations(BrewRefreshChange::Refresh)) {
            assert!(!operation.under_sudo(), "{operation}");
        }
        let atom = Resource::BrewRefresh(atom);
        assert_eq!(
            atom.under_sudo(),
            UnderSudo {
                probe: false,
                change: false
            }
        );
        assert!(atom.never_as_root());
    }

    /// The atom reads as changed on every run, and never as found or as
    /// made. So no removal comes of it: its undo waits, whatever its
    /// entry says.
    #[test]
    fn a_brew_refresh_atom_reads_as_changed_and_never_as_made_and_nothing_undoes_it() {
        let atom = BrewRefreshResource {};
        assert_eq!(
            BrewRefresh::first(&atom, &BrewRefresh::found()),
            First::Thing(Did::Changed)
        );

        let key = BrewRefresh::key(&atom, &"");
        for did in [Did::Made, Did::Changed, Did::Found] {
            let undo = BrewRefresh::undo(&Made {
                key: &key,
                sudo: false,
                first: First::Thing(did),
                wrote: None,
                key_file: None,
                added: &[],
            });
            assert_eq!(undo, Undo::Wait);
        }
    }

    /// On a locked machine the item is refused by name: its fetch is
    /// not pinned, since no lock holds Homebrew or a package of its.
    #[test]
    fn a_brew_refresh_atom_s_fetch_is_not_pinned_since_no_lock_holds_a_package_of_homebrew_s() {
        let answers = fetch_answers::<BrewRefresh>(BrewRefreshParams {});
        assert_eq!(answers, [Fetch::NotPinned(NotPinned::PackageOfNoLock)]);
    }

    #[test]
    fn a_brew_refresh_atom_is_a_plan_error_offline() {
        assert_eq!(
            offline_answers::<BrewRefresh>(BrewRefreshParams {}),
            [Offline::PlanError]
        );
    }
}
