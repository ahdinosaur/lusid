//! What lusid did first to a thing, read from the first probe of its atom.

use serde::{Deserialize, Serialize};

/// What lusid did first to one thing, or to one aspect of a thing.
///
/// Written as one word, as `"made"`: a managed set holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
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
///
/// Written as `{"thing":"made"}`, or as
/// `{"unit":{"enabling":"made","starting":"found"}}`, with no `starting`
/// where the probe did not read it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum First {
    /// The atom manages one thing.
    Thing(Did),
    /// The atom is a systemd unit, or a Windows service that was there
    /// before lusid: one atom that manages two things, and one key, with
    /// no aspect.
    Unit {
        /// Whether the unit is enabled.
        enabling: Did,
        /// Whether the unit runs. `None` where the probe did not read it,
        /// as on a machine that is not booted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        starting: Option<Did>,
    },
}

impl First {
    /// The reading of an atom that manages one thing: [`Did::read`].
    pub fn thing(as_wanted: bool, nothing_there: bool) -> Self {
        First::Thing(Did::read(as_wanted, nothing_there))
    }

    /// This reading, an earlier run's, beside `later`, a later run's of
    /// the same atom: what lusid did first is never read again. The one
    /// thing a later run adds is a unit's starting, where no run before it
    /// read whether the unit ran, as a build into a root does not.
    pub fn kept_beside(self, later: First) -> First {
        match (self, later) {
            (
                First::Unit {
                    enabling,
                    starting: None,
                },
                First::Unit { starting, .. },
            ) => First::Unit { enabling, starting },
            (first, _) => first,
        }
    }

    /// Whether lusid made the thing: nothing was there. A unit reads as
    /// made where lusid made either of its aspects, its enabling or its
    /// starting, since each is a thing an undo takes back.
    pub fn made(self) -> bool {
        match self {
            First::Thing(did) => did == Did::Made,
            First::Unit { enabling, starting } => {
                enabling == Did::Made || starting == Some(Did::Made)
            }
        }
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
    fn a_first_reading_is_kept_beside_a_later_one_and_a_unit_takes_the_starting_no_run_had_read() {
        let made = First::Thing(Did::Made);
        assert_eq!(made.kept_beside(First::Thing(Did::Found)), made);

        let unit = |enabling, starting| First::Unit { enabling, starting };
        let in_a_root = unit(Did::Made, None);
        assert_eq!(
            in_a_root.kept_beside(unit(Did::Found, Some(Did::Made))),
            unit(Did::Made, Some(Did::Made))
        );
        let live = unit(Did::Made, Some(Did::Made));
        assert_eq!(live.kept_beside(unit(Did::Found, Some(Did::Found))), live);
        assert_eq!(live.kept_beside(unit(Did::Found, None)), live);
    }

    #[test]
    fn a_thing_reads_as_made_where_nothing_was_there_and_a_unit_where_lusid_made_either_aspect() {
        assert!(First::Thing(Did::Made).made());
        assert!(!First::Thing(Did::Changed).made());
        assert!(!First::Thing(Did::Found).made());

        let unit = |enabling, starting| First::Unit { enabling, starting };
        assert!(unit(Did::Made, Some(Did::Found)).made());
        assert!(unit(Did::Found, Some(Did::Made)).made());
        assert!(unit(Did::Made, None).made());
        assert!(!unit(Did::Changed, Some(Did::Found)).made());
        assert!(!unit(Did::Found, None).made());
    }

    #[test]
    fn a_reading_is_written_as_a_word_under_what_it_is_of() {
        let written = |first: First| serde_json::to_string(&first).expect("write the reading");
        assert_eq!(written(First::Thing(Did::Made)), r#"{"thing":"made"}"#);
        let unit = First::Unit {
            enabling: Did::Changed,
            starting: None,
        };
        assert_eq!(written(unit), r#"{"unit":{"enabling":"changed"}}"#);
        let read: First =
            serde_json::from_str(r#"{"unit":{"enabling":"found","starting":"made"}}"#)
                .expect("read the reading");
        assert_eq!(
            read,
            First::Unit {
                enabling: Did::Found,
                starting: Some(Did::Made),
            }
        );
    }

    #[test]
    fn a_resource_gives_the_reading_of_its_atom_s_type() {
        let package = Resource::Apt(AptResource::Present {
            package: "curl".into(),
        });
        assert_eq!(
            package.first(&ResourceState::Apt(AptState::NotInstalled {
                adds: Vec::new()
            })),
            First::Thing(Did::Made)
        );

        let unit = Resource::Systemd(SystemdResource {
            name: "nginx.service".into(),
            enabled: Some(true),
            active: Some(true),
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
