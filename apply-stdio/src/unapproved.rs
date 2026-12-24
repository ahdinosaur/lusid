//! What an apply held to a change set found other than the change set
//! approved, as the core decides it and the final event holds it.

use std::{collections::BTreeSet, fmt};

use serde::{Deserialize, Serialize};

use lusid_plan::PlanPath;
use lusid_resource::{AtomKey, VersionStep, VersionSteps};

/// An atom that an apply found other than its change set approved, or a
/// thing lusid made whose removal is not as approved.
///
/// On the wire:
///
/// ```json
/// {"atom":"file:/etc/motd","difference":{"OtherChange":{"predicted":true}}}
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Unapproved {
    /// The atom's key. For a difference of a removal, the key of the
    /// thing, which is of no atom of the tree.
    pub atom: AtomKey,

    /// How what was found for it differs from what was approved.
    pub difference: Difference,
}

/// How what an apply found for an atom differs from what was approved.
///
/// `predicted` is whether the difference is a prediction's: the preview
/// probed the atom ahead of a change that the apply made first, and that
/// change may have made the difference. Then the machine may be as the run
/// left it, and that change did other to the atom than the preview
/// predicted. Where it is `false`, nothing the run did before it probed
/// the atom can have made the difference: the run made no change before
/// the probe, or the difference is a file's write that replaces other
/// bytes than approved where all the run did first was to remove files
/// and empty directories. That write's answer is marked
/// `follows_a_change` in the change set all the same.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Difference {
    /// The atom would change, and no change was approved.
    Change {
        /// See [`Difference`].
        predicted: bool,
    },

    /// The atom is as the plan wants it, and a change was approved. It is
    /// never of a prediction: a predicted change that turns out not to be
    /// needed is as approved. So it holds no mark on the wire, and its
    /// [`predicted`](Difference::predicted) is `false`.
    NoChange {},

    /// The atom would change another way than was approved.
    OtherChange {
        /// See [`Difference`].
        predicted: bool,
    },

    /// The atom would change, and the preview could not probe it, so its
    /// answer was unknown. It has no mark: the preview gave no answer.
    WasUnknown {},

    /// The atom's change fires the handlers of `item`, and no approval
    /// covers that: the change set does not hold the handlers for this
    /// atom with the operations they would fire with, and no yes to an ask
    /// covered the atom's change. An atom of the item whose firing of them
    /// is covered is not listed. The atom's own change may be as approved,
    /// and may be of an earlier epoch than the one the handlers are due
    /// in. It has no mark.
    Handlers {
        /// The path of the item whose `on_change` would fire.
        item: PlanPath,
    },

    /// The run's managed set gives the removal of the thing, which is
    /// there, and the change set holds no removal of it. It has no mark,
    /// as no difference of a removal has: a removal is made before the
    /// run's first change, so it is never a prediction.
    Removal {},

    /// The change set holds the removal of the thing, and the run would
    /// not make it: the set holds it no longer or not as made, another
    /// set of the machine came to hold it, nothing is there to remove,
    /// or what is there is no longer what lusid wrote. A plan that names
    /// the thing again is so too where the change set's selection leaves
    /// that atom out, and else the change set is refused first, as one
    /// that does not answer for the atom.
    NoRemoval {},

    /// The run would remove the thing another way than was approved.
    OtherRemoval {},

    /// The atom is an upgrade, and what it would move or leave is not
    /// what was approved. `packages` holds each package that is not as
    /// approved, and is never empty: one whose versions are not the
    /// approved ones, one the upgrade would leave where it was approved
    /// to move it or the other way, one that waits now and was not
    /// approved, and one that was approved and waits no longer. Where
    /// no upgrade was approved it holds every package that waits, and
    /// where nothing waits now, every package that was approved.
    ///
    /// An upgrade whose packages are not the approved ones is this, and
    /// never a [`Change`](Difference::Change), a
    /// [`NoChange`](Difference::NoChange) or an
    /// [`OtherChange`](Difference::OtherChange).
    OtherUpgrade {
        /// See [`Difference`].
        predicted: bool,

        /// In the order of the packages' names.
        packages: Vec<PackageDifference>,
    },
}

/// One package of an upgrade that an apply found other than its change
/// set approved.
///
/// On the wire:
///
/// ```json
/// {"package":"curl:amd64","approved":{"from":"8.14.1-1","to":"8.14.1-2","left":false},"found":{"from":"8.14.1-1","to":"8.14.1-3","left":false}}
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackageDifference {
    /// The package, as its manager names it.
    pub package: String,

    /// What the approved upgrade named for the package: the version
    /// installed and the version to install, or, for a package it
    /// would leave, the version that waits. `None` where it did not
    /// name the package.
    pub approved: Option<VersionStep>,

    /// What the upgrade the apply found names for the package. `None`
    /// where the package waits no longer. One of the two is always
    /// there: [`between`](Self::between) makes no entry of a package
    /// neither upgrade names.
    pub found: Option<VersionStep>,
}

impl PackageDifference {
    /// Each package that `found`, the upgrade an apply found, does not
    /// name as `approved`, the upgrade that was approved, names it, in
    /// the order of the names. None where the two name the same.
    pub fn between(approved: &VersionSteps, found: &VersionSteps) -> Vec<Self> {
        let named = approved.keys().chain(found.keys());
        let named: BTreeSet<&String> = named.collect();
        let differs = named.into_iter().filter_map(|package| {
            let (approved, found) = (approved.get(package), found.get(package));
            (approved != found).then(|| Self {
                package: package.clone(),
                approved: approved.cloned(),
                found: found.cloned(),
            })
        });
        differs.collect()
    }
}

/// The package with the versions found, then the versions approved:
/// `curl:amd64 8.14.1-1 -> 8.14.1-3 (approved: 8.14.1-1 -> 8.14.1-2)`,
/// `jq:amd64 1.7 -> 1.8 (not approved)`,
/// `curl:amd64 waits no longer (approved: 8.14.1-1 -> 8.14.1-2)`, and,
/// for a package the upgrade has come to leave,
/// `tar:amd64 stays at 1.35, where 1.36 waits (not approved)`.
impl fmt::Display for PackageDifference {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let package = &self.package;
        match (&self.approved, &self.found) {
            (Some(approved), Some(found)) => write!(f, "{package} {found} (approved: {approved})"),
            (None, Some(found)) => write!(f, "{package} {found} (not approved)"),
            (Some(approved), None) => {
                write!(f, "{package} waits no longer (approved: {approved})")
            }
            (None, None) => write!(f, "{package}"),
        }
    }
}

impl Difference {
    /// The difference's mark: whether it is a prediction's
    /// ([`Difference`]). `None` where there is none, for an atom the preview
    /// could not probe and for handlers.
    pub fn predicted(&self) -> Option<bool> {
        match self {
            Difference::Change { predicted }
            | Difference::OtherChange { predicted }
            | Difference::OtherUpgrade { predicted, .. } => Some(*predicted),
            Difference::NoChange {} => Some(false),
            Difference::WasUnknown {}
            | Difference::Handlers { .. }
            | Difference::Removal {}
            | Difference::NoRemoval {}
            | Difference::OtherRemoval {} => None,
        }
    }

    /// Whether the difference is of a removal, and so of no atom of the
    /// tree and of no epoch.
    pub fn of_a_removal(&self) -> bool {
        match self {
            Difference::Removal {} | Difference::NoRemoval {} | Difference::OtherRemoval {} => true,
            Difference::Change { .. }
            | Difference::NoChange {}
            | Difference::OtherChange { .. }
            | Difference::WasUnknown {}
            | Difference::Handlers { .. }
            | Difference::OtherUpgrade { .. } => false,
        }
    }
}

impl Unapproved {
    /// How many differences [`named`](Self::named) names before it counts
    /// the rest.
    const MAX_NAMED: usize = 8;

    /// `differences` in words, for a message or a line of a log: the
    /// first eight, each as its `Display`, then a count of the rest. So a
    /// list of any length makes a line a person can read. The final event
    /// holds every difference. An upgrade's difference names its first
    /// eight packages the same way.
    pub fn named(differences: &[Unapproved]) -> String {
        Self::first_named(differences).join("; ")
    }

    /// The first eight of `items`, each as its `Display`, then a count
    /// of the rest where there are more.
    fn first_named<T: fmt::Display>(items: &[T]) -> Vec<String> {
        let mut named: Vec<String> = items
            .iter()
            .take(Self::MAX_NAMED)
            .map(T::to_string)
            .collect();
        if items.len() > Self::MAX_NAMED {
            named.push(format!("and {} more", items.len() - Self::MAX_NAMED));
        }
        named
    }

    /// `differences` with each upgrade's after every other, each kind
    /// in the order it came in: the order of a reader that gives a
    /// package a line or an entry of its own within a bound, so that an
    /// upgrade's packages take no room another atom's difference needs.
    pub fn upgrades_last(differences: &[Unapproved]) -> Vec<&Unapproved> {
        let (plain, upgrades): (Vec<&Unapproved>, Vec<&Unapproved>) = differences
            .iter()
            .partition(|unapproved| unapproved.packages().is_empty());
        plain.into_iter().chain(upgrades).collect()
    }

    /// The packages of an upgrade's difference, and none for any other.
    /// A reader with a line for each names them under
    /// [`head`](Self::head).
    pub fn packages(&self) -> &[PackageDifference] {
        match &self.difference {
            Difference::OtherUpgrade { packages, .. } => packages,
            Difference::Change { .. }
            | Difference::NoChange {}
            | Difference::OtherChange { .. }
            | Difference::WasUnknown {}
            | Difference::Handlers { .. }
            | Difference::Removal {}
            | Difference::NoRemoval {}
            | Difference::OtherRemoval {} => &[],
        }
    }

    /// The difference in words, with its mark, and with no package of
    /// an upgrade's: what its `Display` says ahead of them.
    pub fn head(&self) -> String {
        let mut head = String::new();
        self.write_head(&mut head)
            .expect("a write to a string does not fail");
        head
    }

    fn write_head(&self, f: &mut impl fmt::Write) -> fmt::Result {
        let atom = &self.atom;
        match &self.difference {
            Difference::Change { .. } => {
                write!(f, "{atom} would change, where no change was approved")?
            }
            Difference::NoChange {} => {
                write!(f, "{atom} would not change, where a change was approved")?
            }
            Difference::OtherChange { .. } => {
                write!(f, "{atom} would change another way than was approved")?
            }
            Difference::WasUnknown {} => {
                write!(f, "{atom} would change, which the preview could not know")?
            }
            Difference::Handlers { item } => write!(
                f,
                "{atom} would fire the `on_change` of {item}, which was not approved as it would fire"
            )?,
            Difference::Removal {} => {
                write!(f, "{atom} would be removed, where no removal was approved")?
            }
            Difference::NoRemoval {} => write!(
                f,
                "{atom} would not be removed, where its removal was approved"
            )?,
            Difference::OtherRemoval {} => {
                write!(f, "{atom} would be removed another way than was approved")?
            }
            Difference::OtherUpgrade { .. } => {
                write!(f, "{atom} would upgrade other than was approved")?
            }
        }
        if self.difference.predicted() == Some(true) {
            write!(f, " (a prediction, made ahead of an earlier change)")?;
        }
        Ok(())
    }
}

/// [`Unapproved::head`], then for an upgrade its first eight packages,
/// each as its `Display`, and a count of the rest.
impl fmt::Display for Unapproved {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_head(f)?;
        let packages = self.packages();
        if packages.is_empty() {
            return Ok(());
        }
        write!(f, ": {}", Self::first_named(packages).join(", "))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unknown(id: usize) -> Unapproved {
        Unapproved {
            atom: AtomKey::new("command", format!("c{id}")),
            difference: Difference::WasUnknown {},
        }
    }

    #[test]
    fn named_names_the_first_eight_differences_and_counts_the_rest() {
        let eight: Vec<Unapproved> = (0..8).map(unknown).collect();
        let all_eight = Unapproved::named(&eight);
        assert_eq!(all_eight.matches("would change").count(), 8);
        assert!(!all_eight.contains("more"), "{all_eight}");

        let eleven: Vec<Unapproved> = (0..11).map(unknown).collect();
        assert_eq!(
            Unapproved::named(&eleven),
            format!("{all_eight}; and 3 more")
        );

        assert_eq!(
            Unapproved::named(&eight[..1]),
            "command:c0 would change, which the preview could not know"
        );
        assert_eq!(Unapproved::named(&[]), "");
    }

    fn steps(packages: &[(&str, Option<&str>, &str)]) -> VersionSteps {
        let steps = packages.iter().map(|(package, from, to)| {
            let step = VersionStep {
                from: from.map(str::to_owned),
                to: (*to).to_owned(),
                left: false,
            };
            ((*package).to_owned(), step)
        });
        steps.collect()
    }

    /// Two upgrades differ in each package they do not name alike: one
    /// at another version to install or installed, one that waits now
    /// and was not approved, and one that waits no longer. A package
    /// both name alike is no difference.
    #[test]
    fn two_upgrades_differ_in_each_package_at_other_versions_than_approved_each_not_approved_and_each_that_waits_no_longer()
     {
        let approved = steps(&[
            ("curl:amd64", Some("8.14.1-1"), "8.14.1-2"),
            ("gone:all", Some("1.0"), "2.0"),
            ("lib-new:all", None, "1.0"),
            ("moved:all", Some("1.0"), "2.0"),
            ("same:all", Some("1.0"), "2.0"),
        ]);
        let found = steps(&[
            ("curl:amd64", Some("8.14.1-1"), "8.14.1-3"),
            ("jq:amd64", Some("1.7"), "1.8"),
            ("lib-new:all", None, "1.0"),
            ("moved:all", Some("1.5"), "2.0"),
            ("same:all", Some("1.0"), "2.0"),
        ]);

        let differ: Vec<String> = PackageDifference::between(&approved, &found)
            .iter()
            .map(PackageDifference::to_string)
            .collect();

        assert_eq!(
            differ,
            [
                "curl:amd64 8.14.1-1 -> 8.14.1-3 (approved: 8.14.1-1 -> 8.14.1-2)",
                "gone:all waits no longer (approved: 1.0 -> 2.0)",
                "jq:amd64 1.7 -> 1.8 (not approved)",
                "moved:all 1.5 -> 2.0 (approved: 1.0 -> 2.0)",
            ]
        );
        assert_eq!(PackageDifference::between(&approved, &approved), []);
        // A package the upgrade adds, where none was approved.
        let added =
            PackageDifference::between(&steps(&[]), &steps(&[("lib-new:all", None, "1.0")]));
        assert_eq!(
            added[0].to_string(),
            "lib-new:all added at 1.0 (not approved)"
        );

        // A package the upgrade leaves where it is differs from one it
        // moves, though the versions are the same: one it has come to
        // leave, one it was to leave and would now move, one it leaves
        // that no approved upgrade named, and one it was to leave that
        // waits no longer. One left as approved is no difference.
        let left = |mut steps: VersionSteps| {
            steps.values_mut().for_each(|step| step.left = true);
            steps
        };
        let moves = steps(&[("tar:amd64", Some("1.35"), "1.36")]);
        let leaves = left(moves.clone());
        let differ = |approved: &VersionSteps, found: &VersionSteps| {
            let differ = PackageDifference::between(approved, found);
            let differ: Vec<String> = differ.iter().map(PackageDifference::to_string).collect();
            differ.join("; ")
        };
        assert_eq!(
            differ(&moves, &leaves),
            "tar:amd64 stays at 1.35, where 1.36 waits (approved: 1.35 -> 1.36)"
        );
        assert_eq!(
            differ(&leaves, &moves),
            "tar:amd64 1.35 -> 1.36 (approved: stays at 1.35, where 1.36 waits)"
        );
        assert_eq!(
            differ(&steps(&[]), &leaves),
            "tar:amd64 stays at 1.35, where 1.36 waits (not approved)"
        );
        assert_eq!(
            differ(&leaves, &steps(&[])),
            "tar:amd64 waits no longer (approved: stays at 1.35, where 1.36 waits)"
        );
        assert_eq!(differ(&leaves, &leaves), "");
    }

    /// An upgrade's difference says its packages after its words and
    /// its mark, the first eight and a count of the rest, and holds
    /// each on the wire with the versions approved and found.
    #[test]
    fn an_upgrade_s_difference_names_its_first_eight_packages_and_counts_the_rest_and_the_wire_holds_each()
     {
        let of = |approved: &VersionSteps, found: &VersionSteps, predicted| Unapproved {
            atom: AtomKey::new("apt-upgrade", "packages"),
            difference: Difference::OtherUpgrade {
                predicted,
                packages: PackageDifference::between(approved, found),
            },
        };
        let approved = steps(&[("curl:amd64", Some("8.14.1-1"), "8.14.1-2")]);
        let found = steps(&[
            ("curl:amd64", Some("8.14.1-1"), "8.14.1-3"),
            ("jq:amd64", Some("1.7"), "1.8"),
        ]);

        let stopped = of(&approved, &found, false);

        assert_eq!(
            stopped.to_string(),
            "apt-upgrade:packages would upgrade other than was approved: \
             curl:amd64 8.14.1-1 -> 8.14.1-3 (approved: 8.14.1-1 -> 8.14.1-2), \
             jq:amd64 1.7 -> 1.8 (not approved)"
        );
        assert_eq!(
            stopped.head(),
            "apt-upgrade:packages would upgrade other than was approved"
        );
        assert_eq!(stopped.packages().len(), 2);
        assert_eq!(
            serde_json::to_value(&stopped).expect("encode"),
            serde_json::json!({
                "atom": "apt-upgrade:packages",
                "difference": { "OtherUpgrade": { "predicted": false, "packages": [
                    {
                        "package": "curl:amd64",
                        "approved": { "from": "8.14.1-1", "to": "8.14.1-2", "left": false },
                        "found": { "from": "8.14.1-1", "to": "8.14.1-3", "left": false },
                    },
                    {
                        "package": "jq:amd64",
                        "approved": null,
                        "found": { "from": "1.7", "to": "1.8", "left": false },
                    },
                ] } },
            })
        );

        // A prediction's mark stands ahead of the packages.
        let predicted = of(&approved, &found, true);
        assert!(
            predicted.to_string().starts_with(
                "apt-upgrade:packages would upgrade other than was approved \
                 (a prediction, made ahead of an earlier change): curl:amd64 "
            ),
            "{predicted}"
        );

        // Eleven packages: eight are named, and three counted.
        let many: Vec<(String, Option<&str>, &str)> = (0..11)
            .map(|n| (format!("p{n:02}:all"), Some("1"), "2"))
            .collect();
        let many: Vec<(&str, Option<&str>, &str)> = many
            .iter()
            .map(|(package, from, to)| (package.as_str(), *from, *to))
            .collect();
        let said = of(&steps(&[]), &steps(&many), false).to_string();
        assert_eq!(said.matches("(not approved)").count(), 8, "{said}");
        assert!(
            said.ends_with("p07:all 1 -> 2 (not approved), and 3 more"),
            "{said}"
        );

        // Any other difference has no package, and its words are whole.
        let other = unknown(0);
        assert!(other.packages().is_empty());
        assert_eq!(other.head(), other.to_string());
    }
}
