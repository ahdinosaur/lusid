//! The version lists of a run: what [`AppUpdate::VersionList`] holds, and
//! what a reader makes of the two lists of one package manager.
//!
//! [`AppUpdate::VersionList`]: crate::AppUpdate::VersionList

pub use lusid_resource::{PackageManager, Versions};
use serde::{Deserialize, Serialize};

/// When a version list was taken, of the two a run takes of a package
/// manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Taken {
    /// Just ahead of the first operation of the manager's that the run
    /// came to: before its first package change.
    Before,

    /// Once the run started nothing more, and ahead of its final event:
    /// after its last package change.
    After,
}

/// Every package a package manager holds as installed, each with its
/// version, as the machine gave it: what [`AppUpdate::VersionList`]
/// holds.
///
/// On the wire:
/// `{"manager":"Apt","taken":"Before","packages":{"curl:amd64":"8.14.1-2"}}`.
///
/// [`AppUpdate::VersionList`]: crate::AppUpdate::VersionList
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionList {
    /// The package manager the list is of.
    pub manager: PackageManager,

    /// Which of the run's two lists of that manager it is.
    pub taken: Taken,

    /// Each installed package's name, as its manager names it, with its
    /// version, in the order of the names. A package of dpkg's is named
    /// with its architecture, as `curl:amd64`.
    pub packages: Versions,
}

/// One package that is not in the list after as it was in the list
/// before.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VersionMoved {
    /// The package is in both lists, at two versions.
    Changed {
        package: String,
        from: String,
        to: String,
    },

    /// The package is in the list after alone.
    Added { package: String, version: String },

    /// The package is in the list before alone.
    Gone { package: String, version: String },
}

impl VersionMoved {
    /// The package's name.
    pub fn package(&self) -> &str {
        match self {
            Self::Changed { package, .. }
            | Self::Added { package, .. }
            | Self::Gone { package, .. } => package,
        }
    }

    /// What a reader shows a person of it, in one line.
    pub fn words(&self) -> String {
        match self {
            Self::Changed { package, from, to } => format!("{package} {from} -> {to}"),
            Self::Added { package, version } => format!("{package} added at {version}"),
            Self::Gone { package, version } => format!("{package} gone, was at {version}"),
        }
    }
}

/// Each package that is not in `after` as it was in `before`, in the
/// order of the names: one that is in both at two versions, one that was
/// added and one that is gone.
fn moved(before: &Versions, after: &Versions) -> Vec<VersionMoved> {
    let was = before
        .iter()
        .filter_map(|(package, from)| match after.get(package) {
            Some(to) if to == from => None,
            Some(to) => Some(VersionMoved::Changed {
                package: package.clone(),
                from: from.clone(),
                to: to.clone(),
            }),
            None => Some(VersionMoved::Gone {
                package: package.clone(),
                version: from.clone(),
            }),
        });
    let added = after
        .iter()
        .filter(|(package, _)| !before.contains_key(*package))
        .map(|(package, version)| VersionMoved::Added {
            package: package.clone(),
            version: version.clone(),
        });
    let mut moved: Vec<VersionMoved> = was.chain(added).collect();
    moved.sort_by(|one, other| one.package().cmp(other.package()));
    moved
}

/// What a reader holds of the version lists of one package manager, as
/// far as it has folded them. It never shows a person a whole list:
/// [`Self::words`] counts the packages and names each that moved.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum VersionLists {
    /// The list before is folded, and the list after is not: the run is
    /// in flight, or it ended where no list could be read any more.
    Before(Versions),

    /// Both lists are folded: how many packages the list after holds,
    /// and each package that moved between the two.
    Both {
        packages_total: usize,
        moved: Vec<VersionMoved>,
    },

    /// The list after is folded with no list before it. No run's whole
    /// stream holds one so: the fold refuses no order of the two, and
    /// keeps the count.
    AfterAlone { packages_total: usize },
}

impl VersionLists {
    /// What `held` becomes once `list` is folded.
    pub fn fold(held: Option<&Self>, list: &VersionList) -> Self {
        let packages_total = list.packages.len();
        match (list.taken, held) {
            (Taken::Before, _) => Self::Before(list.packages.clone()),
            (Taken::After, Some(Self::Before(before))) => Self::Both {
                packages_total,
                moved: moved(before, &list.packages),
            },
            (Taken::After, _) => Self::AfterAlone { packages_total },
        }
    }

    /// What a reader shows a person of the lists of `manager`: the line
    /// that counts the packages ([`Self::head`]), and once both lists are
    /// folded a line more for each package that moved.
    pub fn words(&self, manager: PackageManager) -> Vec<String> {
        let each = self
            .moved()
            .iter()
            .map(|moved| format!("{manager}: {}", moved.words()));
        std::iter::once(self.head(manager)).chain(each).collect()
    }

    /// Each package that moved between the two lists, and none until
    /// both are folded.
    pub fn moved(&self) -> &[VersionMoved] {
        match self {
            Self::Both { moved, .. } => moved,
            Self::Before(_) | Self::AfterAlone { .. } => &[],
        }
    }

    /// The line that counts the packages of the lists of `manager`, and
    /// says how many moved once both lists are folded.
    pub fn head(&self, manager: PackageManager) -> String {
        match self {
            Self::Before(before) => format!(
                "{manager}: {} package(s) installed before the run's first package change",
                before.len()
            ),
            Self::Both {
                packages_total,
                moved,
            } => {
                let differ = match moved.len() {
                    0 => "none differs".to_owned(),
                    1 => "1 differs".to_owned(),
                    several => format!("{several} differ"),
                };
                format!(
                    "{manager}: {packages_total} package(s) installed as the run ended, and \
                     {differ} from before its first package change"
                )
            }
            Self::AfterAlone { packages_total } => format!(
                "{manager}: {packages_total} package(s) installed as the run ended, and the list \
                 from before its first package change is not in what was read"
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn versions(packages: &[(&str, &str)]) -> Versions {
        packages
            .iter()
            .map(|(package, version)| ((*package).to_owned(), (*version).to_owned()))
            .collect()
    }

    fn list(taken: Taken, packages: &[(&str, &str)]) -> VersionList {
        VersionList {
            manager: PackageManager::Apt,
            taken,
            packages: versions(packages),
        }
    }

    /// Two lists differ in each package that is in both at two versions,
    /// each that was added and each that is gone, in the order of the
    /// names, and in no package that both hold at one version.
    #[test]
    fn two_version_lists_differ_in_each_package_changed_added_or_gone_and_in_no_other() {
        let before = versions(&[("a", "1"), ("curl", "8.1"), ("old", "1"), ("same", "2")]);
        let after = versions(&[("curl", "8.2"), ("new", "1"), ("same", "2"), ("z", "9")]);

        let words: Vec<String> = moved(&before, &after)
            .iter()
            .map(VersionMoved::words)
            .collect();

        assert_eq!(
            words,
            [
                "a gone, was at 1",
                "curl 8.1 -> 8.2",
                "new added at 1",
                "old gone, was at 1",
                "z added at 9",
            ]
        );
        assert!(moved(&before, &before).is_empty());
        assert!(moved(&Versions::new(), &Versions::new()).is_empty());
    }

    /// A reader's words for a manager's lists count the packages and
    /// name each that moved, with both versions: no word of a package
    /// that is as it was.
    #[test]
    fn the_words_of_a_manager_s_lists_count_the_packages_and_name_each_that_moved() {
        let before = list(Taken::Before, &[("curl:amd64", "8.1"), ("same:all", "2")]);
        let after = list(
            Taken::After,
            &[("curl:amd64", "8.2"), ("new:all", "1"), ("same:all", "2")],
        );

        let held = VersionLists::fold(None, &before);
        assert_eq!(
            held.words(PackageManager::Apt),
            ["apt: 2 package(s) installed before the run's first package change"]
        );
        let both = VersionLists::fold(Some(&held), &after);
        assert_eq!(
            both.words(PackageManager::Apt),
            [
                "apt: 3 package(s) installed as the run ended, and 2 differ from before its \
                 first package change",
                "apt: curl:amd64 8.1 -> 8.2",
                "apt: new:all added at 1",
            ]
        );
        let unmoved = VersionLists::fold(
            Some(&held),
            &list(Taken::After, &[("curl:amd64", "8.1"), ("same:all", "2")]),
        );
        assert_eq!(
            unmoved.words(PackageManager::Apt),
            [
                "apt: 2 package(s) installed as the run ended, and none differs from before its \
                 first package change"
            ]
        );
        let alone = VersionLists::fold(None, &after);
        assert_eq!(
            alone.words(PackageManager::Apt),
            [
                "apt: 3 package(s) installed as the run ended, and the list from before its \
                 first package change is not in what was read"
            ]
        );
    }
}
