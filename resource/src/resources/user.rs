//! `@resource/user`: a user account, on Linux, on macOS and on Windows.
//!
//! The atom, the probe's state and the change are one code for the three.
//! What differs is what a plan for macOS or for Windows may write
//! ([`UserParams::refused_on`]), how the account is read, how its
//! processes are, and each operation, which
//! `lusid_operation::operations::user` holds.
//!
//! On Windows the probe is two of the system's calls, which
//! `lusid_operation::operations::user::windows` holds with what was read
//! of them on a machine. An account there has no uid, no primary group and
//! no shell that a plan picks, and its profile is Windows's to make, so a
//! state read there holds the account's id, its full name and its local
//! groups, and a group's name is one name in any case ([`User::change_on`]).
//!
//! The probe is one read for Linux and macOS. The account is looked up with
//! `getpwnam_r`, through `nix::unistd::User::from_name` (nix 0.31.3,
//! `src/unistd.rs`: `User` and `from_name` are built for every target but
//! Redox, and `gecos` for every one but 32-bit Android). The groups are
//! read from `id -Gn`, which id(1) of macOS has as Linux's does. Read on
//! a Mac, macOS 26.6.2: the lookup answers for a local account, `gecos` is
//! its record's `RealName`, and an account no record has reads as absent.
//! It answers for a record `dscl` made too, with its uid and its home.

use std::{collections::BTreeSet, fmt::Display};

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::CommandError;
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::{
        file::FilePath,
        user::{UserOperation, macos::is_record_name, windows},
    },
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, Shape, StructFields};
use lusid_system::OsKind;
use rimu::Spanned;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo, UndoReach,
};

/// Plan-level parameters for the `@resource/user` resource.
///
/// Tagged by `state: "present" | "absent"`. Mirrors the shape used by Salt (`user.present`)
/// and Ansible (`ansible.builtin.user`), adapted to lusid's typed params schema.
// TODO(cc): add password (hashed), lock/unlock (`usermod -L`/`-U`), and account
// expiry (`chage` / `usermod --expiredate`) support. Salt and Ansible both expose
// these.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UserParams {
    Present {
        name: String,
        uid: Option<u32>,
        group: Option<String>,
        /// Supplementary groups the user must belong to. Missing groups are
        /// added; groups the user is already in are left alone, and groups not
        /// listed here are *not* removed - this is append-only, not an exact
        /// list. `None` or an empty list means "don't touch supplementary group
        /// membership".
        append_groups: Option<Vec<String>>,
        comment: Option<String>,
        home: Option<FilePath>,
        shell: Option<String>,
        system: Option<bool>,
        create_home: Option<bool>,
    },
    Absent {
        name: String,
        remove_home: Option<bool>,
    },
}

impl DeclaredParams for UserParams {
    const MEANS: &'static str = "A user account. It sets no password. On macOS it is a local account, and an administrator is an account in the group `admin`. On Windows it is a local account that no password signs in to until a person gives it one, and an administrator is an account in the group `Administrators`.";

    const SHAPES: &'static [Shape] = {
        const NAME: Param = Param::new("name", Kind::String, "The account's name.");
        &[
            Shape::when(
                "state",
                "present",
                "The account is there.",
                &[NAME],
                &[
                    Param::new(
                        "uid",
                        Kind::Number,
                        "The account's id. On Linux the machine picks one where it is left out. On macOS nothing does, so it is required there. Refused on Windows, which gives each account its id.",
                    ),
                    Param::new(
                        "group",
                        Kind::String,
                        "The account's primary group. Left out on macOS, it is `staff`. Refused on Windows, where an account has none to pick.",
                    ),
                    Param::new(
                        "append_groups",
                        Kind::StringList,
                        "Groups the account must be in. A group the list leaves out is kept. On Windows they are local groups, and a new account is in none the list does not name.",
                    ),
                    Param::new(
                        "comment",
                        Kind::String,
                        "The account's comment, as a full name. On Windows it is the account's full name, and Windows gives a new account its name as one where this is left out.",
                    ),
                    Param::new(
                        "home",
                        Kind::TargetPath,
                        "The home directory. Left out on macOS, it is `/Users/<name>`. Refused on Windows, which makes an account's profile when it first signs in.",
                    ),
                    Param::new(
                        "shell",
                        Kind::String,
                        "The login shell, as `/bin/bash`. Left out on macOS, it is `/bin/zsh`. Refused on Windows, where an account has none.",
                    ),
                    Param::new(
                        "system",
                        Kind::Boolean,
                        "True to make a system account. False where it is left out. Refused on macOS and on Windows, which have no such account.",
                    ),
                    Param::new(
                        "create_home",
                        Kind::Boolean,
                        "Whether to make the home directory. Left out, it is made for an account that is no system account. Refused on Windows, where lusid makes none.",
                    ),
                ],
            ),
            Shape::when(
                "state",
                "absent",
                "The account is not there.",
                &[NAME],
                &[Param::new(
                    "remove_home",
                    Kind::Boolean,
                    "True to remove the home directory too. False where it is left out. Refused on Windows, where the account's profile is left.",
                )],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let state = fields.take_discriminator("state", &["present", "absent"])?;
        Ok(match state {
            "present" => UserParams::Present {
                name: fields.required_string("name")?,
                uid: fields.optional_u32("uid")?,
                group: fields.optional_string("group")?,
                append_groups: fields.optional_string_list("append_groups")?,
                comment: fields.optional_string("comment")?,
                home: fields.optional_target_path("home")?.map(FilePath::new),
                shell: fields.optional_string("shell")?,
                system: fields.optional_bool("system")?,
                create_home: fields.optional_bool("create_home")?,
            },
            "absent" => UserParams::Absent {
                name: fields.required_string("name")?,
                remove_home: fields.optional_bool("remove_home")?,
            },
            _ => unreachable!(),
        })
    }
}

/// What a `user` item writes that its declared system does not take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserRefusal {
    /// `system`, on macOS: the word picks an id from Linux's range of
    /// system accounts, and macOS has no such range that a tool picks from.
    SystemOnMacos,

    /// No `uid` for an account that is to be there, on macOS: `dscl`
    /// picks none.
    NoUidOnMacos,

    /// A `name` lusid does not write into a record's path, on macOS.
    NameOnMacos,

    /// A `name` Windows takes for no local account
    /// ([`windows::is_account_name`]).
    NameOnWindows,

    /// A param an account on Windows has nothing for.
    NotOnWindows(NotOnWindows),

    /// A `comment` or a group of `append_groups` that holds a zero
    /// character, on Windows, where a text ends at one: the param.
    ZeroOnWindows(&'static str),
}

/// A param of a `user` item that an account on Windows has nothing for,
/// each refused whatever its value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotOnWindows {
    /// Windows gives an account its id, the last part of its SID.
    Uid,

    /// A local account has no primary group that anything picks.
    Group,

    /// Windows makes an account's profile, at a path it chooses, when the
    /// account first signs in.
    Home,

    /// An account has no login shell.
    Shell,

    /// Windows has no range of system accounts.
    System,

    /// lusid makes no profile: Windows does, at the first sign-in.
    CreateHome,

    /// lusid removes the account and leaves its profile.
    RemoveHome,
}

impl NotOnWindows {
    /// Every such param, in the order an item is refused for them.
    pub const ALL: [NotOnWindows; 7] = [
        NotOnWindows::Uid,
        NotOnWindows::Group,
        NotOnWindows::Home,
        NotOnWindows::Shell,
        NotOnWindows::System,
        NotOnWindows::CreateHome,
        NotOnWindows::RemoveHome,
    ];

    fn param(self) -> &'static str {
        match self {
            NotOnWindows::Uid => "uid",
            NotOnWindows::Group => "group",
            NotOnWindows::Home => "home",
            NotOnWindows::Shell => "shell",
            NotOnWindows::System => "system",
            NotOnWindows::CreateHome => "create_home",
            NotOnWindows::RemoveHome => "remove_home",
        }
    }

    fn why(self) -> &'static str {
        match self {
            NotOnWindows::Uid => "Windows gives each account its id",
            NotOnWindows::Group => {
                "an account there has no primary group to pick. Name its groups in `append_groups`"
            }
            NotOnWindows::Home => {
                "Windows makes an account's profile, where it chooses, when the account first signs in"
            }
            NotOnWindows::Shell => "an account there has no login shell",
            NotOnWindows::System => "Windows has no system accounts of that kind",
            NotOnWindows::CreateHome => {
                "lusid makes no home there, and Windows makes an account's profile when the account first signs in"
            }
            NotOnWindows::RemoveHome => {
                "lusid removes the account and leaves its profile, which may hold a person's files"
            }
        }
    }
}

impl UserRefusal {
    /// The param the refusal is of, which the plan error is placed at
    /// where the item writes it.
    pub fn param(self) -> &'static str {
        match self {
            UserRefusal::SystemOnMacos => "system",
            UserRefusal::NoUidOnMacos => "uid",
            UserRefusal::NameOnMacos | UserRefusal::NameOnWindows => "name",
            UserRefusal::NotOnWindows(param) => param.param(),
            UserRefusal::ZeroOnWindows(param) => param,
        }
    }
}

impl Display for UserRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            UserRefusal::SystemOnMacos => {
                "takes no `system` for macos: a Mac has no system accounts a tool picks an id for. Give the account its `uid`, and `create_home: false` where it is to have no home"
            }
            UserRefusal::NoUidOnMacos => {
                "needs a `uid` for macos where `state` is \"present\": nothing on a Mac picks one"
            }
            UserRefusal::NameOnMacos => {
                "takes for macos only a `name` of a letter or `_`, then letters, digits, `_`, `-` and `.`: the name is a part of the account's record"
            }
            UserRefusal::NameOnWindows => {
                "takes for windows only a `name` of 1 to 20 characters that is not all spaces, with no period at its end, no control character and none of `\" / \\ [ ] : | < > + = ; , ? *`"
            }
            UserRefusal::ZeroOnWindows(param) => {
                return write!(
                    f,
                    "takes no `{param}` that holds a zero character for windows: Windows ends a text at one"
                );
            }
            UserRefusal::NotOnWindows(param) => {
                return write!(
                    f,
                    "takes no `{}` for windows: {}",
                    param.param(),
                    param.why()
                );
            }
        })
    }
}

impl UserParams {
    /// What of this item a plan for `os` may not write, read from the
    /// declared system alone. `None` for Linux, which takes every param.
    ///
    /// `remove_home`, `create_home`, `group`, `append_groups`, `comment`,
    /// `home` and `shell` each have their meaning on macOS.
    ///
    /// On Windows an item takes a `name`, `append_groups` and a `comment`,
    /// and no other param at any value: the first of [`NotOnWindows::ALL`]
    /// it writes is the refusal. A zero character in a text is one too.
    pub fn refused_on(&self, os: OsKind) -> Option<UserRefusal> {
        let (UserParams::Present { name, .. } | UserParams::Absent { name, .. }) = self;
        match os {
            OsKind::Linux => return None,
            OsKind::Macos => {}
            OsKind::Windows => {
                if !windows::is_account_name(name) {
                    return Some(UserRefusal::NameOnWindows);
                }
                return NotOnWindows::ALL
                    .into_iter()
                    .find(|param| self.writes(*param))
                    .map(UserRefusal::NotOnWindows)
                    .or_else(|| self.holds_a_zero().map(UserRefusal::ZeroOnWindows));
            }
        }
        if !is_record_name(name) {
            return Some(UserRefusal::NameOnMacos);
        }
        match self {
            UserParams::Present {
                system: Some(_), ..
            } => Some(UserRefusal::SystemOnMacos),
            UserParams::Present { uid: None, .. } => Some(UserRefusal::NoUidOnMacos),
            UserParams::Present { .. } | UserParams::Absent { .. } => None,
        }
    }

    /// The first of `comment` and `append_groups` whose text holds a zero
    /// character. A `name` that holds one is refused as a name.
    fn holds_a_zero(&self) -> Option<&'static str> {
        let UserParams::Present {
            comment,
            append_groups,
            ..
        } = self
        else {
            return None;
        };
        let holds = |text: &String| text.contains('\0');
        if comment.as_ref().is_some_and(holds) {
            return Some("comment");
        }
        let groups = append_groups.as_deref().unwrap_or_default();
        groups.iter().any(holds).then_some("append_groups")
    }

    /// Whether the item writes `param`, at any value.
    fn writes(&self, param: NotOnWindows) -> bool {
        match self {
            UserParams::Present {
                uid,
                group,
                home,
                shell,
                system,
                create_home,
                ..
            } => match param {
                NotOnWindows::Uid => uid.is_some(),
                NotOnWindows::Group => group.is_some(),
                NotOnWindows::Home => home.is_some(),
                NotOnWindows::Shell => shell.is_some(),
                NotOnWindows::System => system.is_some(),
                NotOnWindows::CreateHome => create_home.is_some(),
                NotOnWindows::RemoveHome => false,
            },
            UserParams::Absent { remove_home, .. } => {
                param == NotOnWindows::RemoveHome && remove_home.is_some()
            }
        }
    }
}

impl Display for UserParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UserParams::Present { name, .. } => write!(f, "User::Present(name = {name})"),
            UserParams::Absent { name, remove_home } => {
                write!(
                    f,
                    "User::Absent(name = {name}, remove_home = {remove_home:?})"
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserResource {
    Present {
        name: String,
        uid: Option<u32>,
        group: Option<String>,
        append_groups: Option<Vec<String>>,
        comment: Option<String>,
        home: Option<FilePath>,
        shell: Option<String>,
        system: bool,
        create_home: bool,
    },
    Absent {
        name: String,
        remove_home: bool,
    },
}

impl Display for UserResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UserResource::Present { name, .. } => write!(f, "User::Present(name = {name})"),
            UserResource::Absent { name, remove_home } => {
                write!(
                    f,
                    "User::Absent(name = {name}, remove_home = {remove_home})"
                )
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UserState {
    Absent,
    /// On Windows the `uid` is the last part of the account's SID, the
    /// `comment` its full name and the `extra_groups` its local groups.
    /// The `primary_group` and the `shell` are empty there, and the
    /// `home` is what the account database holds as one, which is empty
    /// for an account nobody gave one and is no profile's path.
    Present {
        uid: u32,
        primary_group: String,
        extra_groups: Vec<String>,
        comment: String,
        home: String,
        shell: String,
        /// Whether the account runs a process, where the probe read it:
        /// for an atom that wants the account gone, on a machine that is
        /// booted. `None` where it did not.
        runs_a_process: Option<bool>,
    },
}

impl Display for UserState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UserState::Absent => write!(f, "User::Absent"),
            UserState::Present {
                uid,
                primary_group,
                home,
                shell,
                ..
            } => {
                // An account on Windows has no group and no shell to show,
                // and mostly no home.
                write!(f, "User::Present(uid = {uid}")?;
                for (label, value) in [("group", primary_group), ("home", home), ("shell", shell)] {
                    if !value.is_empty() {
                        write!(f, ", {label} = {value}")?;
                    }
                }
                write!(f, ")")
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum UserStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    /// On Windows, a read of the account that failed: it says neither
    /// that the account is there nor that it is not.
    #[error(transparent)]
    Windows(#[from] windows::ReadError),

    /// The lookup in the passwd database failed, so the probe cannot say
    /// whether the user is there. The cause is the machine's: its
    /// `nsswitch.conf`, or a service that file names.
    #[error("could not look up the user `{name}`: {source}")]
    LookupUser {
        name: String,
        #[source]
        source: lusid_fs::LookupError,
    },

    /// The lookup of the user's primary group in the group database
    /// failed, as [`Self::LookupUser`] does for the user.
    #[error("could not look up the group of gid {gid}: {source}")]
    LookupGroup {
        gid: u32,
        #[source]
        source: lusid_fs::LookupError,
    },

    /// The machine's processes could not be read, `/proc` on Linux and
    /// `ps` on macOS, so the probe cannot say whether the account runs a
    /// process.
    #[error("could not read the processes of the user `{name}`: {source}")]
    Processes {
        name: String,
        #[source]
        source: std::io::Error,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum UserChange {
    Create {
        name: String,
        uid: Option<u32>,
        primary_group: Option<String>,
        /// Supplementary groups to append at creation. On a fresh `useradd`,
        /// there are no existing groups to merge with, so this is just the set
        /// to install.
        append_groups: Vec<String>,
        comment: Option<String>,
        home: Option<FilePath>,
        shell: Option<String>,
        system: bool,
        create_home: bool,
    },
    Modify {
        name: String,
        uid: Option<u32>,
        primary_group: Option<String>,
        /// Declared supplementary groups that the user is not yet a member of.
        /// `None` means no membership change is needed; `Some` means append
        /// these via `usermod -aG` without touching the rest.
        append_groups: Option<Vec<String>>,
        comment: Option<String>,
        home: Option<FilePath>,
        shell: Option<String>,
    },
    Delete {
        name: String,
        remove_home: bool,
        /// The account runs a process, so its sessions and its processes
        /// are ended before it is removed.
        ends_processes: bool,
    },
}

impl Display for UserChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            UserChange::Create { name, .. } => write!(f, "User::Create(name = {name})"),
            UserChange::Modify { name, .. } => write!(f, "User::Modify(name = {name})"),
            UserChange::Delete {
                name,
                remove_home,
                ends_processes,
            } => {
                write!(f, "User::Delete(name = {name}, remove_home = {remove_home}")?;
                if *ends_processes {
                    write!(f, ", runs processes that are ended first")?;
                }
                write!(f, ")")
            }
        }
    }
}

impl ResourceChangeTrait for UserChange {
    fn kind(&self) -> ChangeKind {
        match self {
            UserChange::Create { .. } => ChangeKind::Added,
            UserChange::Modify { .. } => ChangeKind::Modified,
            UserChange::Delete { .. } => ChangeKind::Removed,
        }
    }
}

#[derive(Debug, Clone)]
pub struct User;

#[async_trait]
impl ResourceType for User {
    const ID: &'static str = "user";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux, OsKind::Macos, OsKind::Windows];

    fn refused_on(params: &Self::Params, os: OsKind) -> Option<crate::Refused> {
        params.refused_on(os).map(|refusal| crate::Refused {
            param: refusal.param(),
            says: refusal.to_string(),
        })
    }

    type Params = UserParams;
    type Resource = UserResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let resource = match params {
            UserParams::Present {
                name,
                uid,
                group,
                append_groups,
                comment,
                home,
                shell,
                system,
                create_home,
            } => {
                let system = system.unwrap_or(false);
                UserResource::Present {
                    name,
                    uid,
                    group,
                    append_groups,
                    comment,
                    home,
                    shell,
                    system,
                    // Match useradd/Salt/Ansible: create a home for normal users, skip for system users.
                    create_home: create_home.unwrap_or(!system),
                }
            }
            UserParams::Absent { name, remove_home } => UserResource::Absent {
                name,
                remove_home: remove_home.unwrap_or(false),
            },
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), resource)]
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    /// A user is made from the plan and the machine alone.
    fn fetch(_resource: &Self::Resource) -> crate::Fetch {
        crate::Fetch::Nothing
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: no user of the name.
        let nothing_there = matches!(state, UserState::Absent);
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A user lusid made is left: its home and its files are data lusid
    /// did not write. The entry is dropped and the run says so. An item
    /// with `state: "absent"` is the word that removes one.
    fn undo(_made: &Made<'_>) -> Undo<Self::Resource> {
        Undo::Leave
    }

    /// No removal of a user is made. One built later runs `userdel`, which
    /// rewrites the machine's user files.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        let (UserResource::Present { name, .. } | UserResource::Absent { name, .. }) = resource;
        AtomKey::new(Self::ID, name)
    }

    type State = UserState;
    type StateError = UserStateError;

    /// The probe starts `id`, for a user that is there. The lookups before
    /// it start no program, and the probe on Windows starts none at all.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, UserStateError::Command(error) if error.program_not_found())
    }

    /// Windows's case: the system's two reads of the account, which
    /// change nothing and answer for a standard user too. No process of
    /// the account is read.
    #[cfg(windows)]
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let (UserResource::Present { name, .. } | UserResource::Absent { name, .. }) = resource;
        let account = windows::found(name, windows::read(name))?;
        Ok(found_on_windows(account))
    }

    #[cfg(unix)]
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let name = match resource {
            UserResource::Present { name, .. } | UserResource::Absent { name, .. } => name,
        };

        let Some(passwd_entry) = read_user(name, nix::unistd::User::from_name(name))? else {
            return Ok(UserState::Absent);
        };

        let gid = passwd_entry.gid;
        let primary_group = read_primary_group(gid.as_raw(), nix::unistd::Group::from_gid(gid))?;

        let extra_groups = get_supplementary_groups(name, &primary_group).await?;

        let uid = passwd_entry.uid.as_raw();
        let wanted_gone = matches!(resource, UserResource::Absent { .. });
        // A root that is not booted runs nothing, and its `/proc` may be
        // that of the machine it is built on.
        let runs_a_process = if wanted_gone && !lusid_cmd::is_told_offline() {
            let processes =
                lusid_operation::operations::user::processes_of(uid).map_err(|source| {
                    UserStateError::Processes {
                        name: name.clone(),
                        source,
                    }
                })?;
            Some(!processes.is_empty())
        } else {
            None
        };

        Ok(UserState::Present {
            uid,
            primary_group,
            extra_groups,
            comment: passwd_entry.gecos.to_string_lossy().into_owned(),
            home: passwd_entry.dir.to_string_lossy().into_owned(),
            shell: passwd_entry.shell.to_string_lossy().into_owned(),
            runs_a_process,
        })
    }

    type Change = UserChange;

    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        Self::change_on(OsKind::BUILT_FOR, resource, state)
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        const ENDED: &str = "end-processes";
        let op = match change {
            UserChange::Create {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
                system,
                create_home,
            } => Operation::User(UserOperation::Add {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
                system,
                create_home,
            }),
            UserChange::Modify {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
            } => Operation::User(UserOperation::Modify {
                name,
                uid,
                primary_group,
                append_groups,
                comment,
                home,
                shell,
            }),
            UserChange::Delete {
                name,
                remove_home,
                ends_processes: true,
            } => {
                return vec![
                    CausalityTree::leaf(
                        CausalityMeta::id(ENDED.into()),
                        Operation::User(UserOperation::EndProcesses { name: name.clone() }),
                    ),
                    CausalityTree::leaf(
                        CausalityMeta::requires(vec![ENDED.into()]),
                        Operation::User(UserOperation::Delete { name, remove_home }),
                    ),
                ];
            }
            UserChange::Delete {
                name,
                remove_home,
                ends_processes: false,
            } => Operation::User(UserOperation::Delete { name, remove_home }),
        };
        vec![CausalityTree::leaf(CausalityMeta::default(), op)]
    }
}

impl User {
    /// The change that takes an account from `state` to what `resource`
    /// wants, on `os`. One code for the three systems, but for a group's
    /// name, which Windows reads in any case. A
    /// worker asks for its own system's ([`ResourceType::change`]).
    pub fn change_on(os: OsKind, resource: &UserResource, state: &UserState) -> Option<UserChange> {
        match (resource, state) {
            (UserResource::Absent { .. }, UserState::Absent) => None,

            (
                UserResource::Absent { name, remove_home },
                UserState::Present { runs_a_process, .. },
            ) => Some(UserChange::Delete {
                name: name.clone(),
                remove_home: *remove_home,
                ends_processes: *runs_a_process == Some(true),
            }),

            (
                UserResource::Present {
                    name,
                    uid,
                    group,
                    append_groups,
                    comment,
                    home,
                    shell,
                    system,
                    create_home,
                },
                UserState::Absent,
            ) => Some(UserChange::Create {
                name: name.clone(),
                uid: *uid,
                primary_group: group.clone(),
                append_groups: append_groups.clone().unwrap_or_default(),
                comment: comment.clone(),
                home: home.clone(),
                shell: shell.clone(),
                system: *system,
                create_home: *create_home,
            }),

            (
                UserResource::Present {
                    name,
                    uid,
                    group,
                    append_groups,
                    comment,
                    home,
                    shell,
                    system: _,
                    create_home: _,
                },
                UserState::Present {
                    uid: current_uid,
                    primary_group: current_primary_group,
                    extra_groups: current_extra_groups,
                    comment: current_comment,
                    home: current_home,
                    shell: current_shell,
                    runs_a_process: _,
                },
            ) => {
                let uid_change = uid.filter(|declared| *declared != *current_uid);

                let group_change = group
                    .as_ref()
                    .filter(|declared| declared.as_str() != current_primary_group.as_str())
                    .cloned();

                let append_groups_change = append_groups.as_ref().and_then(|declared| {
                    // The primary group is one the account is in, so an
                    // item that lists it asks nothing more: the one the
                    // account is left with, where the item names another.
                    // An account on Windows is read with no primary group.
                    let primary = group.as_deref().unwrap_or(current_primary_group);
                    let current: BTreeSet<String> = current_extra_groups
                        .iter()
                        .map(String::as_str)
                        .chain([primary])
                        .filter(|group| !group.is_empty())
                        .map(|group| group_as_compared(os, group))
                        .collect();
                    let mut seen: BTreeSet<String> = BTreeSet::new();
                    let missing: Vec<String> = declared
                        .iter()
                        .filter(|group| {
                            let group = group_as_compared(os, group);
                            !current.contains(&group) && seen.insert(group)
                        })
                        .cloned()
                        .collect();
                    if missing.is_empty() {
                        None
                    } else {
                        Some(missing)
                    }
                });

                // Note(cc): raw string equality on GECOS. If something outside lusid
                // (e.g. `chfn`) has populated the sub-fields past the comment - the field
                // is `full_name,room,work_phone,home_phone` - we'll see "Alice,,,,5551234"
                // against a declared "Alice" and emit a spurious Modify. We assume the
                // plan owns the comment fully, so this is acceptable.
                let comment_change = comment
                    .as_ref()
                    .filter(|declared| declared.as_str() != current_comment.as_str())
                    .cloned();

                let home_change = home
                    .as_ref()
                    .filter(|declared| declared.as_path() != std::path::Path::new(current_home))
                    .cloned();

                let shell_change = shell
                    .as_ref()
                    .filter(|declared| declared.as_str() != current_shell.as_str())
                    .cloned();

                if uid_change.is_none()
                    && group_change.is_none()
                    && append_groups_change.is_none()
                    && comment_change.is_none()
                    && home_change.is_none()
                    && shell_change.is_none()
                {
                    None
                } else {
                    Some(UserChange::Modify {
                        name: name.clone(),
                        uid: uid_change,
                        primary_group: group_change,
                        append_groups: append_groups_change,
                        comment: comment_change,
                        home: home_change,
                        shell: shell_change,
                    })
                }
            }
        }
    }
}

/// A group's name as it is compared with another on `os`: as written on
/// Linux and on macOS, and in any case on Windows.
fn group_as_compared(os: OsKind, group: &str) -> String {
    match os {
        OsKind::Linux | OsKind::Macos => group.to_string(),
        OsKind::Windows => windows::group_as_compared(group),
    }
}

/// The state of an account as a read on Windows found it.
#[cfg(any(windows, test))]
fn found_on_windows(account: Option<windows::Account>) -> UserState {
    let Some(windows::Account { info, groups }) = account else {
        return UserState::Absent;
    };
    UserState::Present {
        uid: info.rid,
        primary_group: String::new(),
        extra_groups: groups,
        comment: info.full_name,
        home: info.home_dir,
        shell: String::new(),
        runs_a_process: None,
    }
}

/// What a lookup of the user `name` in the passwd database said, as
/// `getpwnam_r` gives it: an entry, no entry, or an error. No entry is the
/// one answer that reads as absent. An error is a lookup that could not
/// look, and gives no state.
///
/// glibc gives an error only where the last service `nsswitch.conf` lists
/// for the database failed. Where an earlier one failed, such as a file
/// that cannot be opened, and the last said "no entry", the lookup says
/// "no entry" too, and nothing here can tell.
///
/// `getent passwd` cannot stand in for this: it exits 2 for a lookup that
/// failed as it does for a user that is not there.
#[cfg(unix)]
fn read_user(
    name: &str,
    lookup: nix::Result<Option<nix::unistd::User>>,
) -> Result<Option<nix::unistd::User>, UserStateError> {
    lookup.map_err(|source| UserStateError::LookupUser {
        name: name.to_string(),
        source,
    })
}

/// The name of a user's primary group, from what a lookup of its `gid` in
/// the group database said, as `getgrgid_r` gives it. A lookup that could
/// not look is an error here too.
#[cfg(unix)]
fn read_primary_group(
    gid: u32,
    lookup: nix::Result<Option<nix::unistd::Group>>,
) -> Result<String, UserStateError> {
    match lookup {
        Ok(Some(group)) => Ok(group.name),
        // Note(cc): A user without a resolvable primary group shouldn't happen on a
        // well-formed system, but we don't want to block on it - return an empty group
        // name and let the change() logic treat it as a mismatch against whatever the
        // plan declares.
        Ok(None) => Ok(String::new()),
        Err(source) => Err(UserStateError::LookupGroup { gid, source }),
    }
}

/// All supplementary groups for `name`, i.e. every group the user is a member of
/// except the primary one. Uses `id -Gn` for the full list, then filters.
// Note(cc): of the readings of `id -Gn` in `macos_tests`, the administrator's
// was taken from a Mac and the standard user's is written by form. Trigger
// to replace it: a Mac that holds an account with no admin rights.
#[cfg(unix)]
async fn get_supplementary_groups(
    name: &str,
    primary_group: &str,
) -> Result<Vec<String>, UserStateError> {
    let stdout = lusid_cmd::Command::new("id")
        .args(["-Gn", name])
        .run()
        .await?;
    Ok(groups_beside(
        &String::from_utf8_lossy(&stdout),
        primary_group,
    ))
}

/// The groups `id -Gn` printed, less the primary one: names with white
/// space between them, on Linux and on macOS alike.
// A build for Windows leaves the probe that calls it out, and builds it for
// its tests alone.
#[cfg(any(unix, test))]
fn groups_beside(printed: &str, primary_group: &str) -> Vec<String> {
    printed
        .split_whitespace()
        .filter(|group| *group != primary_group)
        .map(str::to_string)
        .collect()
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    #[test]
    fn a_user_atom_s_key_is_the_account_s_name() {
        let present = UserParams::Present {
            name: "deploy".into(),
            uid: None,
            group: None,
            append_groups: None,
            comment: None,
            home: Some(FilePath::new("/srv/deploy")),
            shell: None,
            system: None,
            create_home: None,
        };
        let absent = UserParams::Absent {
            name: "deploy".into(),
            remove_home: None,
        };
        assert_eq!(written_keys::<User>(present), ["user:deploy"]);
        assert_eq!(written_keys::<User>(absent), ["user:deploy"]);
    }

    #[test]
    fn two_user_atoms_of_one_name_agree_on_one_state_and_one_account() {
        let present = |shell: &str, groups: &[&str]| {
            ResourceParams::User(UserParams::Present {
                name: "deploy".into(),
                uid: None,
                group: None,
                append_groups: Some(groups.iter().map(|group| group.to_string()).collect()),
                comment: None,
                home: Some(FilePath::new("/srv/deploy")),
                shell: Some(shell.into()),
                system: None,
                create_home: None,
            })
        };
        let absent = |remove_home| {
            ResourceParams::User(UserParams::Absent {
                name: "deploy".into(),
                remove_home,
            })
        };
        let plain = || present("/bin/sh", &["docker"]);
        assert_eq!(agreement(plain(), plain()), ["user:deploy agrees"]);
        assert_eq!(
            agreement(plain(), present("/bin/bash", &["docker"])),
            ["user:deploy differs"]
        );
        // Two items that each append one account to a group ask two things
        // of it: the lists are not joined.
        assert_eq!(
            agreement(plain(), present("/bin/sh", &["sudo"])),
            ["user:deploy differs"]
        );
        assert_eq!(agreement(plain(), absent(None)), ["user:deploy differs"]);
        assert_eq!(
            agreement(absent(None), absent(Some(true))),
            ["user:deploy differs"]
        );
    }
}

// Rests on the user database's own entry and error, `nix`'s, each test
// here, which Unix alone has.
#[cfg(all(test, unix))]
mod probe_tests {
    use nix::errno::Errno;

    use super::*;

    #[test]
    fn a_user_probe_that_could_not_look_fails_and_gives_no_state() {
        let read = read_user("deploy", Err(Errno::EIO));
        assert!(
            matches!(
                &read,
                Err(UserStateError::LookupUser { name, source: Errno::EIO }) if name == "deploy"
            ),
            "{read:?}"
        );
    }

    #[test]
    fn a_user_probe_that_could_not_look_up_the_primary_group_fails_and_gives_no_state() {
        let read = read_primary_group(1500, Err(Errno::EIO));
        assert!(
            matches!(
                &read,
                Err(UserStateError::LookupGroup {
                    gid: 1500,
                    source: Errno::EIO
                })
            ),
            "{read:?}"
        );
    }

    #[test]
    fn a_user_that_is_not_there_is_an_answer() {
        let read = read_user("deploy", Ok(None));
        assert!(matches!(read, Ok(None)), "{read:?}");
    }

    /// The lookup the probe makes, made for real: this machine's passwd
    /// database says "no entry", and not an error, for a name it does not
    /// hold.
    #[test]
    fn a_user_this_machine_does_not_hold_reads_as_absent() {
        let name = "lusid-test-no-such-user";
        let read = read_user(name, nix::unistd::User::from_name(name));
        assert!(matches!(read, Ok(None)), "{read:?}");
    }

    #[test]
    fn a_primary_group_that_is_not_there_reads_as_no_name() {
        let read = read_primary_group(1500, Ok(None));
        assert!(matches!(&read, Ok(name) if name.is_empty()), "{read:?}");
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_user_atom_cannot_be_probed_yet_where_id_is_not_there() {
        cannot_probe_yet_without_its_program(|error| User::cannot_probe_yet(&error.into())).await;
    }

    #[test]
    fn a_user_atom_applies_offline_as_on_a_live_machine() {
        let params = UserParams::Absent {
            name: "deploy".into(),
            remove_home: None,
        };
        assert_eq!(
            crate::key::offline_answers::<User>(params),
            [Offline::AsLive]
        );
    }

    #[test]
    fn a_user_atom_fetches_nothing() {
        let params = UserParams::Absent {
            name: "deploy".into(),
            remove_home: None,
        };
        assert_eq!(
            crate::key::fetch_answers::<User>(params),
            [crate::Fetch::Nothing]
        );
        let made = UserResource::Present {
            name: "deploy".into(),
            uid: None,
            group: None,
            append_groups: None,
            comment: None,
            home: None,
            shell: None,
            system: false,
            create_home: true,
        };
        assert_eq!(User::fetch(&made), crate::Fetch::Nothing);
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_user_that_is_not_there_reads_as_made_and_one_of_another_shell_as_changed() {
        let present = UserResource::Present {
            name: "deploy".into(),
            uid: None,
            group: None,
            append_groups: None,
            comment: None,
            home: None,
            shell: Some("/bin/bash".into()),
            system: false,
            create_home: true,
        };
        let there = |shell: &str| UserState::Present {
            uid: 1500,
            primary_group: "deploy".into(),
            extra_groups: Vec::new(),
            comment: String::new(),
            home: "/home/deploy".into(),
            shell: shell.into(),
            runs_a_process: None,
        };
        assert_eq!(
            User::first(&present, &UserState::Absent),
            First::Thing(Did::Made)
        );
        assert_eq!(
            User::first(&present, &there("/bin/sh")),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            User::first(&present, &there("/bin/bash")),
            First::Thing(Did::Found)
        );

        // An atom that wants the user gone is never made.
        let absent = UserResource::Absent {
            name: "deploy".into(),
            remove_home: false,
        };
        assert_eq!(
            User::first(&absent, &there("/bin/bash")),
            First::Thing(Did::Changed)
        );
        assert_eq!(
            User::first(&absent, &UserState::Absent),
            First::Thing(Did::Found)
        );
    }
}

#[cfg(test)]
mod absent_tests {
    use super::*;

    fn there(runs_a_process: Option<bool>) -> UserState {
        UserState::Present {
            uid: 1500,
            primary_group: "ada".into(),
            extra_groups: Vec::new(),
            comment: String::new(),
            home: "/home/ada".into(),
            shell: "/bin/bash".into(),
            runs_a_process,
        }
    }

    fn absent(remove_home: bool) -> UserResource {
        UserResource::Absent {
            name: "ada".into(),
            remove_home,
        }
    }

    /// The operations a change becomes, each as its id, what it requires
    /// and its words.
    fn operations(change: UserChange) -> Vec<(Option<String>, Vec<String>, String)> {
        User::operations(change)
            .into_iter()
            .map(|tree| match tree {
                CausalityTree::Leaf { meta, node } => (meta.id, meta.requires, node.to_string()),
                CausalityTree::Branch { .. } => panic!("a user's operation is a leaf"),
            })
            .collect()
    }

    #[test]
    fn an_absent_user_that_runs_a_process_has_its_processes_ended_and_is_then_removed() {
        let change = User::change(&absent(true), &there(Some(true))).expect("a change");
        assert_eq!(
            change.to_string(),
            "User::Delete(name = ada, remove_home = true, runs processes that are ended first)"
        );
        assert_eq!(
            operations(change),
            [
                (
                    Some("end-processes".to_string()),
                    vec![],
                    "User::EndProcesses(name = ada)".to_string()
                ),
                (
                    None,
                    vec!["end-processes".to_string()],
                    "User::Delete(name = ada, remove_home = true)".to_string()
                ),
            ]
        );
    }

    #[test]
    fn an_absent_user_that_runs_nothing_or_whose_processes_were_not_read_is_removed_alone() {
        for runs_a_process in [Some(false), None] {
            let change = User::change(&absent(false), &there(runs_a_process)).expect("a change");
            assert_eq!(
                change.to_string(),
                "User::Delete(name = ada, remove_home = false)"
            );
            assert_eq!(
                operations(change),
                [(
                    None,
                    vec![],
                    "User::Delete(name = ada, remove_home = false)".to_string()
                )]
            );
        }
        assert!(User::change(&absent(false), &UserState::Absent).is_none());
    }
}

/// The type on macOS: what a plan for a Mac may write, the reading of an
/// account there, and the change for each pair of wanted and found. The
/// commands of each change are tested in `lusid-operation`.
#[cfg(test)]
mod macos_tests {
    use super::*;

    /// What `id -Gn <name>` prints on a Mac for an account that is no
    /// administrator and for one that is. The administrator's was taken
    /// on a Mac, macOS 26.6.2. The standard user's is written by form:
    /// id(1) says `-G` prints the groups "as white-space separated
    /// numbers, in no particular order" and `-n` their names, and the names
    /// are groups macOS ships.
    const STANDARD: &str = "staff everyone localaccounts _lpoperator com.apple.access_ssh\n";
    const ADMINISTRATOR: &str = "staff everyone localaccounts _appserverusr admin _appserveradm _appstore _lpadmin _lpoperator _developer _analyticsusers com.apple.access_ftp com.apple.access_screensharing com.apple.access_ssh com.apple.access_remote_ae com.apple.sharepoint.group.1\n";

    fn found(printed: &str) -> UserState {
        UserState::Present {
            uid: 502,
            primary_group: "staff".into(),
            extra_groups: groups_beside(printed, "staff"),
            comment: "Ada Lovelace".into(),
            home: "/Users/ada".into(),
            shell: "/bin/zsh".into(),
            runs_a_process: None,
        }
    }

    fn wanted(groups: Option<&[&str]>) -> UserResource {
        UserResource::Present {
            name: "ada".into(),
            uid: Some(502),
            group: Some("staff".into()),
            append_groups: groups
                .map(|groups| groups.iter().map(|group| group.to_string()).collect()),
            comment: Some("Ada Lovelace".into()),
            home: Some(FilePath::new("/Users/ada")),
            shell: Some("/bin/zsh".into()),
            system: false,
            create_home: true,
        }
    }

    #[test]
    fn the_recorded_reading_of_a_standard_user_and_of_an_administrator_on_macos_parses_to_its_groups()
     {
        assert_eq!(
            groups_beside(STANDARD, "staff"),
            [
                "everyone",
                "localaccounts",
                "_lpoperator",
                "com.apple.access_ssh"
            ]
        );
        let administrator = groups_beside(ADMINISTRATOR, "staff");
        assert!(administrator.iter().any(|group| group == "admin"));
        assert!(!administrator.iter().any(|group| group == "staff"));
        assert!(
            !groups_beside(STANDARD, "staff")
                .iter()
                .any(|group| group == "admin")
        );
        // A user that is not there is no reading of `id`: the lookup before
        // it says so, which `probe_tests` holds, and for real on the
        // machine the suite runs on.
    }

    #[test]
    fn a_user_s_change_on_macos_is_a_create_a_modify_a_delete_or_none_for_each_pair_of_wanted_and_found()
     {
        let change = |wanted: &UserResource, found: &UserState| {
            User::change_on(OsKind::Macos, wanted, found).map(|change| change.to_string())
        };
        let gone = UserResource::Absent {
            name: "ada".into(),
            remove_home: false,
        };
        let standard = found(STANDARD);
        let administrator = found(ADMINISTRATOR);

        // A user as wanted is no change, a standard one and an
        // administrator alike.
        assert_eq!(change(&wanted(None), &standard), None);
        assert_eq!(change(&wanted(Some(&[])), &standard), None);
        assert_eq!(change(&wanted(Some(&["admin"])), &administrator), None);
        // A list of groups is appended to: an administrator stays one
        // under an item that does not name `admin`.
        assert_eq!(change(&wanted(None), &administrator), None);
        assert_eq!(change(&gone, &UserState::Absent), None);

        assert_eq!(
            change(&wanted(Some(&["admin"])), &UserState::Absent).as_deref(),
            Some("User::Create(name = ada)")
        );
        assert_eq!(
            change(&gone, &standard).as_deref(),
            Some("User::Delete(name = ada, remove_home = false)")
        );

        // A standard user the item marks as an administrator joins `admin`
        // and nothing else of it changes.
        let Some(UserChange::Modify {
            uid,
            primary_group,
            append_groups,
            comment,
            home,
            shell,
            ..
        }) = User::change_on(OsKind::Macos, &wanted(Some(&["admin", "staff"])), &standard)
        else {
            panic!("a standard user that is to be an administrator is modified");
        };
        assert_eq!(append_groups, Some(vec!["admin".to_string()]));

        assert!(
            uid.is_none()
                && primary_group.is_none()
                && comment.is_none()
                && home.is_none()
                && shell.is_none()
        );

        // An item that moves the account to another primary group and
        // lists the one it leaves appends that one in the same change.
        let moved = UserResource::Present {
            name: "ada".into(),
            uid: None,
            group: Some("admin".into()),
            append_groups: Some(vec!["staff".into(), "admin".into()]),
            comment: None,
            home: None,
            shell: None,
            system: false,
            create_home: true,
        };
        let Some(UserChange::Modify {
            primary_group,
            append_groups,
            ..
        }) = User::change_on(OsKind::Macos, &moved, &standard)
        else {
            panic!("a new primary group is a change");
        };
        assert_eq!(primary_group.as_deref(), Some("admin"));
        assert_eq!(append_groups, Some(vec!["staff".to_string()]));
    }

    fn present(name: &str, uid: Option<u32>, system: Option<bool>) -> UserParams {
        UserParams::Present {
            name: name.into(),
            uid,
            group: None,
            append_groups: None,
            comment: None,
            home: None,
            shell: None,
            system,
            create_home: None,
        }
    }

    #[test]
    fn a_user_item_for_macos_is_refused_a_system_an_account_with_no_uid_and_a_name_that_is_no_record_s()
     {
        let on = |params: &UserParams, os| params.refused_on(os);
        let macos = OsKind::Macos;
        assert_eq!(on(&present("ada", Some(502), None), macos), None);
        for system in [true, false] {
            assert_eq!(
                on(&present("ada", Some(502), Some(system)), macos),
                Some(UserRefusal::SystemOnMacos)
            );
        }
        assert_eq!(
            on(&present("ada", None, None), macos),
            Some(UserRefusal::NoUidOnMacos)
        );
        assert_eq!(
            on(&present("../Groups/admin", Some(502), None), macos),
            Some(UserRefusal::NameOnMacos)
        );
        let absent = |name: &str| UserParams::Absent {
            name: name.into(),
            remove_home: Some(true),
        };
        // An account that is to be gone needs no uid.
        assert_eq!(on(&absent("ada"), macos), None);
        assert_eq!(on(&absent("a/b"), macos), Some(UserRefusal::NameOnMacos));

        // Linux takes each of them.
        for params in [
            present("ada", None, Some(true)),
            present("../Groups/admin", None, None),
            absent("a/b"),
        ] {
            assert_eq!(on(&params, OsKind::Linux), None);
        }
        for refusal in [
            UserRefusal::SystemOnMacos,
            UserRefusal::NoUidOnMacos,
            UserRefusal::NameOnMacos,
        ] {
            assert!(
                refusal
                    .to_string()
                    .contains(&format!("`{}`", refusal.param())),
                "{refusal}"
            );
        }
    }
}

/// The type on Windows: what a plan for a Windows machine may write, the
/// state of an account as it is read there, and the change for each pair
/// of wanted and found. The parse of a reading and the steps of each
/// change are tested in `lusid-operation`.
#[cfg(test)]
mod windows_tests {
    use super::*;

    /// The account `lusid-test` as a machine of Windows 11 gave it in an
    /// administrator's session over SSH: once lusid's
    /// own apply had made it, with no group and its name as its full
    /// name, and once a second apply had given it the full name
    /// `Lusid Test` and added it to `Users`.
    fn as_made() -> Option<windows::Account> {
        Some(windows::Account {
            info: windows::Info {
                rid: 1004,
                full_name: "lusid-test".into(),
                home_dir: "".into(),
            },
            groups: Vec::new(),
        })
    }

    fn as_changed() -> Option<windows::Account> {
        Some(windows::Account {
            info: windows::Info {
                rid: 1004,
                full_name: "Lusid Test".into(),
                home_dir: "".into(),
            },
            groups: vec!["Users".into()],
        })
    }

    fn wanted(groups: Option<&[&str]>, comment: Option<&str>) -> UserResource {
        UserResource::Present {
            name: "lusid-test".into(),
            uid: None,
            group: None,
            append_groups: groups
                .map(|groups| groups.iter().map(|group| group.to_string()).collect()),
            comment: comment.map(str::to_string),
            home: None,
            shell: None,
            system: false,
            // What an atom holds where its item says nothing of a home.
            create_home: true,
        }
    }

    #[test]
    fn an_account_read_on_windows_is_a_state_of_its_id_its_full_name_and_its_local_groups() {
        assert!(matches!(found_on_windows(None), UserState::Absent));
        let state = found_on_windows(as_changed());
        assert_eq!(state.to_string(), "User::Present(uid = 1004)");
        let UserState::Present {
            extra_groups,
            comment,
            runs_a_process,
            ..
        } = state
        else {
            panic!("the account is there");
        };
        assert_eq!(extra_groups, ["Users"]);
        assert_eq!(comment, "Lusid Test");
        // No process of an account is read on Windows.
        assert_eq!(runs_a_process, None);
    }

    #[test]
    fn a_user_s_change_on_windows_is_a_create_a_modify_a_delete_or_none_for_each_pair_of_wanted_and_found()
     {
        let on_windows = |wanted: &UserResource, found: Option<windows::Account>| {
            User::change_on(OsKind::Windows, wanted, &found_on_windows(found))
        };
        let change = |wanted: &UserResource, found| {
            on_windows(wanted, found).map(|change| change.to_string())
        };
        let gone = UserResource::Absent {
            name: "lusid-test".into(),
            remove_home: false,
        };

        // An account as wanted is no change: one that names nothing but
        // the account, and one whose full name and group are as found.
        assert_eq!(change(&wanted(None, None), as_made()), None);
        assert_eq!(change(&wanted(Some(&[]), None), as_made()), None);
        assert_eq!(
            change(&wanted(Some(&["Users"]), Some("Lusid Test")), as_changed()),
            None
        );
        // A list of groups is appended to: the account stays in `Users`
        // under an item that names none.
        assert_eq!(change(&wanted(None, None), as_changed()), None);
        assert_eq!(change(&gone, None), None);

        // A group's name is one name in any case, as Windows reads it.
        assert_eq!(
            change(&wanted(Some(&["users", "USERS"]), None), as_changed()),
            None
        );
        // Linux reads the same two as two groups.
        let Some(UserChange::Modify { append_groups, .. }) = User::change_on(
            OsKind::Linux,
            &wanted(Some(&["users"]), None),
            &found_on_windows(as_changed()),
        ) else {
            panic!("a group of another case is another group on Linux");
        };
        assert_eq!(append_groups, Some(vec!["users".to_string()]));

        assert_eq!(
            change(&wanted(Some(&["Users"]), None), None).as_deref(),
            Some("User::Create(name = lusid-test)")
        );
        // No process of the account is read, so none is ended first.
        assert_eq!(
            change(&gone, as_changed()).as_deref(),
            Some("User::Delete(name = lusid-test, remove_home = false)")
        );

        // An account as `NetUserAdd` made it, wanted with a full name and
        // in two groups, is given the name and joins each group once.
        let Some(UserChange::Modify {
            uid,
            primary_group,
            append_groups,
            comment,
            home,
            shell,
            ..
        }) = on_windows(
            &wanted(
                Some(&["Users", "Administrators", "administrators"]),
                Some("Lusid Test"),
            ),
            as_made(),
        )
        else {
            panic!("an account with no group and another full name is modified");
        };
        assert_eq!(
            append_groups,
            Some(vec!["Users".to_string(), "Administrators".to_string()])
        );
        assert_eq!(comment.as_deref(), Some("Lusid Test"));
        assert!(uid.is_none() && primary_group.is_none() && home.is_none() && shell.is_none());

        // A group with no name is no group the account is in: the item is
        // a change, and what Windows makes of such a group was not read.
        let Some(UserChange::Modify { append_groups, .. }) =
            on_windows(&wanted(Some(&[""]), None), as_changed())
        else {
            panic!("a group with no name is not one the account is in");
        };
        assert_eq!(append_groups, Some(vec![String::new()]));

        // One it is already in is left out of the change.
        let Some(UserChange::Modify {
            append_groups,
            comment,
            ..
        }) = on_windows(
            &wanted(Some(&["Administrators", "Users"]), Some("Lusid Test")),
            as_changed(),
        )
        else {
            panic!("a group the account is not in is a change");
        };
        assert_eq!(append_groups, Some(vec!["Administrators".to_string()]));
        assert_eq!(comment, None);
    }

    #[test]
    fn a_user_item_for_windows_is_refused_each_param_an_account_there_has_nothing_for_and_a_name_windows_does_not_take()
     {
        let windows = OsKind::Windows;
        let present = || UserParams::Present {
            name: "lusid-test".into(),
            uid: None,
            group: None,
            append_groups: Some(vec!["Users".into()]),
            comment: Some("Lusid Test".into()),
            home: None,
            shell: None,
            system: None,
            create_home: None,
        };
        let absent = |remove_home| UserParams::Absent {
            name: "lusid-test".into(),
            remove_home,
        };
        // What a Windows item may write.
        assert_eq!(present().refused_on(windows), None);
        assert_eq!(absent(None).refused_on(windows), None);

        let with = |write: fn(&mut UserParams)| {
            let mut params = present();
            write(&mut params);
            params
        };
        let refused: [(UserParams, NotOnWindows); 9] = [
            (
                with(|params| {
                    if let UserParams::Present { uid, .. } = params {
                        *uid = Some(1500);
                    }
                }),
                NotOnWindows::Uid,
            ),
            (
                with(|params| {
                    if let UserParams::Present { group, .. } = params {
                        *group = Some("Users".into());
                    }
                }),
                NotOnWindows::Group,
            ),
            (
                with(|params| {
                    if let UserParams::Present { home, .. } = params {
                        *home = Some(FilePath::new(r"C:\Users\lusid-test"));
                    }
                }),
                NotOnWindows::Home,
            ),
            (
                with(|params| {
                    if let UserParams::Present { shell, .. } = params {
                        *shell = Some("powershell.exe".into());
                    }
                }),
                NotOnWindows::Shell,
            ),
            (
                with(|params| {
                    if let UserParams::Present { system, .. } = params {
                        *system = Some(true);
                    }
                }),
                NotOnWindows::System,
            ),
            (
                with(|params| {
                    if let UserParams::Present { system, .. } = params {
                        *system = Some(false);
                    }
                }),
                NotOnWindows::System,
            ),
            (
                with(|params| {
                    if let UserParams::Present { create_home, .. } = params {
                        *create_home = Some(false);
                    }
                }),
                NotOnWindows::CreateHome,
            ),
            (absent(Some(true)), NotOnWindows::RemoveHome),
            (absent(Some(false)), NotOnWindows::RemoveHome),
        ];
        let mut seen = Vec::new();
        for (params, param) in refused {
            let refusal = params.refused_on(windows).expect("a refusal");
            assert_eq!(refusal, UserRefusal::NotOnWindows(param), "{params}");
            assert!(
                refusal
                    .to_string()
                    .starts_with(&format!("takes no `{}` for windows: ", refusal.param())),
                "{refusal}"
            );
            // Linux takes each of them.
            assert_eq!(params.refused_on(OsKind::Linux), None, "{params}");
            if !seen.contains(&param) {
                seen.push(param);
            }
        }
        assert_eq!(seen, NotOnWindows::ALL);

        // A text that holds a zero character, where Windows ends a text.
        for (zeroed, param) in [
            (
                with(|params| {
                    if let UserParams::Present { comment, .. } = params {
                        *comment = Some("Lusid\0Test".into());
                    }
                }),
                "comment",
            ),
            (
                with(|params| {
                    if let UserParams::Present { append_groups, .. } = params {
                        *append_groups = Some(vec!["Users".into(), "Users\0x".into()]);
                    }
                }),
                "append_groups",
            ),
        ] {
            let refusal = zeroed.refused_on(windows).expect("a refusal");
            assert_eq!(refusal, UserRefusal::ZeroOnWindows(param));
            assert_eq!(refusal.param(), param);
            assert!(refusal.to_string().contains(&format!("`{param}`")));
        }

        // An item that writes two is refused for the first of the order.
        let two = with(|params| {
            if let UserParams::Present { shell, uid, .. } = params {
                *shell = Some("cmd.exe".into());
                *uid = Some(1500);
            }
        });
        assert_eq!(
            two.refused_on(windows),
            Some(UserRefusal::NotOnWindows(NotOnWindows::Uid))
        );

        // The name is read first, for an account that is to be there and
        // for one that is to be gone.
        for name in ["a/b", "ada.", "an-account-s-name-too-long"] {
            let gone = UserParams::Absent {
                name: name.into(),
                remove_home: Some(true),
            };
            let refusal = gone.refused_on(windows).expect("a refusal");
            assert_eq!(refusal, UserRefusal::NameOnWindows, "{name}");
            assert_eq!(refusal.param(), "name");
            assert!(refusal.to_string().contains("`name`"), "{refusal}");
        }
    }
}
