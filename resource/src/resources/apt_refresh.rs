//! A refresh of apt's lists, as one item of a plan.
//!
//! The item names nothing: it is one atom, `apt-refresh:lists`, whose
//! change is an `apt-get update` that fails where a fetch from a source
//! failed. It installs and upgrades no package.
//!
//! It is a change on every run. Nothing says what a refresh would bring
//! without refreshing, and apt does not tell when its lists were last
//! refreshed, so the probe reads nothing and the atom is never as
//! wanted. A preview shows the change and makes none.

use std::fmt::Display;

use async_trait::async_trait;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_operation::{Operation, operations::apt::AptOperation};
use lusid_params::{DeclaredParams, ParseError, Shape, StructFields};
use lusid_system::OsKind;

use crate::{
    AtomKey, ChangeKind, Fetch, First, Made, NotPinned, Offline, ResourceChangeTrait, ResourceType,
    Undo, UndoReach, versions::Refreshed,
};

/// The params of an `apt-refresh` item: none. The item acts on every
/// list apt holds.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AptRefreshParams {}

impl DeclaredParams for AptRefreshParams {
    const MEANS: &'static str = "apt's lists, read again from its sources with `apt-get update`. It is a change on every run, since apt does not tell when its lists were last refreshed. It installs and upgrades no package.";

    const SHAPES: &'static [Shape] = &[Shape::of(&[], &[])];

    fn parse_fields(_fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        Ok(AptRefreshParams {})
    }
}

impl Display for AptRefreshParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AptRefresh")
    }
}

/// The one atom of an `apt-refresh` item: apt's lists are read again
/// from its sources. It holds nothing, so two of them always agree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AptRefreshResource {}

impl Display for AptRefreshResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AptRefresh")
    }
}

/// What the probe knows of apt's lists: how old they are, which apt does
/// not tell. It holds nothing of what a refresh would bring.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AptRefreshState {
    /// When the lists were last refreshed.
    pub refreshed: Refreshed,
}

impl Display for AptRefreshState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.refreshed {
            Refreshed::CannotTell => write!(
                f,
                "AptRefresh::CannotTell(apt does not tell when its lists were last refreshed)"
            ),
            Refreshed::ByTheReading => write!(
                f,
                "AptRefresh::ByTheReading(this reading refreshed apt's lists itself)"
            ),
        }
    }
}

/// The probe reads nothing, so it never fails.
#[derive(Error, Debug)]
pub enum AptRefreshStateError {}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptRefreshChange {
    /// Read apt's lists again from its sources.
    Refresh,
}

impl Display for AptRefreshChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let AptRefreshChange::Refresh = self;
        write!(f, "AptRefresh::Refresh")
    }
}

impl ResourceChangeTrait for AptRefreshChange {
    fn kind(&self) -> ChangeKind {
        ChangeKind::Modified
    }
}

/// What names the atom: every list apt holds.
const NAME: &str = "lists";

#[derive(Debug, Clone)]
pub struct AptRefresh;

#[async_trait]
impl ResourceType for AptRefresh {
    const ID: &'static str = "apt-refresh";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = AptRefreshParams;
    type Resource = AptRefreshResource;

    fn resources(_params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            AptRefreshResource {},
        )]
    }

    /// As an apt install's own update: apt reads and writes a root's own
    /// files.
    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    /// A refresh fetches the lists as apt's sources hold them now, which
    /// no lock holds. A locked machine's install reads the lists again
    /// itself, in its download.
    fn fetch(_resource: &Self::Resource) -> Fetch {
        Fetch::NotPinned(NotPinned::Refresh)
    }

    /// The lists are apt's own, there before lusid, and every run
    /// changes them: the atom never reads as found, and never as made.
    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        First::thing(Self::change(resource, state).is_none(), false)
    }

    /// Nothing undoes a refresh: the lists apt held before are gone, and
    /// the atom is never made.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Wait
    }

    /// No removal comes of the type.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// One key for the machine: apt holds one set of lists.
    fn key(_resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, NAME)
    }

    type State = AptRefreshState;
    type StateError = AptRefreshStateError;

    /// The probe has no error to read.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        match *error {}
    }

    /// Nothing is read off the machine and nothing is fetched: the one
    /// way to learn what a refresh would bring is to refresh, which is
    /// the change. The state says that apt does not tell how old its
    /// lists are.
    async fn state(
        _ctx: &mut Context,
        _resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        Ok(AptRefreshState {
            refreshed: Refreshed::CannotTell,
        })
    }

    type Change = AptRefreshChange;

    /// A change on every run.
    ///
    /// Note(cc): no age makes it as wanted, since apt gives no reading
    /// of its last refresh ([`Refreshed`]). The trigger for an item that
    /// names an age is a reading of it that apt documents, or a
    /// decision on a stamp of lusid's own.
    fn change(_resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match state.refreshed {
            Refreshed::CannotTell | Refreshed::ByTheReading => Some(AptRefreshChange::Refresh),
        }
    }

    /// One operation of apt's, [`AptOperation::Refresh`]: an update
    /// that fails where a fetch from a source failed, so a refresh that
    /// ends well kept no list for want of one. It and an install's own
    /// update of one operation epoch are one command.
    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        let AptRefreshChange::Refresh = change;
        vec![CausalityTree::leaf(
            CausalityMeta::default(),
            Operation::Apt(AptOperation::Refresh),
        )]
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

    fn parsed(fields: &[(&str, Value)]) -> Result<AptRefreshParams, ParseError> {
        let spanned = |value| Spanned::new(value, Span::new(SourceId::empty(), 0, 0));
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), spanned(value.clone()));
        }
        let project = ParamsContext::new("/project", OsKind::Linux);
        AptRefreshParams::parse_params(spanned(Value::Object(map)), &project)
            .map_err(Spanned::into_inner)
    }

    fn cannot_tell() -> AptRefreshState {
        AptRefreshState {
            refreshed: Refreshed::CannotTell,
        }
    }

    /// The item takes no param and makes one atom. Its key is the one
    /// word for every list apt holds, with no scope and no aspect, and
    /// it is the machine's side's: probed as the worker's user, and
    /// changed under `sudo`.
    #[test]
    fn an_apt_refresh_item_takes_no_param_and_makes_one_atom_of_the_key_apt_refresh_lists_on_the_machine_s_side()
     {
        let params = parsed(&[]).expect("an item with no param reads");
        assert_eq!(params.to_string(), "AptRefresh");
        assert_eq!(
            written_keys::<AptRefresh>(params.clone()),
            ["apt-refresh:lists"]
        );
        let [atom] = &leaves(AptRefresh::resources(params))[..] else {
            panic!("one item, one atom");
        };
        assert_eq!(
            Resource::AptRefresh(atom.clone()).under_sudo(),
            UnderSudo {
                probe: false,
                change: true
            }
        );

        // No age and no source is named: the item refreshes every list.
        for named in ["older_than", "source", "package"] {
            let error = parsed(&[(named, Value::String("1d".into()))]).expect_err("refused");
            assert!(
                matches!(&error, ParseError::UnknownField { key, .. } if key == named),
                "{error}"
            );
        }
    }

    /// Two items are one atom: they always agree.
    #[test]
    fn two_apt_refresh_atoms_always_agree() {
        let item = || ResourceParams::AptRefresh(AptRefreshParams {});
        assert_eq!(agreement(item(), item()), ["apt-refresh:lists agrees"]);
    }

    /// The atom is a change on every run, whatever the machine holds:
    /// its state says only that apt does not tell how old its lists
    /// are. The change is a modification, and lowers to the one
    /// refresh of apt's, whose command the operation's own tests hold.
    /// It is of apt's family, so a run takes dpkg's version list around
    /// it.
    #[test]
    fn a_refresh_is_a_change_on_every_run_that_lowers_to_the_one_refresh_of_apt_s() {
        let atom = AptRefreshResource {};
        let state = cannot_tell();
        assert_eq!(
            state.to_string(),
            "AptRefresh::CannotTell(apt does not tell when its lists were last refreshed)"
        );
        assert_eq!(
            serde_json::to_value(&state).expect("encode")["refreshed"],
            "CannotTell"
        );

        let change = AptRefresh::change(&atom, &state).expect("a change, always");

        assert_eq!(change.kind(), ChangeKind::Modified);
        assert_eq!(change.to_string(), "AptRefresh::Refresh");
        let on_the_wire = crate::ResourceChange::AptRefresh(change.clone());
        assert_eq!(
            serde_json::to_value(&on_the_wire).expect("encode"),
            serde_json::json!({ "AptRefresh": "Refresh" })
        );
        // It names no package: an apply held to a change set holds it to
        // being a refresh, and to nothing it would bring.
        assert_eq!(on_the_wire.upgrades(), None);
        let operations = leaves(AptRefresh::operations(change));
        let [Operation::Apt(AptOperation::Refresh)] = &operations[..] else {
            panic!("a refresh is one refresh of apt's: {operations:?}");
        };
        assert_eq!(
            PackageManager::of(&operations[0]),
            Some(PackageManager::Apt)
        );
    }

    /// The atom reads as changed on every run, and never as found or as
    /// made. So no removal comes of it: its undo waits, whatever its
    /// entry says.
    #[test]
    fn an_apt_refresh_atom_reads_as_changed_and_never_as_made_and_nothing_undoes_it() {
        let atom = AptRefreshResource {};
        assert_eq!(
            AptRefresh::first(&atom, &cannot_tell()),
            First::Thing(Did::Changed)
        );

        let key = AptRefresh::key(&atom, &"");
        for did in [Did::Made, Did::Changed, Did::Found] {
            let undo = AptRefresh::undo(&Made {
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

    /// On a locked machine the item is refused by name: what a refresh
    /// brings is held to no lock, and a locked install reads apt's lists
    /// again itself.
    #[test]
    fn an_apt_refresh_atom_s_fetch_is_not_pinned_since_no_lock_holds_what_a_refresh_brings() {
        let answers = fetch_answers::<AptRefresh>(AptRefreshParams {});
        assert_eq!(answers, [Fetch::NotPinned(NotPinned::Refresh)]);
        let said = NotPinned::Refresh.to_string();
        assert!(
            said.starts_with(
                "a refresh brings apt's lists to what its sources hold now, which no lock holds"
            ),
            "{said}"
        );
        assert!(
            said.contains("reads apt's lists again itself, in its download"),
            "{said}"
        );
        assert!(
            said.contains("leave the item out of a locked machine's plan"),
            "{said}"
        );
    }

    #[test]
    fn an_apt_refresh_atom_applies_offline_as_on_a_live_machine() {
        assert_eq!(
            offline_answers::<AptRefresh>(AptRefreshParams {}),
            [Offline::AsLive]
        );
    }
}
