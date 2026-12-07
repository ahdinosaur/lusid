//! A user as a plan reads one: the name, the home and the primary group.
//!
//! A machine's entry in `lusid.toml` may declare one, and that is the one a plan
//! reads. Nothing here reads a user off a machine: the worker of a run is handed
//! the declared one, and acts as whoever it runs as.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct User {
    pub name: String,
    pub home: PathBuf,
    pub primary_group: String,
}
