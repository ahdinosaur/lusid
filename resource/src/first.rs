//! What lusid did first to a thing, read from the first probe of its atom.

/// What lusid did first to one thing, or to one aspect of a thing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Did {
    /// Nothing was there, and lusid made it.
    Made,
    /// Something other than the atom wants was there, and lusid changed
    /// it. Also the answer where the probed state cannot say that nothing
    /// was there.
    Changed,
    /// It was already as the atom wants, and lusid did nothing.
    Found,
}

impl Did {
    /// The reading every type shares: found where the atom's change is
    /// none (`as_wanted`), made where a change starts from nothing, and
    /// changed otherwise.
    ///
    /// So an atom that wants a thing gone never reads as made: with
    /// nothing there it has no change.
    pub fn read(as_wanted: bool, nothing_there: bool) -> Self {
        match (as_wanted, nothing_there) {
            (true, _) => Did::Found,
            (false, true) => Did::Made,
            (false, false) => Did::Changed,
        }
    }
}

/// What lusid did first to the thing an atom manages: the answer of
/// [`ResourceType::first`](crate::ResourceType::first).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum First {
    /// The atom manages one thing.
    Thing(Did),
    /// The atom is a systemd unit: one atom that manages two things, and
    /// one key, with no aspect.
    Unit {
        /// Whether the unit is enabled.
        enabling: Did,
        /// Whether the unit runs. `None` where the probe did not read it,
        /// as on a machine that is not booted.
        starting: Option<Did>,
    },
}

impl First {
    /// The reading of an atom that manages one thing: [`Did::read`].
    pub fn thing(as_wanted: bool, nothing_there: bool) -> Self {
        First::Thing(Did::read(as_wanted, nothing_there))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::apt::{AptResource, AptState};
    use crate::systemd::{SystemdResource, SystemdState};
    use crate::{Resource, ResourceState};

    #[test]
    fn a_reading_is_found_where_no_change_made_from_nothing_and_changed_otherwise() {
        assert_eq!(Did::read(true, true), Did::Found);
        assert_eq!(Did::read(true, false), Did::Found);
        assert_eq!(Did::read(false, true), Did::Made);
        assert_eq!(Did::read(false, false), Did::Changed);
    }

    #[test]
    fn a_resource_gives_the_reading_of_its_atom_s_type() {
        let package = Resource::Apt(AptResource {
            package: "curl".into(),
        });
        assert_eq!(
            package.first(&ResourceState::Apt(AptState::NotInstalled)),
            First::Thing(Did::Made)
        );

        let unit = Resource::Systemd(SystemdResource {
            name: "nginx.service".into(),
            enabled: true,
            active: true,
            user: false,
        });
        let state = ResourceState::Systemd(SystemdState {
            enabled: false,
            active: None,
        });
        assert_eq!(
            unit.first(&state),
            First::Unit {
                enabling: Did::Made,
                starting: None,
            }
        );
    }
}
