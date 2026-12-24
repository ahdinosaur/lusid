//! The version lists a run takes: of each package manager one of whose
//! operations it starts, one list before the first such operation and
//! one as the run ends. See the crate README, "The record".
//!
//! The driver takes them, and the core knows nothing of them: a list is
//! read off the machine, and changes nothing a run decides. A preview
//! starts no operation, so it takes none.

use std::collections::BTreeSet;

use tracing::{info, warn};

use lusid_apply_stdio::{AppUpdate, PackageManager, Taken, VersionList};
use lusid_operation::Operation;

use crate::{ApplyError, emit};

/// The package managers a run has taken its list before of.
#[derive(Debug, Default)]
pub(crate) struct Lists {
    before: BTreeSet<PackageManager>,
}

impl Lists {
    /// The manager whose list before is due ahead of `operation`: the
    /// one whose packages the operation may change, where the run has
    /// taken no list of it yet. `None` ahead of every other operation.
    fn due_before(&self, operation: &Operation) -> Option<PackageManager> {
        PackageManager::of(operation).filter(|manager| !self.before.contains(manager))
    }

    /// Take the list before that is due ahead of `operation`, where one
    /// is, and write it to the stream. A list that cannot be read is an
    /// error, and the operation is then not to be started: the record
    /// would hold no versions from before it.
    pub(crate) async fn take_before(&mut self, operation: &Operation) -> Result<(), ApplyError> {
        let Some(manager) = self.due_before(operation) else {
            return Ok(());
        };
        take(manager, Taken::Before).await?;
        self.before.insert(manager);
        Ok(())
    }

    /// Take the list after of each manager the run took a list before
    /// of, and write each to the stream, now that the run starts nothing
    /// more. `succeeded` is whether the run ended well so far.
    ///
    /// The first list that cannot be taken is the error of a run that
    /// had succeeded. A run that ended any other way keeps its own
    /// ending, and the list's error goes to the log: its record holds
    /// the list before alone.
    pub(crate) async fn take_after(&self, succeeded: bool) -> Result<(), ApplyError> {
        let mut first = Ok(());
        for manager in &self.before {
            let Err(error) = take(*manager, Taken::After).await else {
                continue;
            };
            if succeeded && first.is_ok() {
                first = Err(error);
            } else {
                warn!(
                    %manager,
                    %error,
                    "the version list after the run's last package change could not be taken, and the run ends as it would have: its record holds the list from before its first package change alone"
                );
            }
        }
        first
    }
}

/// Read the version list of `manager` off the machine and write it to
/// the stream, as the one `taken` says.
async fn take(manager: PackageManager, taken: Taken) -> Result<(), ApplyError> {
    let packages = manager.versions().await.map_err(|error| match taken {
        Taken::Before => ApplyError::VersionListBefore { manager, error },
        Taken::After => ApplyError::VersionListAfter { manager, error },
    })?;
    info!(
        %manager,
        ?taken,
        packages = packages.len(),
        "read the package manager's version list off the machine"
    );
    emit(AppUpdate::VersionList(VersionList {
        manager,
        taken,
        packages,
    }))
    .await
}

#[cfg(test)]
mod tests {
    use lusid_operation::operations::apt::AptOperation;

    use super::*;

    /// A list before is due ahead of the first operation of a manager's,
    /// and of no later one.
    #[test]
    fn a_list_before_is_due_ahead_of_a_manager_s_first_operation_alone() {
        let update = Operation::Apt(AptOperation::Update);
        let install = Operation::Apt(AptOperation::Install {
            packages: vec!["curl".to_owned()],
        });
        let mut lists = Lists::default();

        assert_eq!(lists.due_before(&update), Some(PackageManager::Apt));
        lists.before.insert(PackageManager::Apt);
        assert_eq!(lists.due_before(&install), None);
    }
}
