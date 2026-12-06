# AGENTS.md

**lusid** is a Rust project for declarative machine configuration via "plans".

## What this project is

Lusid takes a `.lusid` plan (written in the **Rimu** language), optionally a parameters object, and:

1. Loads + evaluates the plan's `setup(params, system)` function → returns a list of **PlanItem**s.
2. Converts PlanItems into either:
   - **Resource modules** (`@resource/*`) → typed `ResourceParams` (apt/file/pacman/…).
   - Or nested plans (module path) → recursively planned.
3. Validates parameter schemas and values (with span/source error reporting).
4. Expands ResourceParams into a tree of resource **atoms**. `on_change` operations stay on each plan-item branch's `PlanMeta::handlers`.
5. Makes one atom of the atoms of each key (`merge_atoms` in `plan/src/merge.rs`). Two items that manage one thing and want different things for it end the run as a key conflict, before any probe (`check_keys` in `plan/src/conflict.rs`). Where they agree, the thing is one atom that lists each item's path, and is probed once and changed once.
6. Computes dependency **epochs** over the atom tree (topological layers via Kahn's algorithm).
7. For each epoch in order: probe state for atoms in that epoch, compute changes, then get the epoch approved (see below) before applying the change operations (change phase, `Phase::Change`), then applying `on_change` ops for any plan item whose last atom the run covers is in this epoch and which had at least one atom change (on-change phase, `Phase::OnChange`). An atom that several items declare is an atom of each of them. Streams structured updates as JSON to stdout.
8. The `lusid` CLI renders a TUI from those updates.

No operation runs that no **approval** covers, and the worker is given an approval in one of two ways. With no change set it is given an epoch at a time: an epoch that has something to do sends `EpochReady`, an ask, and a yes approves what that event showed. An ask holds a token of its own, which the run makes up at random as it asks, and an answer names its ask by that token alone, so an answer is written only by what has read the ask. `--yes` answers each ask itself, with no read. With a change set (`lusid-apply --change-set <file>`) it was given whole, before the run: the run applies each epoch it finds as the change set holds it, and stops before the first operation of one that is not, as failed with the kind `NotAsApproved`. A change approved as a prediction, ahead of an earlier change, that turns out not to be needed is as approved: nothing runs for it, and its item's handlers fire for the atoms that did change (`Approved::difference` and `Approved::holds_for` in `lusid-apply/src/approval.rs`). A stop lists a handler on each atom whose firing of it no approval covers, and on no other. It asks about one thing: an **unknown** that turns out to be a change, which nothing approved and which is no failure. The run sends `EpochReady` for it, and a yes approves that change and the handlers it fires. `lusid-apply/README.md`, "An approved change set", says what is the same change, what becomes of an unknown and of a prediction that missed, and which change sets are refused before any probe.

Whether someone is there to answer an ask is known when the run asks, never at its start. An ask is answered by a **front end that answers**: one that can show the ask to a person and take the answer, and that has read the run from its start. It says so as it attaches, with `--answers` on the worker it starts, and writes each answer on that worker's stdin: the run's own worker, for the front end that started the run, or a worker in its reading mode that follows the run (`--show-run <run> --follow --answers`), which passes each line on into the run's road, a FIFO beside the run's record. Where none is attached when the run asks, or each that was leaves with no answer, the run ends there as one that **needs approval** (`RunEnding::NeedsApproval`), and the worker exits 4. A no ends it as aborted, with 130. `lusid` gives `--answers` where its renderer answers (`Renderer::answers` in `lusid/src/lib.rs`), which the TUI alone does, over a run it started and over one it came back to: the plain log and `--json`, of a live run or of a record, and the reader of an MCP tool's run show no ask. `lusid-apply/README.md`, "Who answers an ask", has the whole of it, and who may write on the road. Whoever can write there can approve a change to the machine, so a change to where the road is, its mode, or who is counted as there is a change to that section and to its tests in one commit. `lusid apply <machine> --change-set <file>` is handed the stream a `preview --json` wrote. It reads the change set out of it (`lusid/src/change_set.rs`) and stages it for the worker. Such an apply needs no terminal and no `--yes`, and `--yes` beside it is refused: it would approve what the change set does not hold.

On a terminal, `lusid apply <machine>` with no flag that approves it runs two workers, one after the other (`preview_then_apply` in `lusid/src/tui/mod.rs`): a preview, which the TUI shows whole and asks about once, and on a yes the apply held to that preview's change set, whose asks the screen answers. The change set never leaves `lusid`: the one the screen showed is the one the apply is held to. A no, or a screen left before a yes, starts no apply, and `lusid` exits 130. A preview that finds nothing to change asks nothing and starts no apply. Where the apply stops short of its change set, its screen says why (`Stop`) and offers a fresh preview, and on a yes the flow starts over: that preview's screen shows what differs from the change set the apply was held to (`ChangeSetDiff` in `apply-stdio/src/change_set.rs`), and a yes there approves the new one, whole. `--step` starts the apply with no change set and no preview, and the TUI asks before each epoch. `lusid/README.md`, "An apply's two runs", has the rest.

A **preview** (`lusid-apply --preview`) is steps 1 to 6, then step 7 with the writes off: every epoch is probed and its changes computed, with no ack and no operation, so each atom is probed before any change is made. An atom of an epoch that follows a change is answered from what is there now, a prediction the change set marks as `follows_a_change`. An atom whose probe cannot be made until something it requires is applied is **unknown**. The run ends by sending the **change set**, `ChangeSet` in `apply-stdio/src/change_set.rs`: for every atom whether it would change, or that it is unknown, the `on_change` handlers that would fire, and a digest of what it holds. `lusid preview <machine>` starts one. On a terminal it draws the TUI, which shows the whole preview once the change set is in. With no terminal, or under `--no-tui`, it prints the change set at the end of the plain log (`change_set_lines` in `lusid/src/tui/plain.rs`), and under `--json` it passes the stream on. A preview and an apply pick their renderer through one function, `Renderer::pick` in `lusid/src/lib.rs`, and `runs <machine> <run>` picks through it too, and is given that renderer as one of a record (`Renderer::of_a_record`). The MCP tool `plan_preview` starts one too, and returns the change set.

What the TUI shows of a preview it reads from the change set the fold keeps: `Found` in `lusid/src/tui/mod.rs` is an atom's answer there, or that the run leaves the atom out, which it reads from the atom's leaf and never from a change set. A new answer, or a new mark on one, gets its words in `Found::words`, beside its line in `change_set_lines`. The header of a preview that ended reads the change set and never `AppView::had_changes`, which is true after a preview that found a change. `lusid/README.md`, "A preview's screen", has the rest.

`lusid runs <machine> <run>` on a terminal draws the TUI over the run's record (`Screen::of_a_record` in `lusid/src/tui/mod.rs`). The fold over a record is the view: a past run's screen is the one its live run ended on, and a run in flight is followed. So what the TUI shows of a run it reads from the stream, through the fold or beside it in `TuiApp::read_line`, and never from what `lusid` knows of a worker it started: a new thing on the screen then shows on both. What differs for a run `lusid` came back to is read off `TuiApp::came_back`: a stream with no final event is a run that did not end, a read refused before its first line leaves the screen, and the screen can cancel. The key that cancels sends nothing until the screen has asked (`Cancel`), is offered only while the run is in flight and this screen has sent it no cancel, and `q` and Ctrl-C leave a run and never cancel it. `lusid/README.md`, "The screen of a run lusid came back to", has the rest.

A **check** (`lusid check`, with a machine's id or with none for every machine) is steps 1 to 6 and no more, in the `lusid` process itself: `lusid_apply::check` (`lusid-apply/src/check.rs`), which reads a plan through the same `read_plan` a run does. It reaches no machine and starts no worker, so it writes no stream and keeps no record. It prints a line for each machine on stdout, or one JSON object under `--json`, and exits 1 where a plan has a mistake. `docs/reference/cli.md`, "check", has both forms.

A **selection** (`lusid-apply --select <name>`, on an apply or a preview) is a list of names, each an atom's key or a path, and the run covers the atoms they name and every atom those require. `select` in `plan/src/select.rs` works the part out from the merged tree, the edges step 6 computes the epochs from and the names, and reads no machine: keep it so, since a preview and the apply of its change set each work it out and must agree. A name that names nothing ends the run as failed with the kind `Selection`, before any probe. The core drops every atom that is left out from its epoch as it starts (`Run::start`), so no probe and no operation is asked for one, and the tree and `PipelineInfo` still hold the whole plan. A run of a part opens by saying which atoms it covers, `AppUpdate::RunCovers`, before its first probe, and the fold marks every other atom as `LeafState::LeftOut`. A reader shows an atom as left out from that leaf, in an apply and in a preview, live or from a record: never work it out again from the selection's names or from a change set. The plain log's `[selection]` line is that event's. A change set holds the names of its preview's selection and marks each atom that was pulled in, and an apply held to it covers what those names cover in the plan as it is. `lusid-apply/README.md`, "A selection", has the whole of it.

## Principles

- Premature optimization is the root of all evil.
- Do not second guess or make assumptions.
- Prefer robustness over performance.
- Achieve performance with simple fit-for-purpose abstractions, not clever hacks.
- Before adding non-trivial code: confirm the approach is solid, check for simpler alternatives, look at industry tools and existing crates. Complexity is fine when warranted; the point is to be deliberate.

## Working style

- Plain, direct, human-friendly language.
- Value the attention of the reader, be clear and concise, do not be verbose and over-explain.
- No em dashes (—) in prose. Use hyphens, commas, or shorter sentences.
- Don't co-author commits as Claude. Drop the `Co-Authored-By: Claude ...` trailer.
- Comments should age well. Describe intent or a non-obvious constraint, not the change you just made. Avoid "added X for Y", "previously this was Z", or "fixes the case from #123". That belongs in PR descriptions and rots fast.

## Reading order

To understand the runtime behavior, read in this order:
1. `lusid-apply/src/lib.rs` (full pipeline, and the driver of a run)
2. `lusid-apply/src/run.rs` (the core of a run: what each resource epoch decides), then `lusid-apply/src/approval.rs` (what an apply held to a change set is checked against) and `lusid-apply/src/answers.rs` (who answers an ask, the road an answer and a cancel travel, and the thread that reads it)
3. `plan/src/lib.rs` (planning recursion + resource modules)
4. `params/src/lib.rs` (schema/value validation)
5. `causality/src/epoch.rs` (dependency scheduling)
6. `apply-stdio/src/lib.rs` (structured wire types: `AppUpdate`, `AppView`, `LeafState`)
7. `render/src/lib.rs` (`Render` trait, `RenderedNode`, `Palette`)
8. `lusid/src/tui/mod.rs` (how updates are rendered)
9. `lusid/src/reach.rs` (how the CLI reaches a machine and starts the worker there)

## Gotchas / invariants to preserve

### Spans and diagnostics are important
Many errors are `Spanned<...>` or embed `Span` to point to plan source locations. When adding new parsing/validation logic:
- Preserve spans where possible.
- Prefer returning `Spanned<Error>` variants when the error is attributable to a specific value.

### ParamType HostPath vs TargetPath
In `params`:
- `HostPath` expects a **relative** string; it is resolved relative to the source file directory using span source info, and spelled one way by its text (`resolve_by_text` in `params/src/spelling.rs`): no `.` and no `..`, with a `..` that follows a symlink refused. A resource or an operation holds what it leads to by its name in the project, a `SourceName`: see "A source's name is its place in the project".
- `TargetPath` expects an **absolute** path string.

A `TargetPath` a resource takes, or a plan declares as a param, is also spelled one way: `parse_target_path` (`params/src/parse.rs`) refuses a `.` or `..` part, an empty part and a `/` at the end, at the path's place, and rewrites nothing. One location then has one spelling, which the key of what is there rests on. A unit is named one way too: a `systemd` item's and operation's `name` ends in a unit type's suffix (`parse_unit_name` in `operation/src/operations/systemd.rs`), and a short name is refused, never completed.

If you add new path-like types, follow this pattern and be explicit about absolute/relative requirements.

### A plan file's name is its place in the project
A plan file is named by its location within the project, as `plans/web.lusid` (`PlanId` in `plan/src/id.rs`), the same on every machine and by every way in. `lusid-apply/README.md`, "A plan file's name", has the rules.

- The name is what goes on the wire and in front of a person: a plan error's `file`, a key conflict's places, the `plan_id` of an id. Never put where the file is on the worker's machine into a field or a line that names the file.
- Note(cc): a plan error's message is not held to that yet. A parse error's message dumps rimu's error, whose span holds the source id, the file's location.
- The name and the place are two things. The file is read at `PlanId::location`, under the project's directory as the worker's machine holds it, its `--root`. Rimu's `SourceId` is that location, since a relative `host-path` and `host_path()` resolve against it, so a span's source is turned back into the name where it is sent (`PlanId::of_source`).
- A relative path a plan or `lusid.toml` writes is resolved by its text alone, through `resolve_by_text`, which is the one read of the disk: a `..` that follows a symlink is refused. Do not make a path canonical: the dev and the remote way stage a copy with no symlinks, so a name from the disk would differ by the way in.
- A plan file lies in the project. A machine's `plan` outside it is refused by `Config` before any worker starts, and a `module` outside it is a plan error at the `module`. So is a `plan` or a `module` that is an absolute path, wherever it leads: the project is another directory on the next machine.
- A file's secret mark compares its source with the secrets directory by their text, so the worker spells that directory as it spells a source, with `resolve_by_text`.
- Every way in hands the worker the project's directory on its machine and the plan file in it (`Job::command`), and the dev and the remote way stage the plan's directory, and what the plan reads of the project beside it, each at its place in the project (`Job::staged`).

### A source's name is its place in the project
A source is a file or a directory a plan reads through a `host-path`: the `source` of a `file` or a `directory` item, and the `files`, `working_dir` and `env_file` of a `podman-compose` item or operation. It is held by its name, a `SourceName` (`params/src/source.rs`): its location within the project, as `files/motd`, or for a source outside the project the absolute path. `lusid-apply/README.md`, "A source's name", has the rules.

- The name is what the params, the atom, the change and the operation hold, so what every event and a change set's digest hold. Never put where the worker's machine holds a source into a value that is sent, shown or compared: each start of a run in a dev VM or over SSH stages a copy of the project in a directory of its own, so a path there makes one change another change in the next start, and an apply held to a preview's change set then stops as not as approved.
- A parser gets the name from the `StructFields` it is handed (`required_host_path_spanned` and its two siblings), which name the path within the project's directory. `ParseParams::parse_params` takes that directory as a `ParamsContext`. A new `host-path` field is read through them, and held as what they give.
- The worker joins a name to the root only where it reads the source: `SourceName::location`, with the root `read_plan` holds or `Context::root` in a probe or an operation. A `linked` item's link leads to that location.
- Two names are equal where their text is, as an atom and an approved change are compared. `SourceName::within` makes a name, and `SourceName::directory` the name of the directory that holds a source: no other code builds one.
- The tests in `lusid-apply/tests/main/sources.rs` run a preview and an apply from two copies of one project. A resource type or an operation that reads a new source gets its case there.
- Note(cc): the message of a failed probe or operation is not held to this. It may hold the path the worker read, as an `FsError` does.

### Every atom has a key
An atom's key (`AtomKey` in `resource/src/key.rs`) is its identity: what it is on the machine. `ResourceType::key` gives it as a pure function of the atom. `docs/reference/resources.md`, "Keys", has the written form, every type's keys and what a key leaves out.

- A new resource type gives its key, with a test that holds the key of each kind of atom it makes, and its row in that page's table. `resource/README.md` says what goes into one.
- A written key always holds a `:`, which no `id` and no written path can. Keep it so: a selection and `requires` tell the three apart by their text.
- An entry of `requires` that holds a `:` is a key (`Requirement` in `plan/src/model.rs`) and goes into the tree as `PlanNodeId::Key`, where an entry that is an `id` goes in as the sibling's `PlanNodeId::PlanItem`. `merge_atoms` has each atom that an entry names by key answer to `PlanNodeId::Key`, in the tree as declared and in the merged one, so the epochs, `compute_requirements` and a selection read the entry as any other edge. A key that no atom has gets no answer, and the epochs refuse it as they refuse an `id` no sibling has (`EpochError::UnknownRequiresRef`). `required_by` takes an `id` alone.
- The tree the worker sends and runs holds each atom with its key and its paths, as an `Atom` (`plan/src/atom.rs`), which `merge_atoms` makes of the tree of atoms as the items declare them. Every event after the tree names an atom by its key, and the tree alone holds its paths. The key stands under the field `atom`, under `atoms` for a list, as a key of `PipelineInfo`'s `atom_epoch`, and as the scope of an operation's id.
- An atom's index in the tree is no name: it moves when an item is added or dropped. The core (`lusid-apply/src/run.rs`) and the fold (`AppView`) may each hold an atom by its index inside. Nothing on the wire, shown to a person or returned to a program may: not an event, a line of the plain log, a label of the TUI or a result of an MCP tool.
- Two atoms of one key must be equal, by the `PartialEq` every atom derives, or the run ends as a key conflict. So an atom holds what its item asks and how the thing is reached, and nothing else: a field that is neither would make two items that agree differ. A new resource type gets a test of when two of its atoms agree, and its row in that page's second table, under "Two items, one key".
- In the tree `merge_atoms` returns a key names one atom. Equal atoms of one key are one atom, under the first item that declares it, with the path of each. So an atom's items are its `paths`, never its place in the tree: an item's branch may hold fewer atoms than the item declares, or none. The atom's meta keeps the order of each place it was declared at: its `requires` and `required_by`, and under `answers_to` the ids that named it (`CausalityMeta::answers_to`). A merge that gives the order a cycle is a `MergeCycle`, raised where a key conflict is, before any probe, and sent as a dependency error (`RunErrorKind::Dependencies`).

### A probe writes nothing a plan manages
A preview probes every atom and applies nothing, so `ResourceType::state` must be a read. A command a probe runs is one that writes nothing: the git probe runs `git --no-optional-locks status`, since a plain `git status` may write the checkout's index. A new probe that runs a command gets a test that what it reads is byte for byte as it was. One probe cannot be made a free read: a `command` item's probe runs the plan's own `is_installed`, and the docs say so wherever they say a preview applies nothing.

### A type says when its atom cannot be probed yet
A preview probes an atom before what it requires is applied, so a probe may need something that is not there yet, such as the program it starts. `ResourceType::cannot_probe_yet` says so for a probe's error, and every type has one. `docs/reference/resources.md`, "Probes a preview cannot make yet", has each type's answer.

- `resource/README.md`, "Adding a new resource", says what a type reads its answer from: the error's variants, never a message's text, and a probe that can answer keeps its answer.
- The type says what the probe met, and the core decides (`Run::is_unknown` in `lusid-apply/src/run.rs`): the atom is unknown only in a preview, and only where something it requires is still to be applied, directly or through other atoms. With nothing still to be applied the probe has failed, and in an apply it always has.
- An unknown atom has no event of its own: its probe starts, and the change set answers `Unknown` for it, which moves its leaf of the fold to `LeafState::Unknown`.
- `CommandState::Unchecked` is another thing: the state of a `command` with no `is_installed`, which the probe read.
- A new resource type gives its `cannot_probe_yet`, with a test for each case in which it says yes, and its row in that page's table.

### `state: "sourced"` vs `state: "linked"`

`@resource/file` and `@resource/directory` both expose two ways to materialise a host-path source on the target:

- **`state: "sourced"`** - byte-copy of the file, or recursive `cp -r` of the directory tree, into `path`. Accepts optional `mode`/`user`/`group`. Edits to `source` only propagate on the next apply. Use this when the bytes need to live on the target independently of the operator's filesystem (system configs, deployed artifacts, a run in a dev VM or over SSH).
- **`state: "linked"`** - atomic symlink at `path` pointing to `source`. Refuses `mode`/`user`/`group` at the parser level (Linux symlinks have no meaningful mode of their own, and chmod/chown via the link silently mutates the target file in the operator's repo - declined). Edits to `source` show up at `path` immediately. Use this for dotfiles-style ergonomics.

Both states validate at plan-load time (post-`plan()`, pre-resources expansion) that `source` exists and has the expected type - regular file for `@resource/file`, directory for `@resource/directory`. See `ResourceParams::validate_host_paths` in `resource/src/lib.rs`.

Implementation notes:
- The Linked state probe is *lexical*: `readlink(2)` against where the worker's machine holds the source, its name joined to the project's directory. We deliberately don't canonicalize; otherwise drift between a plan declaring `./foo` and an existing link declaring something else is invisible.
- The Sourced directory state probe is intentionally weak (`path` exists as a directory ⇒ `Sourced`). Content drift in `source` after first apply is not detected; declare `state: "absent"` and re-apply to force a refresh. A content-aware recursive diff is a future direction (cf. Salt's `file.recurse`).
- Both resources accept an opt-in `sudo: true` flag (default `false`). When set, the write/symlink/remove and any follow-up chmod/chown shell out under `sudo -n` so an apply on this machine, which runs as the calling user, can land target paths under `/etc/`, `/var/`, etc. without an external stage-and-install workaround. State probes also run under `sudo -n` when the flag is set (via `resource/src/probe.rs`), so paths whose parent the operator can't traverse (e.g. `/etc/sudoers.d/` at `0750 root:root`) are still observable. See `operation/src/sudo.rs` for the shared apply-side shell-out helpers and `resource/src/probe.rs` for the probe-side equivalents.

### Causality IDs must be unique
`compute_epochs` fails on duplicate IDs across leaves/branches. No id in a planned tree is random: two runs of one plan give the same tree. New code that gives a node an id builds it from the item's path (`PlanPath` in `plan/src/path.rs`), as `map_plan_subitems()` does with the `SubItemScope` its caller hands it: the atoms of an item are scoped by the item's path, and the operations of an atom by the atom's key.

### Streaming output protocol
`lusid-apply` emits **newline-delimited JSON** `AppUpdate` messages to stdout.
The `lusid` TUI expects this exact protocol. Avoid printing human text to stdout from `lusid-apply`; use tracing/logging to stderr.

`lusid --json` passes the stream on to its own stdout, each event's line as the bytes the worker wrote, for a program to read, so a line the worker writes is a line of `lusid`'s public output. Every line is one JSON object: declare an event with no fields as `Name {}`, since a unit variant is a bare string on the wire. Under `--json` nothing else goes to `lusid`'s stdout, and `lusid`'s own log goes to stderr always.

Every line is a `Sequenced`: the event, its sequence number, which counts the lines from 0 with none missing, and the time it was written, with three digits after the second always. Write a line only through `emit`, or through `emit_together` where several lines must stand together (`lusid-apply/src/lib.rs`). Both write each line through `write_next`, which numbers the line, reads the clock for it and writes it twice: to the run's record, then to stdout.

The worker keeps every run's stream as the run's record, a file in the state directory of the user it runs as (`lusid-apply/src/record.rs`, and `lusid-apply/README.md`, "The record"). A record holds the stream's lines and nothing else, so what a later reader needs to know of a run goes on the stream as an event, never into a second file. A run with no record does not go on. A test hands the worker its state directory inside the test's temp dir, as `XDG_STATE_HOME`, which both binaries' harnesses do: start a worker in a test only through them.

The stream holds a bounded part of what one operation prints, on each of its two outputs apart: the start as it comes, and of an output that prints more the end, behind two events that say where the stream stopped and how much it left out (`lusid-apply/src/output.rs`, and `lusid-apply/README.md`, "What the stream holds of an output"). So a record's size is bounded by its plan, and the worker holds a bounded part of a line.

- An operation's bytes reach the stream through `read_output` alone. A new operation, or a new pipe of one, is read through it, never around it to `emit`.
- An error's text reaches the stream through `message_for_stream` alone (`lusid-apply/src/message.rs`), which redacts it with the run's redactor: the final event's message, and the `error` of `OperationApplyComplete` and of `ResourceApplyFailed`. A message can hold the stderr of a command lusid itself ran (`CommandError::Failure`). A new event that holds an error's text makes it there, never with `to_string`. The driver holds the redactor from where the run decrypts its secrets, hands the core a clone (`Run::start`) and `apply` the one the final event is made with. The worker logs a failed run's error as that message (`RunNotSucceeded::message`), and the rest of its log is not redacted.
- A chunk counts as its bytes and `CHUNK_CHARGE` more, so that a line of the stream is never longer than 4/3 of what its chunk counts. A change to a chunk's line, as a new field of `OperationApplyStdout` is, holds that or raises the charge.
- A cut by length holds back what may be the start of a secret (`Redactor::redact_to_a_cut` in `secrets/src/redactor.rs`). A change to where a chunk is cut changes that function and the tests of a secret across a cut in `lusid-apply/src/output.rs` in one commit. A chunk that ends at a `\r` or a `\n` is redacted by itself, so a secret of two lines is not redacted.
- An output's end is written as one block, through `emit_together`: an operation's two outputs end together, and their ends written a line each in turn would read as the order the command printed in.
- A reader shows an output as cut from the two events alone. A new front end that shows an operation's output shows both: the TUI's pane (`say_in_op_terminal`) and the plain log (`output_cut_words` and `output_left_out_words` in `lusid/src/tui/plain.rs`) do.

The worker owns its run, and whoever reads its stdout only watches (`lusid-apply/README.md`, "A run outlives its watcher").

- A run started with `--carry-on` takes a stdout that fails as its watcher gone: `emit` writes no later line there, and the run goes to its end with its record alone. Without the flag the run ends at that line. Every way in gives it to the worker of a run (`WorkerCommand::carrying_on` in `lusid/src/reach.rs`), so a new line the worker writes goes through `emit` or `emit_together`, never to stdout by another road.
- A run holds the lock on its record, `flock`'s, from `Record::begin` to the end of its process. `in_flight` in `lusid-apply/src/record.rs` reads it, and is the one thing that says to a reader that a run is in flight: write no mark of it into a file, which a killed run could not clear. The lock a run holds on what was staged for it says one thing more, and to the worker alone: whether that directory may be removed (`lusid-apply/src/staged.rs`). A record with no final event and no lock is a run that did not end.
- A reader that did not start the worker reads how a run ended from the record alone: the final event, and where there is none, the lock. The worker's exit code is read off the ending it made for the final event (`RunNotSucceeded` in `lusid-apply/src/lib.rs`), by `RunEnding::exit_code` (`apply-stdio/src/lib.rs`), so that it says nothing the final event does not. That is the code `lusid runs <machine> <run>` exits with too. Keep the table one: a new ending or a new kind gets its code there, and the worker holds no match from an `ApplyError` to a code.
- A front end attaches to a run by following its record, through the worker's reading mode, and reads the run by no road to the run's worker: so attaching changes nothing of the run, and any number attach at once. Two things go the other way, on the run's road: an answer to an ask, from a front end that attached as one that answers, and a cancel.
- A run in flight is stopped by a cancel that names it, `lusid-apply --cancel-run <run>`, which `lusid runs <machine> <run> --cancel` starts, or by `SIGTERM` or `SIGINT` to its worker's own process (`lusid-apply/README.md`, "Canceling a run"). It ends as aborted, with its final event. The worker of an apply or a preview takes those two signals (`stop_signalled` in `lusid-apply/src/lib.rs`), and a run that only parses takes neither. A signal that reaches the command a run has out as well ends that command, and the run ends as failed.
  - **A cancel cuts nothing in the middle.** The driver looks for one before it makes an epoch's probes and before it starts an operation (`Stops::asked` in `lusid-apply/src/lib.rs`), and feeds `Input::Canceled` in place of each. What is out runs to its own end first. Keep it so: an operation that is cut may leave the machine worse than either of its ends, and a record then holds no start with no end. A new effect that starts something on the machine gets its look there too.
  - The event that says an operation has started is `Effect::RunOperation`'s own, `started`, which the driver writes as it starts the operation and no sooner, as a probe's is. Never send it as an event of its own ahead of the effect: a cancel fed in the effect's place would leave it in the record.
  - The worker reads its stdin and its road from the run's start to its end, on a thread of its own (`Listener` in `lusid-apply/src/answers.rs`). The driver asks it whether a cancel was read, and the listener looks once more before it says: so a cancel written before the driver's look is seen by it, and a test needs no wait on a clock. What the listener reads while no ask stands and is no cancel, it drops.
  - Every apply and every preview has a road, and a run that only parses has none. A run that makes its road removes each road whose run holds no lock on its record, and never the road of a run in flight (`clear_left`).
  - In `lusid`, one function cancels: `cancel_run` in `lusid/src/lib.rs`. A new front end that stops a run calls it, and reads how the run ended from the record after. The TUI of a run `lusid` came back to does, through the `Canceler` its screen is handed.
- A run begins under the lock of `begin.lock` in the records' directory (`begin_lock`), and a listing reads which runs are in flight under it, shared (`listing_lock`). A new reader that lists the records and reads their locks takes it too.
- A run started with `--carry-on` has a session of its own, with no terminal: the worker makes it first of all in `main` (`own_session` in `lusid-apply/src/session.rs`), before it begins its record or reads anything of the plan. So no terminal's signal reaches the run, and a program in it that reads the terminal fails by its own error. An operation asks nothing on a terminal: `sudo -n`, never `sudo`. A worker that leads a process group cannot make a session: with a terminal it is refused, exit 2 and no stream, and with none it goes on. So `lusid` starts the worker in `lusid`'s own group, never as a group's leader (`start_here` in `lusid/src/reach.rs`), and a signal that comes before the run has said its name waits on that name or on the worker's end (`Watched::past_its_start` in `lusid/src/leave.rs`), since in that instant a terminal's signal reaches the worker too.
- An apply does not begin while an apply is in flight (`RecordError::ApplyInFlight`), and ends with a kind of its own, `RunErrorKind::ApplyInFlight`, which holds the name of the run in flight. A preview and a parse begin beside one.
- No run in flight loses its record to the bound.
- A test holds a run at a named event with the hold (`Hold` in `lusid-apply/src/lib.rs`, and that README's "The hold"), and never waits on a clock for a run to get somewhere. The hold is asked for through the worker's environment alone. Name it on no page under `docs/`, add no flag and no setting for it, and keep the tests that hold a run in the `held.rs` of each binary's tests, which hold no `sleep`.

The worker reads its own records too, in its reading mode (`lusid-apply --list-runs` and `--show-run <run>`, `lusid-apply/src/read.rs`), which is what `lusid runs <machine>` starts, by the same way in as a run. Such a start runs no plan, is no run and keeps no record, and its stdout is no stream of its own: the listing, one JSON document (`Runs` in `apply-stdio/src/runs.rs`), or the record's lines as they were written. `--show-run` takes a point, `--from <seq>`, and `--follow`, which goes on with each line a run in flight writes until that run is over: its final event is written, or its worker has let go of the record. A point is a line's sequence number, which is its place in the record, so the reading mode counts lines and reads none. The version, line 0, is written ahead of the line at a point always: a reader is given the version of whatever it reads, since a record may be older than the `lusid` that reads it. `lusid runs <machine> <run>` always follows, so the worker it starts returns only once the run is over, and a record it read to the end with no final event is a run that did not end. A run is named to it by a `RunName`, read from the command line before any path is built, and a record's path is built from a `RunName` alone (`record_path` in `lusid-apply/src/record.rs`): the worker reads as root on a remote machine, so a new mode that takes a run's name takes it as that type, never as a string. A record's last line can be torn, so a reader of records stops at the last newline. A read refuses a records' directory that a run would refuse to write into, one that is not its user's alone or is a link (`held_private` in `lusid-apply/src/record.rs`).

The second line is `AppUpdate::RunStarted`, which says what the run is: its name (`RunName` in `apply-stdio/src/started.rs`), its kind, its plan file, its selection and the digest of the change set an apply is held to. It is written before anything of the plan is read, and wherever the record was begun, whatever became of stdout on the first line, so every record that holds two lines says what its run is. A record whose write failed takes no later line (`Record::write_line` in `lusid-apply/src/record.rs`). The plain log and the TUI's header read the kind from it, to say of a parse that the plan was read. Note(cc): no command of `lusid` starts a parse, and the MCP tool that does reads its events itself, so only a renderer of a parse's record would show those lines.

The first line is the version, `AppUpdate::StreamVersion`, which holds `STREAM_VERSION` (`apply-stdio/src/lib.rs`). Raise the constant by one with any change to the wire that a reader of the version before would misread or refuse: an event added, or an event or a field renamed, removed or given another meaning, or a kind of a failed run's error added. A reader refuses an event it does not know, and so a kind of error it does not know, and skips a field it does not know. Every consumer in `lusid`, the three renderers and the reader of an MCP tool's run, reads through `StreamReader` (`apply-stdio/src/reader.rs`), which refuses a version it does not know, a line that is no event, a line whose sequence number is not the next, and a stream that ends with no final event. A new consumer reads through it too. One that has the lines before a point reads on with `StreamReader::from_point`, which still takes the version first. A reader that takes lines out of their order, as the listing takes a record's last line, reads such a line by itself and not through the reader (`event_of` in `lusid-apply/src/read.rs`).

An event that names one atom holds its `AtomKey` in a field `atom`, and a new one does too. The fold looks the key up in the tree and refuses a key the tree does not hold (`AppViewError::NoSuchAtom`). An operation is no atom, and keeps its `(epoch_index, n)` pair.

`AppUpdate` variants carry the structured domain types directly (`ResourceParams`, `Atom`, `ResourceState`, `ResourceChange`, `Operation`, `PlanTree<...>`). The receiver lowers them to display text through `lusid-render`. A source in any of them is its name, a `SourceName`, and never a path on the worker's machine: see "A source's name is its place in the project".

A preview sends `AppUpdate::ChangeSet` once, as its last event before the final one, and no `EpochReady` and no event of an epoch's apply: it sends each change's `OperationsNode`, and merges, starts and runs no operation. A `ChangeSet` is made through `ChangeSet::new`, or `ChangeSet::of_selection` for the part a selection covers, which puts its answers in the order of their keys and computes its digest, and it is checked as it is read: one whose digest is not its content's does not deserialize, nor does one that holds an atom or an item twice, so no reader holds one. An entry names its atom under `atom`, and a handler its atoms under `atoms`. What a change set holds for an atom, and what its digest is computed over, are in `apply-stdio/README.md`, "The change set".

The last line of the stream is the final event, `AppUpdate::RunEnded`, written once on every ending `apply` returns from: succeeded, failed with the error's kind and message, aborted at an epoch, which holds where in the epoch the run stood (`at`) and what stopped it (`by`), or needing approval at one, which holds which ask went unanswered (`ask`). A new ending gets an arm wherever one is read: the fold, the plain log's `run ` line (`ending_line` in `lusid/src/tui/plain.rs`), the words a listing of runs ends a row with (`listed_ending`, beside it), the TUI's header and body (`status_summary`, `epoch_label`, `run_failure` and `Stop::of` in `lusid/src/tui/mod.rs`), the exit code of the worker and of every reader of the record (`RunEnding::exit_code`, beside the ending) and the MCP server's `succeeded` (`lusid/src/mcp/mod.rs`) and `how_ended` (`lusid/src/mcp/runs.rs`). A listing of runs says of a record with no final event whether its run is in flight (`ListedRun::in_flight`). A preview ends as succeeded with `had_changes: false`, since it changed nothing. A new `ApplyError` variant gets its kind in `error_ending` (`lusid-apply/src/lib.rs`), which is what gives it its exit code. A stream that ends without it is a failed run to a consumer, and `lusid` exits non-zero over one even when its worker exited 0.

A failed probe has no event of its own: the final event's error names its atom (`RunErrorKind::Probe`). The fold, `AppView::update` (`apply-stdio/src/lib.rs`), ends that atom as `ProbeFailed` and every other atom still probing as `ProbeCut`, so a new way for a probe to end goes through the final event too. One way goes through the change set: a preview's `ChangeSet` ends the probe of each atom it answers `Unknown` for, as `LeafState::Unknown`.

A plan error's kind holds its plan file and its place there, found by `PlanError::span`, which walks to the innermost span: a new variant under `PlanError` gets an arm in its type's `span`.

The protocol is bidirectional: at the boundary of each resource epoch that has something to do, the producer emits `AppUpdate::EpochReady`, an ask, and runs no op of the epoch until a front end that answers has said yes: one line of `AskAnswer` JSON, which names the ask by the ask's token, as the `EpochReady` gave it (`{"token":"9f86d081884c7d659a2feaa0c55ad015","action":"apply"}`, or `"abort"`). With `--yes` it still emits the event, and answers it itself, with no read. A no, or a line that is no answer, ends the run as aborted, and the ending says which of the two it was (`AbortedBy`). A line that holds no token is no answer.

An ask's token (`AskToken` in `apply-stdio/src/lib.rs`) is what keeps a line that was written unseen from counting as an answer. The driver makes it as it asks, from the system's randomness, and nothing holds it before the `EpochReady` is written.

- An answer that holds another token than that of the ask the run stands at is dropped. So one that comes late approves nothing of a later ask, and one whose writer did not read the ask approves nothing.
- Keep it so: an answer names its ask by the token and by nothing a writer could work out ahead, as an epoch or a line's number is. A new ask gets a token of its own, from `ask_token`, and a new front end that answers copies the token from the ask it shows.
- A test's front end answers as a real one does: it reads the ask, then writes. The worker's harness does (`Say` in `lusid-apply/tests/main/harness.rs`), and no line a test writes before the ask can hold its token.
- The token is no secret, and is no guard against another user. The road's modes are that.

Every answer the worker reads while no ask stands is dropped too, and an ask stands from just before its `EpochReady` is written: the driver has the listener stand before it writes that event. Nobody there ends the run as needing approval, and the ask is in the stream all the same, just before the final event. A run that applies a change set emits no `EpochReady` for an epoch that is as approved. It emits one for an epoch whose only difference is an unknown that turns out to be a change, with a summary whose changes are those atoms and whose handlers are the ones they fire, with no other change of the epoch in it. The summary says which ask it is (`EpochAsk`), and names each handler a yes approves as a change set does, a `FiredHandler`, never as a count, so a front end that comes back to a run can show either ask from the stream alone. A worker reads its stdin only where it was started with `--answers`, and then from its start to its end. The reverse channel carries an answer and a cancel, `CancelRun`, and nothing else; never write anything else to the child's stdin, and keep it open for as long as the front end is there: the worker reads its closing as the front end gone.

A run held to a change set that stops, or whose change set is refused, ends as failed with a kind of its own, `NotAsApproved` or `ChangeSet`, and the worker exits 3 for both, since a fresh preview mends both. `NotAsApproved` names the epoch, and under `differences` each atom that is not as approved, with how it differs and whether its approved answer was a prediction (`Unapproved` in `apply-stdio/src/unapproved.rs`, which the core makes and the wire carries as it is). Its name and its message claim no cause the worker does not know: the worker cannot tell a machine or a plan that changed from a prediction that missed, and the message says what each difference rules in (`format_not_as_approved` in `lusid-apply/src/lib.rs`). An unknown that turns out to be a change is in a `NotAsApproved` only beside another difference of its epoch. Alone, it is asked about, and with nobody there to answer the run ends as `RunEnding::NeedsApproval`, which holds the epoch, the `ask` as `Unknown` and the same `differences`: each such atom as `WasUnknown`, then each handler it fires as `Handlers`. An epoch's own ask that nobody answers ends the same way, with the `ask` as `Epoch` and no difference, since such a run is held to no change set. That ending is no failure, so it has no `RunErrorKind`, and the worker exits 4 (`format_needs_approval` has its message). A reader puts either into words through `EpochAsk::unanswered`. A run whose selection names nothing ends as failed with the kind `Selection`, which holds the names, and the worker exits 2, as it does for parameters it cannot use. So does an apply refused beside one in flight, with the kind `ApplyInFlight`, which holds that run's name: a new kind of the error is refused by a reader of the version before, so it raises `STREAM_VERSION`.

### The MCP server
`lusid mcp` (`lusid/src/mcp/`) serves the Model Context Protocol on stdin and stdout, through `rmcp`. Stdout carries the protocol's messages and nothing else: never print there, and log through tracing, which writes to stderr.

A tool is a `#[tool]` method of `Server`, and is of one of two kinds. The tools list marks every tool with its kind, in the tool's `_meta` under `lusid/kind` (`KIND` in `lusid/src/mcp/mod.rs`): `meta = reading()` or a writing tool's own.

- A **reading** tool changes nothing a plan manages, and its description holds the sentence "Changes nothing a plan manages.".
- A **writing** tool may, and its description holds "Changes what a plan manages: this is a writing tool." and never the other sentence.
- The test `the_tools_list_keeps_the_reading_tools_apart_from_the_writing_ones_by_a_mark_on_every_tool` reads the mark and the sentence on every tool the server lists, and names each writing tool. A new tool gets its mark, and a new writing tool its name there.
- `readOnlyHint` is no mark: it is false for a reading tool that reaches a machine, which stages lusid's own files there.
- No tool runs a command its caller hands it.

A tool that reads the project reads `lusid.toml` through `Server::project`, as it stands at the call. A reading tool returns one object that holds a list and its `cut`, with the list bounded through `bound::fit`. An item's text that can be of any length is cut first, through `bound::shorten`, and the item says so. Every tool answers a failure of its own with `tool_error`, not a protocol error, whose message the caller would not see.

A reading tool that needs a worker's run starts it through `Server::run`, as a parse or as the worker's preview, and never as an apply. It runs the worker with `Renderer::Events` (`lusid/src/lib.rs`), which hands the run's events back, and holds `Server::one_run` for the length of the run, so the session starts one worker at a time. Neither run asks for an approval. The reader behind that renderer, `collect` (`lusid/src/tui/collect.rs`), is no front end that answers, so its worker is started without `--answers` and a run that asked would end as one that needs approval. It writes a no to an epoch that asks all the same, so no reading tool can approve one. A tool reads how a run ended from its final event and from how the worker exited, both, never from one alone: `succeeded` does it, since each tool's run must succeed. A tool that reaches a machine takes the machine's id and `dev`, named as the verbs' flag is, and beside them only what is its own: `MachineArgs` (`lusid/src/mcp/mod.rs`), or a type of its own that holds the same two, and each refuses an argument it does not name. It picks its way in as the commands do, through `way_in_to`, and its description says what reaching the machine does, by each way in.

A tool's error counts an epoch from 1, as the plain log's `run ` line does, and so does every result: `NotSucceeded` adds the one, `tree_nodes` for an atom's `epoch`, and `lusid/src/mcp/runs.rs` for the two tools below. The stream counts from 0, so a new field that holds an epoch adds the one too.

A tool that reads what a machine has run starts the worker in its reading mode, through `Server::read`, which starts no run and is handed no identity. It holds `Server::one_run` as a run does, so a read waits behind another call's worker. Two starts of one process by the local way write one file in lusid's cache before the rename (`resolve_or_extract_for_arch` in `lusid/src/embedded.rs` names it by the process alone), which is what the lock keeps apart: so it is held over every start, and let go by an apply once its run has said its name. `runs_list` returns the listing `lusid runs <machine> --json` prints, a `Row` for each run, with how the run ended in words of a fixed length. `run_events` returns one run's events from a cursor: it reads the record as `runs <machine> <run> --json --from` passes it on, with no follow, so it never waits, and folds each line as it arrives (`Events` in `lusid/src/mcp/runs.rs`, the `out` of `Renderer::JsonOfRecord`), so it keeps one line and the entries that may fit, whatever the record's length. Note(cc): each call still reads the record from its cursor to its end, since the worker's reading mode takes a point and no end. Trigger: a record long enough that reading it a result at a time is slow.

- **No result holds what an operation printed.** The stream's redaction of an operation's output is not whole, and a credential lusid does not manage is never redacted. An entry counts the chunks and the bytes, as `OperationOutput`, and holds none of them. It says of each output whether the stream cut it and how much the stream left out, which are counts too (`said_of_output`). Keep it so: a new field of an entry is never made of `OperationApplyStdout` or `OperationApplyStderr`. The test `no_result_of_the_events_tool_holds_a_staged_secret_that_an_operation_printed_however_short_and_however_the_output_cut_it` stages two secrets the stream's redaction misses, and its fixture is `ScratchProject::seal_secrets`.
- **A new event gets an arm in `event_entry`**, which is exhaustive, and its row in the table of `docs/reference/cli.md`, "Tools". An entry holds a count in place of a tree, a text cut through `bound::shorten`, and an atom by its key.
- **Every line from the cursor stands in one entry, and in no other.** The read starts one line before the cursor (`Events::point`): that line says the cursor is one the record has, and where it is the final event, that the run has ended. A cursor past the record is refused.
- **The list and `ended` are within `MAX_LIST_BYTES` together**, and an entry over `MAX_ITEM_BYTES` by itself is returned as `TooLong`, so a cursor always moves on.
- A new ending gets its words in `how_ended` and `ended` there, beside `succeeded`.

`change_set_apply` is the one writing tool: it applies one change set to one machine, through `Server::start_apply`, and nothing else in the server starts an apply.

- **It applies what the session's own preview gave, and nothing a caller hands it.** `plan_preview` keeps its change set in `Server::previewed` (`Previewed` in `lusid/src/mcp/apply.rs`), the newest for each machine and for its dev VM, and the tool finds it there by the digest its call names. So the change set a person is asked about is the one the apply is held to.
- **No run starts unless a person was asked about this call and said yes, and the tool fails closed.** The tool carries `anthropic/requiresUserInteraction`, which is the client's to honor, so the server asks for itself too: its first answer to a call is the protocol's `input_required`, with a form (`asking`) and a state of the server's own making, and the client sends the call again with the answer and that state. `Previewed::close` finds an ask by its state alone and closes it there, whatever the call names, and hands it on only where the call names the ask's own machine and change set. `Server::answered` calls it first of all, before it reads the project or the answer, so that a state is good for one answer, whatever becomes of the call. A state that names no ask closes none. `said_yes` takes only a form accepted with `apply` set to true. Every other road ends in a tool error before `start_apply`. Keep it so: a new road to `start_apply` goes through both, and a change to either, or to who counts as asked, changes `docs/reference/cli.md`, "`change_set_apply`", and the tests in `lusid/tests/main/mcp_apply.rs` in one commit.
- **A client that cannot be asked is refused before any ask** (`can_be_asked`): the protocol forbids an ask to a client that declares no way to show one. What a client says of itself proves nothing, so this is a courtesy, and the state is the guard.
- **The ask says what the yes is to**: the machine and where the apply would run (`reached`), the digest, the counts as the plain log words them, and the key of each atom that changes, bounded through `bound::fit`. An ask keeps where it said the apply would run, and its answer counts only while the machine's entry still says the same. A new thing an apply may do that a person should weigh gets its line there.
- **The tool answers a call three ways**: with its ask, with a started run's name, or with a `NoRun`, a tool error whose text ends "No run was started.". A new refusal is a variant there, or of `Refused` in `lusid/src/mcp/apply.rs`. Arguments that do not read are refused by `rmcp` before the tool runs, in its own words.
- **The run is its worker's own.** `start_apply` returns the `RunStart` once the stream has said it, and a task of the session reads the stream to its end with `Renderer::Passed`, so that the worker never waits on a pipe nobody reads. The tool returns the run's name, and its caller reads the run through `run_events`. Nobody answers the run, so an unknown that turns out to change ends it as one that needs approval.
- **A server whose client goes while its apply is in flight exits 0**, and never the 6 of a `lusid` that leaves a run: the session ended as it should, and the tool handed the run's name on. `serve` names each run it leaves on stderr (`leave::left_in_flight`) and removes the change set it staged for one that has read it (`leave::give_back_what_was_read`). A signal that ends `lusid mcp` still exits 6.

`plan_preview` returns the change set its run sent, the one the `preview` command gives. It takes the names of a selection as `select`, read as `--select` reads them (`selection_named`), and its result marks each atom that was pulled in. Its list holds both of the change set's lists as entries, an atom's answer or an item's handlers that would fire, with the atoms that would not change last, so that a cut drops those first. The digest and the counts stand beside the list and are of the whole change set, whatever was cut, and the result's `covers` says so. Its description says that a preview probes every atom, and that the probe of a `command` item runs the plan's own `is_installed`.

`resource_types` returns the catalog, `lusid_resource::catalog()`: every resource type with the shapes its params take. It takes no argument, reaches no machine and reads no project. The whole catalog fits the list's bound, which `the_whole_catalog_is_within_the_bound_and_a_cut_catalog_says_so` holds, and the `Note(cc)` at `resource_types_listed` says what to do when a new type puts it over.

### Every resource type declares its params
What a plan may write for a `@resource/<id>` is data lusid holds: the catalog (`resource/src/catalog.rs`), which the MCP tool `resource_types` returns. `resource/README.md`, "The catalog", has the whole of it.

- A type declares the shapes of its params in its impl of `DeclaredParams` (`params/src/catalog.rs`), beside the parser, `parse_fields`. Change the two together: a param added to the parser gets its line in the shape that arm reads.
- The parser decides what a plan may write, and a test holds the shapes to it, `the_catalog_and_the_parser_agree_for_every_type`. It reads what the parser asked for from `StructFields::asked`, so a parser asks for every key through the `StructFields` it is handed.
- A new type gets its line in `each_type`, which lists it in the catalog and puts it under that test.
- `docs/reference/resources.md` says the same in prose, and the catalog leads. A test holds that each type's section there names every param and every state of the catalog.
- An `@operation/<id>` has no entry: it implements `ParseParams` itself, and `docs/reference/operations.md` holds its params.

### A check reads nothing off a machine
`lusid check` says whether a plan is sound for a machine it does not reach, so nothing a plan reads may come from the machine `lusid` runs on.

- What a plan is given as `system` is what the machine's entry declares: `declared_system` in `lusid/src/check.rs`, the entry's `hostname`, `arch`, `os` and `user`. Never call `System::get` on that road, and never fill a field from the environment.
- An entry may declare no `user`, and then the system holds none (`System::user` is an `Option`). The plan is given no `system.user`, and a read of it is the plan error `EvalError::NoUser` at the read (`plan/src/eval.rs`). Nothing stands in: not the entry's `remote.user`, which is the SSH login, and not the user who runs the check.
- A run still reads its `System` off the machine its worker runs on, user included.
- A check starts no worker. Keep it so: a worker would keep a record, and the tests in `lusid/tests/main/check.rs` hold that none is kept.
- A plan reads to the same tree in a check and in a run only through `read_plan` (`lusid-apply/src/lib.rs`). A new step of reading a plan goes there, so that both take it.

### Reaching a machine
`lusid` reaches the machine a worker runs on through one interface, `Way` in `lusid/src/reach.rs`: `start` stages lusid's own files and starts the worker, and `give_back` returns what the way took and the run does not give back itself. `local`, `dev` and `remote` are `LocalWay`, `DevWay` and `RemoteWay` in `lusid/src/lib.rs`. `lusid/README.md`, "Reaching a machine", says what each stages and gives back.

- `lusid preview <machine>`, `lusid apply <machine>`, `lusid runs <machine>`, `lusid ssh <machine>` and the MCP tools that reach a machine read their way in from the machine's entry in `lusid.toml`, through `way_in` (`lusid/src/reach.rs`), which `way_in_to` (`lusid/src/lib.rs`) calls: the dev VM under `--dev`, SSH for an entry with a `remote`, and this machine for an entry with none, which is refused where its `hostname` is another machine's. It is a pure function of the entry, the flag and this machine's hostname, and its tests hold each case. A new command or tool that names a machine picks its way there through `way_in_to`, never by a rule of its own. `cmd_run` (`lusid/src/lib.rs`) then calls `run_local`, `run_dev` or `run_remote`.
- Start a worker only through `run_worker` (`lusid/src/reach.rs`). It renders the worker's stream and then calls `give_back`, however the run ended. A read that follows a run is started there too, handed what `lusid` knows of the follow: it is rendered until `lusid` stops watching, and a signal that comes after that ends the wait on `give_back`.
- A run outlives `lusid` by every way in (`lusid/README.md`, "A run outlives lusid"). Each way starts the worker of a run with `--carry-on`, which makes itself a session of its own, and watches it (`lusid/src/leave.rs`): the local way as a child, and the dev and the remote way over their SSH session, whose close the run outlives. Where `lusid` goes before the run has ended, it says which run it leaves (`LeftRun`) and exits 6, which no worker exits with. One ending is the exception: `lusid mcp` whose client has gone names the run and exits 0, and "The MCP server" says why. The 6 comes on a signal, and through `left_or` in `lusid/src/lib.rs` for whatever else ends the watching while the worker has not been seen to end, a TUI that was left, a reader that went away and an SSH channel that closed with no exit status among it (`seen_to_end`). So a renderer returns an error where it cannot go on, and never panics: write to stderr through a call that returns its failure, never `eprintln!`, which panics where stderr has gone. A read of the records is no run: it is started without the flag, and on this machine stays in `lusid`'s own group and session. One that follows a run is a front end that may leave it, and `follow_or_leave` in `lusid/src/lib.rs` is the one way: where `lusid` stops watching before it has shown how the run ended, it says which run it stopped following and exits 6, and on this machine ends its reading worker first. What gets 6 is what stopped the watching (`left_following`), never whether the reading worker was seen to end, and a refusal keeps its code. A new front end that follows a run stops watching through it. A new way in starts its run's worker through `watched_from_its_start`.
- A run that outlives `lusid` gives back itself what was staged for it alone, since no `lusid` may be there to (`lusid-apply/README.md`, "What was staged for a run"). The dev and the remote way stage all that one run reads in one directory of that run's own, `stage/runs/<start>` beside the worker (`RunStage` in `lusid/src/lib.rs`), and tell the worker of it as `--staged`.
  - A new file a way stages for a run goes in that directory, through `RunStage`. The worker removes the directory whole, so nothing in it is given back by name.
  - No step of a start removes, replaces or writes over what another run staged, and `give_back` clears nothing of a run's: that run may be in flight. A start removes its own directory only where it fails before its worker has begun (`RunStage::remove`). The tests `a_start_while_a_run_is_in_flight_removes_and_replaces_nothing_that_run_reads` and `the_dev_and_the_remote_way_close_their_session_however_the_run_ended_and_clear_nothing_the_run_gives_back_itself` hold both.
  - The worker removes nothing outside the stage beside its own file. It reads where that file is from the system (`Staged::take` in `lusid-apply/src/staged.rs`), never from its command line, and `lusid` builds the path with the same function, `lusid_apply::staged_for`. Keep it so: the worker may run as root.
  - A run in flight holds the lock on its directory, and `begun` in it says a worker began there. A new reader of the stage tells a killed run's directory from one being staged by those two, and removes neither of the others.
- The dev and the remote way take every step on their machine through their `Session`: `run`, `put`, `start` and `close`. A new step goes through it too, never around it to `Ssh`, so the stand-in of the tests (`reach::stand_in::StandIn`) records it and the tests in `lusid/src/lib.rs` hold its place in the order.
- The dev and the remote way stage a copy of what the plan reads of the project, so that their worker finds the files of a plan `lusid check` calls sound. `run_dev` and `run_remote` read the plan first, in `lusid`'s own process, as a check does (`read_beside` in `lusid/src/stage.rs`, over `lusid_apply::reads`), and hand the way each nested plan and each `host-path` source of the project that lies outside the plan file's directory, as the job's `beside`. `Job::staged` gives the way what to put: that directory, then each of those at its place in the project. `lusid/README.md`, "Reaching a machine", says what is left out and why.
  - A resource type that reads a new `host-path` lists it in `ResourceParams::host_sources` (`resource/src/lib.rs`), beside its check in `validate_host_paths`. Both are handed the project's directory, and say where it holds each source. A source that is validated and not listed is one a staged run does not find.
  - A plan file is known to have been read because the `Store` read it (`Store::local_files_read`). A new way to load a plan file reads it through the store.
  - Reading a plan gives the same tree whether or not the worker's secrets were staged for it: `read_plan` takes no word of how the worker was reached. Keep it so.
  - The read is not `Send`, since it holds rimu's values across its awaits, and an MCP tool's run moves between threads. `read_beside` drives it on a thread of its own.
- No way writes to the path a worker is started from: a run in flight runs from the file there, and a write in place would be refused or would cut it under its feet. The dev and the remote way put the worker in a file beside that path, named for the one start (`start_tag`), and rename it over the path (`put_worker_beside` in `lusid/src/lib.rs`), and the local way does the same in lusid's cache. The test `no_start_of_the_dev_or_the_remote_way_writes_in_place_to_the_path_its_worker_is_started_from` reads every step of every mode for it. A new step that names the worker's path renames onto it, and a new way in puts its worker the same way.
- `Mode::Runs`, the read behind `lusid runs`, is a start made to run beside a run, and it writes over nothing a run in flight runs from or reads: a way stages the worker for it and nothing else, and clears nothing. A new mode that reads beside a run goes through `Mode::reads_the_records`, or says what it stages. The start of an apply, a parse or a preview holds it too: each stages under a name of its own.
- The worker's command line is built once, by `Job::command`, for every way in. A new argument of the worker goes there. What the worker does with the plan is the job's `Mode`: an apply, a parse or a preview, or `Runs`, which runs no plan and has the worker read its machine's records (`lusid-apply/src/read.rs`). A preview holds the names of the run's selection, and so does an apply but one held to a change set, which holds its own. `Job::command` hands them on as `--select`, one for each name. A way hands in the arguments that say where its secrets are: `staged_secrets` gives them for secrets staged for the machine's own key, as the dev and the remote way stage them. It hands in the directory it staged for the run alone too, which `Job::command` hands on as `--staged`.
- What approves an apply is the mode's `Approval`: the ask before each epoch, `--yes` or a change set. `approval` in `lusid/src/lib.rs` says where an `apply` gets it, a pure function of the flags and whether the renderer is the TUI, with a test of each case: with no flag on the TUI the apply previews first (`ApplyFlow::PreviewFirst`), `--step` on the TUI is `Approval::Asked`, and with no TUI an apply needs `--yes` or `--change-set`. A new flag of `apply` that bears on its approval gets its cases there. An `Approval::ChangeSet` holds whether whoever reads the worker's stream answers its ask, which is whether the renderer does (`Renderer::answers`), and `Job::command` hands it on as `--answers`. An `Approval::Asked` is started with `--answers` always, since only a renderer that answers starts one. A way stages the change set's file, whose bytes `Job::change_set_file` gives, where it stages lusid's own files, and hands `Job::command` where it put it. The approval holds what the change set is called too, the file it was handed over as or what the TUI showed it as, and `Job::command` hands it on as `--change-set-name`: the worker names a change set it refuses by that, since the staged copy is gone once the run has ended. `Job::command` refuses the line of an apply held to a change set that was staged nowhere, since that worker would start with no approval. The file is given back as the run's secrets are: the local way removes it, and a run in a dev VM or over SSH removes its own directory, the file in it. A new way in does one or the other.
- On a remote machine `/var/lib/lusid` is root's, and holds the worker, root's, the records under `runs`, which the worker makes, and the stage, `/var/lib/lusid/stage`, the SSH user's alone. The remote way puts every file it stages in the stage (`REMOTE_STAGE` in `lusid/src/lib.rs`), and only the worker in `/var/lib/lusid`, as root's: `bootstrap_remote_dirs` sets whose each directory is, and the modes of `/var/lib/lusid` and the stage, on every start, under `sudo -n` for a user other than root, and gives `/var/lib/lusid` itself to no SSH user. A new file the way stages goes in the stage, and one a run reads in that run's own directory there.
- What a way needs from the operator's machine, it is handed: the worker's bytes, and the secrets as a future it awaits where it stages them. So a test runs a way with no embedded worker and no key.

### Resources, operations, and `on_change` hooks

Plans declare two kinds of items, in two namespaces:

- A **resource** (`@resource/<id>`) describes *desired state* - "nginx should be enabled and active". Lusid probes current state, computes a diff, and converges. Idempotent across re-applies.
- An **operation** (`@operation/<id>`) describes an *imperative action* - "reload nginx", "run this command". Operations are not state-checked; they run when triggered.

Resources live at the top level of `setup`. Operations live only inside an `on_change` block.

#### `on_change` hooks

A resource may declare a list of operations to run when it changes. Hooks fire on any change (new contents, different mode, owner change, etc.) and run after the resource's own change ops in the same resource epoch, before the next epoch's probes. Identical hooks landing in the same epoch coalesce: ten resources each declaring `on_change: reload nginx`, when their atoms all live in the same resource epoch, collapse to one reload.

```rimu
- module: "@resource/file"
  id: "nginx-conf"
  params: { path: "/etc/nginx/nginx.conf", source: "./nginx.conf", state: "sourced" }
  on_change:
    - module: "@operation/systemd"
      params: { name: "nginx.service", action: "reload" }
```

A plan item's `id` registers its hooks too: a `requires: [<id>]` dependent waits for both the resource and its hooks. The dependent's atoms are in a strictly-later resource epoch than the plan item's atoms, and hooks fire in the on-change phase of the latest of those epochs before the next epoch begins, so dependents see the post-hook state.

#### Current limitations

- Hooks are inline only - no by-reference (`on_change: ["handler-id"]`).
- Inline operations cannot declare `id`, `requires`, or `required_by`.
- Triggered on any change - no add/modify/remove distinction.
- **Cross-epoch coalescing not handled.** If resource `a` reloads nginx, resource `b` also reloads nginx, and `b` `requires: ["a"]` (so they're in different resource epochs), nginx reloads twice. `Operation::merge` only coalesces handler ops fired by plan items that share a resource epoch. Workaround: factor the reload into a single dedicated `@resource/command` downstream, or accept the duplicate (nginx reload is idempotent).
- **Hook failure leaves you stuck.** If a hook fails, apply aborts. The resource is now in its target state, so re-applying will NOT re-trigger the hook. Recovery: either run the operation manually (e.g. `sudo systemctl reload nginx`), or briefly toggle a field on the resource (e.g. change `mode` on a `@resource/file`, or `enabled` on a `@resource/systemd`) and re-apply, then revert.
- **`@operation/command` covers a lot.** Only `command` and `systemd` are currently exposed as operations, but `@operation/command` shells out - logrotate signals, cron reloads, cache invalidation, etc. all fit under it.

#### Implementation: change phase / on-change phase per resource epoch

Handlers are parsed alongside the rest of a plan item and stashed in `PlanMeta::handlers` on the plan-item branch. They are never lifted into the atom tree.

A run is a core and a driver. The core, `Run` in `lusid-apply/src/run.rs`, decides: it holds where the run stands, takes one `Input` at each `step`, and returns the `Effect`s to do, in order. It reads no machine and no stream, so a test steps a whole run with values alone. The driver, `drive` in `lusid-apply/src/lib.rs`, does each effect and feeds back what came of it. `lusid-apply/README.md`, "The core and the driver", lists the inputs and the effects.

The core holds every decision of the per-epoch loop, and its tests step each one. The driver holds what touches the machine or the stream. The core makes every event of the per-epoch loop but five: the chunks of an operation's output, `OperationApplyStdout` and `OperationApplyStderr`, and the two words of what the stream left out of one, `OperationApplyOutputCut` and `OperationApplyOutputLeftOut`, which the driver writes as it reads the output, and the ask, `EpochReady`. The core says what to ask (`Effect::AskApproval`, which holds the epoch and the summary), and the driver writes the event with a token it makes up for that ask (`ask_token` in `lusid-apply/src/answers.rs`): the token is random, and the core's steps are the same from run to run. The event that says a probe has started is the core's too, handed to the driver with the probe and written as the probe starts, and so is the one that says an operation has started.

`Run::start` walks the atom tree once to build `handler_branches_of: HashMap<usize, BTreeSet<usize>>` (for each atom, the branches whose handlers a change to it fires: for each item in its `paths`, the nearest branch with handlers from the item's own branch up) and a `latest_epoch_by_branch: BTreeMap<usize, usize>` (for each handler-bearing plan-item branch, the max resource epoch any atom that fires it lives in, among the atoms the run covers). An atom that two items declare stands under the first and fires the handlers of both.

Per resource epoch K, the core:

- **Probes**: asks for a probe of each atom, all in one effect. When every probe is back it takes the atoms in the epoch's order, whatever order the probes came back in, and computes each atom's change. When an atom changes, the core records it under each branch of `handler_branches_of` in `changed_atoms_by_branch: HashMap<usize, BTreeSet<usize>>`.
- **Approval**: with no change set (`Writes::Asked`), asks for an approval, which the driver writes as `EpochReady`, where an atom changes or a handler is due. An epoch with neither asks nothing. Held to a change set (`Writes::Approved`), it goes on where each atom's change and each due handler is what the change set holds (`Approved` in `lusid-apply/src/approval.rs`), and ends the run where one is not (`Ending::NotAsApproved`). Where all that is not is an unknown that changes, with the handlers it fires, the run asks about those alone. The core does not know who is there: the driver says what came of each ask, and where nobody answered (`Input::Unanswered`) the core ends the run as `Ending::NeedsApproval`, for an epoch's ask too. A yes is kept (`Run::asked`), so that a handler those atoms fire in a later epoch is covered too.
- **Change phase** (`Phase::Change`): orders the change ops through `compute_epochs` + `Operation::merge`, and asks for them one at a time.
- **On-change phase** (`Phase::OnChange`): iterates `latest_epoch_by_branch` in (deterministic) BTreeMap order. For each `(branch_idx, latest)` where `latest == K` and `changed_atoms_by_branch` holds `branch_idx`, it reads the handlers off that branch's `meta.handlers` and runs them through the same merge + apply flow. The branch's entry is taken as its handlers are, so a handler fires once.

The on-change phase's ordering inside K means handlers fire strictly after the resource atoms they watch and strictly before the next epoch's change phase. Since a dependent's atoms (with `requires: [<plan-item-id>]`) land in an epoch strictly later than the plan item's latest atom, the on-change phase of that latest epoch has already run before the dependent probes.

The first probe or operation that fails ends the run, and `Canceled` ends it as aborted at the epoch it stands in, with where it stood read off what the run was waiting on (`AbortedAt`). `lusid-apply/README.md` says when the driver sends one.

A preview is the same core, started with `Writes::Off`: `Run::start` takes it beside the tree, the epochs, what each atom requires and the part of the plan to cover, a `Selected` or none for the whole plan. Each epoch is the probes alone. The core keeps an `AtomAnswer` for each atom as it diffs, goes straight on to the next epoch, and past the last epoch sends the change set and ends. It keeps the atoms that are still to be applied (`unsettled`), marks the probe of an atom that requires one (`Probe::may_be_unknown`), and answers unknown for such an atom where its probe cannot be made yet. It asks for no approval and no operation, which a test of the core holds. A change is still recorded under each branch whose handlers it fires, and the change set's handlers are those branches. A new decision of the per-epoch loop says what it does with the writes off.

The core asks for no operation that no approval covers: every road to `begin_phase` for an epoch's changes goes through a yes to that epoch's ask or through the change set's check, and what that check does not hold goes through a yes to the ask that showed it. A new road does too. `Effect::RunOperation` names the atoms the operation runs for, and the test `no_operation_is_asked_for_outside_the_approved_change_set` holds the property over every pair of machines a preview and an apply can find for a small plan of files, each there or not.

## Build / run / test (agent checklist)

### Typical commands
- Build workspace:
  - `cargo build`
- Run CLI:
  - `cargo run -p lusid -- --help`
- Run apply binary (manual):
  - `cargo run -p lusid-apply -- --root <root> --plan <path/to/plan.lusid> --log info --params '{"k":"v"}'`
- Check a project's plans, with no machine reached:
  - `cargo run -p lusid -- --config <dir> check`
- Run tests:
  - `just test` (builds the worker for this machine first; the tests that run the `lusid` binary fail under a plain `cargo test`)
- Lint:
  - `cargo clippy --workspace --all-targets -- -D warnings`
- Format:
  - `cargo fmt --all`

## Coding style expectations (match existing code)

- Error handling uses `thiserror` + rich enums; avoid `anyhow`-style catchalls.
- Many crates use `displaydoc::Display` for error messages; follow that pattern.
- Use a blank line between each error enum variant.
- Prefer small pure functions
- Keep public APIs conservative: prefer adding new types/functions instead of changing signatures.
- Maintain `Clone` friendliness when types are used in trees/flat arenas.
- Import order: std, external crates, internal crates (`lusid_*`), within crate (`crate::`/`self::`/`super::`), with a blank line between each group.

## Safety and operational concerns

This project runs privileged operations (`sudo apt-get`, `sudo pacman`, filesystem ownership changes). When adding new operations:
- Ensure commands are non-interactive.
- Avoid leaking secrets in logs/structured UI updates.
- Keep stdout/stderr streaming for long-running commands.

## Reviews

- Think about long-term maintenance.
- Verify algorithms against relevant specs.
- Check `unsafe` usage is correct and documented with `SAFETY` comments.
- Look for simpler ways to do (or say) the same thing.
- Compare current abstractions against alternatives.
- Add `debug_assert!` to validate assumptions.
- For observations that don't lead to a change now: `Note(cc): xxx` for future readers, `TODO(cc): xxx` if we should change it later.

## Testing

- Don't assume the current code is correct.
- Never change a test just to make it pass - fix the cause.
- Add tests for specific edge cases, not for the sake of count.
- Remove redundant tests.

## Tracing

- Use `tracing::instrument` or manual spans where they add context.
- Use all levels deliberately: `error!` for breakage, `warn!` for degraded-but-recoverable, `info!` for lifecycle events, `debug!` for operational detail, `trace!` for per-frame/hot-path detail.
- Prefer structured fields (`info!(plan_id = %id, "planning complete")`) over string interpolation.
- Write log messages as if you will read them at 3 AM debugging a production issue two years from now.

## Before submitting changes (AI agent self-check)

- Does the change preserve span-aware errors where applicable?
- Does it maintain the stdout JSON protocol from `lusid-apply`?
- Did you avoid printing non-JSON to stdout in apply?
- Are causality IDs still unique and dependencies valid?
- Are new operations safe/non-interactive and appropriately `sudo()`-wrapped?
- Did you add/adjust tests for logic-heavy changes?
