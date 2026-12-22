use std::{collections::BTreeSet, fmt::Display};

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_ctx::Context;
use lusid_operation::{Operation, operations::group::GroupOperation};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::{NoWindowsCase, OsKind};
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo, UndoReach,
};

/// Plan-level parameters for the `@resource/group` resource.
///
/// Tagged by `state: "present" | "absent"`. Mirrors the shape used by Salt
/// (`group.present`) and Ansible (`ansible.builtin.group`), with an additional
/// `append_users` field to declaratively guarantee supplementary group membership.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GroupParams {
    Present {
        name: String,
        gid: Option<u32>,
        system: Option<bool>,
        /// Users that must belong to this group as supplementary members. Missing
        /// users are added; users already in the group are left alone, and users
        /// not listed here are *not* removed - this is append-only, not an exact
        /// list. `None` or an empty list means "don't touch membership". Users
        /// whose *primary* group is this one are unaffected - primary membership
        /// is set on the `user` resource, not here.
        append_users: Option<Vec<String>>,
    },
    Absent {
        name: String,
    },
}

impl DeclaredParams for GroupParams {
    const MEANS: &'static str = "A Unix group.";

    const SHAPES: &'static [Shape] = {
        const NAME: Param = Param::new("name", Kind::String, "The group's name.");
        &[
            Shape::when(
                "state",
                "present",
                "The group is there.",
                &[NAME],
                &[
                    Param::new(
                        "gid",
                        Kind::Number,
                        "The group's id. The machine picks one where it is left out.",
                    ),
                    Param::new(
                        "system",
                        Kind::Boolean,
                        "True to make a system group. False where it is left out.",
                    ),
                    Param::new(
                        "append_users",
                        Kind::StringList,
                        "Users the group must hold. A member the list leaves out is kept.",
                    ),
                ],
            ),
            Shape::when("state", "absent", "The group is not there.", &[NAME], &[]),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let state = fields.take_discriminator("state", &["present", "absent"])?;
        Ok(match state {
            "present" => GroupParams::Present {
                name: fields.required_string("name")?,
                gid: fields.optional_u32("gid")?,
                system: fields.optional_bool("system")?,
                append_users: fields.optional_string_list("append_users")?,
            },
            "absent" => GroupParams::Absent {
                name: fields.required_string("name")?,
            },
            _ => unreachable!(),
        })
    }
}

impl Display for GroupParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GroupParams::Present { name, .. } => write!(f, "Group::Present(name = {name})"),
            GroupParams::Absent { name } => write!(f, "Group::Absent(name = {name})"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum GroupResource {
    Present {
        name: String,
        gid: Option<u32>,
        system: bool,
        append_users: Option<Vec<String>>,
    },
    Absent {
        name: String,
    },
}

impl Display for GroupResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GroupResource::Present { name, .. } => write!(f, "Group::Present(name = {name})"),
            GroupResource::Absent { name } => write!(f, "Group::Absent(name = {name})"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GroupState {
    Absent,
    Present { gid: u32, members: Vec<String> },
}

impl Display for GroupState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GroupState::Absent => write!(f, "Group::Absent"),
            GroupState::Present { gid, members } => write!(
                f,
                "Group::Present(gid = {gid}, members = [{}])",
                members.join(", ")
            ),
        }
    }
}

#[derive(Error, Debug)]
pub enum GroupStateError {
    /// The lookup in the group database failed, so the probe cannot say
    /// whether the group is there. The cause is the machine's: its
    /// `nsswitch.conf`, or a service that file names.
    #[error("could not look up the group `{name}`: {source}")]
    Lookup {
        name: String,
        #[source]
        source: lusid_fs::LookupError,
    },

    #[error(transparent)]
    NoWindowsCase(#[from] NoWindowsCase),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GroupChange {
    Create {
        name: String,
        gid: Option<u32>,
        system: bool,
        /// Users to append as supplementary members after the group is created.
        /// Empty means "no `gpasswd` step".
        append_users: Vec<String>,
    },
    Modify {
        name: String,
        gid: Option<u32>,
        /// Declared users that are not currently members and need to be appended.
        /// Empty means membership is already fine.
        append_users: Vec<String>,
    },
    Delete {
        name: String,
    },
}

impl Display for GroupChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GroupChange::Create { name, .. } => write!(f, "Group::Create(name = {name})"),
            GroupChange::Modify { name, .. } => write!(f, "Group::Modify(name = {name})"),
            GroupChange::Delete { name } => write!(f, "Group::Delete(name = {name})"),
        }
    }
}

impl ResourceChangeTrait for GroupChange {
    fn kind(&self) -> ChangeKind {
        match self {
            GroupChange::Create { .. } => ChangeKind::Added,
            GroupChange::Modify { .. } => ChangeKind::Modified,
            GroupChange::Delete { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Group;

#[async_trait]
impl ResourceType for Group {
    const ID: &'static str = "group";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = GroupParams;
    type Resource = GroupResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let resource = match params {
            GroupParams::Present {
                name,
                gid,
                system,
                append_users,
            } => GroupResource::Present {
                name,
                gid,
                system: system.unwrap_or(false),
                append_users,
            },
            GroupParams::Absent { name } => GroupResource::Absent { name },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), resource)]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    /// A group is made from the plan and the machine alone.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: no group of the name.
        let nothing_there = matches!(state, GroupState::Absent);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A group lusid made is left: files and users of the machine may
    /// be its own by now. The entry is dropped and the run says so. An
    /// item with `state: "absent"` is the word that removes one.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Leave
    }

    /// No removal of a group is made. One built later runs `groupdel`,
    /// which rewrites the machine's group files.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let (GroupResource::Present { name, .. } | GroupResource::Absent { name }) = resource;
        AtomKey::new(Self::ID, name)
    }

    type State = GroupState;
    type StateError = GroupStateError;

    /// The probe starts no program: it asks the C library, which is always
    /// there.
    fn cannot_probe_yet(_error: &Self::StateError) -> bool {
        false
    }

    #[cfg(unix)]
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let name = match resource {
            GroupResource::Present { name, .. } | GroupResource::Absent { name } => name,
        };
        read_group(name, nix::unistd::Group::from_name(name))
    }

    /// Windows's case: refused, by name. The type is not for Windows, so
    /// no plan reaches it.
    #[cfg(windows)]
    async fn state(
        _ctx: &mut Context,
        _resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        Err(NoWindowsCase {
            piece: "a `group` item's probe",
        }
        .into())
    }

    type Change = GroupChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (GroupResource::Absent { .. }, GroupState::Absent) => None,

            (GroupResource::Absent { name }, GroupState::Present { .. }) => {
                Some(GroupChange::Delete { name: name.clone() })
            }

            (
                GroupResource::Present {
                    name,
                    gid,
                    system,
                    append_users,
                },
                GroupState::Absent,
            ) => Some(GroupChange::Create {
                name: name.clone(),
                gid: *gid,
                system: *system,
                append_users: append_users.clone().unwrap_or_default(),
            }),

            (
                GroupResource::Present {
                    name,
                    gid,
                    system: _,
                    append_users,
                },
                GroupState::Present {
                    gid: current_gid,
                    members: current_members,
                },
            ) => {
                let gid_change = gid.filter(|declared| *declared != *current_gid);

                let append_users_change: Vec<String> = append_users
                    .as_ref()
                    .map(|declared| {
                        let current: BTreeSet<&str> =
                            current_members.iter().map(String::as_str).collect();
                        let mut seen: BTreeSet<&str> = BTreeSet::new();
                        declared
                            .iter()
                            .filter(|user| {
                                !current.contains(user.as_str()) && seen.insert(user.as_str())
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();

                if gid_change.is_none() && append_users_change.is_empty() {
                    None
                } else {
                    Some(GroupChange::Modify {
                        name: name.clone(),
                        gid: gid_change,
                        append_users: append_users_change,
                    })
                }
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            GroupChange::Create {
                name,
                gid,
                system,
                append_users,
            } => {
                let mut ops: Vec<CausalityTree<Operation>> = Vec::new();
                let needs_add_users = !append_users.is_empty();

                let add_meta = if needs_add_users {
                    CausalityMeta::id("add".into())
                } else {
                    CausalityMeta::default()
                };
                ops.push(CausalityTree::leaf(
                    add_meta,
                    Operation::Group(GroupOperation::Add {
                        name: name.clone(),
                        gid,
                        system,
                    }),
                ));

                for user in append_users {
                    ops.push(CausalityTree::leaf(
                        CausalityMeta::requires(vec!["add".into()]),
                        Operation::Group(GroupOperation::AddUser {
                            name: name.clone(),
                            user,
                        }),
                    ));
                }

                ops
            }
            GroupChange::Modify {
                name,
                gid,
                append_users,
            } => {
                let mut ops: Vec<CausalityTree<Operation>> = Vec::new();
                let has_gid = gid.is_some();
                let has_users = !append_users.is_empty();

                if has_gid {
                    // Order groupmod before gpasswd when both are emitted: both edit
                    // /etc/group, and while shadow-utils serializes them via the
                    // password-file lock, making the dependency explicit keeps the
                    // plan correct regardless of intra-epoch scheduling.
                    let meta = if has_users {
                        CausalityMeta::id("modify".into())
                    } else {
                        CausalityMeta::default()
                    };
                    ops.push(CausalityTree::leaf(
                        meta,
                        Operation::Group(GroupOperation::Modify {
                            name: name.clone(),
                            gid,
                        }),
                    ));
                }
                for user in append_users {
                    let meta = if has_gid {
                        CausalityMeta::requires(vec!["modify".into()])
                    } else {
                        CausalityMeta::default()
                    };
                    ops.push(CausalityTree::leaf(
                        meta,
                        Operation::Group(GroupOperation::AddUser {
                            name: name.clone(),
                            user,
                        }),
                    ));
                }
                ops
            }
            GroupChange::Delete { name } => vec![CausalityTree::leaf(
                CausalityMeta::default(),
                Operation::Group(GroupOperation::Delete { name }),
            )],
        }
    }
}

/// What a lookup of the group `name` in the group database said, as
/// `getgrnam_r` gives it: an entry, no entry, or an error. No entry is the
/// one answer that reads as absent. An error is a lookup that could not
/// look, and gives no state.
///
/// glibc gives an error only where the last service `nsswitch.conf` lists
/// for the database failed. Where an earlier one failed, such as a file
/// that cannot be opened, and the last said "no entry", the lookup says
/// "no entry" too, and nothing here can tell.
///
/// `getent group` cannot stand in for this: it exits 2 for a lookup that
/// failed as it does for a group that is not there.
#[cfg(unix)]
fn read_group(
    name: &str,
    lookup: nix::Result<Option<nix::unistd::Group>>,
) -> Result<GroupState, GroupStateError> {
    match lookup {
        Ok(Some(group)) => Ok(GroupState::Present {
            gid: group.gid.as_raw(),
            members: group.mem,
        }),
        Ok(None) => Ok(GroupState::Absent),
        Err(source) => Err(GroupStateError::Lookup {
            name: name.to_string(),
            source,
        }),
    }
}

// Rests on the group database's own entry and error, `nix`'s, each test
// here, which Unix alone has.
#[cfg(all(test, unix))]
mod probe_tests {
    use nix::errno::Errno;

    use super::*;

    #[test]
    fn a_group_probe_that_could_not_look_fails_and_gives_no_state() {
        let read = read_group("deploy", Err(Errno::EIO));
        assert!(
            matches!(
                &read,
                Err(GroupStateError::Lookup { name, source: Errno::EIO }) if name == "deploy"
            ),
            "{read:?}"
        );
    }

    #[test]
    fn a_group_that_is_not_there_is_an_answer() {
        let read = read_group("deploy", Ok(None));
        assert!(matches!(read, Ok(GroupState::Absent)), "{read:?}");
    }

    /// The lookup the probe makes, made for real: this machine's group
    /// database says "no entry", and not an error, for a name it does not
    /// hold.
    #[test]
    fn a_group_this_machine_does_not_hold_reads_as_absent() {
        let name = "lusid-test-no-such-group";
        let read = read_group(name, nix::unistd::Group::from_name(name));
        assert!(matches!(read, Ok(GroupState::Absent)), "{read:?}");
    }

    #[test]
    fn a_group_that_is_there_reads_as_its_gid_and_its_members() {
        let group = nix::unistd::Group {
            name: "deploy".into(),
            passwd: c"x".into(),
            gid: 1500.into(),
            mem: vec!["alice".into(), "bob".into()],
        };
        let read = read_group("deploy", Ok(Some(group)));
        assert!(
            matches!(
                &read,
                Ok(GroupState::Present { gid: 1500, members }) if members == &["alice", "bob"]
            ),
            "{read:?}"
        );
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    #[test]
    fn a_group_atom_s_key_is_the_group_s_name() {
        let present = GroupParams::Present {
            name: "deploy".into(),
            gid: Some(1500),
            system: None,
            append_users: None,
        };
        let absent = GroupParams::Absent {
            name: "deploy".into(),
        };
        assert_eq!(written_keys::<Group>(present), ["group:deploy"]);
        assert_eq!(written_keys::<Group>(absent), ["group:deploy"]);
    }

    #[test]
    fn two_group_atoms_of_one_name_agree_on_one_state_one_gid_and_one_list_of_users() {
        let present = |gid, users: &[&str]| {
            ResourceParams::Group(GroupParams::Present {
                name: "deploy".into(),
                gid: Some(gid),
                system: None,
                append_users: Some(users.iter().map(|user| user.to_string()).collect()),
            })
        };
        let absent = ResourceParams::Group(GroupParams::Absent {
            name: "deploy".into(),
        });
        let plain = || present(1500, &["alice"]);
        assert_eq!(agreement(plain(), plain()), ["group:deploy agrees"]);
        assert_eq!(
            agreement(plain(), present(1501, &["alice"])),
            ["group:deploy differs"]
        );
        // Two items that each append a user to one group ask two things of
        // it: the lists are not joined.
        assert_eq!(
            agreement(plain(), present(1500, &["bob"])),
            ["group:deploy differs"]
        );
        assert_eq!(agreement(plain(), absent), ["group:deploy differs"]);
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;

    // Rests on a lookup's own error, `nix`'s errno, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_group_atom_whose_probe_failed_can_never_be_probed_later() {
        let error = GroupStateError::Lookup {
            name: "deploy".into(),
            source: nix::errno::Errno::EIO,
        };
        assert!(!Group::cannot_probe_yet(&error));
    }

    #[test]
    fn a_group_atom_applies_offline_as_on_a_live_machine() {
        let params = GroupParams::Absent {
            name: "deploy".into(),
        };
        assert_eq!(
            crate::key::offline_answers::<Group>(params),
            [Offline::AsLive]
        );
    }

    #[test]
    fn a_group_atom_fetches_nothing() {
        let params = GroupParams::Absent {
            name: "deploy".into(),
        };
        assert_eq!(
            crate::key::fetch_answers::<Group>(params),
            [crate::Fetch::Nothing]
        );
        let made = GroupResource::Present {
            name: "deploy".into(),
            gid: None,
            system: false,
            append_users: None,
        };
        assert_eq!(Group::fetch(&made), crate::Fetch::Nothing);
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_group_that_is_not_there_reads_as_made_and_one_of_another_gid_as_changed() {
        let present = GroupResource::Present {
            name: "deploy".into(),
            gid: Some(1500),
            system: false,
            append_users: None,
        };
        let there = |gid| GroupState::Present {
            gid,
            members: Vec::new(),
        };
        assert_eq!(
            Group::first(&present, &GroupState::Absent),
            First::Thing(Did::Made)
        );
        assert_eq!(
            Group::first(&present, &there(1400)),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Group::first(&present, &there(1500)),
            First::Thing(Did::Found)
        );

        // An atom that wants the group gone is never made.
        let absent = GroupResource::Absent {
            name: "deploy".into(),
        };
        assert_eq!(
            Group::first(&absent, &there(1500)),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            Group::first(&absent, &GroupState::Absent),
            First::Thing(Did::Found)
        );
    }
}
