//! The side of a description a run applies: the machine's, a user's, or
//! both.
//!
//! A worker for Linux or for a Mac is told, by `--side`, and reads it
//! off nothing: as `sudo` is built, a machine does not say without a
//! password whether its `sudo` grants a user anything. A run told
//! nothing applies the whole description as the machine's, and keeps
//! the machine's set, which is root's. A worker built for Windows reads
//! the rights it was started with, which say its side (`rights.rs`).
//!
//! A run told a side applies the atoms of that side and leaves each atom
//! of the other, with no probe and no operation ([`Sided`]). An atom is
//! the machine's where it is probed or changed under `sudo`
//! ([`side_of`]), and the user's where it is neither.
//!
//! - The machine's side keeps the machine's set, as a run told nothing
//!   does.
//! - The user's side keeps a set of that user's own, under their state
//!   directory ([`Sets::of_a_user`](crate::Sets)), and starts no `sudo`.
//!   It is refused, before any probe, each thing it was asked for that
//!   needs root ([`Run::of_a_user`](crate::run::Run::of_a_user)).

use std::collections::BTreeSet;
use std::fmt;

pub use lusid_apply_stdio::{Side, SideError};
use lusid_plan::ItemPlace;
use lusid_resource::{AtomKey, Resource};

use crate::offline::RefusedPart;

/// The side an atom of `resource` is of, read from the plan alone: the
/// machine's where it is probed or changed under `sudo`
/// ([`Resource::under_sudo`]), and the user's where it is neither.
pub(crate) fn side_of(resource: &Resource) -> Side {
    let under_sudo = resource.under_sudo();
    match under_sudo.probe || under_sudo.change {
        true => Side::Machine,
        false => Side::User,
    }
}

/// The side a run was told, and the atoms of the plan it leaves for it:
/// each atom of the other side, by its arena index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sided {
    side: Side,
    left: BTreeSet<usize>,
}

impl Sided {
    /// A run told `side`, of the plan whose atoms `epochs` hold: it
    /// leaves each atom of the other side.
    pub(crate) fn of(side: Side, epochs: &[Vec<(usize, Resource)>]) -> Self {
        let left = epochs
            .iter()
            .flatten()
            .filter(|(_, resource)| side_of(resource) != side)
            .map(|(atom, _)| *atom)
            .collect();
        Self { side, left }
    }

    /// The side the run was told.
    pub(crate) fn side(&self) -> Side {
        self.side
    }

    /// Whether the run leaves the atom at `atom` to the other side.
    pub(crate) fn leaves(&self, atom: usize) -> bool {
        self.left.contains(&atom)
    }
}

/// A thing a user's run holds that needs root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NeedsRoot {
    /// A part of an item the run covers: an atom that is probed or
    /// changed under `sudo`, or an `on_change` operation that runs under
    /// it.
    Item {
        /// The item: its path, and its plan file.
        item: ItemPlace,
        /// What of the item needs root.
        part: RefusedPart,
    },

    /// A thing the run's set says to remove under `sudo`, by its key. No
    /// user's run records one, so the set was written another way.
    Removal {
        /// The key of the thing.
        key: AtomKey,
    },
}

impl fmt::Display for NeedsRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NeedsRoot::Item {
                item,
                part: RefusedPart::Atom(key),
            } => write!(f, "{item} ({key})"),
            NeedsRoot::Item {
                item,
                part: RefusedPart::OnChange(operation),
            } => write!(f, "{item} (its on_change operation {operation})"),
            NeedsRoot::Removal { key } => {
                write!(f, "{key}, which the run's set says to remove under sudo")
            }
        }
    }
}

/// The message of a user's run that `needs` ended.
pub(crate) fn format_needs_root(needs: &[NeedsRoot]) -> String {
    let named: Vec<String> = needs.iter().map(NeedsRoot::to_string).collect();
    format!(
        "this run is the user's side (`--side user`), which starts no sudo, and it was asked \
         for what needs root: {}. Nothing was probed. An item that needs root is the machine's \
         side, which this run leaves unless `--select` names it: take it out of those names. \
         An `on_change` operation under sudo is of no run of the user's side: take it off \
         the item",
        named.join("; ")
    )
}

/// An item of the plan a run covers whose atom a worker that is root
/// never probes or changes ([`Resource::never_as_root`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NeverAsRoot {
    /// The item: its path, and its plan file.
    pub item: ItemPlace,

    /// The key of the item's atom.
    pub key: AtomKey,
}

impl fmt::Display for NeverAsRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} ({})", self.item, self.key)
    }
}

/// The message of a run by a worker that is root that `refused` ended.
pub(crate) fn format_never_as_root(refused: &[NeverAsRoot]) -> String {
    let named: Vec<String> = refused.iter().map(NeverAsRoot::to_string).collect();
    format!(
        "this run's worker is root, and the plan holds what never runs as root: {}. Nothing \
         was probed. Homebrew refuses root, so a `brew`, a `brew-refresh` and a `brew-upgrade` \
         item are applied by a run as the user who owns Homebrew: start lusid as that user, or \
         name the rest of the plan with `--select`",
        named.join("; ")
    )
}

/// The message of a run of the machine's side that `sudo` granted
/// nothing: `needs` is each thing of that side the run covers, and
/// `error` what came of `sudo`.
pub(crate) fn format_machines_side_not_granted(needs: &[NeedsRoot], error: &str) -> String {
    let named: Vec<String> = needs.iter().map(NeedsRoot::to_string).collect();
    format!(
        "this run was told to apply the machine's side (`--side machine`), which needs root, \
         and sudo did not grant it: {}. Nothing was probed. The machine's side is an \
         administrator's to apply. A user with no admin rights applies the user's side, by \
         `side = \"user\"` in the machine's entry. What came of sudo: {error}",
        named.join("; ")
    )
}

#[cfg(test)]
mod tests {
    use lusid_operation::operations::file::FilePath;
    use lusid_operation::operations::winget::WingetScope;
    use lusid_resource::apt_refresh::AptRefreshResource;
    use lusid_resource::apt_upgrade::AptUpgradeResource;
    use lusid_resource::brew_refresh::BrewRefreshResource;
    use lusid_resource::brew_upgrade::BrewUpgradeResource;
    use lusid_resource::file::FileResource;
    use lusid_resource::pacman_upgrade::PacmanUpgradeResource;
    use lusid_resource::winget_upgrade::WingetUpgradeResource;

    use super::*;

    fn file(path: &str, sudo: bool) -> Resource {
        Resource::File(FileResource::Present {
            mode: None,
            owner: Default::default(),
            path: FilePath::new(path),
            sudo,
        })
    }

    /// An atom's side is read from what its resource says of `sudo`, and
    /// a run of one side leaves each atom of the other.
    #[test]
    fn an_atom_under_sudo_is_the_machine_s_and_any_other_the_user_s_and_a_run_of_a_side_leaves_the_other_s()
     {
        assert_eq!(side_of(&file("/etc/motd", true)), Side::Machine);
        assert_eq!(side_of(&file("/home/ada/.profile", false)), Side::User);
        // An upgrade of apt's packages runs under `sudo`, whatever its
        // item says: on a machine with two accounts it is the machine's.
        let upgrade = Resource::AptUpgrade(AptUpgradeResource {});
        assert_eq!(side_of(&upgrade), Side::Machine);
        // And so does the refresh of apt's lists.
        let refresh = Resource::AptRefresh(AptRefreshResource {});
        assert_eq!(side_of(&refresh), Side::Machine);
        // And so does an upgrade of pacman's packages.
        let upgrade = Resource::PacmanUpgrade(PacmanUpgradeResource {});
        assert_eq!(side_of(&upgrade), Side::Machine);
        // An upgrade of Homebrew's packages starts no `sudo`: on a Mac
        // with two accounts it is the user's, of the account that owns
        // Homebrew.
        let upgrade = Resource::BrewUpgrade(BrewUpgradeResource {});
        assert_eq!(side_of(&upgrade), Side::User);
        // An upgrade of winget's packages is of the side its mark
        // says: the machine's packages are the machine's side's, and a
        // user's own are that user's. So on a machine with two accounts
        // it runs once for each.
        let scope = WingetScope::Machine;
        let upgrade = Resource::WingetUpgrade(WingetUpgradeResource { scope });
        assert_eq!(side_of(&upgrade), Side::Machine);
        let scope = WingetScope::User;
        let upgrade = Resource::WingetUpgrade(WingetUpgradeResource { scope });
        assert_eq!(side_of(&upgrade), Side::User);
        // And so does a refresh of Homebrew, unlike apt's.
        let refresh = Resource::BrewRefresh(BrewRefreshResource {});
        assert_eq!(side_of(&refresh), Side::User);

        let epochs = vec![
            vec![
                (2, file("/etc/motd", true)),
                (3, file("/home/ada/a", false)),
            ],
            vec![(5, file("/home/ada/b", false))],
        ];
        let machine_s = Sided::of(Side::Machine, &epochs);
        assert_eq!(machine_s.side(), Side::Machine);
        let left = |sided: &Sided| [2, 3, 5].map(|atom| sided.leaves(atom));
        assert_eq!(left(&machine_s), [false, true, true]);
        assert_eq!(left(&Sided::of(Side::User, &epochs)), [true, false, false]);
    }
}
