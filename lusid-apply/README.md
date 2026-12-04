# lusid-apply

Pipeline orchestrator. Loads a plan, builds the atom tree, schedules atoms into dependency epochs, and processes each epoch in order - probing state, computing changes, expanding operations, and executing them - streaming progress as newline-delimited JSON [`AppUpdate`](../apply-stdio)s on stdout. [`lusid`](../lusid) reads the stream: it renders it as a TUI or a plain log, or under `--json` passes it on to a program as its own stdout.

Shipped as both a library (`lusid_apply::apply`) and a binary (`lusid-apply`). Entry point: `src/lib.rs::apply()`.

## Pipeline

1. **Plan** - [`lusid_plan::plan`] evaluates Rimu, produces `PlanTree<ResourceParams>`.
2. **Resources** - each plan node expands into 1+ typed resource atoms ([`map_plan_subitems`] scopes intra-resource ids). `on_change` operations stay on each plan-item branch's `PlanMeta::handlers`; they are not lifted into the atom tree.
3. **Merge** - [`lusid_plan::merge_atoms`] groups the atoms by key, holds that the atoms of each key are equal, and makes one atom of them, which lists the path of every item that declares it. From here a key names one atom. Atoms of one key that differ end the run as a key conflict, and a merge that gives the order a cycle ends it as a dependency error, both before the tree of atoms is sent and before any probe.
4. **Epoch scheduling** - [`lusid_causality::compute_epochs`] orders atoms into topological layers.
5. **Per-epoch processing** - for each layer in order:
   - **Probes**: probe state for the layer's atoms together, then compute the change per atom, in the layer's order. When an atom changes, it is recorded under the plan-item branch of each item that declares it and has `meta.handlers` (`changed_atoms_by_branch`).
   - **Ask**: where an atom changes or a handler is due, send `EpochReady` and read one answer from stdin. Under `--yes` no answer is read, and the layer goes on. A layer with nothing to do asks nothing.
   - **Change phase** (`Phase::Change`): run the change ops through `compute_epochs` + `Operation::merge`, one at a time.
   - **On-change phase** (`Phase::OnChange`): for every handler-bearing branch whose item's latest atom is in this epoch and which has a changed atom recorded, collect its `on_change` operations and apply them through the same merge + apply flow. The on-change phase fires after the change phase's ops complete and before the next epoch's change phase begins, so handlers run strictly after the atoms they watch and strictly before any dependent's atoms.

In an apply, state is probed *per epoch*, not upfront. By the time atoms in epoch N are probed, every atom in epochs 0..N has already been applied, so probes see fresh-from-disk state. This matters when a prior epoch creates the file or installs the package being probed.

Within each epoch, [`Operation::merge`] coalesces like-typed operations (e.g. multiple `apt install` → one multi-package call) per phase. Coalescing does NOT cross epochs; identical operations in two different epochs run twice.

## Preview

`--preview` goes the same road with the writes off. It is step 5 with no ask and no operation: every epoch is probed and diffed, in order, and nothing is changed. So every atom is probed before any change is made.

- **What it finds.** For each atom, no change, a change or unknown. An atom in an epoch that follows a change is probed with that change not made, so its answer is a prediction from what is there now: a file in a directory that is not there yet is a file to add. The change set marks each such answer, as `follows_a_change`.
- **What it cannot know.** An atom is unknown where its probe cannot be made yet and something it requires is still to be applied. Its resource type says the first, from the probe's error: a program the probe starts is not there (`ResourceType::cannot_probe_yet`). The core says the second, from what each atom requires: an atom it requires would change or is unknown itself, or requires one that is. The same error with nothing still to be applied is a failed probe. The [resources reference](../docs/reference/resources.md#probes-a-preview-cannot-make-yet) has each type.
- **What it sends.** The events of the probes and the diffs, as an apply sends them, each change's operations among them (`OperationsNode`). Then one `ChangeSet` event, what the whole plan would change, and the final event. [`apply-stdio`](../apply-stdio/README.md#the-change-set) has the change set's shape and its digest.
- **What it leaves out.** No `EpochReady`, and no event of an epoch's apply: no operation is merged, started or run. It reads nothing from stdin.
- **How it ends.** As succeeded with `had_changes: false`, since it changed nothing, and the worker exits 0 whatever the change set holds. A probe that fails ends it as it ends any run, with the atom named and no change set sent.
- **Beside other flags.** `--preview` is refused beside `--yes`, which has nothing to answer, and beside `--parse-only`.

A preview applies nothing, so a probe must write nothing a plan manages. One probe is no free read: a `@resource/command` item's probe runs the plan's own `is_installed`, and lusid cannot know what that command does. Write an `is_installed` that only reads.

## The core and the driver

Steps 1 to 4 load and plan, and read the project's files. Step 5 is a core and a driver.

- **The core** (`src/run.rs`, `Run`) decides. It holds where the run stands: which atoms are probed, which epoch waits on an approval, which operation is out. `Run::step` takes one input and returns the effects to do, in order. It reads no machine, no clock and no stream, so its tests step a whole run, a failure and a cancel included, with values alone.
- **A preview** is the same core, started with `Writes::Off`. It asks for every epoch's probes, and never for an approval or an operation. It keeps each atom's answer as it diffs, and its last event before the end is the change set. It marks the probe of each atom that requires something still to be applied (`Probe::may_be_unknown`). Where such a probe cannot be made yet, the driver feeds the failure back with the epoch's other answers, and the core makes the atom unknown. Any other failed probe ends the epoch's probes and the run, as in an apply.
- **The driver** (`src/lib.rs`, `drive`) does. It makes each probe, runs each operation and streams its output, reads each answer from stdin, writes each event, and feeds the core what came of it.

| Input | When the driver feeds it |
| --- | --- |
| `Probed` | a probe is back, with the atom's state or the failure. A failure is fed alone, the epoch's other probes dropped, but for one the core marked as one that may leave its atom unknown |
| `OperationDone` | the operation that was out has ended, well or not |
| `Approved` | the answer to an ask was `apply`, or `--yes` was given and none is read |
| `Cancelled` | the answer to an ask was `abort` or did not parse, or stdin had closed or could not be read |

| Effect | What it asks of the driver |
| --- | --- |
| `Emit` | write this event to the stream |
| `Probe` | make these probes, an epoch's, together, and write each one's start event as it starts |
| `AskApproval` | get an answer for the epoch `EpochReady` just described |
| `RunOperation` | run this operation |
| `End` | the run has ended, thus |

The core takes a cancel at any step: it asks for nothing more and ends the run as aborted at the epoch it stands in. The driver sends one only in answer to an ask, so a run of the binary is aborted before any of that epoch's operations, never in the middle of one.

## Protocol

JSON `AppUpdate`s on stdout; tracing on stderr - nothing else. See [`apply-stdio`](../apply-stdio/README.md) for the message enum.

Every line of stdout is one JSON object: an event, in an envelope that numbers it.

```json
{"seq":0,"event":{"StreamVersion":{"version":8}}}
{"seq":2,"event":{"ResourcesStart":{}}}
```

- **The version.** The first line is the event `StreamVersion`, written before anything of the plan is read. Its `version` is `STREAM_VERSION` in `apply-stdio`, the one place the number lives. A reader refuses a stream whose version it does not know.
- **The sequence number.** `seq` is 0 on the version and one more on each line after it, in the order the lines are written, with none missing. The final event carries the highest. The worker numbers a line under the lock it writes it under (`emit` in `src/lib.rs`).

`lusid --json` passes each event's line on as the bytes the worker wrote, so what the worker writes here is what a program reads from `lusid`.

The last line of stdout is the final event, `RunEnded`, which says how the run ended: succeeded, failed or aborted. It is written once, on every ending the worker returns from: a clean apply, a preview, a `--parse-only` run, an abort at a confirm, and any error, from a plan that does not load to an operation that fails. A failed run's error is in the event, as its kind and its message, and the worker logs it on stderr after. Every event that names an atom names it by its key, which the core reads from the tree as it writes the event: inside, it holds an atom by its index in the tree, and no index leaves it. A failed probe names its atom, which no event before the final one marks: the worker's error carries the atom out of the join that runs an epoch's probes together. A key conflict names its key and the items that declare it. A plan error says where it is too: the plan file as the worker sees it, and the line and column where the error carries a span. The worker reads that file again to turn the span into lines, so a span in a file it can no longer read leaves the error with its file alone, and a warning on stderr. The mapping from the worker's error to the event is `run_ending` in `src/lib.rs`, and the kinds follow the exit codes in `src/main.rs`.

A worker that panics, that a signal ends, or that cannot read its own command line writes no final event, and the last of these writes no version either. A reader treats a stream that ends without a final event as a failed run.

## CLI

```
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             [--yes] [--parse-only]
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             --preview
```

An apply asks before each epoch that has something to do, and `--yes` answers each ask itself. `--parse-only` stops once the plan is a tree of atoms in epochs, and probes nothing. `--preview` probes every atom and changes nothing, and is refused beside either of the other two.
