//! The undo of a thing lusid made, read from what a managed set holds of it.

use crate::{AtomKey, First};

/// What a managed set's entry says of a thing lusid made, as far as an
/// undo reads it: what no probe can read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Made<'a> {
    /// What the thing is on the machine.
    pub key: &'a AtomKey,

    /// Whether the thing's item reached it under `sudo`, by its own word,
    /// `sudo: true`: the undo reaches it the same way.
    pub sudo: bool,

    /// What lusid did first to the thing, which says which aspect lusid
    /// made where an atom manages two.
    pub first: First,
}
