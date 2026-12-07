//! What a resource type or an operation does on a machine that is not
//! booted: a root, a directory that holds a root file system with no
//! machine booted from it.

/// The answer a resource type gives for one of its atoms, or an operation
/// family for one of its operations, on a machine that is not booted.
///
/// It is a pure function of the atom or the operation: nothing is read
/// off the machine. The worker is told that its machine is offline, and
/// asks each atom its run covers, and each `on_change` operation those
/// atoms can fire, before any probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offline {
    /// It applies as on a live machine: its probe and its operations read
    /// and write files, or run a program that needs nothing running.
    AsLive,

    /// A part of it applies. What needs a running machine is left, and is
    /// shown as left.
    InPart,

    /// It cannot be applied. A plan whose run covers it ends as a plan
    /// error that names its item, before any probe.
    PlanError,
}
