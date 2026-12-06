# lusid-apply

Pipeline orchestrator. Loads a plan, builds the atom tree, schedules atoms into dependency epochs, and processes each epoch in order - probing state, computing changes, expanding operations, and executing them - streaming progress as newline-delimited JSON [`AppUpdate`](../apply-stdio)s on stdout. [`lusid`](../lusid) reads the stream: it renders it as a TUI or a plain log, or under `--json` passes it on to a program as its own stdout.

Shipped as both a library (`lusid_apply::apply`) and a binary (`lusid-apply`). Entry point: `src/lib.rs::apply()`. The library has a second entry, [`check`](#check), which reads a plan and is no run.

## Pipeline

1. **Plan** - [`lusid_plan::plan`] evaluates Rimu, produces `PlanTree<ResourceParams>`.
2. **Resources** - each plan node expands into 1+ typed resource atoms ([`map_plan_subitems`] scopes intra-resource ids). `on_change` operations stay on each plan-item branch's `PlanMeta::handlers`; they are not lifted into the atom tree.
3. **Merge** - [`lusid_plan::merge_atoms`] groups the atoms by key, holds that the atoms of each key are equal, and makes one atom of them, which lists the path of every item that declares it. From here a key names one atom. Atoms of one key that differ end the run as a key conflict, and a merge that gives the order a cycle ends it as a dependency error, both before the tree of atoms is sent and before any probe.
4. **Epoch scheduling** - [`lusid_causality::compute_epochs`] orders atoms into topological layers.
5. **Per-epoch processing** - for each layer in order:
   - **Probes**: probe state for the layer's atoms together, then compute the change per atom, in the layer's order. When an atom changes, it is recorded under the plan-item branch of each item that declares it and has `meta.handlers` (`changed_atoms_by_branch`).
   - **Approval**: no operation runs that no approval covers. With no change set, a layer in which an atom changes or a handler is due sends `EpochReady` and reads one answer from stdin, and a yes approves what that event showed. Under `--yes` no answer is read, and the layer goes on. A layer with nothing to do asks nothing. With a change set, see [An approved change set](#an-approved-change-set).
   - **Change phase** (`Phase::Change`): run the change ops through `compute_epochs` + `Operation::merge`, one at a time.
   - **On-change phase** (`Phase::OnChange`): for every handler-bearing branch whose item's latest atom is in this epoch and which has a changed atom recorded, collect its `on_change` operations and apply them through the same merge + apply flow. The on-change phase fires after the change phase's ops complete and before the next epoch's change phase begins, so handlers run strictly after the atoms they watch and strictly before any dependent's atoms.

In an apply, state is probed *per epoch*, not upfront. By the time atoms in epoch N are probed, every atom in epochs 0..N has already been applied, so probes see fresh-from-disk state. This matters when a prior epoch creates the file or installs the package being probed.

Within each epoch, [`Operation::merge`] coalesces like-typed operations (e.g. multiple `apt install` → one multi-package call) per phase. Coalescing does NOT cross epochs; identical operations in two different epochs run twice.

## Preview

`--preview` goes the same road with the writes off. It is step 5 with no ask and no operation: every epoch is probed and diffed, in order, and nothing is changed. So every atom is probed before any change is made.

- **What it finds.** For each atom, no change, a change or unknown. An atom in an epoch that follows a change is probed with that change not made, so its answer is a prediction from what is there now: a file in a directory that is not there yet is a file to add. The change set marks each such answer, as `follows_a_change`.
- **What it cannot know.** An atom is unknown where its probe cannot be made yet and something it requires is still to be applied. Its resource type says the first, from the probe's error: a program the probe starts is not there (`ResourceType::cannot_probe_yet`). The core says the second, from what each atom requires: an atom it requires would change or is unknown itself, or requires one that is. The same error with nothing still to be applied is a failed probe. The [resources reference](../docs/reference/resources.md#probes-a-preview-cannot-make-yet) has each type.
- **What it sends.** The events of the probes and the diffs, as an apply sends them, each change's operations among them (`OperationsNode`). Then one `ChangeSet` event, what the plan would change, or the part of it [a selection](#a-selection) covers, and the final event. [`apply-stdio`](../apply-stdio/README.md#the-change-set) has the change set's shape and its digest.
- **What it leaves out.** No `EpochReady`, and no event of an epoch's apply: no operation is merged, started or run. It reads nothing from stdin.
- **How it ends.** As succeeded with `had_changes: false`, since it changed nothing, and the worker exits 0 whatever the change set holds. A probe that fails ends it as it ends any run, with the atom named and no change set sent.
- **Beside other flags.** `--preview` is refused beside `--yes`, which has nothing to answer, and beside `--parse-only`.

A preview applies nothing, so a probe must write nothing a plan manages. One probe is no free read: a `@resource/command` item's probe runs the plan's own `is_installed`, and lusid cannot know what that command does. Write an `is_installed` that only reads.

## Check

`lusid_apply::check` (`src/check.rs`) is steps 1 to 4 of the pipeline and nothing after: the plan loads, its params and its `host-path` sources validate, its items expand to atoms, atoms of one key agree, and the epochs order. [`lusid check`](../docs/reference/cli.md#check) calls it in its own process, for a machine it does not reach.

- **It is no run.** It writes no stream, keeps no [record](#the-record) and probes nothing. The binary has no flag for it: `--parse-only` is the run that stops at the same place, on the machine, and keeps its record.
- **The system is the caller's.** A run reads its `System` off the machine it runs on. A check is handed one. It reads no fact about this machine, and no part of its environment: only the files the plan names, which are the project's, and a `host-path` source wherever its path leads. A system with no user gives the plan no `system.user`, and a read of it is a plan error at the read.
- **No secret is read.** A file sourced from under the secrets directory is marked as one, as in a run.
- **What it returns.** For a sound plan, how many atoms it reads to and in how many epochs. For a mistake, the error as a failed run's final event holds it, a plan error with its file's name and its place: the same mapping, `error_ending` in `src/lib.rs`.
- **One road.** A run and a check read a plan through one function, `read_plan` in `src/lib.rs`. A run hands it `emit`, so each event of the plan goes on the stream, and a check drops them.

## A selection

`--select <name>`, on an apply or a preview, has the run cover a part of the plan. It may be given more than once. A name is an atom's key or a path: a name with a `:` reads as a key, and any other as a path.

- **What a name names.** A key names the atom that has it. A path names every atom that an item at the path, or under it, declares: an item's atoms, or every atom under a plan call. An atom that several items declare is named by the path of each.
- **What the run covers.** Each atom a name names, and every atom a covered atom requires, however far back, by the edges step 4 computes the epochs from. What depends on a covered atom is left out. [`lusid_plan::select`] works it out from the tree of atoms, the edges and the names, and reads no machine.
- **What is left out.** An atom that is not covered is dropped from its epoch before the core starts, so it is neither probed nor changed, and no event after the tree names it. The tree, `ResourcesNode`, and `PipelineInfo` hold the whole plan, and the epochs keep their numbers.
- **What the run says.** Before its first probe the run sends `RunCovers`: each atom it covers, by its key, marked where it was pulled in, which is where no name names it and a named atom requires it. A reader of the stream knows every other atom of the tree as left out from that event, so the terminal UI shows such an atom as left out and the plain log names the selection. An apply, a preview and an apply held to a change set of a selection each send it, and a run of the whole plan sends none. [`apply-stdio`](../apply-stdio/README.md#events) has its shape.
- **Handlers.** An item's handlers are due in the last epoch of an atom of the item that the run covers, and fire where one of those changed. The change of an atom that several items declare fires the handlers of each.
- **A name that names nothing.** The run ends as failed with the kind `Selection`, which holds each such name, once the epochs are computed and before any probe. The worker exits 2.
- **In a preview.** The change set holds the selection's names, answers for the atoms the run covers and for no other, and marks each atom that was pulled in: one that no name names, which a named atom requires.
- **In an apply held to a change set.** The change set holds the selection of its own preview, and the run covers what those names cover in the plan as it is now. See [An approved change set](#an-approved-change-set).
- **Beside other flags.** `--select` is refused beside `--change-set` and beside `--parse-only`.

## An approved change set

`--change-set <file>` holds an apply to the change set a preview gave. The file holds the value of the preview's `ChangeSet` event, as JSON: `{"digest":...,"selection":[...],"answers":[...],"handlers":[...]}`. The change set is the approval of the whole run, given before it begins. `lusid` writes the file: its `apply --change-set` is handed a preview's whole stream, and stages the change set out of it on the worker's machine ([`lusid`](../lusid/README.md#reaching-a-machine)).

- **What it asks.** Nothing about a layer that is as approved: it sends no `EpochReady` for one. It asks about one thing, a change the preview could not know, and only where it was started as `--watched`: see "An unknown" below. Without that flag it reads nothing from stdin.
- **What it applies.** Each layer is probed and diffed as in any apply. Where what it finds is what the change set holds for it, its operations run: each atom's change, and each handler that is due.
- **Where it stops.** Before the first operation of a layer that is not as approved: an atom would change where no change was approved, would not where one was, or would change another way, or a handler is due that the change set does not hold with the same operations for the same atoms. Layers applied before it stay applied.
- **What is the same change.** Two changes are the same where they are written the same on the wire, which is what the digest is computed over. So a file whose bytes differ from those the preview read is another change.
- **An unknown.** An atom the preview could not probe is as approved where the apply finds no change for it. Where it finds one, nothing approved that change, nor the handlers it fires, and nothing is wrong: the preview could not know. A layer that holds such a change, and nothing else that is not as approved, has two ways on.
  - **Someone is watching** (`--watched`). The run sends `EpochReady` and reads one answer from stdin, as an apply with no change set does for a layer. The event says that it is this ask, with the summary's `ask` as `Unknown`, and shows what is asked and no other change of the layer: `atoms_changed` and `change_labels` are the atoms the preview could not probe, and `handlers` names each handler their changes fire, in this layer or a later one, by its item's path, with its operations. A front end that comes back to the run tells this ask from a layer's by that field alone. A yes approves those changes and those handlers, and the run goes on, held to its change set as before. A no, an answer that does not parse and a stdin that has closed each end the run as aborted, and the worker exits 130.
  - **Nobody is watching.** The run ends as one that needs approval, before the layer's first operation: the ending `NeedsApproval`, which is no failure and no abort, and the worker exits 4. The final event holds the layer and, under `differences`, each such atom as `WasUnknown` and each handler its change fires as `Handlers`. Layers applied before it stay applied, and a fresh preview, which can now probe the atom, gives a change set that holds the change.
  - **How the worker knows.** It is told, by `--watched`. It cannot find out for itself: a run held to a change set needs no terminal, and a stdin that is closed reads as a no. `lusid` gives the flag where it draws the terminal UI, which can show the ask and take the answer.
  - A layer that holds such a change and an atom that is not as approved stops, as below, and asks nothing.
- **A prediction.** The preview probed an atom of a later layer ahead of the changes before it. Where one of those changes did other to the atom than the preview predicted, the run stops as it does for a machine or a plan that changed: the worker cannot tell the two apart. The ending marks each answer that was a prediction.
- **How it ends where it stops.** As failed, with the kind `NotAsApproved`, which names no cause, and the worker exits 3. The final event holds the layer and each difference: the atom's key, how it differs, and whether its approved answer was a prediction ([`apply-stdio`](../apply-stdio/README.md)). The message names the first eight differences, counts the rest, and says what can have caused them, and no cause the worker does not know:
  - A difference is on an answer that was no prediction: the run made no change before it probed that atom, so the machine or the plan has changed since the preview.
  - An item's handlers are not held, no atom that fires them differs itself, and no atom was found not to change where a change was approved: the item gained an `on_change`, so the plan was edited.
  - Neither of these: an earlier change of the run did other than the preview predicted, or the machine or the plan has changed, and the worker cannot tell which.
  - A fresh preview gives a change set that fits what is there now.
- **A change set of a selection.** It approves the part of the plan its names cover. The worker works that part out again, from the names and the plan as it is now, and the run covers it and no other atom. Where it is not exactly the atoms the change set answers for, or a name names nothing now, the change set is of another plan.
- **What is refused.** A file that cannot be read, one that is no change set, one whose digest is not that of what it holds, and a change set of another plan: one that does not answer for exactly the atoms it covers, the plan's or its selection's, each declared by the same items, or that holds handlers the plan does not declare so. Each ends the run as failed with the kind `ChangeSet`, once the tree of atoms is built and before any probe, and the worker exits 3.
- **What a refusal calls it.** The file at `--change-set`, or with `--change-set-name <name>` that name. `lusid` stages a copy of the change set for the worker and clears it once the worker has ended, so it gives a name the person knows the change set by: the file they handed over, which is still there, or for the change set of the preview that `lusid apply` shows on a terminal, which no file holds, `the preview shown before this apply`. Where the worker's own file cannot be read, the message holds that file's path beside the name.
- **Beside other flags.** `--change-set` is refused beside `--yes`, which would approve what the change set does not hold, beside `--select`, since it holds a selection of its own, and beside `--preview` and `--parse-only`. `--watched` and `--change-set-name` are each refused without `--change-set`.

A plan that was edited after its preview and still holds the same atoms is told from a machine that changed only where an item gained an `on_change`, which fires handlers the change set does not hold. An atom whose wanted state changed would change another way than was approved, as it would on a machine that changed.

## A plan file's name

The worker names a plan file by its location within `--root`, as `plans/web.lusid`, with no `.` and no `..` in it. The name is what a plan error's `file`, a key conflict's places and the `plan_id` in each id of the tree hold. It is the same on every machine and by every way in, since `lusid` hands every worker the project's directory on the worker's own machine: the directory that holds `lusid.toml` on a local run, and on a dev or a remote run the directory it staged the plan's directory into, at the plan's own place in the project. The worker follows no symlink to find the name, and makes neither path canonical.

- A nested plan is named the same way: its `module` string resolved against the name of the file that calls it, by its text. `PlanId::join` in `plan/src/id.rs` does it.
- Each `.` is dropped and each `..` taken out with the part before it, by the text alone (`resolve_by_text` in `params/src/spelling.rs`). A `..` that follows a symlink is refused, since the text and the disk part ways there: a plan error at the `module`.
- A `module` that leads outside the root is a plan error at the `module` too, and so is one that is an absolute path.
- The worker sees a symlink only where its machine holds one. A dev or a remote run stages a copy with every symlink left out, so a `..` the local way refuses is taken out by the text there.
- A relative `host-path` is spelled the same way, against the directory of the plan file that writes it. It may lead outside the root.

The name and the place are two things. A plan file is read at its name under the root (`PlanId::location`), and rimu knows its source by that location, since a relative `host-path` is resolved against it. A span's source is turned back into the name where an error is sent (`plan_error_kind` in `src/lib.rs`).

## The core and the driver

Steps 1 to 4 load and plan, and read the project's files. Step 5 is a core and a driver.

- **The core** (`src/run.rs`, `Run`) decides. It holds where the run stands: which atoms are probed, which epoch waits on an approval, which operation is out. It asks for no operation that no approval covers. An approval is one thing given in one of two ways: a step at a time, where a yes to an ask approves what that ask showed (`Writes::Asked`), or whole, as a change set (`Writes::Approved`). A run held to a change set that is watched asks too, about a change the preview could not know alone, and one that is not watched ends there (`Ending::NeedsApproval`). `src/approval.rs` holds what a run is held to, and a test steps every pair of machines a preview and an apply can find for a small plan of files, each there or not. `Run::step` takes one input and returns the effects to do, in order. It reads no machine, no clock and no stream, so its tests step a whole run, a failure and a cancel included, with values alone.
- **A preview** is the same core, started with `Writes::Off`. It asks for every epoch's probes, and never for an approval or an operation. It keeps each atom's answer as it diffs, and its last event before the end is the change set. It marks the probe of each atom that requires something still to be applied (`Probe::may_be_unknown`). Where such a probe cannot be made yet, the driver feeds the failure back with the epoch's other answers, and the core makes the atom unknown. Any other failed probe ends the epoch's probes and the run, as in an apply.
- **A selection** is the same core again, started with the part of the plan to cover (`Selected`). The core opens by saying which atoms that is (`RunCovers`), its first effect, before the first epoch's probes. It drops every other atom from its epoch as it starts, and from there steps as it does over a whole plan: it never asks for the probe or the operation of an atom it does not hold.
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
| `AskApproval` | get an answer for what `EpochReady` just showed: an epoch, or in a run held to a change set the changes of one that the preview could not know |
| `RunOperation` | run this operation, which the effect names the atoms of |
| `End` | the run has ended, thus |

The core takes a cancel at any step: it asks for nothing more and ends the run as aborted at the epoch it stands in. The driver sends one only in answer to an ask, so a run of the binary is aborted before any of that epoch's operations, never in the middle of one.

## Protocol

JSON `AppUpdate`s on stdout; tracing on stderr - nothing else. See [`apply-stdio`](../apply-stdio/README.md) for the message enum.

Every line of stdout is one JSON object: an event, in an envelope that numbers it and says when it was written.

```json
{"seq":0,"at":"2026-12-06T02:36:43.123Z","event":{"StreamVersion":{"version":17}}}
{"seq":1,"at":"2026-12-06T02:36:43.123Z","event":{"RunStarted":{"run":"20261206-023643-123-apply","kind":"Apply","plan":"plans/web.lusid","selection":[],"change_set":null}}}
{"seq":3,"at":"2026-12-06T02:36:43.151Z","event":{"ResourcesStart":{}}}
```

- **The version.** The first line is the event `StreamVersion`, written before anything of the plan is read. Its `version` is `STREAM_VERSION` in `apply-stdio`, the one place the number lives. A reader refuses a stream whose version it does not know.
- **What the run is.** The second line is the event `RunStarted`, written before anything of the plan is read too: the run's name, whether it is an apply, a preview or a parse, the plan file by its name, and the names of its selection. An apply held to a change set names that change set's selection and its digest, under `change_set`, so the worker reads the change set's file as it begins. Where the file does not read, the run names no selection and no change set, and fails where it did before, once the tree of atoms is built.
- **What the run covers.** A run of a part of the plan sends `RunCovers` once the tree and the epochs are sent, before its first probe: see [A selection](#a-selection).
- **The sequence number.** `seq` is 0 on the version and one more on each line after it, in the order the lines are written, with none missing. The final event carries the highest. The worker numbers a line under the lock it writes it under (`emit` in `src/lib.rs`).
- **The time.** `at` is when the line was written, by the clock of the worker's machine, in UTC and to the millisecond, with three digits after the second always. The first line's is when the run began, and the final event's is when it ended. The driver reads the clock as it writes a line, and the core reads none.

`lusid --json` passes each event's line on as the bytes the worker wrote, so what the worker writes here is what a program reads from `lusid`.

The last line of stdout is the final event, `RunEnded`, which says how the run ended: succeeded, failed, aborted or needing approval. It is written once, on every ending the worker returns from: a clean apply, a preview, a `--parse-only` run, an abort at a confirm, a run that needs an approval nobody is there to give, and any error, from a plan that does not load to an operation that fails. A failed run's error is in the event, as its kind and its message, and the worker logs it on stderr after. Every event that names an atom names it by its key, which the core reads from the tree as it writes the event: inside, it holds an atom by its index in the tree, and no index leaves it. A failed probe names its atom, which no event before the final one marks: the worker's error carries the atom out of the join that runs an epoch's probes together. A key conflict names its key and the items that declare it, and a selection that names nothing its names. A plan error says where it is too: the plan file by its name, its place in the project (see [A plan file's name](#a-plan-files-name)), and the line and column where the error carries a span. The worker reads that file again to turn the span into lines, so a span in a file it can no longer read leaves the error with its file alone, and a warning on stderr. The mapping from the worker's error to the event is `run_ending` in `src/lib.rs`, and the kinds follow the exit codes in `src/main.rs`.

A worker that panics, that a signal ends, or that cannot read its own command line writes no final event, and the last of these writes no version either. A reader treats a stream that ends without a final event as a failed run.

## The record

The worker keeps every run's stream on the machine it runs on: each line it writes to stdout is written to the run's record too, as the same bytes. `emit` in `src/lib.rs` is the one place a line is written, and `src/record.rs` holds the record.

- **Where.** In `runs/` under the state directory of the user the worker runs as, one file a run, `<name>.jsonl` (`Paths::state_dir` in [`lusid-ctx`](../ctx)):

  | The worker runs as | The records are in |
  | --- | --- |
  | any user, with `XDG_STATE_HOME` set and not empty | `$XDG_STATE_HOME/lusid/runs` |
  | root | `/var/lib/lusid/runs` |
  | any other user | `$HOME/.local/state/lusid/runs` |

  So a remote run, whose worker is root, keeps its record in the machine's own directory, whatever `HOME` its `sudo` left it. A local run keeps it in the operator's home, and a run in the dev VM in the home of the VM's user. An `XDG_STATE_HOME` that is empty counts as not set, and one that is no absolute path is refused by name, as is a `HOME` that is not set where the directory needs it ([`lusid-ctx`](../ctx)).
- **The run's name.** When the run began, in UTC and to the millisecond, then what it is: `20261206-023643-123-apply`, `-preview` or `-parse`. It holds digits, lowercase letters and `-`, and no other character. Names sort as the runs began: a run takes the first name that sorts after every record in the directory and that no other run has taken, so two runs in one millisecond have two names, and a clock that was set back gives no name that sorts before an older record's. The time in a name is moved on in both cases. The times on the record's lines are the clock's. A record named ahead of the clock holds every later name ahead of it until the clock passes the newest name, and removing every record named ahead mends it sooner. Where the newest record's name holds the last millisecond a timestamp takes, `99991230-220000-999`, no name sorts after it, and the run is refused as one whose record cannot be begun, with a final event that names that record.
- **What it holds.** The stream's lines and nothing else, so a record read through `StreamReader` folds to the view the live run gave. The second line says what the run was, its plan file, its selection and, for an apply held to a change set, that change set's digest. It is written to the record whatever became of stdout on the first line, so every record that holds two lines says what its run was. The first line's `at` is when it began, and the final event's is when it ended. A record with no final event is of a run that was killed, or is still going.
- **The bound.** The worker keeps the newest 100 records of each kind: of the applies, of the previews and of the parses (`RECORDS_KEPT`). A run that begins drops the oldest of its own kind beyond that. So a preview or a parse, which an agent may start freely, drops no apply's record. A file in the directory that is not named as a record is left alone.
- **Who can read it.** The user the worker runs as, and no other: the directory is made with mode `0700` and a record with `0600`. A record holds each change in full, a file's content among it. The worker refuses a directory that was there and is not its user's alone, or is a link.
- **What it may hold of a secret.** What the stream holds: a record is no more redacted than the stream. [The secrets guide](../docs/guides/secrets.md#where-plaintext-lives) says what that is.
- **A record that cannot be kept.** No run goes on with no record. Where the record cannot be begun, the worker writes its version and a final event that names the directory, the record in the way or the variable of the environment at fault to stdout alone, reads nothing of the plan, and exits 2. That run leaves no record, and so does one that cannot drop an older record to hold the bound. Where a line cannot be written later, the run ends there the same way, and its final event still goes to stdout. After a write to the record fails, nothing more is written to it: the record ends where that write failed, so a torn line is its last, and the record holds no final event, as a killed run's does not. A line that cannot be written to stdout still goes to the record, the final event among them.
- **Reading them.** The worker reads its own records, in its reading mode (`src/read.rs`): `--list-runs` and `--show-run <run>`, each of which runs no plan. It is started as any run is, by the same way in and as the same user, so a remote machine's records are read as root.
  - Such a start is no run. It keeps no record, and drops none.
  - It makes no directory, and a machine with none holds no run. A directory that is there and is not its user's alone, or is a link, is refused by name, as a run refuses it.
  - `--list-runs` writes one JSON document on one line: for each record, newest first, the run's name, when it began, what its second line says of it and how it ended (`Runs` in [`lusid-apply-stdio`](../apply-stdio)). It reads three lines of a record, the first, the second and the last whole one, so its cost does not grow with a record's length.
  - A record's last line can be torn, so both read as far as the last newline. A record with no final event there is a run that has not ended: nothing tells a run in flight from one that was killed.
  - A record that does not read as a stream of this worker's version is listed by its name, with why under `unread`. No listing fails over one record.
  - `--show-run <run>` writes the record's lines as they were written. A run with no record is refused by its name, with exit code 5.
  - The run is named by a `RunName`, which a text is only by the form the worker gives a run. The command line is read into one before any path is built, and the path is built from it alone (`record_path` in `src/record.rs`). So a text that holds a `/` or a `..` opens no file.
- **In a test.** A test hands the worker a state directory inside its temp dir, as `XDG_STATE_HOME`, so no test writes a record anywhere else. The harness of the worker's tests does it (`tests/main/harness.rs`), and so does that of the `lusid` binary's.

A record is not synced to the disk as it is written.

## CLI

```
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             [--yes] [--select <name>]...
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             --parse-only
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             --preview [--select <name>]...
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             --change-set <file> [--change-set-name <name>] [--watched]
lusid-apply [--log info] --list-runs
lusid-apply [--log info] --show-run <run>
```

An apply asks before each epoch that has something to do, and `--yes` answers each ask itself. `--parse-only` stops once the plan is a tree of atoms in epochs, and probes nothing. `--preview` probes every atom and changes nothing, and is refused beside either of the other two. `--change-set` applies exactly the change set a preview gave, and is refused beside each of the other three. It asks nothing, but for a change the preview could not know where `--watched` says someone is there to answer. `--select` has an apply or a preview cover a part of the plan, and is refused beside `--parse-only` and `--change-set`.

`--root` is the project's directory as this machine holds it, and `--plan` is a plan file in it. A `--plan` that lies outside the root is refused as a command line that does not read: with exit 2 and no stream.

`--list-runs` and `--show-run` read [the records](#the-record) of this machine's runs, and run no plan. Each takes `--log` and no other argument: one that says something of a plan or of a run is refused beside either. Stdout is then the listing, or the record's lines, and no stream of the start's own.

It exits 0 on a run that succeeded, 1 where the plan or what it targets is wrong, 2 where its environment is, its record that cannot be kept among it, or a name of its selection names nothing, 3 where its change set was not applied in full, 4 where a run held to a change set needs an approval and nobody is watching, and 130 on a no at an ask (`src/main.rs`). A read of the records exits 0 once it has written what it read, whatever became of the runs it read of, 5 where `--show-run` names a run with no record, and 2 where the records cannot be read.
