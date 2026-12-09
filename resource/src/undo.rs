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

/// A type's answer of what undoes a thing of it that lusid made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Undo<R> {
    /// The thing is removed: the atom that wants it gone, which a
    /// removal probes and whose change it makes.
    Remove(R),

    /// The thing is left: lusid never takes a thing of this type back,
    /// since it may hold what lusid did not write. With no probe and no
    /// operation the thing stays as it is, the run says so, and an
    /// apply drops the entry, so lusid tracks the thing no longer.
    Leave,

    /// The entry waits: the type's undo is not built, or the key is of
    /// what is never made, as an aspect of a thing. The thing stays on
    /// the machine and its entry in the set.
    Wait,
}

impl<R> Undo<R> {
    /// The same answer, with the atom of a removal turned into what
    /// `into` makes of it.
    pub fn map<T>(self, into: impl FnOnce(R) -> T) -> Undo<T> {
        match self {
            Undo::Remove(resource) => Undo::Remove(into(resource)),
            Undo::Leave => Undo::Leave,
            Undo::Wait => Undo::Wait,
        }
    }
}
