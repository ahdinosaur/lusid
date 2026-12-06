# lusid

User-facing CLI. Reads `lusid.toml`, spawns the [`lusid-apply`](../lusid-apply) worker (embedded in this binary at build time), and renders its progress as a live [ratatui](https://docs.rs/ratatui) TUI.

## Subcommands

- `machines list` - table of machines from `lusid.toml`, or a JSON array under `--json`.
- `check [<machine>]` - say whether each machine's plan is sound, or one machine's, with no machine reached. The plan is read in this process, as far as a parse goes, with the `hostname`, `arch`, `os` and `user` its entry declares as its `system`. A line for each machine on stdout, or one JSON object under `--json`, and exit `1` where a plan has a mistake.
- `preview <machine>` and `apply <machine>` - the verb, then the machine's id. How the machine is reached is read from its entry: over SSH where the entry has a `remote`, and on this machine where it has none. `--dev` rehearses in the machine's dev VM in place of it, a QEMU VM [`lusid-vm`](../vm) brings up. Each takes `--select <name>` and `--json`, and `apply` takes `--yes`, `--change-set <file>` and `--step` too.
- `preview <machine>` shows what the plan would change on the machine, with a digest, and changes nothing a plan manages. The TUI on a terminal, a plain log on stderr with none or under `--no-tui`, or the worker's stream under `--json`.
- `apply <machine>` on a terminal, with none of those three flags, previews first: the TUI shows the whole preview and asks once, and a yes applies exactly the change set it showed. `--step` previews nothing, and asks before each epoch.
- `apply <machine> --change-set <file>` applies exactly the change set in the stream a `preview --json` wrote, with no `--yes`, and no prompt but for a change the preview could not know, which the TUI asks about.
- `--select <name>`, on `apply` and `preview`, covers a part of the plan: the atoms a key or a path selects, and every atom those require.
- `runs <machine>` - the runs the machine keeps a record of, newest first, with how each ended: a table on stdout, or one JSON object under `--json`. `runs <machine> <run>` shows one run from its record, as a plain log on stderr, or as the record's lines under `--json`, and follows a run in flight to its end: it exits as that run ended. Under `--json`, `--from <seq>` starts at a line. The worker reads its own records there and runs no plan. It takes `--dev` too.
- `ssh <machine>` - a shell on the machine over SSH, for an entry with a `remote = { host = "..." }` block, or in its dev VM under `--dev`. An entry with no `remote` is this machine, and is refused.
- `mcp` - a Model Context Protocol server on stdin and stdout, for an agent to read the project through. Its tools change nothing a plan manages.

## Architecture

```
lusid CLI ──spawn──> lusid-apply ──stdout: AppUpdate JSON──> TUI (ratatui)
                                 ──stderr: text lines ─────> stderr pane
```

`lusid` watches a run, and the worker owns it: a run goes on when `lusid` goes, on this machine, in a dev VM and over SSH alike. See [A run outlives lusid](#a-run-outlives-lusid).

`check` is the one command that starts no worker: it calls [`lusid_apply::check`](../lusid-apply/README.md#check) in this process ([`src/check.rs`](./src/check.rs)), which reads a plan and writes no stream.

`lusid-apply` ships the structured domain types ([`ResourceParams`](../resource), [`Resource`](../resource), [`Operation`](../operation), …) on the wire; the TUI folds them into [`AppView`](../apply-stdio) and lowers them to ratatui text through [`lusid-render`](../render).

### A run's screen

What the TUI draws of any run, a preview's or an apply's:

- A run that failed before its tree came, as on a plan error, has the error in the body, with its plan file, line and column before it as the header has them, and each line of the message where the header has the first (`placed` in [`src/tui/mod.rs`](./src/tui/mod.rs)). So does the Epochs page of a run that failed before its epochs came. A stream that ended with no final event says so there.
- The header's `epoch K/N` of a failed run is the epoch it failed in: that of the atom or the operation the stream last named at work before the final event, in a probe, a change or an operation. The atoms a failed operation was run for are named after it, and may be of an earlier epoch, as the atom that fired a handler is, so they do not move the label. A run that failed before it named one keeps the label it had.
- The detail of a plan item lists each atom it declares. An atom that several items declare stands once in the tree, under the first of them, and is listed in the detail of each.
- An entry of `requires` that is a key reads as the key, as `apt:curl`.
- An atom that a run of a selection leaves out reads `left out` on its row, with a badge of its own, and its detail says why. The fold marks such an atom (`LeafState::LeftOut`) from the event that says what the run covers, which the worker sends before its first probe. So the TUI reads it from the atom's leaf and from no change set: it shows in an apply as in a preview, before a preview's change set is in, and in a preview that fails and sends none.
- An apply held to a change set that stopped short of it has a pane above the pages that says why: `Stop` reads the three endings a fresh preview mends off the final event, a change set that was refused, an epoch that is not as approved and a run that needs approval. It holds the worker's reason for the first, and for the other two each difference as `Unapproved` writes it, with one line more under a difference on an answer that was no prediction. The pane is sized to hold its whole text (`wrapped_rows`), and where the differences do not all fit half of the screen it names as many as fit and counts the rest.
- While the worker asks, the same pane holds what the ask is about, read off `EpochReady` alone (`ask_text`): each change by its atom's key, and each handler a yes approves by its item's path, with its operations and the atoms that fire it. The summary's `ask` says which ask it is. The ask about a change the preview could not know says first that the run is held to an approved change set, and that the rest of the epoch is as approved. The pane fits half of the screen as a stop's does (`fit_items`), and counts what it does not name, the changes the worker left out of the summary among them.

### A preview's screen

The TUI draws a preview on the pages it draws an apply on. What it adds, it reads from the change set the fold keeps (`AppView::change_set`), so it is there once the preview's last event before the final one is folded:

- A pane above the pages: the digest, the counts, that nothing was changed, and what a selection covers. The counts and the selection are the plain log's words (`counts` and `change_set_covers` in [`src/tui/plain.rs`](./src/tui/plain.rs)).
- An atom's answer before its label on its row of the tree, and in its detail.
- `would fire`, with the operations, on the row of each plan item whose handlers would fire.
- The header reads `preview ended`, with how many atoms would change and how many are unknown.
- When the change set comes, follow-mode ends and the selection goes back to the top of the tree.
- A preview made after an apply stopped is read against the change set that apply was held to (`TuiApp::approved`), once, as its own change set comes: `ChangeSetDiff::between` in [`apply-stdio`](../apply-stdio/README.md#the-change-set). The pane counts what differs and names what the approved change set alone holds (`since_approved`). The Tree page marks each row that differs with what was approved for it, and shows those rows alone until `d` (`Differing`).

[The CLI reference](../docs/reference/cli.md#preview) says what a person sees.

### An apply's two runs

`apply <machine>` on a terminal, with no flag that approves it, is `preview_then_apply` in [`src/tui/mod.rs`](./src/tui/mod.rs): a preview, one answer, then the apply held to the preview's change set.

- `approval` in [`src/lib.rs`](./src/lib.rs) says which apply takes this road, as a pure function of the flags and whether the TUI is there.
- Each run is a `cmd_run` of its own, so each reaches the machine, stages and gives back as any run does.
- One `Screen` is handed to both. It holds what the TUI draws, and the one thread that reads the terminal's keys.
- The preview's screen asks once the preview has ended as succeeded, its worker has exited cleanly and the change set holds a change or an unknown (`TuiApp::asked`). A yes or a no leaves that screen, and `TuiApp::previewed` says what became of it.
- The apply's `Approval::ChangeSet` holds the change set the fold kept, so the one the screen showed is the one the worker is held to. Its screen answers, and it is named `the preview shown before this apply`, since no file holds it.
- `tui` takes the terminal for one run and gives it back at the run's end. So between the two runs lusid's own log lines show, and Ctrl-C raises its signal.
- A no, or a screen left before a yes, is `AppError::NotApproved`, and lusid exits `130`. A screen left while the preview's run is in flight is [a run left](#a-run-outlives-lusid), and lusid exits `6`.
- The apply's screen offers a fresh preview once its run has stopped short of its change set and its worker has ended (`TuiApp::offered`). On a yes the flow starts over, and hands the next preview's screen the change set the apply was held to. So the two runs are a loop, taken for as long as an apply stops and the operator says yes.
- The flow goes round only over the worker's own exit. An apply that failed any other way ends the command, whatever the operator answered.

## Reaching a machine

The three ways in, `local`, `dev` and `remote`, differ only in how they reach the machine the worker runs on. Each is a type that meets the `Way` trait of [`src/reach.rs`](./src/reach.rs). A way stages lusid's own files on its machine and starts the worker, then gives back what it took and the run does not give back itself.

| Way | The worker runs | Staged before it starts | Given back |
|---|---|---|---|
| `local` | as a child of `lusid`, in a session of its own for a run, which the worker makes | in lusid's cache: the worker, and the change set of an apply held to one | by `lusid`: that change set, removed |
| `dev` | in the machine's VM, over SSH, in a session of its own for a run | in the home of the VM's user: the worker, and in a directory of the run's own, `stage/runs/<start>`, the plan's directory and what the plan reads of the project beside it, each at its place in the project under `project/`, the change set of an apply held to one and, where the machine has secrets, the VM's own key and the secrets re-encrypted for it | by the run: its directory, removed. By `lusid`: the SSH session |
| `remote` | on the machine, over SSH, in a session of its own for a run | the worker, root's, at `/var/lib/lusid/lusid-apply`, and in a directory of the run's own in the stage, `/var/lib/lusid/stage/runs/<start>`: the secrets re-encrypted for the machine's host key, the plan's directory and what the plan reads of the project beside it, each at its place in the project under `project/`, and the change set of an apply held to one | by the run: its directory, removed. By `lusid`: the SSH session |

- **A run's own directory.** The dev and the remote way stage all that one run reads in one directory, which no other run shares: `stage/runs/<start>` beside the worker, where `<start>` names the one start (`RunStage` and `start_tag` in [`src/lib.rs`](./src/lib.rs)).
  - A start makes its directory with a `mkdir` that fails where the name is taken, so what two runs stage never lies under one name.
  - A start removes and replaces nothing another run staged. So a second run can start while a first goes on, a preview beside an apply among them, and the first still reads its own secrets, its own change set and the project as it stood at its start. The test `a_start_while_a_run_is_in_flight_removes_and_replaces_nothing_that_run_reads` holds it.
  - The run gives the directory back itself. Its worker is told the directory as `--staged`, and removes it at the run's end, however the run ended: `lusid` may be gone by then. `lusid` removes nothing a worker began in, before a run or after it.
  - A run that is killed outright gives nothing back. The next run to begin on the machine removes what was staged for it ([`lusid-apply`](../lusid-apply/README.md#what-was-staged-for-a-run)).
  - A start that fails once it has made its directory removes it again, since no worker began that would (`RunStage::remove`). A `lusid` that is ended in the middle of a start, by a signal too, leaves its directory, and so does a start whose worker was refused before it took the directory, which nothing reads or removes: no worker began in it, so no later run takes it for a killed run's. On a remote machine it may hold the run's secrets, re-encrypted for the machine's host key.
  - A staged run reads each run's own copy of the project. So a file a plan no longer names, or one an earlier run staged, is not there to be read.
  - A `linked` file or directory points at its source, which for a staged run lies in the run's directory and is gone at the run's end. Use `sourced` in a plan that is run in a dev VM or over SSH.
- Every way hands the worker the project's directory on the worker's machine as `--root`, and the plan file in it as `--plan`. The worker names a plan file by its location within the root, so a file has the same name by every way in: `plans/web.lusid` is `/var/lib/lusid/stage/runs/<start>/project/plans/web.lusid` on a remote machine. `Job::command` builds both words, and `Job::staged` says what of the project goes where.
- The dev and the remote way stage what the plan reads, so that the worker finds the files of a plan [`check`](../docs/reference/cli.md#check) calls sound, but for the cases below. Before it reaches the machine, `lusid` reads the plan in its own process, as a check does and for the `system` the machine's entry declares (`read_beside` in [`src/stage.rs`](./src/stage.rs), over `lusid_apply::reads`). That gives every plan file and every `host-path` source the plan names.
  - The plan file's directory is staged whole, as a directory.
  - Each nested plan and each source of the project outside that directory is staged at its own place in the project: a file as a file, and a directory source whole. What lies under a directory that is staged is not staged again.
  - A source outside the project is not staged, and neither is one under the secrets directory, whose copy in the staged project would carry no secret mark for a worker that is handed staged secrets. Each is logged as a warning, by its path. A source under the secrets directory that a directory staged whole holds is staged with that directory: `beside` in `src/stage.rs` leaves a source only where nothing stages it.
  - A directory is copied with every symlink in it left out (`sftp_upload_dir` in `ssh/src/sync.rs`), so a file the plan reaches through a symlink inside the plan file's directory, or inside a directory source, is not on the machine. A file or a directory that is itself staged is read through a symlink.
  - A plan that does not read here is staged as its plan file's directory alone, with the mistake logged as a warning. The worker reads the plan on its machine, and its run says what it finds there.
  - A relative `host-path` among the machine's `params` is read against the project's directory, here and on the machine alike, and the file is staged at its place.
- No way writes the worker to the path a worker is started from, since a run in flight runs from the file there. Each puts the bytes in a file beside that path, named for this one start, and renames it over the path: `local` in `src/embedded.rs`, and `dev` and `remote` through `put_worker_beside` in [`src/lib.rs`](./src/lib.rs). A start that fails or is killed before its rename leaves its file, which nothing reads or removes: `lusid-apply.<start>.new` beside the worker, and for an SSH user other than root `lusid-apply.<start>.upload` in the stage.
- For `runs`, a way stages the worker and nothing else: no plan, no key, no secrets and no change set, and no directory of a run. Its worker is told of nothing staged, and is not told to carry on.
- On a remote machine `/var/lib/lusid` is root's, mode `0755`, whatever the SSH user. It holds the worker, the records of the worker's runs under `runs/`, root's alone, which the worker makes, and the stage, which is the SSH user's alone, mode `0700`, and holds all that the way stages. The first step of every run makes `/var/lib/lusid`, the stage and the stage's `runs/`, and sets whose each is and the two modes, under `sudo -n` for a user other than root. So whoever owned them before, a machine is in this layout once a run has started, and a machine where an earlier lusid gave `/var/lib/lusid` to the SSH user goes back to root at its next run. For an SSH user other than root the worker is put in the stage, as `lusid-apply.<start>.upload`, and root installs it beside its place and renames it there. For root it is put beside its place and renamed.
- An earlier lusid staged straight into `/var/lib/lusid`, and a later one into the stage itself, for every run alike: what they left at `project`, `secrets` and `change-set.json` in either, and a `lusid-apply.upload` a failed run left beside them, stays there, and nothing reads any of it. So does what an earlier lusid left in the home of a dev VM's user: `project`, `secrets`, `identity` and `change-set.json`. A person may remove them.
- One function, `way_in` in [`src/reach.rs`](./src/reach.rs), says which way in a run of a machine takes, and every command and MCP tool that names a machine calls it, through `way_in_to` in [`src/lib.rs`](./src/lib.rs): `preview <machine>`, `apply <machine>`, `runs <machine>`, `ssh <machine>`, `plan_tree` and `plan_preview`. It is pure: the machine's entry, the `--dev` flag and this machine's hostname in, a way out.
  - With `--dev`: `dev`, whatever the entry holds.
  - An entry with a `remote`: `remote`, on every machine, the one it declares included. Its `hostname` is not read.
  - An entry with none: `local`, where its `hostname` is this machine's. Any other hostname is refused, with both hostnames (`ConfigError::NotThisMachine`), and nothing is reached.
- `cmd_run` runs the way it gives through one of three functions, `run_local`, `run_dev` and `run_remote`. `ssh <machine>` opens its shell through `ssh_dev` or `ssh_remote`, and refuses `local`.
- One function, `run_worker`, runs a worker by any way in. Every command and every MCP tool that runs a worker starts it there.
- What the worker does with the plan is the run's `Mode`: an apply, a parse or a preview. It is one word of the worker's command line, the same by every way in. A fourth `Mode` runs no plan: `Runs`, a read of the machine's records, as a listing or as one run's record. `Job::command` then hands the worker the log level and what to read, and nothing of the project.
- What `lusid` does with a worker's stdout is the run's `Renderer`. A listing is no stream, so `runs <machine>` keeps it whole (`Renderer::Kept`) and prints it itself. One run's record reads as its stream did, so `runs <machine> <run>` hands it to the plain log or to the pass-through of `--json`, each in its form for a record (`Renderer::PlainOfRecord` and `Renderer::JsonOfRecord`). That form takes a record with no final event as no failed read, where a live run's stream with none is a failed run, and hands back how the run ended, as its final event says. `cmd_runs` exits by that (`as_the_run_ended`): the code `RunEnding::exit_code` gives, which is the worker's own for that ending, and 1 for a run that did not end. The worker is started to follow the run (`Read::Show` with `follow`), so it returns only once the run is over, and a record it read to the end with no final event is a run that did not end.
- The part of the plan an apply or a preview covers is its `selection`: the names `--select` gave, and none for the whole plan. A preview's `Mode` holds it, and so does each `Approval` but a change set, which holds the selection of its own preview. `Job::command` hands each name to the worker as `--select`, and the worker works out what they cover.
- What approves an apply is its `Approval`: the worker's ask before each epoch, which is `--step`, or `--yes`, or a change set. A change set reaches the worker as a file. `Job::change_set_file` gives its bytes, the same by every way in, each way stages them where it stages its other files, and `Job::command` names the file to the worker as `--change-set`. It says what the change set is called too, as `--change-set-name`: the file the person handed over, or `the preview shown before this apply` for the change set of [an apply's own preview](#an-applys-two-runs). That is what the worker calls the change set where it refuses it: the staged copy may be gone by the time the message is read. A front end that answers says so as it starts its worker: `Renderer::answers` says which renderer is one, and the TUI alone is, since it alone can show an ask and take the answer. `Job::command` then starts the worker as `--answers`, for an apply under `--step` and for one held to a change set, and the TUI writes each answer on that worker's stdin, as an `AskAnswer` that names the ask (`write_answer` in [`src/tui/mod.rs`](./src/tui/mod.rs)). The worker asks whoever is there when it asks, so a run whose screen was left, and one that only the plain log or `--json` reads, ends at its ask as one that needs approval. A read of a run's record takes `answers` too (`Read::Show`), for a front end that follows a run from its start and answers its asks: `runs <machine> <run>` gives none, since neither of its renderers shows an ask. [`lusid-apply`](../lusid-apply/README.md#who-answers-an-ask) has the road an answer travels. `src/change_set.rs` reads a change set out of the stream a `preview --json` wrote, which is what `apply --change-set` is handed.
- What a way gives back, it gives back however the worker ended. So does a run: its worker removes what was staged for it after a run that succeeded, failed, stopped or was refused.
- No way stages or gives back the record of a run. The worker keeps it itself, on its machine, in the state directory of the user it runs as: [`lusid-apply`](../lusid-apply/README.md#the-record) says where that is by each way in.
- The dev and the remote way take every step on their machine through a `Session`: an SSH session, or in a test a stand-in that records each step and starts a worker of its own. So their steps run in a test with no connection.
- A new way in is one more type that meets `Way`.

## A run outlives lusid

A run is its worker's own, by every way in ([`lusid-apply`](../lusid-apply/README.md#a-run-outlives-its-watcher)). `lusid` watches it for as long as `lusid` runs, and the run goes to its end when `lusid` goes: on this machine, and in a dev VM or over SSH when the session that started it closes.

- **How the local way starts it.** With `--carry-on`, in `lusid`'s own process group (`start_here` in [`src/reach.rs`](./src/reach.rs)). The worker then makes itself a session of its own, with no terminal, so what a terminal sends the group `lusid` runs in, Ctrl-C and a hangup, does not reach it. It must lead no group to make one, which is why `lusid` does not start it as a group's leader.
- **How the dev and the remote way start it.** With `--carry-on` too, through the machine's shell over SSH, and under `sudo -n` for a user other than root. The worker has no terminal there. When the session closes, the worker's stdout stops taking its lines, which a run that carries on takes for a watcher that has gone, and it goes on with its record alone.
- **The instant before the session.** On this machine, between the worker's start and its session the worker is in `lusid`'s group, so a terminal's signal reaches it too, and ends it before it has begun anything. A signal that comes then has `lusid` wait until the run has said its name, which the worker does only once it has its session, or until the worker is seen to end (`Watched::past_its_start` in [`src/leave.rs`](./src/leave.rs)). A run that said its name goes on, and `lusid` says it leaves it. A worker that ended began nothing, and `lusid` ends with 128 plus the signal's number and no line of a run left. A second signal ends the wait, and a run still unnamed then is said to be left before it said its name. A signal before `lusid` knows the worker's process waits on nothing, and ends `lusid` with that code and no line. A worker started by then is in `lusid`'s group, so a terminal's signal reaches it too, and one sent to `lusid` alone leaves it to go on unwatched. One not yet started may still be, as `lusid` exits, and goes on unwatched.
- **A read of the records** is no run: its worker is started in `lusid`'s own group, without the flag. So is one that follows a run in flight. A follower that is ended goes as any command does, and says nothing of the run: `lusid` names a run it leaves only where it started that run's worker.
- **Coming back.** The line `lusid` prints as it leaves a run holds the command that follows it, `lusid runs <machine> <run>`, with `--dev` for a run in a dev VM.
- **Leaving a run.** `lusid` leaves a run it watches where a signal ends `lusid`, where the operator leaves the TUI before the final event, and where anything else ends the watching while the run is in flight: the reader of `--json` or of the plain log has gone, the stream is refused, or the session to the run's machine closed with no exit status of the worker, as a lost connection does. Each time it says which run it leaves and why, with the worker's process where that is on this machine, and exits 6 (`LeftRun` in [`src/leave.rs`](./src/leave.rs), and `left_or` in [`src/lib.rs`](./src/lib.rs) for all but a signal). An ending after the worker was seen to end is the run's own.
- **The run's name.** `lusid` reads it off the second line of the worker's stdout as the bytes go by to the renderer (`NameTap`), so every renderer leaves a run the same way.
- **The staged change set.** On this machine `lusid` removes it as it stops watching, once the worker has read it: the worker has ended, or has said its run's name. A run left before that keeps the file, in lusid's cache. A run in a dev VM or over SSH removes its own, with all that was staged for it.
- **Signals.** The first run, by any way in, has `lusid` take `SIGINT`, `SIGHUP` and `SIGTERM` for the rest of its life (`leave::watch`). The local way takes them as it starts its worker, and the dev and the remote way once their session is open (`watched_over_a_session` in [`src/lib.rs`](./src/lib.rs)). One that comes while a watched run is in flight ends `lusid` with the line and exit 6: the worker was started, and was not seen to end. One that comes with none in flight, as on the screen of a run that has ended, ends it with 128 plus the signal's number. The line is written straight to stderr, since the terminal may be gone. A command that starts no run's worker keeps the system's own way with them.
- **A session that closes.** `lusid` reads a dev or a remote worker's end off its SSH channel. A channel that closes with no exit status says nothing of the worker, so the run is one `lusid` left, and not one that failed (`seen_to_end` in [`src/lib.rs`](./src/lib.rs), and `Watched::lost`). Note(cc): a server reports a worker that a signal ended with no exit status too, in a message `lusid-ssh` does not read yet. So the line `lusid` prints then says the run goes on unless a signal ended its worker, and that `lusid runs <machine> <run>` says which. Trigger to drop that clause: `lusid-ssh` reads `exit-signal`. A renderer calls a stream that such a close cut no failed run: the plain log leaves out its `run failed` line (`cut_stream_line` in `src/tui/plain.rs`), and the TUI's header reads `session closed` (`end_not_reported` in `src/tui/mod.rs`).
- **In a test.** A test holds a run at a named event through the worker's own hold, which reaches the worker through `lusid`'s environment ([`lusid-apply`](../lusid-apply/README.md#the-hold)). `tests/main/held.rs` has them, and `Gate` in `tests/main/harness.rs`.

## `lusid.toml`

```toml
log = "info"

[machines.my-laptop]
hostname = "laptop"
arch = "x86-64"
os = { type = "linux", linux = "debian", debian = 13 }
plan = "./plans/laptop.lusid"
params = { extra_pkgs = ["ripgrep"] }
```

CLI flags and env vars (`LUSID_CONFIG`, `LUSID_LOG`) override the corresponding TOML keys.

The `lusid-apply` worker is baked into the binary at build time (see [`build.rs`](./build.rs) and [`src/embedded.rs`](./src/embedded.rs)) - no runtime path to configure.
