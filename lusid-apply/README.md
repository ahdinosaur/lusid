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
   - **Approval**: no operation runs that no approval covers. With no change set, a layer in which an atom changes or a handler is due sends `EpochReady`, an ask, and a yes approves what that event showed: see [Who answers an ask](#who-answers-an-ask). Under `--yes` the worker answers itself, and the layer goes on. A layer with nothing to do asks nothing. With a change set, see [An approved change set](#an-approved-change-set).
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

`lusid_apply::check` (`src/check.rs`) is steps 1 to 4 of the pipeline and nothing after: the plan loads, its params and the `host-path` sources of its items and their handlers validate, its items expand to atoms, atoms of one key agree, and the epochs order. [`lusid check`](../docs/reference/cli.md#check) calls it in its own process, for a machine it does not reach.

- **It is no run.** It writes no stream, keeps no [record](#the-record) and probes nothing. The binary has no flag for it: `--parse-only` is the run that stops at the same place, on the machine, and keeps its record.
- **The system is the caller's.** A run reads its `System` off the machine it runs on. A check is handed one. It reads no fact about this machine, and no part of its environment: only the files the plan names, which are the project's, and a `host-path` source wherever its path leads. A system with no user gives the plan no `system.user`, and a read of it is a plan error at the read.
- **No secret is read.** A file sourced from under the secrets directory is marked as one, as in a run.
- **What it returns.** For a sound plan, how many atoms it reads to and in how many epochs. For a mistake, the error as a failed run's final event holds it, a plan error with its file's name and its place, and a `host-path` or a resource-prepare error with the name of the file that writes the source and its place there: the same mapping, `error_ending` in `src/lib.rs`.
- **One road.** A run and a check read a plan through one function, `read_plan` in `src/lib.rs`. A run hands it `emit`, so each event of the plan goes on the stream, and a check drops them.
- **What the plan reads.** `lusid_apply::reads` reads a plan as `check` does and returns the files it read: each plan file, the plan's own and every nested one, and each `host-path` source an item or an operation of its `on_change` names, as a file or as a directory. `lusid` calls it before a run in a dev VM or over SSH, to stage those files for the worker. A plan with a mistake gives the mistake a check gives.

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

- **What it asks.** Nothing about a layer that is as approved: it sends no `EpochReady` for one. It asks about one thing, a change the preview could not know: see "An unknown" below.
- **What it applies.** Each layer is probed and diffed as in any apply. Where what it finds is what the change set holds for it, its operations run: each atom's change, and each handler that is due.
- **Where it stops.** Before the first operation of a layer that is not as approved: an atom would change where no change was approved, or would change another way, or would not change where a change was approved on an answer that was no prediction, or a handler is due that an atom fires whose firing of it no approval covers: the change set does not hold the handler for that atom with the same operations, and no yes to an ask covered the atom's change. Layers applied before it stay applied.
- **What is the same change.** Two changes are the same where they are written the same on the wire, which is what the digest is computed over. So a file whose bytes differ from those the preview read is another change.
- **Where the project stands is no part of a change.** A change, an operation and a handler's operation hold a source by [its name](#a-source-s-name), its place in the project. So the change set a preview gave from one copy of a project is as approved in an apply from another: in a dev VM and over SSH each start stages a copy of its own, and `lusid apply <machine>` on a terminal is two starts.
- **An unknown.** An atom the preview could not probe is as approved where the apply finds no change for it. Where it finds one, nothing approved that change, nor the handlers it fires, and nothing is wrong: the preview could not know. A layer that holds such a change, and nothing else that is not as approved, is asked about.
  - **The ask.** The run sends `EpochReady`, as an apply with no change set does for a layer. The event says that it is this ask, with the summary's `ask` as `Unknown`, and shows what is asked and no other change of the layer: `atoms_changed` and `change_labels` are the atoms the preview could not probe, and `handlers` names each handler their changes fire, in this layer or a later one, by its item's path, with its operations. A front end that comes back to the run tells this ask from a layer's by that field alone.
  - **Someone answers.** A yes approves those changes and those handlers, and the run goes on, held to its change set as before. A no ends the run as aborted, and the worker exits 130. [Who answers an ask](#who-answers-an-ask) says who is there.
  - **Nobody is there.** The run ends as one that needs approval, before the layer's first operation: the ending `NeedsApproval`, which is no failure and no abort, and the worker exits 4. The final event holds the layer, the `ask` as `Unknown` and, under `differences`, each such atom as `WasUnknown` and each handler its change fires as `Handlers`. Layers applied before it stay applied, and a fresh preview, which can now probe the atom, gives a change set that holds the change.
  - A layer that holds such a change and an atom that is not as approved stops, as below, and asks nothing.
- **A prediction.** The preview probed an atom of a later layer ahead of the changes before it. Where one of those changes did other to the atom than the preview predicted, the run stops as it does for a machine or a plan that changed: the worker cannot tell the two apart. The ending marks each answer that was a prediction.
  - **A predicted change that is not needed** stops nothing. The atom is as the plan wants it, nothing is done for it, and the layer goes on, its event saying no change. A new file with the `mode` its write already leaves is one: the preview predicts a change of mode, since no file is there, and the apply finds none.
  - **Its item's handlers** fire for those of their approved atoms that did change, with the operations approved for them, and not at all where none did. An atom that fires them, where no approval covers its firing of them, stops the run, as "Where it stops" says.
  - **On an answer that was no prediction**, no change where one was approved stops the run: the run made no change before it probed that atom, so the machine or the plan has changed since the preview.
  - **What it costs.** The mark is by layer, so it is on every atom after the run's first change. Where something else than the run made such an atom right after the preview, the run goes on too.
- **How it ends where it stops.** As failed, with the kind `NotAsApproved`, which names no cause, and the worker exits 3. The final event holds the layer and each difference: the atom's key, how it differs, and whether its approved answer was a prediction ([`apply-stdio`](../apply-stdio/README.md)). A handler's difference is on each atom whose firing of it no approval covers, and on no other: an atom that the change set holds the handler for, or whose change a yes to an ask covered, is not listed. The message names the first eight differences, counts the rest, and says what can have caused them, and no cause the worker does not know:
  - A difference is on an answer that was no prediction: the run made no change before it probed that atom, so the machine or the plan has changed since the preview.
  - An item's handlers are listed, and no atom they are listed on differs itself: each changed as approved and the change set holds no handler for it, so the item gained an `on_change`, and the plan was edited.
  - Neither of these: an earlier change of the run did other than the preview predicted, or the machine or the plan has changed, and the worker cannot tell which.
  - A fresh preview gives a change set that fits what is there now.
- **A change set of a selection.** It approves the part of the plan its names cover. The worker works that part out again, from the names and the plan as it is now, and the run covers it and no other atom. Where it is not exactly the atoms the change set answers for, or a name names nothing now, the change set is of another plan.
- **What is refused.** A file that cannot be read, one that is no change set, one whose digest is not that of what it holds, and a change set of another plan: one that does not answer for exactly the atoms it covers, the plan's or its selection's, each declared by the same items, or that holds handlers the plan does not declare so. Each ends the run as failed with the kind `ChangeSet`, once the tree of atoms is built and before any probe, and the worker exits 3.
- **What a refusal calls it.** The file at `--change-set`, or with `--change-set-name <name>` that name. `lusid` stages a copy of the change set for the worker, which is gone once the run has ended, so it gives a name the person knows the change set by: the file they handed over, which is still there, or for the change set of the preview that `lusid apply` shows on a terminal, which no file holds, `the preview shown before this apply`. Where the worker's own file cannot be read, the message holds that file's path beside the name.
- **Beside other flags.** `--change-set` is refused beside `--yes`, which would approve what the change set does not hold, beside `--select`, since it holds a selection of its own, and beside `--preview` and `--parse-only`. `--change-set-name` is refused without `--change-set`.

A plan that was edited after its preview and still holds the same atoms is told from a machine that changed only where an item gained an `on_change`, which fires handlers the change set does not hold. An atom whose wanted state changed would change another way than was approved, as it would on a machine that changed.

## Who answers an ask

A run asks by writing `EpochReady`: a layer's ask, in an apply with no change set, or an unknown's, in one held to a change set. Then it looks who is there to answer (`src/answers.rs`). Whether someone is there is known when the run asks, never at its start.

- **A front end that answers** can show an ask to a person and take the answer, and has read the run from its start: one that came in at a point has not seen what a yes would approve. It says so as it attaches, with `--answers` on the worker it starts, and writes each answer on that worker's stdin.
  - **The one that started the run** starts the run's own worker with `--answers`. It is there until that stdin closes.
  - **One that attached later** starts a worker in its reading mode, `--show-run <run> --follow --answers`, which opens the run's road and passes each line of its stdin on. It is there until that stdin closes, or that worker ends. `--answers` is refused beside `--from`, and beside `--show-run` with no `--follow`.
  - A worker started without `--answers` reads nothing from its stdin, and whoever reads its stdout is nobody there.
- **An answer** is one line of JSON that names the ask by the ask's token, as the `EpochReady` gave it under `token`: `{"token":"9f86d081884c7d659a2feaa0c55ad015","action":"apply"}`, or `"abort"` (`AskAnswer` in [`apply-stdio`](../apply-stdio/README.md)). A yes approves what that ask showed. A no ends the run as aborted, exit 130.
  - **The token** is the ask's own. The run makes it up as it asks, from 128 bits of the system's randomness (`ask_token` in `src/answers.rs`), and writes it in the `EpochReady` as 32 characters of lowercase hex. Nothing holds it before the ask is written, and no two asks hold the same one, in one run or in two. So an answer is written only by what has read the ask: a line written before the run asked, or by a writer that took nothing from the ask, approves nothing, however it was timed.
  - A front end copies the token from the ask and reads nothing out of it. An answer holds no layer: the token alone names the ask.
  - The token is no secret from the run's user, who can read the record, and it is no guard against another user: the road's modes are that.
  - A run that cannot be given random bytes cannot ask. It ends as failed, with the kind `Environment`, before the ask is written.
  - A line that is no answer is a no: consent is explicit. So is a line longer than `PIPE_BUF`, 4096 bytes: a reading worker passes such a line on as one that is no answer, and nothing of it. The ending says that nobody said no outright: see [Canceling a run](#canceling-a-run), "How it ends".
  - A line is one once its newline is in. What a stdin ends on with no newline is no answer.
  - A reading worker writes each line onto the road in one write, which reaches it whole, so the lines of front ends that came by one never mix. A FIFO does not tell its writers apart: a process of the run's user that writes the road by hand can write a part of a line, which joins what is written next.
  - An answer counts once its ask stands, which is from just before its `EpochReady` is written. The run reads its front ends from its start to its end, and drops what it reads while no ask stands: an answer, which is kept for no later ask, and a line that is no answer, which stops nothing there. Outside an ask only [a cancel](#canceling-a-run) stops a run.
  - An answer that holds another token than that of the ask the run stands at is dropped. So a yes that comes late, after someone else answered, approves nothing of the next ask, and a yes with a token its writer made up approves nothing at all.
  - A line that holds no token is no answer, and so a no. One that names a layer in its place, as `{"resource_epoch":3,"action":"apply"}`, is such a line: a layer can be counted ahead, and names no ask.
  - Where two front ends answer one ask, the first answer the worker reads counts: the starter's before one on the road, where both are in.
- **Nobody there.** Where no front end that answers is attached when the run looks, or each that was has left with no answer, the run ends as one that needs approval, before the layer's first operation: `NeedsApproval`, exit 4. The ending says which ask it was. For a layer's ask its `differences` is empty, since no change set approved anything, and the `EpochReady` before it shows what was asked.
- **The road** is a FIFO beside the run's record, `<run>.answers`, which the run makes as it starts and removes at its end. Every apply and every preview has one, since [a cancel](#canceling-a-run) travels it too, and a run that only parses has none. A road a killed run left has no reader, so nobody attaches to it, and the next run that makes a road removes it: one whose run holds no lock on its record. The road of a run in flight is left, as a preview's beside an apply.
- **Who may use it.** Whoever can write on the road can approve a change to the machine, and can stop a run. The FIFO has mode `0600`, in the records' directory, which is the worker's user's alone and is refused where it is not ([The record](#the-record)). So the user the run is as, and root, can open it, and nobody else. Over SSH that user is root, and the SSH user reaches the road only through `sudo`, as it reaches the worker.
  - **The run reads only the road it made, in the directory it checked.** It opens the records' directory once and holds it open for as long as it reads its road (`Held` in `src/record.rs`). What it checks is the directory it holds, and not what stands at the path: a directory, its user's, with no bit for its group or for others. It makes the road through what it holds, and checks what the road's name then opens: a FIFO, its user's, with mode `0600`.
  - **It opens nothing of the road by a path after.** A road that every front end has left is opened again, and that open goes through the directory the run holds and is held to the device and the inode of the FIFO the run made. The road is removed the same way, where it is still the FIFO the run made, and so are the roads that killed runs left, each by its record's lock as the held directory has it. A road that was taken out of the directory is read no more.
  - **A reading worker attaches the same way**, for an answer and for a cancel: it opens the directory, checks what it opened, and opens the road through it. It refuses a road that is no FIFO of its user's with mode `0600`, and attaches to none.
  - So a user who can write a directory above the records' gets no line read by moving the records' directory away and putting a directory, or a link to one, at its path with a road of their own in it. No layout lusid makes has such a user: over SSH `/var/lib/lusid` is root's, and elsewhere the records are under the user's own home. A state directory set in a shared tree, by `XDG_STATE_HOME`, has one.
  - The record and the lock a run begins under are opened by the path, which is checked once: what the run holds open is its road's directory alone.
- **A run that waits.** A run whose front end is there and does not answer waits, for as long as that front end stays. A cancel ends that wait.
- **Reading all through.** The run reads its stdin, where it was started with `--answers`, and its road on a thread of its own, from its start to its end (`Listener` in `src/answers.rs`). So a front end's write never waits on the run.

## Canceling a run

A run in flight can be stopped, wherever it stands. It ends as aborted, with its final event, and the worker exits 130.

- **Two ways in.** A cancel that names the run, and a signal to the run's own process.
  - **By its name.** `lusid-apply --cancel-run <run>` writes one line onto the run's road, `{"action":"cancel"}` (`CancelRun` in [`apply-stdio`](../apply-stdio/README.md)), and returns once it is written. It does not wait for the run to end. [`lusid runs <machine> <run> --cancel`](../docs/reference/cli.md#canceling-a-run) starts it, by the way in to the machine, as it starts a read of the records. A worker started with `--answers` takes the same line on its stdin.
  - **By a signal.** `SIGTERM` or `SIGINT` to the worker's own process. The worker of an apply or a preview takes both from before its record is begun, so neither ends such a run with no final event. It keeps both taken to the end of its process: a second signal changes nothing, and only `SIGKILL` ends a worker that waits on what it has out. A run that only parses takes neither, and a signal ends it as the system does. A terminal's Ctrl-C does not reach a run that was told to carry on, which has a session of its own.
    - A signal that reaches more than the worker is another thing. The commands a run starts are in the worker's process group, so a signal to that group, a service manager that stops every process of a unit, and a Ctrl-C at a worker a person started by hand without `--carry-on` each reach the command that is out too. That command ends by the signal, its operation fails, and the run ends as failed, with its final event. A command is started in the worker's group (`cmd/src/lib.rs`, `Command::spawn`).
- **Who may cancel is who may answer**: whoever can open the road, the user the run is as and root. See [Who answers an ask](#who-answers-an-ask).
- **Nothing is cut in the middle.** The driver looks for a cancel before it makes an epoch's probes and before it starts an operation, and at an ask in place of the answer. So the probes and the operation that are out when a cancel comes run to their own end, their events are written, and the run stops before the next thing it would start. The record of a run that was canceled holds no probe and no operation that started and has no end.
  - An operation that is cut may leave the machine worse than either of its ends, so the worker ends none. A probe is waited for too. Ending a dropped probe's command takes a signal, and whether one the worker's user sends ends a command under `sudo -n` is not something lusid has run. A probe that is waited for leaves no program running once the worker has exited, whatever it was started under.
  - **What it costs.** A cancel takes effect only once what is out has ended. A command that never ends holds it. Ending that command by hand fails its operation, and the run ends as failed. A worker killed outright, by `SIGKILL`, ends with no final event, and what it had started may run on.
  - A cancel that comes while the plan is still read is taken before the first epoch's probes.
  - A look is one read of what the front ends have written by then. So a cancel that was written before the run looks is seen by that look, with no wait on a thread.
- **A run that ends first** ends as it would have. A cancel that comes while the run's last operation is out finds a run that has succeeded, or failed, by the time it would look.
- **How it ends.** The final event is `Aborted`, with the epoch, where in it the run stood, `at`, and what stopped it, `by`:

  | `at` | Where the run stood |
  | --- | --- |
  | `Probes` | At the epoch's probes, before any of them was made: nothing of the epoch was changed. |
  | `Ask` | At the epoch's ask, which the `EpochReady` before the final event shows: no operation of the epoch ran. |
  | `{"Operation":{"index":[3,1]}}` | Before the operation at that index, which did not start. Each operation of the epoch before it ran to its end, and none after it ran. |

  | `by` | What stopped it |
  | --- | --- |
  | `No` | A front end said no to the ask. |
  | `NotAnAnswer` | A front end wrote a line that is no answer while the ask stood. Nobody said no outright. |
  | `Cancel` | A cancel that named the run. |
  | `Signal` | `SIGTERM` or `SIGINT` to the worker's process. |

- **What stays.** Nothing is undone. Epochs applied before it stay applied, and so do the operations of the epoch that ran. A run in a dev VM or over SSH gives back what was staged for it, as on every ending.
- **A run that is over** takes no cancel: `--cancel-run` refuses it by its name, with exit code 7, and writes nothing. That is a run that ended, and one that was killed. A run with no record is refused with 5, as `--show-run` refuses it.
- **A run with no road yet.** A cancel that finds a run in flight with no road tries again, ten times a second, for as long as the run is in flight: the run has not made its road yet, or it only parses and is over in a moment. So a cancel of a run whose road was taken from under it waits until that run is over, and is then refused.
- **At an ask.** A cancel is read ahead of nothing that was written before it: an answer that is in first counts. A run that stands at an ask whose front end never answers is ended by a cancel, and by nothing else.

## A plan file's name

The worker names a plan file by its location within `--root`, as `plans/web.lusid`, with no `.` and no `..` in it. The name is what a plan error's `file`, a host-path or a resource-prepare error's `file`, a key conflict's places and the `plan_id` in each id of the tree hold. It is the same on every machine and by every way in, since `lusid` hands every worker the project's directory on the worker's own machine: the directory that holds `lusid.toml` on a local run, and on a dev or a remote run the directory it staged the plan's files into, each at its own place in the project. The worker follows no symlink to find the name, and makes neither path canonical.

- A nested plan is named the same way: its `module` string resolved against the name of the file that calls it, by its text. `PlanId::join` in `plan/src/id.rs` does it.
- Each `.` is dropped and each `..` taken out with the part before it, by the text alone (`resolve_by_text` in `params/src/spelling.rs`). A `..` that follows a symlink is refused, since the text and the disk part ways there: a plan error at the `module`.
- A `module` that leads outside the root is a plan error at the `module` too, and so is one that names the root itself, or is an absolute path.
- The worker sees a symlink only where its machine holds one. A dev or a remote run stages a copy with every symlink left out, so a `..` the local way refuses is taken out by the text there.
- A relative `host-path` is spelled the same way, against the directory of the plan file that writes it. It may lead outside the root.

The name and the place are two things. A plan file is read at its name under the root (`PlanId::location`), and rimu knows its source by that location, since a relative `host-path` is resolved against it. A span's source is turned back into the name where an error is sent (`place` in `src/lib.rs`), a plan error's, a host-path error's and a resource-prepare error's.

## A source's name

A source is a file or a directory a plan reads through a `host-path`: the `source` of a `file` or a `directory` item, and the `files`, the `working_dir` and the `env_file` of a `podman-compose` item or operation. The worker holds one by its name, a `SourceName` (`params/src/source.rs`), from the moment the plan's value is parsed.

- **In the project.** The name is the source's location within `--root`, as `files/motd`, with no `.` and no `..`: the path the plan wrote, resolved against its plan file's directory by its text, as [a plan file's name](#a-plan-file-s-name) is. It is the same by every way in and in every start, wherever the worker's machine holds the project.
- **Outside the project.** The name is the absolute path the plan's value leads to. No way in stages such a source, so a staged run finds one only where its machine holds a file at that path itself.
- **Where it is written.** The name is what the stream holds for a source, in every event, and what a `host-path` error's message names. So is what a screen shows of one.
- **Where it is read.** The worker joins a name to its root where it reads the source, and nowhere else (`SourceName::location`): as the plan is read, to check that the source is there and to hash a compose project's files, in a `sourced` file's probe, and in the operation that copies or links it. A `linked` item's link leads to that location, and its probe compares the link with it.
- **The parser is handed the root.** `ParseParams::parse_params` takes the `ParamsContext`, which holds the project's directory, and `StructFields` names each `host-path` field within it. A new field that takes a `host-path` reads it through `StructFields`, and holds what that gives.
- **What still holds a location.** The text of an error other than a `host-path` error: the message of a failed probe or operation may hold the path the worker read.

## The core and the driver

Steps 1 to 4 load and plan, and read the project's files. Step 5 is a core and a driver.

- **The core** (`src/run.rs`, `Run`) decides. It holds where the run stands: which atoms are probed, which epoch waits on an approval, which operation is out. It asks for no operation that no approval covers. An approval is one thing given in one of two ways: a step at a time, where a yes to an ask approves what that ask showed (`Writes::Asked`), or whole, as a change set (`Writes::Approved`). A run held to a change set asks too, about a change the preview could not know alone. The core does not know who is there to answer: it sends each ask, and ends the run as one that needs approval where the driver says nobody answered (`Ending::NeedsApproval`). `src/approval.rs` holds what a run is held to, and a test steps every pair of machines a preview and an apply can find for a small plan of files, each there or not. `Run::step` takes one input and returns the effects to do, in order. It reads no machine, no clock and no stream, so its tests step a whole run, a failure and a cancel included, with values alone. It is handed the run's redactor as it starts, and makes the text of an operation's failure through it.
- **A preview** is the same core, started with `Writes::Off`. It asks for every epoch's probes, and never for an approval or an operation. It keeps each atom's answer as it diffs, and its last event before the end is the change set. It marks the probe of each atom that requires something still to be applied (`Probe::may_be_unknown`). Where such a probe cannot be made yet, the driver feeds the failure back with the epoch's other answers, and the core makes the atom unknown. Any other failed probe ends the epoch's probes and the run, as in an apply.
- **A selection** is the same core again, started with the part of the plan to cover (`Selected`). The core opens by saying which atoms that is (`RunCovers`), its first effect, before the first epoch's probes. It drops every other atom from its epoch as it starts, and from there steps as it does over a whole plan: it never asks for the probe or the operation of an atom it does not hold.
- **The driver** (`src/lib.rs`, `drive`) does. It makes each probe, runs each operation and streams [what the stream holds of its output](#what-the-stream-holds-of-an-output), gets each ask's answer from whoever is there (`src/answers.rs`), writes each event, and feeds the core what came of it. Before an epoch's probes and before each operation it looks whether the run was told to stop, and feeds a cancel in its place where it was.

| Input | When the driver feeds it |
| --- | --- |
| `Probed` | a probe is back, with the atom's state or the failure. A failure is fed alone, the epoch's other probes dropped, but for one the core marked as one that may leave its atom unknown |
| `OperationDone` | the operation that was out has ended, well or not |
| `Approved` | the answer to an ask was `apply`, or `--yes` was given and none is read |
| `Canceled` | the answer to an ask was `abort`, or a line that is no answer. Or a cancel was read, or a signal taken: then it is fed in place of an epoch's probes, of an ask's answer or of an operation, none of which was started |
| `Unanswered` | nobody was there to answer an ask, or each who was left with no answer |

| Effect | What it asks of the driver |
| --- | --- |
| `Emit` | write this event to the stream |
| `Probe` | make these probes, an epoch's, together, and write each one's start event as it starts |
| `AskApproval` | write the ask, `EpochReady`, of the epoch and the summary the effect holds, with a token made up for it, and get an answer that holds that token from whoever is there. The ask is of an epoch, or in a run held to a change set of the changes of one that the preview could not know |
| `RunOperation` | write the event that says this operation has started, which the effect holds, and run the operation, which the effect names the atoms of |
| `End` | the run has ended, thus |

The core takes a cancel at any step: it asks for nothing more and ends the run as aborted at the epoch it stands in, and says where it stood by what it was waiting on. The driver feeds one in place of what the core asked for, and never while an operation is out: it waits for that operation, feeds its end, and feeds the cancel in place of the next. So the event that says an operation has started is the effect's own, written as the driver starts the operation and no sooner. [Canceling a run](#canceling-a-run) has the rest.

## Protocol

JSON `AppUpdate`s on stdout; tracing on stderr - nothing else. See [`apply-stdio`](../apply-stdio/README.md) for the message enum.

Every line of stdout is one JSON object: an event, in an envelope that numbers it and says when it was written.

```json
{"seq":0,"at":"2026-12-06T02:36:43.123Z","event":{"StreamVersion":{"version":27}}}
{"seq":1,"at":"2026-12-06T02:36:43.123Z","event":{"RunStarted":{"run":"20261206-023643-123-apply","kind":"Apply","plan":"plans/web.lusid","selection":[],"change_set":null}}}
{"seq":3,"at":"2026-12-06T02:36:43.151Z","event":{"ResourcesStart":{}}}
```

- **The version.** The first line is the event `StreamVersion`, written before anything of the plan is read. Its `version` is `STREAM_VERSION` in `apply-stdio`, the one place the number lives. A reader refuses a stream whose version it does not know.
- **What the run is.** The second line is the event `RunStarted`, written before anything of the plan is read too: the run's name, whether it is an apply, a preview or a parse, the plan file by its name, and the names of its selection. An apply held to a change set names that change set's selection and its digest, under `change_set`, so the worker reads the change set's file as it begins. Where the file does not read, the run names no selection and no change set, and fails where it did before, once the tree of atoms is built.
- **What the run covers.** A run of a part of the plan sends `RunCovers` once the tree and the epochs are sent, before its first probe: see [A selection](#a-selection).
- **The sequence number.** `seq` is 0 on the version and one more on each line after it, in the order the lines are written, with none missing. The final event carries the highest. The worker numbers a line under the lock it writes it under (`emit` in `src/lib.rs`). A reader holds a stream to its numbers: `StreamReader` refuses a line that does not carry the next, and names both. So a line's number is its place in the record, which is how the reading mode finds the line a read starts from.
- **The time.** `at` is when the line was written, by the clock of the worker's machine, in UTC and to the millisecond, with three digits after the second always. The first line's is when the run began, and the final event's is when it ended. The driver reads the clock as it writes a line, and the core reads none.

`lusid --json` passes each event's line on as the bytes the worker wrote, so what the worker writes here is what a program reads from `lusid`.

The last line of stdout is the final event, `RunEnded`, which says how the run ended: succeeded, failed, aborted or needing approval. It is written once, on every ending the worker returns from: a clean apply, a preview, a `--parse-only` run, a no to an ask, a cancel, a run that needs an approval nobody is there to give, and any error, from a plan that does not load to an operation that fails. A failed run's error is in the event, as its kind and its message, and the worker logs it on stderr after. Every event that names an atom names it by its key, which the core reads from the tree as it writes the event: inside, it holds an atom by its index in the tree, and no index leaves it. A failed probe names its atom, which no event before the final one marks: the worker's error carries the atom out of the join that runs an epoch's probes together. A key conflict names its key and the items that declare it, a selection that names nothing its names, and an apply refused beside one in flight that run's name. A plan error says where it is too: the plan file by its name, its place in the project (see [A plan file's name](#a-plan-files-name)), and the line and column where the error carries a span. The worker reads that file again to turn the span into lines, so a span in a file it can no longer read leaves the error with its file alone, and a warning on stderr. The mapping from the worker's error to the event is `run_ending` in `src/lib.rs`. The worker's exit code is read off that ending, by `RunEnding::exit_code` in `apply-stdio`, which is what a front end that has the record and no exit of the worker reads the code off too: one table gives a run's code to its worker and to every reader.

A worker that panics, that is killed outright, or that cannot read its own command line writes no final event, and the last of these writes no version either. Nor does a worker told to carry on that cannot leave its terminal: see [A run outlives its watcher](#a-run-outlives-its-watcher). A reader treats a stream that ends without a final event as a failed run.

## What the stream holds of an output

An operation's output is the bytes it writes on its stdout and on its stderr while it runs. The stream holds a bounded part of each, and says what it left out, so that no record and no worker's memory grows with what a command prints (`src/output.rs`).

- **A chunk.** Each output is read into chunks, and a chunk is one line of the stream, `OperationApplyStdout` or `OperationApplyStderr`. A chunk ends at a `\r` or a `\n`, which it holds, or once 8 KiB are read with neither (`OutputBound::chunk`). So a line with no end is several chunks, and the worker holds a bounded part of it.
- **What a chunk counts.** Its bytes, as the stream writes them, and 128 more. A chunk's line is never longer than 4/3 of that, whatever the numbers in it, so a great many short chunks count as what they cost the record.
- **The start is written as it comes.** The chunks of an output are written as they come while they count 1 MiB or less together (`OutputBound::head`).
- **Past that, the end is kept.** At the first chunk the head has no room for, the stream says `OperationApplyOutputCut`, once, and takes no more of that output as it comes. The worker reads on to the output's end, so the command never waits on a full pipe. It keeps the newest chunks that count 256 KiB or less together (`OutputBound::tail`), and counts each chunk it drops.
- **What was left out.** When the output ends, the stream says `OperationApplyOutputLeftOut`, with how many chunks were dropped and how many bytes they held, and then holds the kept chunks: the output's end, which is where a failed command says why. Both counts are 0 where the tail held everything past the head. Bytes are counted as the stream would have written them: after redaction, and with what is no UTF-8 as the U+FFFD it is written as, three bytes for as little as one. So the count can be over what the command printed.
- **The end is one block.** The word of what was left out and the chunks of the end are written with no other line of the stream between them (`emit_together` in `src/lib.rs`). They are written when the output ends, so their `at` is then, and where they stand among the other output's lines says nothing of the order the command printed in. A run that was killed after the cut holds the cut, and no end.
- **Each output has a bound of its own.** What a command prints on its stdout takes no room from its stderr.
- **So a record's size is bounded by its plan.** The lines of one output are at most 4/3 of the head and the tail together, 1,747,626 bytes, and two lines more.
- **A cut by length hides no secret.** A chunk is redacted by itself, and a cut by length falls anywhere. So at such a cut the worker holds back the end of what it read that may be the start of a secret, and a whole secret that lies across that place, and the next chunk opens with it (`Redactor::redact_to_a_cut` in [`lusid-secrets`](../secrets)). It holds back an unfinished UTF-8 character too, three bytes at most. What is held back of a secret is shorter than twice the longest secret of the run. The two are what the worker holds of a line beside one read. So a chunk can be longer than 8 KiB, and so can one that holds what is no UTF-8, which grows up to three times as it is written. Secrets that overlap, as a run of a secret that overlaps itself does, `abababab` in a line of `ab`, are redacted as overlapping secrets are anywhere, not reliably. A secret that a `\r` or a `\n` cuts is still not redacted: [the secrets guide](../docs/guides/secrets.md#where-plaintext-lives) says what the redaction misses.
- **A cut by length may fall inside an escape sequence**, and a terminal emulator then draws the rest of the sequence as text.
- **The numbers** stand against what an apply prints through pipes, as lusid runs a command. `apt-get install -y` of 338 packages printed 136,309 bytes in 3,820 chunks, which count 625,269: the head holds an install of some 570 packages whole. `podman pull` of an image of seven layers printed 801 bytes.

## A run outlives its watcher

The worker owns its run. Whoever reads its stdout only watches: a watcher may go, and a run that was started with `--carry-on` goes to its end without one.

- **A session of its own.** With `--carry-on` the worker makes itself a session of its own as it starts, before it begins its record or reads anything of the plan (`own_session` in `src/session.rs`). A new session has no terminal, and nothing the run starts has one. So no signal a terminal sends reaches the run, and the run is the same thing watched or not, and by every way in. Without the flag the worker stays in the session it was started in.
- **One that cannot.** The system refuses a new session to a process that leads a process group. Such a worker with a terminal does not begin: it exits 2 with no stream, as on a command line that does not read, and its message names the way out, a start through `lusid` or under the program `setsid`. A shell makes each job a group's leader, so a person who starts the worker with `--carry-on` at a shell meets this. One with no terminal goes on: it has none to leave, as a worker an SSH session starts may lead a session with none already.

- **Where the lines go.** `emit` writes each line to the record, then to stdout. With `--carry-on`, a stdout that fails is a watcher that has gone, and no failure: the run says so once in its log, writes no later line to stdout, and goes on with its record alone. So the record ends with the final event. Without the flag the run ends at the first line stdout does not take, as failed.
- **Its log.** The worker's stderr is the watcher's too. Once nobody reads it, what the worker logs is lost, and no log line fails the run.
- **An ask.** A run that asks is answered by a front end that is attached as one that answers: see [Who answers an ask](#who-answers-an-ask). A watcher that went is nobody there, so a run that asks after it went, with no other front end attached, ends as one that needs approval.
- **What starts it.** `lusid`, by every way in, with `--carry-on` ([`lusid`](../lusid/README.md#a-run-outlives-lusid)). By its local way the worker is a child of `lusid`, started in `lusid`'s own process group, so it can make its session. By the dev and the remote way it is started over SSH, and goes on when that session closes: its stdout then takes no line, which is a watcher that has gone.
- **What was staged for it.** A run that outlives whoever staged its files gives them back itself: see [What was staged for a run](#what-was-staged-for-a-run).
- **In flight.** A run holds a lock on its record, `flock`'s, from the record's first moment to the end of its process (`src/record.rs`). A record whose lock is held is a run in flight. One with no final event and no lock is a run that did not end: its worker was killed, or could not write its record to the end. Nothing is written to mark a run in flight, so a killed run leaves no such mark to clear.
- **How a run ended, with no exit to read.** A reader that did not start the worker reads the record alone: the final event, and where there is none, whether the record is held. The worker's exit code says nothing the final event does not, since it is read off the ending that event holds (`RunNotSucceeded` in `src/lib.rs`). One run parts from that: a run that succeeded whose final event could not be written, to its record or to stdout, exits 2, by the error of that write. A listing has both, as `ended` and `in_flight`.
- **Attaching to one.** A front end attaches by following the run's record, with the reading mode's `--show-run <run> --follow`: see [The record](#the-record), "Reading them". It reads, and holds no lock of the run's: any number attach at once, each may leave and attach again, and none changes the run but one that answers its ask, which attaches with `--answers`. Its first read is under the lock a run begins under, shared, for that instant, as a listing's is, so a run that begins just then waits that long.
- **One apply at a time.** An apply does not begin while an apply is in flight on the machine as the same user. It is refused before anything of the plan is read, as one whose record cannot be begun: exit 2, a final event of the kind `ApplyInFlight`, which holds the name of the run in flight under `run`, and no record of its own. The machine is busy and not broken, so a caller can wait for that run or follow it. A preview and a parse begin beside an apply, and an apply beside them.
- **Stopping one.** A cancel that names the run, or `SIGTERM` or `SIGINT` to the worker's process: see [Canceling a run](#canceling-a-run). The run ends as aborted, with its final event. Nothing that the run changed is put back. A worker killed outright ends with no final event, and an operation it had started may run on to its own end.
- **A program that reads the terminal.** A run that carries on has none, so a program in it that opens the terminal fails at once, by its own error, as `cat: /dev/tty: No such device or address`, and the run ends as failed, with a final event. So does a `sudo` that wants a password: a `sudo -n` finds no time stamp that a `sudo -v` made on a terminal. So an operation asks nothing on a terminal.
- **One run begins at a time.** A run begins under the lock of `begin.lock` in the records' directory: it names its record, takes the record's lock and drops the older records there. A listing takes the same lock, shared, to read which runs are in flight (`listing_lock`). So no reader that takes it sees a record its run does not yet hold.

### What was staged for a run

The dev and the remote way of `lusid` stage what one run reads in a directory of that run's own: its copy of the project, its secrets and its change set. The run may outlive the `lusid` that staged them, so the worker gives the directory back itself (`src/staged.rs`).

- **Being told.** `--staged <name>` gives the one name of the directory, and never a path. The worker takes the directory before it begins its record or reads anything of the plan.
- **Which directory.** One of the stage beside the worker's own file: `stage/runs/<name>` in the directory the worker's file is in, as the system says where that file is (`staged_for`). The worker builds the path itself, so no path on its command line says what it removes. `lusid` builds the path it stages into with the same function.
- **A name that is not one.** The worker may run as root. A `--staged` that is not one part of a path is refused before anything is removed: exit 2 and no stream, as on a command line that does not read. That is a path, `.`, `..`, a name with a `/` in it and the empty name. So is a name under which no directory stands, or a link does, and any stage where `stage` or `runs` is itself a link.
- **Held at the take.** The name is checked once, as the worker takes the directory. The stage is its owner's to change after that, and over SSH that owner may run the worker as root already.
- **At the run's end.** The worker removes the directory, with all that is in it, once the final event is written, however the run ended: succeeded, failed, stopped as not as approved, aborted, needing approval, or refused beside an apply in flight. A command line the worker refuses after it took the directory gives it back too. A removal that fails is logged, and changes nothing of how the run ended.
- **The lock alone says whose a directory is.** A run's directory is held under `flock`'s lock from its making to its removal, and nothing is written into it to mark it: it holds what was staged, and nothing else.
  - **A start holds it.** `lusid-apply --hold-staged <name>` makes the directory, for its user alone, and holds its lock (`Holder`). `lusid` starts it as a process of its session, before it stages anything. It writes one line of JSON on its stdout once the directory is made, `{"held":"<name>"}`, and holds the directory until its stdin ends: `lusid` let go, or the session closed, however it closed. A name that is taken is refused, with exit 2 and nothing on stdout.
  - **The run's worker holds it** from the take to the end of its process (`Staged`). Both hold the lock shared, so the worker takes it while the start still holds it, and no instant has the directory held by nobody.
  - **A start that lets go** removes the directory where no worker holds it: a start that failed, and one that was ended before its worker began. Where the run's worker holds it, the directory is left to the run. The holder tries the lock for itself alone, on the descriptor it holds it shared with, and removes the directory only where the try is given and the name still leads to the directory it holds.
  - **A worker that comes second.** A start that is ended in the instant before its worker has taken the directory has it removed first. The worker then finds no directory, and is refused as above: no run begins.
- **A directory nobody holds is nobody's.** A run that is killed outright, or panics, gives nothing back, and neither does a start whose holder was killed with it. A run that begins with `--staged` removes each directory of the stage whose lock it is given for itself alone, before it begins its record (`Staged::clear_left`). It leaves one a start or a run holds. So a start takes nothing from a run in flight or from one about to begin. What an earlier lusid left under `stage/runs` has no holder, and goes the same way.
- **One lock of the stage**, on `stage/runs` itself, is held where a directory is made, where a worker takes its own, and where one nobody holds is removed. So no run removes a directory in the instant before its start holds it, and no worker takes one that is being removed. A directory that is removed between a worker's opening it and its locking it would still lock with no error, so the worker also looks, once it holds the lock, that the name still leads to what it holds.
- **Two workers told one name** both take the directory, since the lock is shared. `lusid` names a directory for one start and starts one worker over it.
- **Without the flag** the worker removes nothing: a run on the machine `lusid` runs on reads the project where it stands.

### The hold

A test stops a run at a named event, lets it go and waits for its end, with no wait on a clock.

- **Asking for one.** The worker's binary reads `LUSID_APPLY_HOLD` from its environment, as `OperationApplyStart=/tmp/x/gate`: an event's name, and the absolute path of a FIFO the test made. Nothing else asks for a hold: no flag, no setting of `lusid.toml`, no command of `lusid`. A value that does not read ends the start with exit 2 and no stream.
- **Reaching the worker.** The environment is inherited, so a hold reaches a worker that `lusid` or `lusid mcp` starts on this machine. A worker over SSH gets no variable of `lusid`'s.
- **What the run does.** Once it has written its first event of that name, to the record and to stdout, it opens the gate to read and reads to its end. It holds the stream's lock meanwhile, so it writes no line after the event until it is let go.
- **What the test does.** It opens the gate to write. The open returns once the run has opened the other end: the run is held. Closing it lets the run go. To wait for the run's end, it takes a shared lock on the run's record, which is given once the worker's process has gone.
- **Where.** `Gate`, `Held` and `wait_until_over` in `tests/main/harness.rs`, and the same three in the harness of the `lusid` binary's tests. The tests that hold a run are in `tests/main/held.rs` of each.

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
- **What it holds.** The stream's lines and nothing else, so a record read through `StreamReader` folds to the view the live run gave. The second line says what the run was, its plan file, its selection and, for an apply held to a change set, that change set's digest. It is written to the record whatever became of stdout on the first line, so every record that holds two lines says what its run was. The first line's `at` is when it began, and the final event's is when it ended. A record with no final event is of a run in flight, or of one that did not end: [the record's lock](#a-run-outlives-its-watcher) says which.
- **Its size.** A record's lines are its plan's and its run's, and what an operation printed is bounded: [What the stream holds of an output](#what-the-stream-holds-of-an-output). The count of records below is the other bound. Nothing bounds the bytes of a machine's records together.
- **The bound.** The worker keeps the newest 100 records of each kind: of the applies, of the previews and of the parses (`RECORDS_KEPT`). A run that begins drops the oldest of its own kind beyond that. So a preview or a parse, which an agent may start freely, drops no apply's record. The record of a run in flight is never dropped: it is left beside the 100, and goes once its run is over and a later run of its kind begins. A file in the directory that is not named as a record is left alone, the lock a run begins under among them.
- **Who can read it.** The user the worker runs as, and no other: the directory is made with mode `0700` and a record with `0600`. A record holds each change in full, a file's content among it. The worker refuses a directory that was there and is not its user's alone, or is a link.
- **What it may hold of a secret.** What the stream holds: a record is no more redacted than the stream. The worker redacts two things as it writes them: what an operation prints, and an error's message (`src/message.rs`). [The secrets guide](../docs/guides/secrets.md#where-plaintext-lives) says what that leaves.
- **A record that cannot be kept.** No run goes on with no record. Where the record cannot be begun, the worker writes its version and a final event that names the directory, the record in the way or the variable of the environment at fault to stdout alone, reads nothing of the plan, and exits 2. That run leaves no record, and so does one that cannot drop an older record to hold the bound. Where a line cannot be written later, the run ends there the same way, and its final event still goes to stdout. After a write to the record fails, nothing more is written to it: the record ends where that write failed, so a torn line is its last, and the record holds no final event, as a killed run's does not. A line that cannot be written to stdout still goes to the record, the final event among them.
- **Reading them.** The worker reads its own records, in its reading mode (`src/read.rs`): `--list-runs` and `--show-run <run>`, each of which runs no plan. It is started as any run is, by the same way in and as the same user, so a remote machine's records are read as root.
  - Such a start is no run. It keeps no record, and drops none.
  - It makes no directory, and a machine with none holds no run. A directory that is there and is not its user's alone, or is a link, is refused by name, as a run refuses it. In a directory that is there, `--list-runs` makes `begin.lock` where no run has yet, and nothing else.
  - `--list-runs` writes one JSON document on one line: for each record, newest first, the run's name, when it began, what its second line says of it, how it ended and whether it is in flight (`Runs` in [`lusid-apply-stdio`](../apply-stdio)). It reads three lines of a record, the first, the second and the last whole one, so its cost does not grow with a record's length.
  - A record's last line can be torn, so both read as far as the last newline. A record with no final event there is a run that has not ended. A listing says whether it is in flight: it tries the record's lock before it reads the lines, since a worker writes its final event before it lets go.
  - A record that does not read as a stream of this worker's version is listed by its name, with why under `unread`. No listing fails over one record.
  - `--show-run <run>` writes the record's lines as they were written. A run with no record is refused by its name, with exit code 5.
  - `--from <seq>`, with `--show-run`, starts at the line whose number is `<seq>`: the record's first line, the version, is written ahead of it, then that line and each after it. The lines are counted, and not read, since a line's number is its place in the record. `--from 0` and `--from 1` are the record from its start.
  - `--follow`, with `--show-run`, goes on once those lines are written: each line the run writes after them is written as it comes, whole, until the run is over. The run is over once the record's last line is the final event, or no worker holds the record. Whether a worker holds it is read before the lines are, so a record that is seen let go holds every line it will. The first such read is under the lock a run begins under, shared, as a listing's is.
    - A run that is over is followed as it is shown: the read returns at once.
    - A run that was killed is followed to its last whole line, and the read exits 0. Its reader finds no final event in what it was given, and knows the run did not end, since a follow returns only once the run is over.
    - A follow from a point past the final event of a run that has ended has no ending to come to. It is refused with exit code 2, and the error names the line the run ended at. Where the run had ended when the follow began, nothing is written. Where the run was in flight then and ended before it reached the point, the version line was written while the follow waited, and is all that was.
    - The record is polled, ten times a second while the run writes nothing (`FOLLOW_POLL` in `src/read.rs`, whose note says when a notification from the file system is worth its second road).
    - A follow whose reader has gone ends at its next write, so it stays until the run writes a line or is over. A `lusid` that leaves a run it follows on this machine ends the worker that read for it, so only a follower that was killed outright leaves one so, and one over SSH.
  - The run is named by a `RunName`, which a text is only by the form the worker gives a run. The command line is read into one before any path is built, and the path is built from it alone (`record_path` in `src/record.rs`). So a text that holds a `/` or a `..` opens no file.
- **In a test.** A test hands the worker a state directory inside its temp dir, as `XDG_STATE_HOME`, so no test writes a record anywhere else. The harness of the worker's tests does it (`tests/main/harness.rs`), and so does that of the `lusid` binary's.

A record is not synced to the disk as it is written.

## CLI

```
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             [--carry-on] [--staged <name>] [--yes | --answers] [--select <name>]...
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             [--carry-on] [--staged <name>] --parse-only
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             [--carry-on] [--staged <name>] --preview [--select <name>]...
lusid-apply --root <path> --plan <path.lusid> [--params '{"k":"v"}'] [--log info]
             [--carry-on] [--staged <name>] --change-set <file> [--change-set-name <name>]
             [--answers]
lusid-apply [--log info] --list-runs
lusid-apply [--log info] --show-run <run> [--from <seq>] [--follow]
lusid-apply [--log info] --show-run <run> --follow --answers
lusid-apply [--log info] --cancel-run <run>
lusid-apply [--log info] --hold-staged <name>
```

An apply asks before each epoch that has something to do, and `--yes` answers each ask itself. `--parse-only` stops once the plan is a tree of atoms in epochs, and probes nothing. `--preview` probes every atom and changes nothing, and is refused beside either of the other two. `--change-set` applies exactly the change set a preview gave, and is refused beside each of the other three. It asks nothing, but for a change the preview could not know. `--answers` says that whoever started the worker answers on its stdin, and is refused beside each flag of a run that asks nothing: see [Who answers an ask](#who-answers-an-ask). `--select` has an apply or a preview cover a part of the plan, and is refused beside `--parse-only` and `--change-set`.

`--carry-on` has any run go to its end when stdout stops taking its lines: see [A run outlives its watcher](#a-run-outlives-its-watcher). `--staged` gives the name of the directory that was staged for the run alone, which the run removes at its end: see [What was staged for a run](#what-was-staged-for-a-run). A name that is not one part of a path, or that no directory of the stage beside the worker stands under, is refused, with exit 2 and no stream.

`--root` is the project's directory as this machine holds it, and `--plan` is a plan file in it. A `--plan` that lies outside the root, or names the root itself, is refused as a command line that does not read: with exit 2 and no stream.

`--list-runs` and `--show-run` read [the records](#the-record) of this machine's runs, and run no plan. Each takes `--log` and no argument that says something of a plan or of a run: one is refused beside either. `--show-run` takes `--from` and `--follow` too, and each of those is refused without it. With `--follow` and no `--from` it takes `--answers`. Stdout is then the listing, or the record's lines, and no stream of the start's own.

`--cancel-run` tells a run in flight to stop, and runs no plan either: see [Canceling a run](#canceling-a-run). It takes `--log` and no other argument, and writes nothing on stdout.

`--hold-staged` makes the directory of a run that is about to be staged, and holds it for the start until its stdin ends, and runs no plan either: see [What was staged for a run](#what-was-staged-for-a-run). It takes `--log` and no other argument. Its stdout is one line of JSON, `{"held":"<name>"}`, and no stream.

It exits 0 on a run that succeeded, 1 where the plan or what it targets is wrong, 2 where its environment is, its record that cannot be kept among it, or a name of its selection names nothing, 3 where its change set was not applied in full, 4 where a run needs an approval and nobody was there to answer its ask, and 130 where it was aborted, by a no to an ask or by a cancel: the code is read off the ending the worker made for the final event (`RunEnding::exit_code` in `apply-stdio`), so the worker holds no table of its own. It never exits 6, which is `lusid`'s own, for a run it left in flight or stopped following. A read of the records exits 0 once it has written what it read, whatever became of the runs it read of, 5 where `--show-run` names a run with no record, and 2 where the records cannot be read, or where a follow is asked to start past the end of a run that has ended. A cancel exits 0 once it is written to its run, 5 for a run with no record, 7 for a run that is over, and 2 where the records cannot be read or the run's road cannot be written. What holds a run's directory exits 0 once it has let the directory go, and 2 where it could not make it.
