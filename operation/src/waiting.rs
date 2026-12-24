//! One package that waits for an upgrade, as an upgrade item's change
//! names it and its operation is held to it.

use std::fmt::Display;

use serde::{Deserialize, Serialize};

/// One package that waits for an upgrade: what a change names, and what
/// an operation is held to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Waiting {
    /// The package, named as its manager's version list names it: with
    /// its architecture for dpkg's, `curl:amd64`, and with its kind for
    /// Homebrew's, `formula/xz`.
    pub package: String,
    /// The version that is installed, as the version list holds it, and
    /// `None` for a package the upgrade adds.
    pub from: Option<String>,
    /// The version the upgrade installs.
    pub to: String,
}

/// As a reader of a run's version lists words a package that moved:
/// `curl:amd64 8.14.1-1 -> 8.14.1-2`, and `libnew:amd64 added at 1.0`.
impl Display for Waiting {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Waiting { package, from, to } = self;
        match from {
            Some(from) => write!(f, "{package} {from} -> {to}"),
            None => write!(f, "{package} added at {to}"),
        }
    }
}
