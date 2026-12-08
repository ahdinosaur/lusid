//! What a plan reads of a machine, as the machine's entry in `lusid.toml`
//! declares it, and how each fact is read off the machine lusid is running on.
//!
//! [`System`] is the Rust side of what plans receive as the `system` argument to
//! their `setup(params, system)` function. It's serialized into a Rimu value via
//! `rimu-interop` and exposed so plans can branch on hostname, OS distro, user,
//! and so on.
//!
//! No plan is handed a fact read off a machine. `lusid` reads this machine's
//! hostname to tell whether an entry is this machine, and a run's worker reads
//! its machine's OS to hold the declared one against it.

mod arch;
mod hardware;
mod id;
mod os;
mod path;
mod user;

use serde::Deserialize;
use serde::Serialize;

pub use crate::arch::*;
pub use crate::hardware::*;
pub use crate::id::*;
pub use crate::os::*;
pub use crate::path::*;
pub use crate::user::*;

/// Information about a machine, surfaced to plan scripts.
///
/// It is what the machine's entry in `lusid.toml` declares, for a check
/// and for a run alike: a run's worker is handed it, and reads none of it
/// off the machine it runs on. An entry may declare no user. A system
/// with none is given to a plan with no `user` key, so a plan that reads
/// `system.user` fails where it reads it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct System {
    pub hostname: Hostname,
    pub arch: Arch,
    pub os: Os,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<User>,
}
