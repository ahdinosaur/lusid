//! The core of a run: what the worker decides once a plan is a tree of
//! atoms in epochs, and none of what it does.
//!
//! A [`Run`] is where one run stands. [`Run::start`] and [`Run::step`] are
//! pure: each returns the [`Effect`]s the driver is to do, in order, and
//! the driver feeds back what came of each as an [`Input`]. Nothing here
//! reads a machine, a clock or a stream, so a test steps a whole run with
//! values alone. The driver is `drive` in `lib.rs`.
//!
//! What the core decides, per resource epoch:
//!
//! - **The probes.** Every atom of the epoch is probed, all asked for in
//!   one effect. Nothing is diffed until every probe is back, and then the
//!   atoms are taken in the epoch's order, whatever order the probes came
//!   back in.
//! - **The ask.** An epoch in which an atom changes, or a handler is due,
//!   sends [`AppUpdate::EpochReady`] and asks for an approval. An epoch
//!   with nothing to do asks nothing.
//! - **The change phase** ([`Phase::Change`]). The operations of the
//!   epoch's changes are ordered into operation epochs, merged by family
//!   within each, and run one at a time.
//! - **The on-change phase** ([`Phase::OnChange`]). The handlers of each
//!   plan item whose last atom is in this epoch, and of which an atom
//!   changed in this epoch or an earlier one, run the same way. A handler
//!   fires once. An atom that several items declare is an atom of each of
//!   them, so a change to it fires the handlers of each, once each.
//! - **A failure.** The first probe or operation that fails ends the run.
//!
//! A preview is the same run with the writes off ([`Writes::Off`]). Every
//! epoch is probed and diffed as above, and none asks and none runs an
//! operation, so each atom is probed before any change is made. The run
//! keeps each atom's answer, and ends by sending the whole plan's
//! [`ChangeSet`]: the answers, and the handlers that would fire.
//!
//! A preview's probe may meet something that is not there yet, such as a
//! program an earlier item is to put in place. Where the atom's type says
//! so ([`ResourceStateError::cannot_probe_yet`]) and something the atom
//! requires is still to be applied, the atom is unknown: it has no state,
//! no change and no event of the epoch, and the change set says so. Where
//! nothing it requires is still to be applied, the probe has failed. An
//! apply probes an atom once what it requires has been applied, so there
//! such a probe has always failed.
//!
//! The core addresses an atom by its arena index in the tree, which is its
//! own address for the atom, and the driver's in a probe and its answer.
//! Every event the core makes names the atom by its key, and so does the
//! ending of a run that failed: an index is no name, and goes no further
//! than the driver.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::fmt::Display;
use std::mem::Discriminant;

use lusid_apply_stdio::{
    AppUpdate, AtomAnswer, ChangeLabel, ChangeSet, EpochSummary, FiredHandler, Phase,
};
use lusid_causality::{EpochError, compute_epochs};
use lusid_operation::Operation;
use lusid_plan::{
    Atom, PlanFlatTree, PlanFlatTreeNode, PlanMeta, PlanNodeId, PlanPath, PlanTree, SubItemScope,
    map_plan_subitems,
};
use lusid_resource::{AtomKey, Resource, ResourceChangeTrait, ResourceState, ResourceStateError};
use lusid_tree::Tree;

/// Whether a run makes the changes it finds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Writes {
    /// An apply: the changes of each epoch are asked about and made before
    /// the next epoch is probed.
    On,

    /// A preview: every epoch is probed and diffed, and the run asks for
    /// no approval and no operation. It ends by sending the change set.
    Off,
}

/// What the driver feeds the core: what came of an effect, or a cancel.
///
/// `F` is the driver's account of why an operation failed, which may be
/// the operation's own error or a fault in carrying its output. The core
/// reads no more of it than its message, and hands it back in
/// [`Ending::OperationFailed`].
#[derive(Debug)]
pub(crate) enum Input<F> {
    /// What a probe found: the atom's state, or why it could not be read.
    /// `atom` is the [`Probe::atom`] of the probe this answers.
    Probed {
        atom: usize,
        found: Result<ResourceState, ResourceStateError>,
    },

    /// What the operation that was out did.
    OperationDone(Result<(), F>),

    /// A yes to the approval the run asked for.
    Approved,

    /// Stop the run. A cancel may come at any step. The run ends at once,
    /// as aborted at the epoch it stands in, and asks for no probe and no
    /// operation more. Nothing is undone: the operations of that epoch
    /// that have run stay run. A probe or an operation still out when the
    /// cancel comes is the driver's to end or to wait for, and what it
    /// then feeds back is dropped, as every input after the end is.
    Cancelled,
}

/// What the core asks of the driver. The driver does a step's effects in
/// order. [`Emit`](Effect::Emit) and [`End`](Effect::End) take no answer,
/// and each other effect is answered with one [`Input`].
#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "an effect lives for one step, in a list the driver drains, so a box around each event would save nothing"
)]
pub(crate) enum Effect<F> {
    /// Write this event as the next line of the stream.
    Emit(AppUpdate),

    /// Make the probes of this epoch, which may be made together, and
    /// answer each with [`Input::Probed`].
    Probe {
        resource_epoch: usize,
        probes: Vec<Probe>,
    },

    /// Ask for an approval of the epoch that the [`AppUpdate::EpochReady`]
    /// sent just before describes. Answer with [`Input::Approved`] or
    /// [`Input::Cancelled`].
    AskApproval,

    /// Run this operation, and answer with [`Input::OperationDone`].
    /// `index` is the operation's place in the stream. One operation is
    /// out at a time.
    RunOperation {
        index: (usize, usize),
        operation: Operation,
    },

    /// The run has ended. It is a step's last effect, and the run's.
    End(Ending<F>),
}

/// One probe to make.
#[derive(Debug)]
pub(crate) struct Probe {
    /// The core's address for the atom, to hand back in
    /// [`Input::Probed`].
    pub(crate) atom: usize,
    pub(crate) resource: Resource,
    /// Whether the atom is unknown where its type says that it cannot be
    /// probed yet: the run is a preview, and something the atom requires
    /// is still to be applied. The driver feeds such a failure back with
    /// the epoch's other answers, where any other ends the epoch's probes.
    pub(crate) may_be_unknown: bool,
    /// The event that says this probe has started. The driver sends it as
    /// the probe starts and no sooner, so the stream never says of a probe
    /// that was not made that it started.
    pub(crate) started: AppUpdate,
}

/// How a run ended.
#[derive(Debug)]
pub(crate) enum Ending<F> {
    /// Every epoch was processed. `had_changes` says whether the run
    /// changed an atom, which a preview never does.
    Succeeded { had_changes: bool },

    /// The run was cancelled in this epoch: at its ask, before any of its
    /// operations, or at a later step of it.
    Aborted { resource_epoch: usize },

    /// The atom of this key could not be probed.
    ProbeFailed {
        atom: AtomKey,
        error: ResourceStateError,
    },

    /// An operation failed. `atoms` are the keys of the atoms it ran for,
    /// in the tree's order.
    OperationFailed { atoms: Vec<AtomKey>, failure: F },

    /// The operations of an epoch's changes could not be ordered.
    Unordered(EpochError<PlanNodeId>),
}

/// An operation, or a subtree of them, with the atoms it runs for.
type Attributed<T> = (BTreeSet<usize>, T);

/// One run of a planned tree, and where it stands.
pub(crate) struct Run {
    /// The tree of atoms, by arena index.
    tree: PlanFlatTree<Atom>,
    /// For each atom, the branches whose handlers a change to it fires:
    /// one for each of its items that has handlers.
    handler_branches_of: HashMap<usize, BTreeSet<usize>>,
    /// For each plan-item branch with handlers, the last resource epoch an
    /// atom that fires them is in, which is the epoch its handlers fire in. A
    /// `BTreeMap` so that handlers fire in the same order on every run.
    latest_epoch_by_branch: BTreeMap<usize, usize>,
    /// The atoms of each resource epoch not yet begun. An epoch's atoms
    /// are taken as it begins.
    epochs: Vec<Vec<(usize, Resource)>>,
    /// For each atom, the atoms it requires directly. An atom with no
    /// entry requires none.
    requires: HashMap<usize, BTreeSet<usize>>,
    /// A preview's atoms, of the epochs diffed so far, that an apply would
    /// not find as they were probed: each would change, is unknown, or
    /// requires an atom that is here. An apply keeps none.
    unsettled: BTreeSet<usize>,
    /// The atoms that changed, under each branch whose handlers they
    /// fire, until that branch's handlers fire. Which atoms, and not only
    /// which branches, so a handler that fails names the atoms that fired
    /// it.
    changed_atoms_by_branch: HashMap<usize, BTreeSet<usize>>,
    /// Whether an atom was found to change, in an epoch already diffed.
    found_changes: bool,
    writes: Writes,
    /// A preview's answer for each atom diffed so far. An apply keeps
    /// none.
    answers: Vec<AtomAnswer>,
    /// How many operation epochs the run has sent, which numbers the next.
    operation_epochs_sent: usize,
    stage: Stage,
}

/// Where a run stands, and so which input it waits on.
enum Stage {
    /// The epoch's probes are out. `states` holds what has come back:
    /// each atom's state, or `None` for an atom that cannot be probed yet.
    Probing {
        resource_epoch: usize,
        atoms: Vec<(usize, Resource)>,
        states: BTreeMap<usize, Option<ResourceState>>,
    },

    /// The epoch waits on an approval, with the operations of its changes.
    Asking {
        resource_epoch: usize,
        changes: Vec<Attributed<PlanTree<Operation>>>,
    },

    /// One operation of the epoch is out.
    Operating {
        index: (usize, usize),
        atoms: BTreeSet<usize>,
        queue: OperationQueue,
    },

    /// The run has ended, and takes no input more.
    Ended,
}

/// The operations of one phase of an epoch that have not been asked for.
struct OperationQueue {
    resource_epoch: usize,
    phase: Phase,
    /// The number of the operation epoch in hand.
    operation_epoch: usize,
    /// The place in that operation epoch of the next operation.
    next: usize,
    /// The rest of the operation epoch in hand.
    rest: VecDeque<Attributed<Operation>>,
    /// The operation epochs after it, each merged.
    later: VecDeque<Vec<Attributed<Operation>>>,
}

impl Run {
    /// A run of `tree`, in which a key names one atom, and whose atoms
    /// `epochs` orders, each atom with its arena index in `tree`.
    /// `requires` holds, for each atom that requires another, the atoms it
    /// requires directly, each by its arena index: the edges `epochs` was
    /// ordered by. `writes` says whether it is an apply or a preview.
    /// Returns the run at its start and the effects that open it.
    pub(crate) fn start<F>(
        tree: PlanTree<Atom>,
        epochs: Vec<Vec<(usize, Resource)>>,
        requires: HashMap<usize, BTreeSet<usize>>,
        writes: Writes,
    ) -> (Self, Vec<Effect<F>>) {
        let tree: PlanFlatTree<Atom> = tree.into();
        debug_assert!(
            epochs
                .iter()
                .flatten()
                .all(|(atom, _)| matches!(tree.get(*atom), Ok(PlanFlatTreeNode::Leaf { .. }))),
            "an epoch holds each atom with the arena index of its leaf",
        );
        let handler_branches_of = build_handler_branches_of(&tree);
        let latest_epoch_by_branch = build_latest_epoch_by_branch(&epochs, &handler_branches_of);

        let mut run = Run {
            tree,
            handler_branches_of,
            latest_epoch_by_branch,
            epochs,
            requires,
            unsettled: BTreeSet::new(),
            changed_atoms_by_branch: HashMap::new(),
            found_changes: false,
            writes,
            answers: Vec::new(),
            operation_epochs_sent: 0,
            stage: Stage::Ended,
        };
        let mut effects = Vec::new();
        run.begin_epoch(0, &mut effects);
        run.debug_assert_end_is_said(false, &effects);
        (run, effects)
    }

    /// Take one input, and return the effects it leads to, in order.
    ///
    /// # Panics
    ///
    /// On an input the run did not ask for, while it has not ended. After
    /// the end every input is dropped.
    pub(crate) fn step<F: Display>(&mut self, input: Input<F>) -> Vec<Effect<F>> {
        let mut effects = Vec::new();
        let had_ended = matches!(self.stage, Stage::Ended);
        // The stage is taken, and each arm sets the one the run goes on
        // in. An arm that sets none has ended the run.
        match (std::mem::replace(&mut self.stage, Stage::Ended), input) {
            (Stage::Ended, _) => {}

            (
                Stage::Probing { resource_epoch, .. }
                | Stage::Asking { resource_epoch, .. }
                | Stage::Operating {
                    queue: OperationQueue { resource_epoch, .. },
                    ..
                },
                Input::Cancelled,
            ) => effects.push(Effect::End(Ending::Aborted { resource_epoch })),

            (
                Stage::Probing { .. },
                Input::Probed {
                    atom,
                    found: Err(error),
                },
            ) if !self.is_unknown(atom, &error) => effects.push(Effect::End(Ending::ProbeFailed {
                atom: self.key_of(atom),
                error,
            })),

            (
                Stage::Probing {
                    resource_epoch,
                    atoms,
                    mut states,
                },
                Input::Probed { atom, found },
            ) => {
                debug_assert!(
                    atoms.iter().any(|(index, _)| *index == atom),
                    "atom {atom} was probed, and is not of resource epoch {resource_epoch}",
                );
                // A probe that failed is here only where its atom is
                // unknown, which has no state.
                let probed_before = states.insert(atom, found.ok()).is_some();
                debug_assert!(!probed_before, "atom {atom} was probed twice");
                if states.len() == atoms.len() {
                    self.diff_epoch(resource_epoch, atoms, states, &mut effects);
                } else {
                    self.stage = Stage::Probing {
                        resource_epoch,
                        atoms,
                        states,
                    };
                }
            }

            (
                Stage::Asking {
                    resource_epoch,
                    changes,
                },
                Input::Approved,
            ) => self.begin_phase(resource_epoch, Phase::Change, changes, &mut effects),

            (Stage::Operating { index, queue, .. }, Input::OperationDone(Ok(()))) => {
                effects.push(Effect::Emit(AppUpdate::OperationApplyComplete {
                    index,
                    error: None,
                }));
                self.next_operation(queue, &mut effects);
            }

            (Stage::Operating { index, atoms, .. }, Input::OperationDone(Err(failure))) => {
                let error = failure.to_string();
                effects.push(Effect::Emit(AppUpdate::OperationApplyComplete {
                    index,
                    error: Some(error.clone()),
                }));
                // A set of arena indices, so the keys are in the tree's
                // order.
                let atoms: Vec<AtomKey> = atoms.iter().map(|&atom| self.key_of(atom)).collect();
                effects.extend(atoms.iter().map(|atom| {
                    Effect::Emit(AppUpdate::ResourceApplyFailed {
                        atom: atom.clone(),
                        error: error.clone(),
                    })
                }));
                effects.push(Effect::End(Ending::OperationFailed { atoms, failure }));
            }

            (stage, input) => panic!(
                "a run that is {} was fed {}, which it did not ask for",
                stage.name(),
                input.name(),
            ),
        }
        self.debug_assert_end_is_said(had_ended, &effects);
        effects
    }

    /// A step ends the run exactly when its last effect is
    /// [`Effect::End`]: a run never ends without saying how, and never
    /// goes on past its end. `had_ended` is whether the run had ended
    /// before the step.
    fn debug_assert_end_is_said<F>(&self, had_ended: bool, effects: &[Effect<F>]) {
        debug_assert_eq!(
            matches!(self.stage, Stage::Ended),
            had_ended || matches!(effects.last(), Some(Effect::End(_))),
            "a run ends with `Effect::End`, and only then",
        );
    }

    /// The atom at `atom`, the arena index of its leaf.
    fn atom_at(&self, atom: usize) -> &Atom {
        match self.tree.get(atom) {
            Ok(PlanFlatTreeNode::Leaf { node, .. }) => node,
            _ => unreachable!("the core addresses an atom by the arena index of its leaf"),
        }
    }

    /// The key of the atom at `atom`, the arena index of its leaf: what an
    /// event names the atom by.
    fn key_of(&self, atom: usize) -> AtomKey {
        self.atom_at(atom).key.clone()
    }

    /// Whether something `atom` requires is still to be applied, as a
    /// preview has found so far: an atom it requires would change or is
    /// unknown, or requires one that is, however far back. Every atom an
    /// atom requires is in an earlier epoch, so each is diffed by the time
    /// this one is probed. In an apply nothing is: what an atom requires
    /// has been applied by the time it is probed.
    fn requires_unsettled(&self, atom: usize) -> bool {
        let mut required = self.requires.get(&atom).into_iter().flatten();
        required.any(|required| self.unsettled.contains(required))
    }

    /// Whether the probe of `atom`, which failed with `error`, leaves the
    /// atom unknown: its type says it cannot be probed yet, and something
    /// it requires is still to be applied. Any other failed probe ends the
    /// run.
    fn is_unknown(&self, atom: usize, error: &ResourceStateError) -> bool {
        error.cannot_probe_yet() && self.requires_unsettled(atom)
    }

    /// Begin a resource epoch: ask for a probe of each of its atoms. Past
    /// the last epoch, the run ends, and a preview sends its change set
    /// first.
    fn begin_epoch<F>(&mut self, resource_epoch: usize, effects: &mut Vec<Effect<F>>) {
        let Some(atoms) = self.epochs.get_mut(resource_epoch).map(std::mem::take) else {
            let had_changes = match self.writes {
                Writes::On => self.found_changes,
                Writes::Off => {
                    effects.push(Effect::Emit(AppUpdate::ChangeSet(self.take_change_set())));
                    false
                }
            };
            effects.push(Effect::End(Ending::Succeeded { had_changes }));
            return;
        };
        if atoms.is_empty() {
            return self.diff_epoch(resource_epoch, atoms, BTreeMap::new(), effects);
        }
        effects.push(Effect::Probe {
            resource_epoch,
            probes: atoms
                .iter()
                .map(|(atom, resource)| Probe {
                    atom: *atom,
                    resource: resource.clone(),
                    may_be_unknown: self.requires_unsettled(*atom),
                    started: AppUpdate::ResourceStatesNodeStart {
                        atom: self.key_of(*atom),
                    },
                })
                .collect(),
        });
        self.stage = Stage::Probing {
            resource_epoch,
            atoms,
            states: BTreeMap::new(),
        };
    }

    /// Every probe of the epoch is back. Send each atom's state and its
    /// change, in the epoch's order, then ask for the epoch where it has
    /// something to do, and go on to its operations where it has not.
    ///
    /// In an apply the probes are made after every earlier epoch's
    /// operations have run, so a state is what those operations left. A
    /// preview runs none: it keeps each atom's answer and goes on to the
    /// next epoch, so a state is what the machine held before any change.
    ///
    /// A preview's atom with no state, `None` in `states`, cannot be
    /// probed yet. Its answer is unknown, and it has no event here: no
    /// state was read, and nothing says whether it would change.
    fn diff_epoch<F>(
        &mut self,
        resource_epoch: usize,
        atoms: Vec<(usize, Resource)>,
        mut states: BTreeMap<usize, Option<ResourceState>>,
        effects: &mut Vec<Effect<F>>,
    ) {
        let atoms_total = atoms.len();
        // Whether an apply would probe this epoch after a change it made:
        // an atom of an earlier epoch changes.
        let follows_a_change = self.found_changes;
        let mut epoch_changes = false;
        let mut changes: Vec<Attributed<PlanTree<Operation>>> = Vec::new();
        let mut change_labels: Vec<ChangeLabel> = Vec::new();
        for (atom, resource) in atoms {
            let found = states
                .remove(&atom)
                .expect("every atom of the epoch was probed");
            let Some(state) = found else {
                debug_assert_eq!(self.writes, Writes::Off, "an apply holds no unknown atom");
                let answer = AtomAnswer::unknown(self.atom_at(atom), follows_a_change);
                self.answers.push(answer);
                self.unsettled.insert(atom);
                continue;
            };
            let key = self.key_of(atom);
            let change = resource.change(&state);
            effects.push(Effect::Emit(AppUpdate::ResourceStatesNodeComplete {
                atom: key.clone(),
                state,
            }));

            if let Writes::Off = self.writes {
                let answer = AtomAnswer::new(self.atom_at(atom), follows_a_change, change.clone());
                self.answers.push(answer);
                if change.is_some() || self.requires_unsettled(atom) {
                    self.unsettled.insert(atom);
                }
            }

            if let Some(change) = &change {
                epoch_changes = true;
                for &branch in self.handler_branches_of.get(&atom).into_iter().flatten() {
                    self.changed_atoms_by_branch
                        .entry(branch)
                        .or_default()
                        .insert(atom);
                }
                change_labels.push(ChangeLabel {
                    atom: key.clone(),
                    kind: change.kind(),
                    summary: change.to_string(),
                });
            }
            effects.push(Effect::Emit(AppUpdate::ResourceChangesNode {
                atom: key.clone(),
                change: change.clone(),
            }));

            if let Some(change) = change {
                // A key names one atom, so it scopes the ids of that
                // atom's operations apart from every other atom's.
                let operations: Vec<PlanTree<Operation>> =
                    map_plan_subitems(SubItemScope::Operations(key.clone()), change, |change| {
                        change.operations()
                    })
                    .collect();
                effects.push(Effect::Emit(AppUpdate::OperationsNode {
                    atom: key,
                    operations: PlanTree::Branch {
                        meta: PlanMeta::default(),
                        children: operations.clone(),
                    },
                }));
                changes.extend(
                    operations
                        .into_iter()
                        .map(|subtree| (BTreeSet::from([atom]), subtree)),
                );
            }
        }

        self.found_changes |= epoch_changes;

        // A preview asks nothing and runs nothing. What this epoch would
        // change, and which handlers it would fire, are in the change set
        // the run ends with.
        if let Writes::Off = self.writes {
            return self.begin_epoch(resource_epoch + 1, effects);
        }

        // The handlers due in this epoch: those of each branch whose last
        // atom is in it, and under which an atom has changed, in this
        // epoch or an earlier one.
        let handlers_pending = self
            .latest_epoch_by_branch
            .iter()
            .filter(|(branch, latest)| {
                **latest == resource_epoch && self.changed_atoms_by_branch.contains_key(branch)
            })
            .count();
        let atoms_changed = change_labels.len();

        // An epoch with no change and no handler due changes nothing on the
        // target, so nobody is asked about it.
        if atoms_changed > 0 || handlers_pending > 0 {
            effects.push(Effect::Emit(AppUpdate::EpochReady {
                resource_epoch,
                summary: build_epoch_summary(
                    atoms_total,
                    atoms_changed,
                    handlers_pending,
                    change_labels,
                ),
            }));
            effects.push(Effect::AskApproval);
            self.stage = Stage::Asking {
                resource_epoch,
                changes,
            };
        } else {
            self.begin_phase(resource_epoch, Phase::Change, changes, effects);
        }
    }

    /// Begin a phase of an epoch with the operations it is to run, each
    /// subtree with the atoms it runs for: one atom for a change, and the
    /// atoms that fired it for a handler.
    ///
    /// The operations are ordered into operation epochs, and merged by
    /// family within each. A merge joins the atoms of what it merges, so
    /// an operation that fails names every atom it ran for.
    fn begin_phase<F>(
        &mut self,
        resource_epoch: usize,
        phase: Phase,
        subtrees: Vec<Attributed<PlanTree<Operation>>>,
        effects: &mut Vec<Effect<F>>,
    ) {
        if subtrees.is_empty() {
            return self.end_phase(resource_epoch, phase, effects);
        }
        let combined: PlanTree<Attributed<Operation>> = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: subtrees
                .into_iter()
                .map(|(atoms, subtree)| tag_subtree_with_atoms(&atoms, subtree))
                .collect(),
        };
        match compute_epochs(combined.map(Some).map_meta(PlanMeta::to_causality)) {
            Err(error) => effects.push(Effect::End(Ending::Unordered(error))),
            Ok(operation_epochs) => {
                let queue = OperationQueue {
                    resource_epoch,
                    phase,
                    operation_epoch: 0,
                    next: 0,
                    rest: VecDeque::new(),
                    later: operation_epochs
                        .into_iter()
                        .map(merge_with_attributions)
                        .collect(),
                };
                self.next_operation(queue, effects);
            }
        }
    }

    /// Ask for the next operation of a phase. Where the operation epoch in
    /// hand has none left, send the next operation epoch, and where the
    /// phase has none left, end it.
    ///
    /// An operation epoch's number counts the operation epochs of the
    /// whole run, both phases of every resource epoch, so it rises by one
    /// with each that is sent.
    fn next_operation<F>(&mut self, mut queue: OperationQueue, effects: &mut Vec<Effect<F>>) {
        loop {
            if let Some((atoms, operation)) = queue.rest.pop_front() {
                debug_assert!(
                    !atoms.is_empty(),
                    "an operation runs for no atom, so its failure would name none",
                );
                let index = (queue.operation_epoch, queue.next);
                queue.next += 1;
                effects.push(Effect::Emit(AppUpdate::OperationApplyStart { index }));
                effects.push(Effect::RunOperation { index, operation });
                self.stage = Stage::Operating {
                    index,
                    atoms,
                    queue,
                };
                return;
            }
            let Some(operations) = queue.later.pop_front() else {
                return self.end_phase(queue.resource_epoch, queue.phase, effects);
            };
            queue.operation_epoch = self.operation_epochs_sent;
            queue.next = 0;
            self.operation_epochs_sent += 1;
            effects.push(Effect::Emit(AppUpdate::OperationsApplyEpochAdded {
                epoch_index: queue.operation_epoch,
                resource_epoch: queue.resource_epoch,
                phase: queue.phase,
                operations: operations
                    .iter()
                    .map(|(_, operation)| operation.clone())
                    .collect(),
            }));
            queue.rest = operations.into();
        }
    }

    /// A phase's operations have all run. After the change phase comes the
    /// epoch's on-change phase, and after that the next epoch. So a
    /// handler fires after the atoms it watches have changed, and before
    /// anything that requires its plan item is probed.
    fn end_phase<F>(&mut self, resource_epoch: usize, phase: Phase, effects: &mut Vec<Effect<F>>) {
        match phase {
            Phase::Change => {
                let handlers = self.take_due_handlers(resource_epoch);
                self.begin_phase(resource_epoch, Phase::OnChange, handlers, effects);
            }
            Phase::OnChange => self.begin_epoch(resource_epoch + 1, effects),
        }
    }

    /// The handlers due in this epoch, each with the atoms that fired it,
    /// so that a handler that fails marks those and no sibling that stood.
    /// A branch's changed atoms are taken as its handlers are, and a
    /// branch has one last epoch, so a handler fires once.
    fn take_due_handlers(&mut self, resource_epoch: usize) -> Vec<Attributed<PlanTree<Operation>>> {
        let mut due = Vec::new();
        for (branch, latest) in &self.latest_epoch_by_branch {
            if *latest != resource_epoch {
                continue;
            }
            let Some(trigger_atoms) = self.changed_atoms_by_branch.remove(branch) else {
                continue;
            };
            debug_assert!(
                !trigger_atoms.is_empty(),
                "a handler is due with no atom that fired it",
            );
            let handlers = match self.tree.get(*branch) {
                Ok(PlanFlatTreeNode::Branch { meta, .. }) => &meta.handlers,
                _ => unreachable!("`latest_epoch_by_branch` holds branches with handlers alone"),
            };
            due.extend(handlers.iter().cloned().map(|handler| {
                (
                    trigger_atoms.clone(),
                    PlanTree::Leaf {
                        meta: PlanMeta::default(),
                        node: handler,
                    },
                )
            }));
        }
        due
    }

    /// The change set of a preview whose every epoch is diffed: the answer
    /// kept for each atom, and the handlers of every branch under which an
    /// atom would change. An apply fires those handlers in each branch's
    /// last epoch, and no others, where the machine is as it was probed.
    fn take_change_set(&mut self) -> ChangeSet {
        let handlers = self
            .changed_atoms_by_branch
            .iter()
            .map(|(branch, atoms)| {
                let meta = match self.tree.get(*branch) {
                    Ok(PlanFlatTreeNode::Branch { meta, .. }) => meta,
                    _ => unreachable!("an atom's change is recorded under a branch with handlers"),
                };
                FiredHandler {
                    item: meta
                        .item_path()
                        .expect("a branch with handlers is a plan item's")
                        .clone(),
                    // A set of arena indices, so sorted here by key.
                    atoms: atoms
                        .iter()
                        .map(|&atom| self.key_of(atom))
                        .collect::<BTreeSet<_>>()
                        .into_iter()
                        .collect(),
                    operations: meta.handlers.clone(),
                }
            })
            .collect();
        ChangeSet::new(std::mem::take(&mut self.answers), handlers)
    }
}

impl Stage {
    /// What the run is doing, for the message of an input it did not ask
    /// for.
    fn name(&self) -> &'static str {
        match self {
            Stage::Probing { .. } => "probing",
            Stage::Asking { .. } => "asking for an approval",
            Stage::Operating { .. } => "running an operation",
            Stage::Ended => "ended",
        }
    }
}

impl<F> Input<F> {
    fn name(&self) -> &'static str {
        match self {
            Input::Probed { .. } => "a probe's answer",
            Input::OperationDone(_) => "an operation's end",
            Input::Approved => "an approval",
            Input::Cancelled => "a cancel",
        }
    }
}

/// Tag every leaf of a subtree of operations with `atoms`, and keep each
/// branch's meta, so that the atoms an operation runs for go with it
/// through `compute_epochs` and the merge.
fn tag_subtree_with_atoms(
    atoms: &BTreeSet<usize>,
    subtree: PlanTree<Operation>,
) -> PlanTree<Attributed<Operation>> {
    match subtree {
        Tree::Leaf { meta, node } => Tree::Leaf {
            meta,
            node: (atoms.clone(), node),
        },
        Tree::Branch { meta, children } => Tree::Branch {
            meta,
            children: children
                .into_iter()
                .map(|c| tag_subtree_with_atoms(atoms, c))
                .collect(),
        },
    }
}

/// Merge an op-epoch's worth of attributed ops, preserving each merged op's
/// source-atom attribution.
///
/// `Operation::merge` partitions inputs by family and produces outputs of
/// the same family, so we record the per-family atom-set union pre-merge
/// and look it back up per merged op. Distinct ops within a family (e.g.
/// `apt install` vs `apt remove`) all inherit that family-wide union -
/// over-attribution that is acceptable since apply halts on the first
/// failure anyway.
fn merge_with_attributions(ops: Vec<Attributed<Operation>>) -> Vec<Attributed<Operation>> {
    let mut atoms_per_family: HashMap<Discriminant<Operation>, BTreeSet<usize>> = HashMap::new();
    let plain_ops: Vec<Operation> = ops
        .into_iter()
        .map(|(atoms, op)| {
            atoms_per_family
                .entry(std::mem::discriminant(&op))
                .or_default()
                .extend(atoms);
            op
        })
        .collect();

    Operation::merge(plain_ops)
        .into_iter()
        .map(|op| {
            let atoms = atoms_per_family
                .get(&std::mem::discriminant(&op))
                .cloned()
                .unwrap_or_default();
            (atoms, op)
        })
        .collect()
}

/// Walk up `parent_of` from `from`, the node itself first, until we hit a
/// branch whose `meta.handlers` is non-empty. Returns that branch's arena
/// index, or `None` if neither the node nor an ancestor has handlers.
fn nearest_handler_branch<Node>(
    from: usize,
    parent_of: &HashMap<usize, usize>,
    flat: &PlanFlatTree<Node>,
) -> Option<usize>
where
    Node: Clone,
{
    let mut cur = Some(from);
    while let Some(idx) = cur {
        if let Ok(PlanFlatTreeNode::Branch { meta, .. }) = flat.get(idx)
            && !meta.handlers.is_empty()
        {
            return Some(idx);
        }
        cur = parent_of.get(&idx).copied();
    }
    None
}

/// For each atom, the branches whose handlers a change to it fires: for
/// each plan item that declares the atom, the nearest branch with
/// handlers, from the item's own branch up. An atom of which no item has
/// handlers has no entry.
///
/// An atom that several items declare stands under the first of them
/// alone, so each item is found by its path, and not by where the atom
/// stands.
fn build_handler_branches_of(flat: &PlanFlatTree<Atom>) -> HashMap<usize, BTreeSet<usize>> {
    let parent_of = flat.parent_of();
    let item_index: HashMap<&PlanPath, usize> = flat
        .nodes_indexed()
        .filter_map(|(index, node)| {
            let (PlanFlatTreeNode::Branch { meta, .. } | PlanFlatTreeNode::Leaf { meta, .. }) =
                node;
            meta.item_path().map(|path| (path, index))
        })
        .collect();

    let mut handler_branches_of = HashMap::new();
    for (index, node) in flat.nodes_indexed() {
        let PlanFlatTreeNode::Leaf { node: atom, .. } = node else {
            continue;
        };
        let branches: BTreeSet<usize> = atom
            .paths
            .iter()
            .filter_map(|path| {
                let item = *item_index
                    .get(path)
                    .expect("each path of an atom is that of a plan item in the tree");
                nearest_handler_branch(item, &parent_of, flat)
            })
            .collect();
        if !branches.is_empty() {
            handler_branches_of.insert(index, branches);
        }
    }
    handler_branches_of
}

/// For every handler-bearing plan-item branch that an atom in `epochs`
/// fires, record the max resource-epoch any such atom appears in. Used by
/// the on-change phase to decide when to fire each branch's handlers.
fn build_latest_epoch_by_branch(
    epochs: &[Vec<(usize, Resource)>],
    handler_branches_of: &HashMap<usize, BTreeSet<usize>>,
) -> BTreeMap<usize, usize> {
    let mut latest: BTreeMap<usize, usize> = BTreeMap::new();
    for (epoch_idx, atoms) in epochs.iter().enumerate() {
        for (atom_idx, _) in atoms {
            for &branch_idx in handler_branches_of.get(atom_idx).into_iter().flatten() {
                latest
                    .entry(branch_idx)
                    .and_modify(|e| *e = (*e).max(epoch_idx))
                    .or_insert(epoch_idx);
            }
        }
    }
    latest
}

/// Cap on the number of [`ChangeLabel`]s the producer includes in an
/// [`EpochSummary`]. Beyond this the count survives via
/// `truncated_count`, so the consumer can show "and N more". Sized for a
/// reasonable terminal screen of "what's about to apply".
const MAX_CHANGE_LABELS: usize = 16;

/// Build an [`EpochSummary`] for the confirm prompt, truncating
/// `change_labels` at [`MAX_CHANGE_LABELS`] so a wide-fanout epoch can't
/// produce an unbounded wire payload.
fn build_epoch_summary(
    atoms_total: usize,
    atoms_changed: usize,
    handlers_pending: usize,
    mut change_labels: Vec<ChangeLabel>,
) -> EpochSummary {
    let truncated_count = change_labels.len().saturating_sub(MAX_CHANGE_LABELS);
    if change_labels.len() > MAX_CHANGE_LABELS {
        change_labels.truncate(MAX_CHANGE_LABELS);
    }
    EpochSummary {
        atoms_total,
        atoms_changed,
        handlers_pending,
        change_labels,
        truncated_count,
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use lusid_apply_stdio::ChangeKind;
    use lusid_operation::operations::command::{CommandExecutor, CommandOperation};
    use lusid_operation::operations::file::FilePath;
    use lusid_plan::{PlanId, merge_atoms};
    use lusid_resource::file::{FileResource, FileState, FileStateError};

    use super::*;

    /// Why an operation failed, as a test's driver says it: a message alone.
    type Failure = &'static str;

    /// An atom that wants the file at `path` to be there. Probed as
    /// absent it changes, by one operation, and probed as present it
    /// stands.
    fn file(path: &str) -> Resource {
        Resource::File(FileResource::Present {
            path: FilePath::new(path),
            sudo: false,
        })
    }

    fn absent() -> ResourceState {
        ResourceState::File(FileState::Absent)
    }

    fn present() -> ResourceState {
        ResourceState::File(FileState::Present)
    }

    fn probed(atom: usize, state: ResourceState) -> Input<Failure> {
        Input::Probed {
            atom,
            found: Ok(state),
        }
    }

    /// A plan item at the path `id`, with `handlers`, whose atoms are a
    /// file at each of `paths`.
    fn item(id: &str, handlers: Vec<Operation>, paths: &[&str]) -> PlanTree<Resource> {
        PlanTree::Branch {
            meta: PlanMeta {
                id: Some(PlanNodeId::PlanItem {
                    path: id.parse().expect("the test's path is one"),
                    plan_id: PlanId::Path(PathBuf::from("test.lusid")),
                }),
                handlers,
                ..PlanMeta::default()
            },
            children: paths.iter().copied().map(resource_leaf).collect(),
        }
    }

    /// The tree a run is given: `tree` with its atoms named, and those of
    /// one key as one atom.
    fn atoms(tree: PlanTree<Resource>) -> PlanTree<Atom> {
        merge_atoms(&tree).expect("the test's atoms agree, and have an order")
    }

    /// What a run is told its atoms require: each pair is an atom, and an
    /// atom it requires directly.
    fn requires(pairs: &[(usize, usize)]) -> HashMap<usize, BTreeSet<usize>> {
        let mut requires: HashMap<usize, BTreeSet<usize>> = HashMap::new();
        for &(atom, required) in pairs {
            requires.entry(atom).or_default().insert(required);
        }
        requires
    }

    /// Three items of one file each. In the arena the root is 0, the items
    /// are 1, 3 and 5, and their atoms are 2 (`/a`), 4 (`/b`) and 6
    /// (`/c`). `/a` and `/b` are in epoch 0 and `/c` in epoch 1, since
    /// `/c` requires `/a`.
    fn two_epochs() -> (Run, Vec<Effect<Failure>>) {
        two_epochs_with(Writes::On)
    }

    /// [`two_epochs`], as an apply or as a preview.
    fn two_epochs_with(writes: Writes) -> (Run, Vec<Effect<Failure>>) {
        let tree = plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]);
        let epochs = vec![
            vec![(2, file("/a")), (4, file("/b"))],
            vec![(6, file("/c"))],
        ];
        Run::start(atoms(tree), epochs, requires(&[(6, 2)]), writes)
    }

    /// One line for each effect: an event by its name on the wire and what
    /// it is about, and each other effect behind an arrow. An effect that
    /// asks for an epoch's probes is one line, which gives each atom's
    /// address and the event its probe starts with. An event names an
    /// atom by its key, as `file:/a`.
    fn told(effects: &[Effect<Failure>]) -> Vec<String> {
        effects
            .iter()
            .map(|effect| match effect {
                Effect::Emit(event) => sent(event),
                Effect::Probe {
                    resource_epoch,
                    probes,
                } => {
                    let probes: Vec<String> = probes
                        .iter()
                        .map(|probe| format!("{} ({})", probe.atom, sent(&probe.started)))
                        .collect();
                    format!("-> probe, of epoch {resource_epoch}: {}", probes.join(", "))
                }
                Effect::AskApproval => "-> ask".to_string(),
                Effect::RunOperation {
                    index: (epoch, nth),
                    ..
                } => format!("-> run {epoch}.{nth}"),
                Effect::End(Ending::Succeeded { had_changes: true }) => {
                    "-> end: succeeded, with changes".to_string()
                }
                Effect::End(Ending::Succeeded { had_changes: false }) => {
                    "-> end: succeeded, with no change".to_string()
                }
                Effect::End(Ending::Aborted { resource_epoch }) => {
                    format!("-> end: aborted at epoch {resource_epoch}")
                }
                Effect::End(Ending::ProbeFailed { atom, .. }) => {
                    format!("-> end: the probe of {atom} failed")
                }
                Effect::End(Ending::OperationFailed { atoms, failure }) => {
                    let atoms: Vec<String> = atoms.iter().map(AtomKey::to_string).collect();
                    format!(
                        "-> end: an operation failed for {}: {failure}",
                        atoms.join(", ")
                    )
                }
                Effect::End(Ending::Unordered(error)) => format!("-> end: unordered: {error}"),
            })
            .collect()
    }

    /// Feed the run one input, and say what it leads to.
    fn step(run: &mut Run, input: Input<Failure>) -> Vec<String> {
        told(&run.step(input))
    }

    fn sent(event: &AppUpdate) -> String {
        match event {
            AppUpdate::ResourceStatesNodeStart { atom } => {
                format!("ResourceStatesNodeStart {atom}")
            }
            AppUpdate::ResourceStatesNodeComplete { atom, state } => {
                format!("ResourceStatesNodeComplete {atom}: {state}")
            }
            AppUpdate::ResourceChangesNode { atom, change } => match change {
                Some(_) => format!("ResourceChangesNode {atom}: a change"),
                None => format!("ResourceChangesNode {atom}: no change"),
            },
            AppUpdate::OperationsNode { atom, .. } => format!("OperationsNode {atom}"),
            AppUpdate::EpochReady {
                resource_epoch,
                summary,
            } => format!(
                "EpochReady {resource_epoch}: {} of {} atoms change, {} handlers due",
                summary.atoms_changed, summary.atoms_total, summary.handlers_pending,
            ),
            AppUpdate::OperationsApplyEpochAdded {
                epoch_index,
                resource_epoch,
                phase,
                operations,
            } => format!(
                "OperationsApplyEpochAdded {epoch_index}: epoch {resource_epoch}, {phase:?}, {} operations",
                operations.len(),
            ),
            AppUpdate::OperationApplyStart {
                index: (epoch, nth),
            } => format!("OperationApplyStart {epoch}.{nth}"),
            AppUpdate::OperationApplyComplete {
                index: (epoch, nth),
                error,
            } => match error {
                None => format!("OperationApplyComplete {epoch}.{nth}"),
                Some(error) => format!("OperationApplyComplete {epoch}.{nth}: {error}"),
            },
            AppUpdate::ResourceApplyFailed { atom, error } => {
                format!("ResourceApplyFailed {atom}: {error}")
            }
            AppUpdate::ChangeSet(change_set) => {
                let said = change_set.answers().iter().map(|answer| {
                    let found = if answer.is_change() {
                        "changes"
                    } else if answer.is_unknown() {
                        "is unknown"
                    } else {
                        "stands"
                    };
                    let follows = if answer.follows_a_change {
                        ", after an earlier change"
                    } else {
                        ""
                    };
                    format!("{} {found}{follows}", answer.atom)
                });
                let fired = change_set.handlers().iter().map(|fired| {
                    let atoms: Vec<String> = fired.atoms.iter().map(AtomKey::to_string).collect();
                    format!(
                        "{} fires {} operations for {}",
                        fired.item,
                        fired.operations.len(),
                        atoms.join(", ")
                    )
                });
                let said: Vec<String> = said.chain(fired).collect();
                format!("ChangeSet: {}", said.join("; "))
            }
            other => panic!("the core sends no {other:?}"),
        }
    }

    #[test]
    fn a_run_of_two_epochs_is_stepped_to_its_end_with_its_effects_in_order() {
        let (mut run, opening) = two_epochs();
        assert_eq!(
            told(&opening),
            [
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), 4 (ResourceStatesNodeStart file:/b)"
            ],
        );

        // The probes come back in the other order. Nothing is said until
        // both are in, and then the atoms are taken in the epoch's order.
        assert_eq!(step(&mut run, probed(4, present())), [] as [&str; 0]);
        assert_eq!(
            step(&mut run, probed(2, absent())),
            [
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "EpochReady 0: 1 of 2 atoms change, 0 handlers due",
                "-> ask",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 0: epoch 0, Change, 1 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 0.0",
                "-> probe, of epoch 1: 6 (ResourceStatesNodeStart file:/c)",
            ],
        );
        assert_eq!(
            step(&mut run, probed(6, absent())),
            [
                "ResourceStatesNodeComplete file:/c: Absent",
                "ResourceChangesNode file:/c: a change",
                "OperationsNode file:/c",
                "EpochReady 1: 1 of 1 atoms change, 0 handlers due",
                "-> ask",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 1: epoch 1, Change, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "-> end: succeeded, with changes",
            ],
        );
    }

    /// A preview probes every epoch before anything is changed: `/c`, in
    /// epoch 1, is probed with the change to `/a` in epoch 0 not made, and
    /// its change is predicted all the same. Nothing is asked and no
    /// operation is run, and the run ends by sending the change set.
    #[test]
    fn a_preview_is_stepped_to_its_end_and_asks_for_no_approval_and_no_operation() {
        let (mut run, opening) = two_epochs_with(Writes::Off);
        let mut effects = opening;
        effects.extend(run.step(probed(4, present())));
        effects.extend(run.step(probed(2, absent())));
        effects.extend(run.step(probed(6, absent())));

        assert_eq!(
            told(&effects),
            [
                "-> probe, of epoch 0: 2 (ResourceStatesNodeStart file:/a), 4 (ResourceStatesNodeStart file:/b)",
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "-> probe, of epoch 1: 6 (ResourceStatesNodeStart file:/c)",
                "ResourceStatesNodeComplete file:/c: Absent",
                "ResourceChangesNode file:/c: a change",
                "OperationsNode file:/c",
                "ChangeSet: file:/a changes; file:/b stands; file:/c changes, after an earlier change",
                "-> end: succeeded, with no change",
            ],
        );
        assert!(
            !effects
                .iter()
                .any(|effect| matches!(effect, Effect::RunOperation { .. } | Effect::AskApproval)),
            "a preview asked for an operation or an approval",
        );
    }

    /// The handler of an item fires where an atom of the item would
    /// change, whichever epoch the atom is in, so the change set holds it
    /// with the atoms that fire it. Where no atom of the item would
    /// change, it holds no handler.
    #[test]
    fn a_preview_s_change_set_holds_each_handler_that_would_fire() {
        let (mut run, _) = item_with_a_handler_with(Writes::Off);
        step(&mut run, probed(2, absent()));
        assert_eq!(
            step(&mut run, probed(3, present())),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "ChangeSet: file:/a changes; file:/b stands, after an earlier change; \
                 conf fires 1 operations for file:/a",
                "-> end: succeeded, with no change",
            ],
        );

        let (mut run, _) = item_with_a_handler_with(Writes::Off);
        step(&mut run, probed(2, present()));
        assert_eq!(
            step(&mut run, probed(3, present()))
                .get(2)
                .map(String::as_str),
            Some("ChangeSet: file:/a stands; file:/b stands"),
        );
    }

    /// The answer of a probe that could not start its program: `sudo`, for
    /// a file under `sudo: true`. A file's type says of it that the atom
    /// cannot be probed yet.
    fn cannot_probe_yet(atom: usize) -> Input<Failure> {
        let spawn = lusid_cmd::CommandError::Spawn {
            command: "sudo -n sh".into(),
            error: std::io::ErrorKind::NotFound.into(),
        };
        let error = ResourceStateError::File(FileStateError::Probe(spawn.into()));
        assert!(error.cannot_probe_yet(), "{error}");
        Input::Probed {
            atom,
            found: Err(error),
        }
    }

    /// The atoms whose probe `effects` asks for as one that may leave its
    /// atom unknown.
    fn may_be_unknown(effects: &[Effect<Failure>]) -> Vec<usize> {
        let probes = effects.iter().filter_map(|effect| match effect {
            Effect::Probe { probes, .. } => Some(probes),
            _ => None,
        });
        probes
            .flatten()
            .filter(|probe| probe.may_be_unknown)
            .map(|probe| probe.atom)
            .collect()
    }

    /// `/c` requires `/a`, which would change, and the probe of `/c`
    /// cannot be made yet. So `/c` is unknown: it has no event of its
    /// epoch, and the change set answers for it with no kind.
    #[test]
    fn a_preview_answers_unknown_for_an_atom_that_cannot_be_probed_until_what_it_requires_is_applied()
     {
        let (mut run, _) = two_epochs_with(Writes::Off);
        step(&mut run, probed(4, present()));
        let next = run.step(probed(2, absent()));
        assert_eq!(may_be_unknown(&next), [6]);

        assert_eq!(
            step(&mut run, cannot_probe_yet(6)),
            [
                "ChangeSet: file:/a changes; file:/b stands; file:/c is unknown, after an earlier change",
                "-> end: succeeded, with no change",
            ],
        );
    }

    /// `/c` requires `/a` alone, which stands. `/b` would change, in the
    /// epoch before `/c`, and `/c` does not require it. So nothing that is
    /// still to be applied can put there what the probe of `/c` met
    /// missing, and the probe has failed. So has the probe of an atom that
    /// requires nothing.
    #[test]
    fn a_probe_that_cannot_be_made_has_failed_where_nothing_its_atom_requires_is_still_to_be_applied()
     {
        let (mut run, _) = two_epochs_with(Writes::Off);
        step(&mut run, probed(2, present()));
        let next = run.step(probed(4, absent()));
        assert_eq!(may_be_unknown(&next), [] as [usize; 0]);
        assert_eq!(
            step(&mut run, cannot_probe_yet(6)),
            ["-> end: the probe of file:/c failed"],
        );

        let (mut run, opening) = two_epochs_with(Writes::Off);
        assert_eq!(may_be_unknown(&opening), [] as [usize; 0]);
        assert_eq!(
            step(&mut run, cannot_probe_yet(2)),
            ["-> end: the probe of file:/a failed"],
        );
    }

    /// Unknown is kept for a probe whose type says it cannot be made yet.
    /// A probe that fails any other way has failed, whatever its atom
    /// requires.
    #[test]
    fn a_probe_that_fails_another_way_has_failed_though_what_its_atom_requires_would_change() {
        let (mut run, _) = two_epochs_with(Writes::Off);
        step(&mut run, probed(4, present()));
        step(&mut run, probed(2, absent()));
        let unreadable =
            ResourceStateError::File(FileStateError::MissingSecret { name: "key".into() });
        assert!(!unreadable.cannot_probe_yet());

        assert_eq!(
            step(
                &mut run,
                Input::Probed {
                    atom: 6,
                    found: Err(unreadable),
                }
            ),
            ["-> end: the probe of file:/c failed"],
        );
    }

    /// A preview of three items of one file each, in a chain: `/b` (4)
    /// requires `/a` (2), and `/c` (6) requires `/b`.
    fn chain() -> Run {
        let tree = plain_branch(vec![
            item("a", vec![], &["/a"]),
            item("b", vec![], &["/b"]),
            item("c", vec![], &["/c"]),
        ]);
        let epochs = vec![
            vec![(2, file("/a"))],
            vec![(4, file("/b"))],
            vec![(6, file("/c"))],
        ];
        let requires = requires(&[(4, 2), (6, 4)]);
        Run::start::<Failure>(atoms(tree), epochs, requires, Writes::Off).0
    }

    /// What an atom requires reaches as far back as the chain does: `/c`
    /// requires `/a` through `/b`. So `/c` is unknown where `/a` would
    /// change, whether `/b` stands or is unknown itself.
    #[test]
    fn an_atom_is_unknown_where_something_it_requires_through_another_atom_is_still_to_be_applied()
    {
        let mut run = chain();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, present()));
        assert_eq!(
            step(&mut run, cannot_probe_yet(6))
                .first()
                .map(String::as_str),
            Some(
                "ChangeSet: file:/a changes; file:/b stands, after an earlier change; \
                 file:/c is unknown, after an earlier change"
            ),
        );

        let mut run = chain();
        step(&mut run, probed(2, absent()));
        let next = run.step(cannot_probe_yet(4));
        assert_eq!(may_be_unknown(&next), [6]);
        assert_eq!(
            step(&mut run, cannot_probe_yet(6))
                .first()
                .map(String::as_str),
            Some(
                "ChangeSet: file:/a changes; file:/b is unknown, after an earlier change; \
                 file:/c is unknown, after an earlier change"
            ),
        );

        // With `/a` as the plan wants it, nothing in the chain is still
        // to be applied.
        let mut run = chain();
        step(&mut run, probed(2, present()));
        step(&mut run, probed(4, present()));
        assert_eq!(
            step(&mut run, cannot_probe_yet(6)),
            ["-> end: the probe of file:/c failed"],
        );
    }

    /// An apply probes `/c` after the change to `/a` has been made, so
    /// nothing `/c` requires is still to be applied, and a probe that
    /// cannot be made has failed, as it always has.
    #[test]
    fn an_apply_s_probe_that_cannot_be_made_has_failed() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, present()));
        step(&mut run, Input::Approved);
        let next = run.step(Input::OperationDone(Ok(())));
        assert_eq!(may_be_unknown(&next), [] as [usize; 0]);

        assert_eq!(
            step(&mut run, cannot_probe_yet(6)),
            ["-> end: the probe of file:/c failed"],
        );
    }

    /// Both atoms of epoch 0 change, by two file operations in one
    /// operation epoch. An operation is charged to every atom of its
    /// family in the operation epoch, so each of the two runs for both
    /// atoms.
    #[test]
    fn a_failed_operation_ends_the_run_as_failed_and_names_its_atoms() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 0: epoch 0, Change, 2 operations",
                "OperationApplyStart 0.0",
                "-> run 0.0",
            ],
        );

        // Neither the second operation nor the probe of epoch 1 is asked
        // for.
        assert_eq!(
            step(&mut run, Input::OperationDone(Err("disk full"))),
            [
                "OperationApplyComplete 0.0: disk full",
                "ResourceApplyFailed file:/a: disk full",
                "ResourceApplyFailed file:/b: disk full",
                "-> end: an operation failed for file:/a, file:/b: disk full",
            ],
        );
    }

    #[test]
    fn a_failed_probe_ends_the_run_as_failed_and_names_its_atom() {
        let (mut run, _) = two_epochs();
        let unreadable = ResourceStateError::File(FileStateError::MissingSecret {
            name: "key".to_string(),
        });
        let failed = Input::Probed {
            atom: 4,
            found: Err(unreadable),
        };
        assert_eq!(
            step(&mut run, failed),
            ["-> end: the probe of file:/b failed"]
        );
        // The probe that was still out comes back to a run that has ended.
        assert_eq!(step(&mut run, probed(2, absent())), [] as [&str; 0]);
    }

    /// The cancel comes while the first of the epoch's two operations is
    /// out.
    #[test]
    fn a_cancel_in_the_middle_of_an_epoch_ends_the_run_as_aborted() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));
        step(&mut run, probed(4, absent()));
        assert_eq!(
            step(&mut run, Input::Approved).last().map(String::as_str),
            Some("-> run 0.0"),
        );

        assert_eq!(
            step(&mut run, Input::Cancelled),
            ["-> end: aborted at epoch 0"],
        );
        // The operation that was out ends after the run has: the second
        // operation is not asked for, nor the probe of epoch 1.
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [] as [&str; 0],
        );
    }

    #[test]
    fn a_cancel_while_probes_are_out_asks_for_nothing_more() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));

        assert_eq!(
            step(&mut run, Input::Cancelled),
            ["-> end: aborted at epoch 0"],
        );
        assert_eq!(step(&mut run, probed(4, absent())), [] as [&str; 0]);
    }

    /// A no to the ask, which is the one cancel the worker's binary
    /// feeds: before any operation of the epoch.
    #[test]
    fn a_cancel_at_the_ask_ends_the_run_before_the_epoch_s_operations() {
        let (mut run, _) = two_epochs();
        step(&mut run, probed(2, absent()));
        assert_eq!(
            step(&mut run, probed(4, present()))
                .last()
                .map(String::as_str),
            Some("-> ask"),
        );

        assert_eq!(
            step(&mut run, Input::Cancelled),
            ["-> end: aborted at epoch 0"],
        );
    }

    /// One item with a handler and two atoms, `/a` (2) in epoch 0 and `/b`
    /// (3) in epoch 1.
    fn item_with_a_handler() -> (Run, Vec<Effect<Failure>>) {
        item_with_a_handler_with(Writes::On)
    }

    /// [`item_with_a_handler`], as an apply or as a preview.
    fn item_with_a_handler_with(writes: Writes) -> (Run, Vec<Effect<Failure>>) {
        let tree = plain_branch(vec![item("conf", vec![handler_op()], &["/a", "/b"])]);
        let epochs = vec![vec![(2, file("/a"))], vec![(3, file("/b"))]];
        Run::start(atoms(tree), epochs, requires(&[(3, 2)]), writes)
    }

    #[test]
    fn a_handler_fires_once_after_its_item_s_last_atom_and_only_on_a_change() {
        // Both atoms change. Epoch 0 ends with no handler fired, though an
        // atom of the item has changed: the item's last atom is in epoch 1.
        let (mut run, _) = item_with_a_handler();
        assert_eq!(
            step(&mut run, probed(2, absent())),
            [
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "EpochReady 0: 1 of 1 atoms change, 0 handlers due",
                "-> ask",
            ],
        );
        step(&mut run, Input::Approved);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 0.0",
                "-> probe, of epoch 1: 3 (ResourceStatesNodeStart file:/b)",
            ],
        );

        // In epoch 1 the handler is due. It runs once, after the epoch's
        // own change.
        assert_eq!(
            step(&mut run, probed(3, absent())),
            [
                "ResourceStatesNodeComplete file:/b: Absent",
                "ResourceChangesNode file:/b: a change",
                "OperationsNode file:/b",
                "EpochReady 1: 1 of 1 atoms change, 1 handlers due",
                "-> ask",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 1: epoch 1, Change, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "OperationsApplyEpochAdded 2: epoch 1, OnChange, 1 operations",
                "OperationApplyStart 2.0",
                "-> run 2.0",
            ],
        );
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 2.0",
                "-> end: succeeded, with changes",
            ],
        );

        // Neither atom changes: no epoch asks, and the handler never
        // fires.
        let (mut run, _) = item_with_a_handler();
        assert_eq!(
            step(&mut run, probed(2, present())),
            [
                "ResourceStatesNodeComplete file:/a: Present",
                "ResourceChangesNode file:/a: no change",
                "-> probe, of epoch 1: 3 (ResourceStatesNodeStart file:/b)",
            ],
        );
        assert_eq!(
            step(&mut run, probed(3, present())),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "-> end: succeeded, with no change",
            ],
        );
    }

    /// Only the first atom changes. The handler waits for the item's last
    /// atom all the same, and its epoch asks though no atom of it changes.
    #[test]
    fn a_handler_whose_item_changed_in_an_earlier_epoch_makes_its_last_epoch_ask() {
        let (mut run, _) = item_with_a_handler();
        step(&mut run, probed(2, absent()));
        step(&mut run, Input::Approved);
        step(&mut run, Input::OperationDone(Ok(())));

        assert_eq!(
            step(&mut run, probed(3, present())),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "EpochReady 1: 0 of 1 atoms change, 1 handlers due",
                "-> ask",
            ],
        );
        assert_eq!(
            step(&mut run, Input::Approved),
            [
                "OperationsApplyEpochAdded 1: epoch 1, OnChange, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
    }

    /// The shell command of each operation `effects` asks to run.
    fn commands(effects: &[Effect<Failure>]) -> Vec<&str> {
        effects
            .iter()
            .filter_map(|effect| match effect {
                Effect::RunOperation {
                    operation: Operation::Command(operation),
                    ..
                } => Some(operation.command.as_str()),
                _ => None,
            })
            .collect()
    }

    /// `one` and `again` both declare `/a`, which is one atom (2), under
    /// `one` (1). `again` (3) declares `/b` (4) too, in epoch 1. Each item
    /// has a handler of its own, which fires in its item's last epoch:
    /// that of `one` in epoch 0, and that of `again` in epoch 1, though
    /// `/b` does not change, and though `/a` does not stand under it.
    #[test]
    fn a_change_to_an_atom_that_two_items_declare_fires_a_handler_of_each_item_once() {
        let tree = plain_branch(vec![
            item("one", vec![shell_op("reload one")], &["/a"]),
            item("again", vec![shell_op("reload again")], &["/a", "/b"]),
        ]);
        let epochs = vec![vec![(2, file("/a"))], vec![(4, file("/b"))]];
        let (mut run, _) =
            Run::start::<Failure>(atoms(tree), epochs, requires(&[(4, 2)]), Writes::On);

        assert_eq!(
            step(&mut run, probed(2, absent())),
            [
                "ResourceStatesNodeComplete file:/a: Absent",
                "ResourceChangesNode file:/a: a change",
                "OperationsNode file:/a",
                "EpochReady 0: 1 of 1 atoms change, 1 handlers due",
                "-> ask",
            ],
        );
        step(&mut run, Input::Approved);
        let on_change = run.step(Input::OperationDone(Ok(())));
        assert_eq!(
            told(&on_change),
            [
                "OperationApplyComplete 0.0",
                "OperationsApplyEpochAdded 1: epoch 0, OnChange, 1 operations",
                "OperationApplyStart 1.0",
                "-> run 1.0",
            ],
        );
        assert_eq!(commands(&on_change), ["reload one"]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 1.0",
                "-> probe, of epoch 1: 4 (ResourceStatesNodeStart file:/b)",
            ],
        );

        assert_eq!(
            step(&mut run, probed(4, present())),
            [
                "ResourceStatesNodeComplete file:/b: Present",
                "ResourceChangesNode file:/b: no change",
                "EpochReady 1: 0 of 1 atoms change, 1 handlers due",
                "-> ask",
            ],
        );
        let on_change = run.step(Input::Approved);
        assert_eq!(
            told(&on_change),
            [
                "OperationsApplyEpochAdded 2: epoch 1, OnChange, 1 operations",
                "OperationApplyStart 2.0",
                "-> run 2.0",
            ],
        );
        assert_eq!(commands(&on_change), ["reload again"]);
        assert_eq!(
            step(&mut run, Input::OperationDone(Ok(()))),
            [
                "OperationApplyComplete 2.0",
                "-> end: succeeded, with changes",
            ],
        );
    }

    #[test]
    fn a_run_of_no_epochs_ends_at_its_start_with_no_change() {
        let (_, opening) = Run::start::<Failure>(
            atoms(plain_branch(vec![])),
            vec![],
            requires(&[]),
            Writes::On,
        );
        assert_eq!(told(&opening), ["-> end: succeeded, with no change"]);
    }

    #[test]
    #[should_panic(expected = "did not ask for")]
    fn an_input_the_run_did_not_ask_for_is_refused() {
        let (mut run, _) = two_epochs();
        step(&mut run, Input::Approved);
    }

    fn handler_op() -> Operation {
        shell_op("true")
    }

    fn resource_leaf(path: &str) -> PlanTree<Resource> {
        PlanTree::Leaf {
            meta: PlanMeta::default(),
            node: file(path),
        }
    }

    fn handler_branch(children: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        PlanTree::Branch {
            meta: PlanMeta {
                handlers: vec![handler_op()],
                ..PlanMeta::default()
            },
            children,
        }
    }

    fn plain_branch(children: Vec<PlanTree<Resource>>) -> PlanTree<Resource> {
        PlanTree::Branch {
            meta: PlanMeta::default(),
            children,
        }
    }

    /// Pre-order arena layout: root branch is 0; its handler-bearing child
    /// branch is 1; that branch's two leaves are 2 and 3.
    #[test]
    fn parent_of_records_each_node_pointing_at_its_branch() {
        let tree = plain_branch(vec![handler_branch(vec![
            resource_leaf("/a"),
            resource_leaf("/b"),
        ])]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        assert_eq!(parent_of.get(&0), None, "root has no parent entry");
        assert_eq!(
            parent_of.get(&1),
            Some(&0),
            "handler branch's parent is root"
        );
        assert_eq!(
            parent_of.get(&2),
            Some(&1),
            "leaf /a's parent is handler branch"
        );
        assert_eq!(
            parent_of.get(&3),
            Some(&1),
            "leaf /b's parent is handler branch"
        );
    }

    #[test]
    fn nearest_handler_branch_skips_intermediate_no_handler_branches() {
        // root (no handlers) -> handler-bearing branch -> no-handler branch -> leaf.
        // The leaf's nearest handler ancestor is the handler-bearing branch
        // (two parent hops), not the immediate no-handler parent.
        let tree = plain_branch(vec![handler_branch(vec![plain_branch(vec![
            resource_leaf("/a"),
        ])])]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        // Arena layout: 0=root, 1=handler-branch, 2=no-handler-branch, 3=leaf.
        let leaf_idx = 3;
        let handler_branch_idx = 1;
        assert_eq!(
            nearest_handler_branch(leaf_idx, &parent_of, &flat),
            Some(handler_branch_idx),
        );
    }

    #[test]
    fn nearest_handler_branch_returns_nearest_not_outermost() {
        // outer (handlers) -> inner (handlers) -> leaf. The innermost
        // handler-bearing branch wins regardless of how deep the nesting is.
        let tree = plain_branch(vec![handler_branch(vec![handler_branch(vec![
            resource_leaf("/a"),
        ])])]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        // Arena layout: 0=root, 1=outer-handler, 2=inner-handler, 3=leaf.
        let leaf_idx = 3;
        let inner_handler_idx = 2;
        assert_eq!(
            nearest_handler_branch(leaf_idx, &parent_of, &flat),
            Some(inner_handler_idx),
        );
    }

    #[test]
    fn nearest_handler_branch_returns_none_when_no_ancestor_has_handlers() {
        let tree = plain_branch(vec![resource_leaf("/a")]);
        let flat: PlanFlatTree<Resource> = tree.into();
        let parent_of = flat.parent_of();

        assert_eq!(nearest_handler_branch(1, &parent_of, &flat), None);
    }

    #[test]
    fn build_latest_epoch_records_max_epoch_per_handler_branch() {
        // Two atoms of one item with a handler, placed in epochs 0 and 2.
        let tree = plain_branch(vec![item("conf", vec![handler_op()], &["/a", "/b"])]);
        let flat: PlanFlatTree<Atom> = atoms(tree).into();

        // Arena layout: 0=root, 1=the item's branch, 2=leaf /a, 3=leaf /b.
        let epochs = vec![vec![(2, file("/a"))], vec![], vec![(3, file("/b"))]];

        let latest = build_latest_epoch_by_branch(&epochs, &build_handler_branches_of(&flat));
        assert_eq!(latest.get(&1), Some(&2), "branch's latest epoch is 2");
        assert_eq!(
            latest.len(),
            1,
            "only the handler-bearing branch is tracked"
        );
    }

    #[test]
    fn build_latest_epoch_skips_branches_without_handlers() {
        let tree = plain_branch(vec![item("conf", vec![], &["/a"])]);
        let flat: PlanFlatTree<Atom> = atoms(tree).into();

        let epochs = vec![vec![(2, file("/a"))]];
        let latest = build_latest_epoch_by_branch(&epochs, &build_handler_branches_of(&flat));
        assert!(latest.is_empty());
    }

    #[test]
    fn build_epoch_summary_truncates_long_change_lists() {
        let labels: Vec<ChangeLabel> = (0..MAX_CHANGE_LABELS + 5)
            .map(|i| ChangeLabel {
                atom: AtomKey::new("file", format!("/etc/foo-{i}")),
                kind: ChangeKind::Modified,
                summary: "modify".into(),
            })
            .collect();
        let total_labels = labels.len();
        let summary = build_epoch_summary(20, total_labels, 0, labels);
        assert_eq!(summary.change_labels.len(), MAX_CHANGE_LABELS);
        assert_eq!(summary.truncated_count, 5);
        // atoms_changed mirrors the producer's count, not the truncated
        // list length, so the consumer can report "5 changes (showing 16)".
        assert_eq!(summary.atoms_changed, total_labels);
    }

    #[test]
    fn build_epoch_summary_under_cap_keeps_everything() {
        let labels = vec![ChangeLabel {
            atom: AtomKey::new("file", "/etc/foo"),
            kind: ChangeKind::Modified,
            summary: "modify".into(),
        }];
        let summary = build_epoch_summary(1, 1, 0, labels);
        assert_eq!(summary.change_labels.len(), 1);
        assert_eq!(summary.truncated_count, 0);
    }

    fn shell_op(cmd: &str) -> Operation {
        Operation::Command(CommandOperation {
            command: cmd.to_string(),
            executor: CommandExecutor::Shell,
            sudo: false,
        })
    }

    #[test]
    fn tag_subtree_attaches_atoms_to_every_leaf() {
        // Branch with two leaves: every descendant leaf inherits the same
        // atom set; branch metadata is preserved.
        let subtree: PlanTree<Operation> = PlanTree::Branch {
            meta: PlanMeta::default(),
            children: vec![
                PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: shell_op("echo a"),
                },
                PlanTree::Leaf {
                    meta: PlanMeta::default(),
                    node: shell_op("echo b"),
                },
            ],
        };
        let atoms: BTreeSet<usize> = [3, 4].into_iter().collect();
        let tagged = tag_subtree_with_atoms(&atoms, subtree);
        let leaves = collect_leaves(&tagged);
        assert_eq!(leaves.len(), 2);
        for (leaf_atoms, _) in &leaves {
            assert_eq!(leaf_atoms, &atoms);
        }
    }

    fn collect_leaves<T: Clone>(tree: &PlanTree<T>) -> Vec<T> {
        match tree {
            Tree::Leaf { node, .. } => vec![node.clone()],
            Tree::Branch { children, .. } => children.iter().flat_map(collect_leaves).collect(),
        }
    }

    #[test]
    fn merge_with_attributions_unions_atoms_across_dedup() {
        // Two identical Command ops from different atoms collapse to one
        // merged op carrying the union of their atom sets.
        let op = shell_op("reload nginx");
        let merged = merge_with_attributions(vec![
            (BTreeSet::from([1]), op.clone()),
            (BTreeSet::from([7]), op),
        ]);
        assert_eq!(merged.len(), 1);
        let (atoms, _) = &merged[0];
        assert_eq!(atoms, &BTreeSet::from([1, 7]));
    }

    #[test]
    fn merge_with_attributions_keeps_distinct_ops_separate_but_unions_family() {
        // Two distinct Command ops won't dedup, but both inherit the family
        // union - this is the conservative over-attribution noted in the
        // function's doc-comment.
        let merged = merge_with_attributions(vec![
            (BTreeSet::from([1]), shell_op("echo a")),
            (BTreeSet::from([2]), shell_op("echo b")),
        ]);
        assert_eq!(merged.len(), 2);
        for (atoms, _) in &merged {
            assert_eq!(atoms, &BTreeSet::from([1, 2]));
        }
    }

    #[test]
    fn merge_with_attributions_empty_input_is_empty_output() {
        let merged = merge_with_attributions(Vec::new());
        assert!(merged.is_empty());
    }
}
