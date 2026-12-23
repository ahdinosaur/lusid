//! What an item writes that the system its plan is for does not take.
//!
//! A type is for a system, or it is not ([`ResourceType::SYSTEMS`]). A
//! type that is for a system may still take a param on one system and not
//! on another: a file has a mode on Linux and none on Windows. The type
//! says so in [`ResourceType::refused_on`], read from the declared system
//! alone, and the plan's reader refuses the item where it writes the
//! param, before any probe.
//!
//! [`ResourceType::SYSTEMS`]: crate::ResourceType::SYSTEMS
//! [`ResourceType::refused_on`]: crate::ResourceType::refused_on

use std::fmt::{self, Display};

/// One param of an item that the system its plan is for does not take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused {
    /// The param the refusal is of, which the plan error is placed at
    /// where the item writes it.
    pub param: &'static str,

    /// What the type takes or does not, as the plan error says it after
    /// the type's name: "takes no `mode` for windows: ...".
    pub says: String,
}

impl Display for Refused {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.says)
    }
}

/// What an item of a `file` or a `directory` writes of its `thing`, a
/// path on the machine, that a plan for Windows may not: a link, a mode,
/// a user and a group, in that order.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Written {
    /// `state: "linked"`.
    pub linked: bool,
    /// A `mode`.
    pub mode: bool,
    /// A `user`.
    pub user: bool,
    /// A `group`.
    pub group: bool,
}

impl Written {
    /// The first of these that Windows does not take, for an item of
    /// `thing`, "file" or "directory". Windows holds who may reach a path
    /// in an access list, which lusid does not write: what is made there
    /// takes the list its folder gives. And lusid makes no link there.
    pub(crate) fn refused_on_windows(self, thing: &'static str) -> Option<Refused> {
        let (param, says) = if self.linked {
            (
                "state",
                "takes no `state: \"linked\"` for windows: lusid makes no link there. `state: \"sourced\"` copies the source".to_owned(),
            )
        } else if self.mode {
            (
                "mode",
                format!(
                    "takes no `mode` for windows: a {thing} there has none, and takes the access its folder gives"
                ),
            )
        } else if self.user {
            (
                "user",
                format!(
                    "takes no `user` for windows: lusid gives a {thing} no owner there, and it takes the access its folder gives"
                ),
            )
        } else if self.group {
            (
                "group",
                format!(
                    "takes no `group` for windows: lusid gives a {thing} no group there, and it takes the access its folder gives"
                ),
            )
        } else {
            return None;
        };
        Some(Refused { param, says })
    }
}
