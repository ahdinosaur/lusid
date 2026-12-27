# lusid-apply-stdio

Shared wire protocol between `lusid-apply` (producer) and the `lusid` TUI
(consumer). Both crates depend on this one so every message is typed at
both ends. A program is a consumer too: `lusid --json` passes the stream on
to its own stdout, each event's line as the bytes the worker wrote.

## Message stream

[`AppUpdate`](src/lib.rs) is a `Serialize`+`Deserialize` enum. `lusid-apply`
emits one update per newline on stdout; the TUI deserializes each and folds
it into its [`AppView`](src/lib.rs) state.

Every line is one JSON object, a [`Sequenced`](src/lib.rs): an event, its
sequence number and the time it was written.

```json
{"seq":7,"at":"2026-12-06T02:36:43.151Z","event":{"ResourceStatesNodeStart":{"atom":"apt:curl"}}}
```

- `seq` counts the lines of one run's stream: 0 on the first, and one more
  on each line after it, in the order they are written, with none missing.
  The final event carries the highest.
- `at` is when the worker wrote the line, by its machine's clock: a time
  in UTC as RFC 3339 writes one, to the millisecond, with three digits
  after the second always, as `…:43.000Z` on a whole second. A reader
  takes any number of digits, as a record of an older worker holds
  fewer. The first line's is when the run began, and the final event's is when it ended. A clock that
  is set back mid-run gives a line an earlier time than the line before
  it: `seq` is the order, never `at`.
- `event` is one JSON object with one key, the event's name, whose value
  holds the event's fields. An event with no fields has an empty object
  there, `{"ResourcesStart":{}}`.

The examples below show the `event` alone.

## Version

The first line of every stream is the version:

```json
{"seq":0,"at":"2026-12-06T02:36:43.123Z","event":{"StreamVersion":{"version":49}}}
```

`version` is [`STREAM_VERSION`](src/lib.rs), a whole number. It goes up by
one with any change to the wire that a reader of the version before would
misread or refuse: a new event among them, since the reader refuses an
event it does not know, and so is a new kind of a failed run's error,
which the reader refuses too. A new field of an event leaves the version as
it is, since the reader skips a field it does not know. A new field of a
change or of a handler's operation does not: a change set's digest is checked
over what the reader holds of it, so a reader that skips the field refuses
the change set. Version 33 is such a field, the mode of a file's write, and version 34 another, the user and the group of a file's write. A field
removed raises it as well: version 35 holds a secret file's content as its
length alone, where 34 held the SHA-256 of its bytes too. An event or a kind
of error removed raises it, so that a record that holds one is refused by
its version and not misread: version 38 has no `OperationApplyOutputWithheld`,
which said that the stream held nothing of what an operation printed, and no
`ResourcePrepare`. A line back to the producer that a producer of the
version before would misread raises it too, though no event changes: version
39 has the beat, which a producer of 38 reads as a no. Version 40 has the password's ask, `SudoAsks`, with the line that answers it and the two words an ending holds for it, `SudoAsk` and `Sudo`: a reader of 39 refuses the event, and a producer of 39 reads a password's line as a no. Version 41 has that ask sent again after a wrong password, with `after_wrong_password` in each `SudoAsks`: a reader of 40 holds that a run asks once, and would show the second ask as the first. Version 42 has what an apply carries in, `HandlersCarriedIn` and `HandlersDropped`: a reader of 41 refuses both, and would not count what a run carried in as owed. Version 43 has a change set that holds a handler as owed: a reader of 42 would take the `atoms` of such a handler as atoms that would change, and a producer of 42 held to such a change set would not fire it. Version 44 has a state changed: the state of a link that is not as wanted, `NotLinked` of a file and of a directory, says whether the path held nothing, and a reader of 43 refuses it. Version 45 has the word that a run's managed set names another plan file than the run's own, `SetNamesAnotherPlan`: a reader of 44 refuses the event. Version 46 has what a run's managed set holds that the plan stopped naming, `SetHoldsUnnamed`: a reader of 45 refuses the event. Version 47 has, in that event, the keys another set of the machine holds, `held_by_others`: a reader of 46 would show a run that dropped such a key as one that said nothing of it. Version 48 has a removal: `removing` in that event, the event `Removal`, the ask `Removals`, the phase `Removal` and the error kind `Removal`. A reader of 47 refuses the event, the phase and the kind, and would show the removals' ask as an epoch's. Version 49 has a change set that holds a removal, under `removals`, which its digest covers, and the three differences of a removal in a `NotAsApproved`: a reader of 48 skips the field, works out another digest than the one the change set states and refuses it, and refuses the differences. Version 52 has a removal that left its thing, `Left` in a `Removal`, which a preview sends too: a reader of 51 refuses the event. Version 53 has an ask that gives up ten minutes after it is written, whoever is watching, and no beat: a producer of 53 reads the beat a front end of 52 writes as a no. Version 54 has the `version` of a git clone's change: a reader of 53 skips the field, works out another digest for a change set that holds such a change than the one it states, and refuses it. Version 55 has a preview that goes on past a probe that fails: the answer `Failed`, the kind `Probes` of the ending, and `waits_on` in an `Unknown` answer. A reader of 54 knows neither the answer nor the kind, and reads another digest for a change set whose unknown answer names what it waits on. Version 56 has `ends_processes` in the change that removes a user, and the operation `EndProcesses` of a user ahead of its removal: a reader of 55 skips the field, works out another digest for a change set that holds such a change than the one it states, and refuses it, and it refuses the operation. Version 57 has a removal that leaves a directory, `NotEmpty` and `NotADirectory` as the `why` of a `Removal` that came as `Left`, and the directory change and operation `RemoveEmpty`: a reader of 56 knows none of them, and refuses the line. Version 58 has an apt atom that says whether it wants its package installed or gone, `Present` and `Absent`, an apt state that holds the packages an install would add or a removal would take, and the apt change and operation `Remove`: a reader of 57 refuses each. Version 59 has an apt-repo atom that is `Present`, `Absent` or `Unmade`, the apt-repo states `There`, `NotAsWritten` and `NothingRecorded`, the apt-repo change and operation `Remove`, and a unit's atom whose `enabled` or `active` may be `null`: a reader of 58 refuses each. Version 60 has a flatpak-remote atom that is `Unmade`, the flatpak-remote states `Shipped`, `ShippedThere` and `InUse`, a removal that came as `InUse`, and `Shipped` as the `why` of a `Removal` that came as `Left`: a reader of 59 refuses each. Version 61 has a pacman and an aur atom that are each `Present` or `Absent`, a pacman state `NotInstalled` that holds the packages an install would add, a state of either that is `Removable`, the change `Remove` of either and the pacman operation `Remove`: a reader of 60 refuses each. Version 62 has a locked machine's apt atoms, `PresentAt` and `Held`, the second under the key `apt.lock:packages` with no path, the apt state `Behind` and the apt change `Upgrade`: a reader of 61 refuses each. Version 63 has a locked machine's install as the apt change `InstallAt`, and the three apt operations a locked machine's change lowers to, `Download`, `Compare` and `InstallCompared`: a reader of 62 refuses each. Version 64 has `LockWritten`, the lock a preview that writes its machine's lock read off the machine: a reader of 63 refuses it. Version 65 has the kind of error `OffTheList`, of a run its machine's list refused: a reader of 64 refuses it. Version 66 has the session a worker started with `--session` takes on its stdin, and the kind of error `Session`, of a session refused in its opening: a reader of 65 refuses the kind, and the two ends of a session are held to one version, so the number rises with any change to a session's opening or to a key of its request (`lusid-apply/README.md`, "A session"). Version 67 has a run told a side: `RunLeaves`, the `to` of a leaf that is left out, and the `side` of a change set, which its digest covers. A reader of 66 refuses the event, and works out another digest for such a change set than the one it states. Version 68 has the `brew` resource: an atom, a state, a change and an operation may each be a `Brew`, which a reader of 67 refuses. Version 69 has the `defaults` resource: an atom, a state, a change and an operation may each be a `Defaults`, which a reader of 68 refuses. Version 70 has the `launchd` resource: an atom, a state, a change and an operation may each be a `Launchd`, which a reader of 69 refuses. Version 71 has a removal that leaves an apt repository as `KeyFileNotAsWritten`, and the two states its undo's probe may give, `KeyNotAsWritten` and `KeyNothingRecorded`, each of which a reader of 70 refuses. Version 72 has the `registry` resource: an atom, a state, a change and an operation may each be a `Registry`, which a reader of 71 refuses. Version 73 has the `winget` resource: an atom, a state, a change and an operation may each be a `Winget`, which a reader of 72 refuses. Version 74 has the `windows-service` resource: an atom, a state, a change and an operation may each be a `WindowsService`, which a reader of 73 refuses. Version 75 has the `scheduled-task` resource: an atom, a state, a change and an operation may each be a `ScheduledTask`, which a reader of 74 refuses. Version 76 has a package manager's version list, `VersionList`, which a reader of 75 refuses. Version 77 has the `apt-upgrade` resource: an atom, a state and a change may each be an `AptUpgrade`, and an apt operation may be an `Upgrade`, each of which a reader of 76 refuses. Version 78 has the difference `OtherUpgrade` in a `NotAsApproved`, an upgrade with each package that is not as approved, which a reader of 77 refuses. Version 79 has the `apt-refresh` resource: an atom, a state and a change may each be an `AptRefresh`, and an apt operation may be a `Refresh`, each of which a reader of 78 refuses. Version 80 has the packages an upgrade leaves where they are: `ResourceLeftOffline` and an answer's `left_offline` may hold `Packages`, on a live machine too, which a reader of 79 refuses. A package of an `OtherUpgrade` says whether it is `left`, and an `AptUpgrade` state holds the packages left: a reader of 79 skips both, and would show a package the upgrade leaves as one it moves. Version 81 has Homebrew's version list: the `manager` of a `VersionList` may be `Brew`, which a reader of 80 refuses. Version 82 has winget's version list: the `manager` of a `VersionList` may be `Winget`, which a reader of 81 refuses. Version 83 has Homebrew's upgrade item: an atom, a state and a change may each be a `BrewUpgrade`, and a brew operation an `Upgrade`, each of which a reader of 82 refuses. Version 84 has Homebrew's refresh item: an atom, a state and a change may each be a `BrewRefresh`, and a brew operation a `Refresh`, each of which a reader of 83 refuses. Version 85 has pacman's upgrade item: an atom, a state and a change may each be a `PacmanUpgrade`, and a pacman operation an `Upgrade` that holds its packages, each of which a reader of 84 refuses. A package an upgrade leaves may hold a `reason`. The `pacman -Syu` an install starts with, which was the bare `Upgrade`, is `RefreshAndUpgrade`: a reader of 84 refuses it too. Version 86 has winget's upgrade item: an atom, a state and a change may each be a `WingetUpgrade`, and a winget operation an `Upgrade` that holds its scope and its packages, each of which a reader of 85 refuses. Version 87 has an upgrade's state whose `refreshed` is `ByTheReading`, lists the probe fetched itself, as a `PacmanUpgrade`'s is: a reader of 86 knows `CannotTell` alone, and refuses the state. The version is the one
word the two ends exchange before a front end writes anything, so a front end
that refuses a stream by it writes no line its producer cannot read. The
stream may still
change between versions of lusid: the number says which stream this is,
and promises nothing about the next.

The version goes up too where a line reads the same and means another
thing. Version 30 is one: from it on, the output of an operation and an
error's message hold `<redacted>` in the place of every secret the run
decrypted, however short, wherever the output was cut, and with or
without the secret's own last newline. [The secrets
guide](../docs/guides/secrets.md#where-plaintext-lives) lists what is
still not replaced, as a secret printed encoded. A stream of version 29
or before holds such a secret as it was printed. No field says which, so
the reader tells the two apart by the version, and refuses the older.

`lusid` embeds its worker, so the two are always one version. A reader of
another build checks the first line before it trusts the rest.

## Reader

[`StreamReader`](src/reader.rs) is the consumer's reader: `read` takes one
line and returns its event, and `end` is called once the stream has ended.
The TUI, the plain log and the pass-through of `--json` all read through
it. It refuses, with a [`StreamError`](src/reader.rs):

| Refusal | The stream |
| --- | --- |
| `UnknownVersion` | Opens with a version other than `STREAM_VERSION`. The error names both. |
| `NoVersion` | Has a first line that is not a version. |
| `NotAnEvent` | Has a line that is not an event of this version, its first line's envelope included. |
| `OutOfSequence` | Has a line whose `seq` is not the next: a line is missing before it, or it came twice. The error names the number that comes next and the number the line carries. |
| `NoFinalEvent` | Ended before `RunEnded`. An empty stream is one of these. |

A blank line is skipped. A refused line moves nothing: the reader still
waits for the line it named.

Once it has read the final event, `ending` gives how the run ended. A
front end that did not start the worker exits with
[`RunEnding::exit_code`](src/lib.rs) of it, the code the worker itself
exits with for that ending.

The worker reads its own exit code off the ending it made for the final event, by the same function, so the table there is the only one.

### From a point

A consumer that has the lines before some line reads on from that one,
with `StreamReader::from_point(seq)`. The stream it is handed is the
record's first line, the version, and then the line whose `seq` is the
point and every line after it:

```json
{"seq":0,"at":"2026-12-06T02:36:43.123Z","event":{"StreamVersion":{"version":49}}}
{"seq":7,"at":"2026-12-06T02:36:43.151Z","event":{"ResourceStatesNodeStart":{"atom":"apt:curl"}}}
{"seq":8,"at":"2026-12-06T02:36:43.160Z","event":{"ResourceStatesNodeComplete":{"atom":"apt:curl","state":"..."}}}
```

- The version is always given, and is always line 0. So a reader at a
  point checks the version before it reads on, as one from the start
  does, and refuses a version it does not know. Records outlive an
  upgrade of lusid, so the version of a record is not known until its
  first line is read.
- After the version the reader waits for the line at the point, and
  refuses any other as `OutOfSequence`. From there it holds the numbers
  as it does from the start.
- The points 0 and 1 are the stream from its start.
- [`AppView`](#appview) is folded from the start of a stream. A consumer
  that draws a view reads from the start, and a point is for one that
  keeps the events it has read.

`lusid-apply --show-run <run> --from <seq>` writes such a stream, and
`lusid runs <machine> <run> --json --from <seq>` passes it on.

### A part of a record

A consumer that takes a record a piece at a time reads a part of it, with `StreamReader::of_a_part()`. `lusid-apply --show-run <run> --from <seq> --within <bytes>` writes one, and its crate's README, "The record", says which lines a part holds: the version, a window of lines from the point, each line of the rest that says how the run ended, and the last line.

- The lines of a part carry rising numbers, with lines missing between them. The reader holds them to that, and refuses a line it has passed as `OutOfSequence`. It cannot say that it has every line: the consumer tells the window from the rest, by the numbers.
- The version is line 0 of a part too, and is checked the same way.
- `says_how_a_run_ended` says, of one line, whether its event is one that how a run ended is folded from: the four `fold_owed` reads, `RunToldToStop` and `RunEnded`. It reads the line for its event's name alone. An event that says more of a run's end gets its name there. A `VersionList` is none of them: a part is bounded, and a list is as long as the machine's packages are many, so a part holds one only where its window does, or where the list is the record's last whole line, as in a record read just after it was written.

## The listing of runs

One document of this crate is no stream: [`Runs`](src/runs.rs), the listing of the runs a machine keeps a record of. The worker writes it for `lusid-apply --list-runs`, as one JSON object on one line, and `lusid runs <machine> --json` prints it.

```json
{"runs":[{"run":"20261206-023643-123-apply","began":"2026-12-06T02:36:43.123Z","started":{"run":"20261206-023643-123-apply","kind":"Apply","plan":"plans/web.lusid","selection":[],"change_set":null},"ended":{"at":"2026-12-06T02:36:44.902Z","ending":{"Succeeded":{"had_changes":true}}},"in_flight":false,"unread":null}]}
```

Each entry is what three lines of one record hold, newest run first:

| Field | What |
| --- | --- |
| `run` | The run's name, as its record is named. |
| `began` | The `at` of the record's first line. |
| `started` | The payload of its second line, `RunStarted`. |
| `ended` | The `at` of its last whole line, and under `ending` that line's payload, `RunEnded`. `null` where the last whole line is no final event: the run has not ended. |
| `in_flight` | Whether the run is in flight: it has not ended, and its worker still holds the record. A run with no `ended` that is not in flight did not end: it was killed, its machine went down while it ran, or it could not write its record to the end. |
| `unread` | Why the record does not read as a stream of this version, and `null` where it does. `began`, `started` and `ended` are then `null`. |

A time is written as a line's `at` is, with three digits after the second. The listing has no version of its own: `lusid` embeds its worker, so the two are one build.

## Events

Variants carry the structured domain types ([`ResourceParams`], [`Atom`],
[`ResourceState`], [`ResourceChange`], [`Operation`], `PlanTree<...>`) directly;
there is no intermediate view layer. The consumer renders to text on demand
via [`lusid-render`](../render).

A value that names a source, a file or a directory a plan reads through
a `host-path`, holds the source's name, a
[`SourceName`](../params/src/source.rs), and never where the worker's
machine holds it:

```json
{"InProject":"files/motd"}
{"Outside":"/etc/motd"}
```

- `InProject` is the source's place in the project, relative to the
  directory that holds `lusid.toml`, with no `.` and no `..`. It is the
  same by every way in and in every start of a run, wherever the worker's
  machine holds the project. The project's own directory is `""`.
- `Outside` is a source that is not in the project, as the absolute path
  the worker reads it at. No run sends one: a plan that names a source
  outside the project is a plan error.
- The name stands wherever an event holds a source: the `source` of a
  `file` or a `directory` item, in its params (1), its atom (2), its
  change (4b), its operations (4c) and the change set.
- The text of an error is another thing. The message of a failed probe or
  operation may hold the path the worker read.

Outline:

0. `StreamVersion { version }` - the version of the stream, see above. It
   is written before the plan is read, so a plan that does not load still
   has it.

   `RunStarted { run, kind, plan, selection, change_set }` - what the run
   is, on the second line, before the plan is read too:

   ```json
   {"RunStarted":{"run":"20261206-023643-123-apply","kind":"Apply","plan":"plans/web.lusid","selection":["web/nginx"],"change_set":"sha256:9f2c..."}}
   ```

   - `run` is the run's name, a [`RunName`](src/started.rs): when it
     began, in UTC and to the millisecond, then what it is. It holds
     digits, lowercase letters and `-`. The worker keeps the run's record
     under it: see [`lusid-apply`](../lusid-apply/README.md#the-record).
     Its time is moved on where two runs would share a name, so read when
     a run began from the first line's `at`.
   - `kind` is `Apply`, `Preview` or `Parse`: what the name's last word
     says, so a program need not take the name apart. A line whose `kind`
     is not its name's does not read.
   - `plan` is the plan file, named as every event names one: by its place
     in the project.
   - `selection` holds the names `--select` gave, as a change set holds
     them, and is empty for a run of the whole plan. An apply held to a
     change set holds that change set's selection.
   - `change_set` is the digest of the change set an apply is held to, as
     the change set states it, so a record says what its apply was
     approved as. It is `null` for a preview, a parse, an apply held to
     none and an apply whose change set does not read. A line with no
     such field, as an older worker wrote, names none.

   A run whose record cannot be begun sends no `RunStarted`: its stream is
   the version and the final event (5), whose error has the kind
   `Environment`. A run whose record was begun sends it, whatever became
   of stdout on the first line, so its record holds it, unless the
   record's own first write failed.

   `HandlersCarriedIn { items, of_other_plans, not_read }` - what an apply on a machine that is booted carries in from the apply before it, before anything of the plan is read: see [What an apply carries in](#what-an-apply-carries-in). No other run sends it. Once the plan is read, and after `RunCovers` where the run sends one, such a run sends `HandlersDropped { items }` where it drops any of them, before its first probe.
1. `ResourceParams { resource_params: PlanTree<ResourceParams> }` - the plan
   tree with typed params filled in.

   A plan in which two items want different things for one key goes from
   here to the final event (5), whose error is a `KeyConflict`. So does a
   plan whose order has a cycle once the items that agree on a key are one
   atom, with the error `Dependencies`.
2. `ResourcesStart` / `ResourcesNode { tree: PlanTree<Atom> }`
   / `ResourcesComplete` carrying the full atoms tree, one leaf per resource
   atom.

   A leaf's `node` is the atom, an `Atom` of `lusid-plan`, with its two
   names:

   ```json
   {"key":"file.mode:/etc/motd","paths":["web/motd"],"resource":{"File":{"Mode":{"path":"/etc/motd","mode":420}}}}
   ```

   - `key` says what the atom is on the machine, as a key is written.
   - `paths` holds the path of each plan item that declares the atom, as a
     path is written, each once, in the plan's order.
   - `resource` is what the plan asks of the thing.

   A key names one leaf. Where two items declare one thing, or one item
   declares it twice, the worker sends one atom for it:

   - The atom stands where the first of them stood, with the path of each
     item in `paths`.
   - Every other item's branch stays, with its `id` and its `handlers`,
     and holds the atoms that only it declares, which may be none.
   - The leaf's `meta` holds what the atom keeps of its other places:
     their `requires` and `required_by`, and under `answers_to` the ids
     that named them, each of which names this atom too.

   An entry of `requires` that names an atom by its key is
   `{"Key":"apt:curl"}`, where one that names an item is a `PlanItem`.
   The atom of that key holds the same `{"Key":"apt:curl"}` under its
   leaf's `answers_to`. An atom that no `requires` names by its key
   holds none.

   The key and the paths are the same on every run of one plan, and adding
   or dropping an item changes no other atom's.

   **How an event names an atom.** Every event below that names an atom
   names it by its key. Most hold it under the field `atom`, or `atoms` for
   a list:

   ```json
   {"ResourceStatesNodeStart":{"atom":"file.mode:/etc/motd"}}
   ```

   - The tree alone holds an atom's paths. A consumer that wants them
     looks the key up in the tree, where a key names one leaf.
   - No event holds an atom's place in the tree. A place moves when an
     item is added or dropped, so it is no name.
   - `PipelineInfo` (3) holds each atom's key as a key of its `atom_epoch`
     map.
   - The id of an operation holds its atom's key too, as its scope:
     `{"SubItem":{"scope":{"Operations":"apt:curl"},"item_id":"update"}}`.
   - An operation is no atom: the events of (4e) and (4f) name one by
     `index`, the pair of its epoch's `epoch_index` and its own place in
     that epoch.
3. `PipelineInfo { resource_epochs_total, atom_epoch }` - once-per-apply
   summary emitted after `ResourcesComplete` and before any per-epoch event.
   Ships the total number of resource epochs and a mapping from each atom's
   key to its resource epoch, in the order of the keys.

   Under `--parse-only` the stream goes from here to the final event (5):
   `lusid-apply` probes no target state and runs no ops.

   `RunCovers { covered }` - what a run of a part of the plan covers, sent
   once, after `PipelineInfo` and before the first probe:

   ```json
   {"RunCovers":{"covered":[{"atom":"directory:/srv/www","pulled_in":true},{"atom":"file:/srv/www/motd","pulled_in":false}]}}
   ```

   - `covered` holds one entry for each atom the run covers, in the order
     of the keys: its key under `atom`, and `pulled_in`, which is `true`
     for an atom that no name of the selection names, covered because a
     selected atom requires it.
   - Every other atom of the tree is left out: the run neither probes nor
     changes it, and no later event names it.
   - An apply or a preview that was given a selection sends it, and so
     does an apply held to a change set that holds one. `RunStarted` holds
     the selection's names.
   - A run of the whole plan sends none. Neither does a run that ends
     before it has worked the part out, as one whose selection names
     nothing does.
   `RunLeaves { side, atoms }` - what a run told a side leaves to the
   other, sent once, after `RunCovers` where there is one and before the
   first probe:

   ```json
   {"RunLeaves":{"side":"machine","atoms":["file:/home/ada/.profile"]}}
   ```

   - `side` is the side the run applies, `"machine"` or `"user"`. An atom
     is the machine's where it is probed or changed under `sudo`, and the
     user's where it is neither.
   - `atoms` holds the key of each atom of the other side, in the order of
     the keys: the run neither probes nor changes it, and no later event
     names it. A run of a part lists only the atoms its selection covers.
     It is empty where the run leaves nothing.
   - The fold moves each such atom from `Planned` to `LeftOut`, with the
     side it is left to under `to`, which is `null` for an atom a
     selection left out.
   - An apply and a preview that were told a side send it, and a run told
     none, which applies both, sends none.
   `SudoAsks { token, prompt, after_wrong_password }` - the password's ask, sent after `PipelineInfo` and before `RunCovers` and the first probe, by an apply or a preview that has a step under `sudo` on a machine whose `sudo` wants a password:

   ```json
   {"SudoAsks":{"token":"9f86d081884c7d659a2feaa0c55ad015","prompt":"[sudo] password for me:","after_wrong_password":false}}
   ```

   - Such a run authenticates to `sudo` before anything else it does on the machine. Where `sudo` asks nothing, the event is not sent, and a run with no step under `sudo` sends none either. [`lusid-apply`](../lusid-apply/README.md#the-passwords-ask) says which runs have such a step.
   - `token` is the ask's own name, an `AskToken`, as an `EpochReady` holds one (4d). `prompt` is what `sudo` asked with, for a front end to show.
   - **No event holds a password.** A front end that is attached as one that answers gives it by one line back, a `SudoPassword`, which holds the ask's token: `{"token":"9f86d081884c7d659a2feaa0c55ad015","action":"password","password":"<the password>"}`. A line with a key more than those three is no password's line, and one whose password holds a line end, a carriage return or a NUL is no answer: `sudo` would take a part of it. `SudoPassword::line` builds the line, and refuses one longer than a line can be, `LINE_MAX`, 4096 bytes: a password of some four thousand bytes.
   - A front end refuses with an `AskAnswer` that holds the token and says `"abort"`, and the run ends as `Aborted`, with `at` as `"SudoAsk"`. One that says `"apply"` is no answer: a yes is no password, so `--yes` answers no such ask either.
   - It gives up as an `EpochReady` does, `ASK_LIMIT` after it is written, whoever shows it.
   - **It is sent again where the password was wrong**, as often as the machine's `sudo` asks, three times unless its sudoers says otherwise. Each is an ask of its own, with a `token` of its own, and `after_wrong_password` is `true` in each but a run's first: the password given at the ask before it was wrong. A front end shows that, and answers with a line that holds the new token.
   - With nobody there to answer, the run waits for a person to attach as a front end that answers, for `ASK_LIMIT` from the ask, and writes no event meanwhile: the ask is the stream's last line for as long as the run stands at it. Then it ends as `NeedsApproval`, with `ask` as `"Sudo"` (5), before any probe. Once `sudo` has asked as often as it will and taken no password, the run ends as `Failed`, with the kind `Environment`, before any probe: the message says how many passwords `sudo` was given, and what `sudo` said.
   - The producer hands the password to `sudo` and keeps it out of every event, its record and its log. From then on its redactor holds it, so the output of an op and an error's message hold `<redacted>` in its place. A wrong password is kept the same way.

   `SetNamesAnotherPlan { set, named, plan }` - the run's managed set `set` names the plan file `named` as the last that wrote it, and the run's own is `plan`, each by its name in its project (`AnotherPlan`). A preview and an apply send it once, after `PipelineInfo`, and before any `SudoAsks`, `RunCovers`, `HandlersDropped` and the first probe, and a run with no set, or whose set names its own plan file, sends none. It is the one tell of a set's name that two descriptions were given alike, and of a plan file that moved, and it refuses nothing. `AppView::set_names_another_plan` keeps it, and `AnotherPlan::words` is the line every reader shows a person.

   `LockWritten { lock, no_instant, in_no_index }` - the machine's lock as a preview that writes one read it off the machine (`WrittenLock`). Such a preview sends it once, after `PipelineInfo` and any `SudoAsks`, and before the final event. It sends no probe's event and no `ChangeSet`, and no other run sends one. The producer writes no file: whoever started it writes the lock where the machine's entry names it.
   - `lock` is the lock as the text of its file, TOML, which the lock's own reading takes.
   - `no_instant` lists each source of apt's the lock holds at no instant, as its archive and its suite with a space between: the source's own entry on the machine names none.
   - `in_no_index` lists each package the machine would have that the lock does not hold, as `curl (amd64) at 8.14.1-2`: no index of apt's gives a SHA-256 for its file.

   `SetHoldsUnnamed { no_set, forgotten, waiting, left, named_to_forget, held_by_others, removing }` - what the run's managed set holds that no part of the plan names any more (`Unnamed`). A preview and an apply send it once, after `RunCovers` and `HandlersDropped` and before the first probe: a run on a machine with no set of its name, with `no_set` as `true` and every list empty, and a run whose set holds such a key that it reads, which for a run of a part is one recorded under its selection. A run that reads no such key sends nothing.
   - `forgotten` lists the things lusid found or changed, in the set's order. An apply has dropped each from the set by the time it sends the event, and what is on the machine stays as lusid last left it. A preview lists what an apply would forget, and writes nothing.
   - `waiting` lists the things lusid made whose type has no undo built, and on a machine that is not booted those whose undo cannot be made there, as a container. Each stays in the set and on the machine, and waits on an undo.
   - `left` lists the things lusid made of a type lusid never removes, in the set's order: a user, a group, a git checkout and a command. Each is still on the machine as it is, with no probe and no operation. An apply has dropped each from the set by the time it sends the event, so lusid tracks the thing no longer. A preview lists what an apply would leave so, and writes nothing. No change set holds such a key. The list is new in version 50.
   - `named_to_forget` lists the things the plan names to forget, in a plan file's `forget`, in the set's order, whatever lusid did first to each: none of them is in another list, and one that another set holds too is in `held_by_others`, not here. Each is still on the machine as it is, with no probe and no operation. An apply has dropped each from the set by the time it sends the event, and a preview lists what an apply would drop, and writes nothing. No change set holds such a key. A key the plan names to forget that the set does not hold is in no list. The list is new in version 51.
   - `removing` lists the things lusid made that an apply removes, in the order it removes them: each is of a type whose undo removes it, as a file's does, and no other set of the machine holds it. An apply with no change set removes each behind one ask, below. An apply held to a change set asks nothing and removes each its change set holds. A preview lists what the set gives as it begins, then reads what is at each: its change set holds those whose thing is there and is what lusid wrote, under `removals` ([The change set](#the-change-set)), so one already gone, or one an apply would leave, is in this list and not in that one.
   - `held_by_others` lists the things another set of the machine still holds, whatever lusid did first to each, and none of them is in another list. An apply has dropped each from the run's set by the time it sends the event, and the thing is never removed: it is the other description's still. A preview lists what an apply would drop. Each is a `HeldByOthers`: `key` and `paths` as below, and `sets`, the name of each other set that holds the key, one or more, in the names' order.
   - Each key of `forgotten`, `waiting`, `left`, `named_to_forget` and `removing` is an `UnnamedKey`: `key`, an `AtomKey`, and `paths`, the path of each plan item that declared it, as the set's entry recorded them. The field is `key` and not `atom`: the key is of no atom of the run's tree.
   - A run of a part lists only the keys recorded at a path under its selection.
   - `AppView::set_holds_unnamed` keeps it, beside the tree, and `Unnamed::words` gives the lines every reader shows a person (a reader short of room, as the TUI's `set` pane, takes fewer names of what an apply removes, by `Unnamed::words_naming`): one for a machine with no set, and else one for what is forgotten, one for what waits, one for what is left, one for what the plan names to forget, one for what another set holds, with each set's name, and one for what an apply removes.

   **The removals**, in an apply with no change set whose `SetHoldsUnnamed` lists a key as `removing`, come next, before the first resource epoch. A removed key is of no atom of the tree, so no event of a removal names an atom, and the fold looks none of them up.
   - `EpochReady { resource_epoch: 0, token, summary }` with the summary's `ask` as `Removals` is the one ask about them, sent where a removal found its thing there. Its `change_labels` name each such thing by its key, under `atom`, with the kind of its undo's change, `Removed` but for a unit, whose every change is `Modified`, and the list is never cut: `truncated_count` is 0. `atoms_total` counts the removals the run read, `atoms_changed` those that delete something, and `handlers` is empty: a removal fires none. It is answered as an epoch's ask is (4d), and `--yes` answers it. With nobody there the run ends as `NeedsApproval`, with `ask` as `"Removals"`, `resource_epoch` as 0 and no difference, and nothing was removed.
   - `OperationsApplyEpochAdded { epoch_index, resource_epoch: 0, phase: Removal, operations }` holds the operations of one removal, and each runs as an operation of any phase does (4e), with `OperationApplyStart`, its output and `OperationApplyComplete`. No `ResourceApplyFailed` follows one that fails: the run ends as `Failed`, with the kind `Removal`.
   - `Removal { key, paths, came }` says what came of one removal (`Removal`), once the run's set holds the key no longer, or keeps it for a later apply. `came` is `{"Removed":{}}`, the thing was removed, behind the ask; `{"NothingThere":{}}`, nothing was there to remove, and nobody was asked; `{"HeldByOthers":{"sets":["infra"]}}`, another set of the machine came to hold the key between the run's first read of the sets and its taking of their lock, and the thing was left; `{"Left":{"why":"NotAsWritten","dropped":true}}`, the thing is there and is not what lusid wrote, so it was left as it is, with `why` also `KeyFileNotAsWritten` of an apt repository whose key file is not, `NothingRecorded` where the set holds nothing to tell by, as of a file an older lusid recorded, `NotEmpty` of a directory that holds anything the run does not remove, `NotADirectory` where what is at a directory's path is none, and `Shipped` of a system flatpak remote a package ships; or `{"InUse":{}}`, the thing is lusid's and something installed still comes from it, as a runtime from a flatpak remote, so it was left as it is and the set keeps its key for a later apply. The last four are sent before the ask. A preview sends a `Left` with `dropped: false` for a thing an apply would leave, an `InUse` for one an apply would keep, and no other `Removal`. A removal the run stopped before sends none, and its key stays in the set.
   - `AppView::removals` keeps each, beside the tree, and `Removal::words` is the line every reader shows a person.

4. Per resource epoch, in strict order:

   a. **Probe**: per-atom `ResourceStatesNodeStart { atom }` /
      `ResourceStatesNodeComplete { atom, state: ResourceState }`. Atoms in
      the same epoch probe in parallel, so their events interleave.

      A probe that fails ends an apply, and no event marks its atom: the
      final event's error names it (5). No atom of that epoch is sent
      `ResourceStatesNodeComplete`, so every atom of it that was sent
      `ResourceStatesNodeStart` has a probe with no answer.

      A preview goes on past a probe that fails. The atom has no event
      more, and the change set answers `Failed` for it. An atom that
      requires it, directly or through other atoms, is not probed: it is
      sent no `ResourceStatesNodeStart`, and the change set answers
      `Unknown` for it. The run ends as failed with the kind `Probes`,
      after its change set.

   b. **Diff**: per-atom
      `ResourceChangesNode { atom, change: Option<ResourceChange> }`.
      `None` is a no-op leaf and prunes the leaf from later projections.

      A run sends `ResourceLeftOffline { atom, left }` ahead of that event, for an atom that wants what the run leaves. A run that was told its machine is not booted sends it for an atom that wants what such a machine cannot be given: `{"ResourceLeftOffline":{"atom":"systemd:nginx.service","left":"Start"}}`. `left` is `Start` for a unit wanted running, which nothing can start there. A run on any machine sends it for an upgrade item that leaves a package where it is: `{"ResourceLeftOffline":{"atom":"apt-upgrade:packages","left":{"Packages":[{"package":"lib-shared:all","at":"1.0","waits":"2.0"}]}}}`. `Packages` holds each such package in the order of the names, and is never empty: `package`, as its manager names it, `at`, the version it stays at, and `waits`, the version that waits. A package of pacman's holds a `reason` too, `"Replaced"` or `"Ignored"`, which a package of apt's, of Homebrew's or of winget's leaves out: `{"package":"other","at":"1.0-1","waits":"newother 2.0-1","reason":"Replaced"}`. For one another package would replace, `waits` is that package with its version, and for one `pacman.conf` holds back, the version. The atom's change holds nothing of that part, so an atom with this event and no change is not as the plan wants it. A preview sends it too.

   c. **Plan ops**: per-changed-atom
      `OperationsNode { atom, operations: PlanTree<Operation> }`.

   d. **Confirm**: `EpochReady { resource_epoch, token, summary }` fires after
      (a)-(c) complete for this epoch, but only if at least one atom changed
      or a handler is queued (otherwise the epoch is empty and skipped).
      The summary's `ask` says which ask it is: `Epoch` here, and
      `Unknown` for the ask below. Its `change_labels` hold one entry for
      each changed atom, up to a bound, each with the atom's key under
      `atom`. Its `handlers` hold each handler due in the epoch, as the
      change set holds one: the item's path under `item`, the keys of the
      atoms that fire it under `atoms`, and its `operations`. A handler
      the run carried in holds under `owed` the run that left it owed, and
      under `atoms` the atoms it runs for: see
      [What an apply carries in](#what-an-apply-carries-in). An epoch with
      no change and such a handler due asks.

      The event is an ask, and the producer runs no op of the epoch until it is answered. Its `token` is the ask's own name, an `AskToken`: a string the producer makes up at random as it asks, which nothing held before and no other ask holds. A front end that is attached as one that answers writes one line of `AskAnswer` JSON, which holds that token as the event gave it, and no epoch: `{"token":"9f86d081884c7d659a2feaa0c55ad015","action":"apply"}`, or `"abort"`. So an answer is written only by what has read the ask. A yes approves what the event showed. A no, or a line that is no answer, ends the run as `Aborted`. A line that holds no token is no answer, and nor is one with a key more than `token` and `action`. An answer that holds another token is dropped, and so is one the producer reads while no ask stands: an ask stands from just before this event is written. The ask gives up `ASK_LIMIT`, ten minutes, after the event is written, whoever is watching: a front end writes nothing between the ask and its answer, and nothing it writes lengthens the time. `Sequenced::gives_up_at` is that moment for the ask's line, ten minutes after its `at`, which a front end shows. Where no such front end is attached once the event is written, or each that was leaves with no answer, or the ten minutes pass, the run ends as `NeedsApproval` (5). Under `--yes` the event is still written, and the producer answers it itself. [`lusid-apply`](../lusid-apply/README.md#who-answers-an-ask) says who is attached, and what an answer travels on.

      A run that applies a change set (`--change-set`) sends no `EpochReady` for an epoch that is as approved, and reads no answer for one: the change set approved its epochs before it began. An epoch found as the change set holds it goes straight on to (e). One that is not ends the run as failed, with the kind `NotAsApproved`, before any of its ops.

      One epoch is neither: all that is not as approved in it is an atom the preview could not probe, answered `Unknown`, that turns out to change. The run sends `EpochReady` for it, and is answered as above. The summary's `ask` is then `Unknown`, and it holds what is asked and no other change of the epoch: `atoms_changed` and `change_labels` are those atoms, and `handlers` the handlers their changes fire, in this epoch or a later one, each with those atoms alone under `atoms`. `atoms_total` counts the epoch's atoms, as ever. A yes approves both. With nobody there to answer, the run ends as `NeedsApproval` (5), before any of the epoch's ops.

      On a machine that is not booted such a run asks nobody. In the ask's place it sends `UnknownsAppliedOffline { resource_epoch, summary }`, once for the epoch, and goes straight on to (e): no approval covers those changes, and the event is what says so. Its `summary` is the one the ask would have held, with the `ask` as `Unknown`.

   e. **Change phase**: first `HandlersOwed { items }`, where a change of
      the epoch fires handlers that no earlier epoch's change did: see
      [What a run leaves owed](#what-a-run-leaves-owed). Then
      `OperationsApplyEpochAdded { epoch_index, resource_epoch, phase: Change, operations }`
      with merged change ops, then per-op
      `OperationApplyStart` / `OperationApplyStdout` / `OperationApplyStderr` /
      `OperationApplyComplete` events.

      The stream holds a bounded part of each of an operation's two
      outputs. Where one prints past the bound, two events say so, each
      with the operation's `index` and the output as `stream`, `Stdout` or
      `Stderr`:

      ```json
      {"OperationApplyOutputCut":{"index":[0,0],"stream":"Stdout"}}
      {"OperationApplyOutputLeftOut":{"index":[0,0],"stream":"Stdout","chunks":90152,"bytes":538805}}
      ```

      - `OperationApplyOutputCut` comes once, after the chunks of the
        output's start: the stream takes no more of that output as it
        comes.
      - `OperationApplyOutputLeftOut` comes when the output has ended,
        with how many chunks the stream does not hold and how many bytes
        they held. The chunks of that output after it are the output's
        end, and no other line stands between it and them. Both counts are
        0 where nothing was left out.
      - A reader shows an output as cut from these two alone. The fold
        holds each to an operation it knows, and keeps nothing of them.

      [`lusid-apply`](../lusid-apply/README.md#what-the-stream-holds-of-an-output)
      has the bound and its numbers.

   f. **On-change phase**: same shape with `phase: OnChange`, carrying the
      `on_change` handlers for any plan-item branch whose latest atom landed
      in this epoch and which had at least one atom change, or whose
      handlers the run carried in.

      On a machine that is not booted, a handler that acts on what is running is nothing to do, as a unit's restart. The run starts none of those, and holds none in an `OperationsApplyEpochAdded`. It says which it left, once for an epoch that has one, as the phase begins: `OperationsLeftOffline { resource_epoch, operations }`, each operation once, in the order the handlers fire.

      After the `OperationApplyComplete` of the last operation that ran for an item comes `HandlersSettled { items }`, which names the item: see [What a run leaves owed](#what-a-run-leaves-owed).

   On the first failing op, an extra `OperationApplyComplete { error: Some(..) }`
   is emitted, followed by one `ResourceApplyFailed { atom, error }` per
   atom attributed to that op (the atom of a change-phase op; the
   triggering atoms of the branch for on-change handlers; and every atom
   whose op the merge folded into one of the op's family), and the apply
   halts. Each `error` is the failure's message, with the run's secrets
   redacted as in an op's output. Atoms not attributed to the failed op
   keep whatever state their prior events established.

   Under `--preview` each epoch is (a) to (c) alone: no confirm and no
   operation run, so every atom is probed before any change is made. After the
   last epoch comes one `ChangeSet` event, see
   [The change set](#the-change-set), and then the final event (5). A
   preview that fails sends no `ChangeSet`, unless what failed is an atom's probe:
   its change set then answers `Failed` for each. A removal's probe that
   fails ends a preview with none.

   A preview's atom that cannot be probed yet is sent `ResourceStatesNodeStart` and no event more: it has no state, so (a) has no answer for it, and (b) and (c) nothing to say. The change set answers `Unknown` for it. So is an atom whose probe failed, which the change set answers `Failed` for.

   At any point of a run that steps its epochs, after its second line, `RunStarted`, comes `{"RunToldToStop":{"by":"Cancel"}}`: the run was told to stop, and `by` says by what, `"Cancel"`, a cancel that named the run, or `"Signal"`, `SIGTERM` or `SIGINT` to the producer's process.

   - It is written once, for the first of them, as the producer takes it: while probes or an op are out, at an ask, or between two things the run does. So it stands before the end of what the run had out then, and a reader knows from it that the run is stopping.
   - It says nothing of how the run ends. A run that had something more to start, once what it had out ended well, ends as `Aborted` (5). Any other ends as it would have, succeeded or failed: the word came too late, and this event is what says that it came.
   - A run that ended as `Aborted` by a cancel or a signal holds it. One that was stopped by a no at its ask holds none.
   - The lines an output's end is written in stay together: no `RunToldToStop` stands between an `OperationApplyOutputLeftOut` and the chunks after it.
   - It may be the last line before the final event, where the run was told as it ended. So a reader finds a preview's `ChangeSet` and the `EpochReady` of an ask nobody answered by their names, and never by their place before the final event.
   - The fold keeps what told the run in `AppView::told_to_stop`, whatever the run's ending.

   An apply that comes to an operation of a package manager's sends that manager's **version list** twice, as `VersionList`: every package the manager holds as installed, each with its version, as the machine gave it.

   ```json
   {"VersionList":{"manager":"Apt","taken":"Before","packages":{"adduser:all":"3.152","curl:amd64":"8.14.1-2+deb13u2"}}}
   ```

   - `manager` is `"Apt"`, for dpkg's database, `"Pacman"`, `"Brew"`, for Homebrew, or `"Winget"`. `packages` holds each package's name, as its manager names it, with its version, in the order of the names. dpkg holds one name once for each architecture, so a package of dpkg's is named with its architecture, as `curl:amd64` and `adduser:all`. A package an AUR helper built is in pacman's list.
   - Homebrew's list holds its formulae and its casks. One name can be both, so a package of Homebrew's is named with its kind, as `formula/docker` and `cask/docker`, in the form of a `brew` atom's key. The name is Homebrew's own, with no tap, so the key of an item that names its package with a tap or by an alias is not that package's name in the list. Homebrew keeps a formula at each version nothing cleaned up, so the version of such a package is each one it holds with a space between, as `"formula/xz":"5.8.3 5.8.4"`, in the order of their text.
   - winget's list holds each installed program winget matches to a package of its own source, named by that package's id, as `Git.Git`. It holds the machine's packages and those of the user the worker runs as, together, and says of none whose it is: a `winget` atom's key holds a scope, and a name in the list holds none. A program winget's source does not know is in no list. The version is the installed one as winget names it: the text of the program's own entry, the source's version that text stands for, or, where it stands for none and winget can make one, a guess from the nearest, as `< 3.15.2`. The last two rest on winget's copy of its source's index, so a version may differ between a run's two lists where that copy changed and the package did not. Where winget lists one id more than once, the package's version is each of them with a space between.
   - `taken` is `"Before"` for the list that stands just ahead of the `OperationApplyStart` of the first operation of the manager's that the run comes to: before the run's first package change. A run that is canceled between the list and that operation holds the list and no such start. An operation is its manager's by its family: `Apt` is apt's, `Pacman` and `Aur` are pacman's, `Brew` is Homebrew's and `Winget` is winget's. An apt repository, a flatpak and a container are no package of any.
   - `taken` is `"After"` for the list the run takes once it starts nothing more, ahead of its final event: after its last package change. It is sent however the run ends, succeeded, failed, aborted or left at an ask nobody answered, for each manager the run sent a list before of. A `RunToldToStop` may stand between it and the final event.
   - So an apply that finds every package as wanted sends none, an apply that only removes a package sends both, and a preview sends none: it starts no operation. An apply whose first such operation changes no package, as an `apt-get update` that fails, sends two lists that are equal. A `pacman` item's install starts with pacman's upgrade of the machine, so its two lists hold every package that upgrade moved.
   - A list that cannot be read before the operation ends the run as `Failed`, of the kind `Environment`, with that operation not started. One that cannot be read after ends a run that had succeeded the same way. A run that ended otherwise keeps its ending: its stream holds the list before alone, and the worker's log says why.
   - Nothing of a list is read from what an operation printed: each is the manager's own query of what it holds, `dpkg-query -W`, `pacman -Q`, `brew list --versions --json` and `winget dscv3 package --export`, which needs no root and installs and removes nothing. The first three write nothing. winget's writes files of winget's own, and downloads what its cache lacks of each package it lists ([`@resource/winget`](../docs/reference/resources.md#resourcewinget)). A line of the query's answer that is no package and version fails the reading, and so does an answer of Homebrew's that is no list of formulae and casks, and a line of winget's that holds no version or is of another source than winget's own.
   - dpkg's list holds every package dpkg holds at a version and has not removed, at that version: one that is installed, and one that an install or an upgrade left part done, as `unpacked` or `half-configured`. So a package that a failed upgrade left part done is in the list after at the version dpkg holds for it. A package that was removed and whose configuration files are left is in no list.
   - A list is as long as the machine's packages are many, at a name and a version each, whatever the plan.
   - The fold keeps a manager's list before until its list after comes, and from then on what moved between the two and no list: `AppView::version_lists`, a `VersionLists` for each manager. `VersionLists::moved` gives each package that is in both lists at two versions, each that was added and each that is gone, and `VersionLists::words` is what every reader shows a person: a count of the packages, `VersionLists::head`, and each package that moved. No reader prints a whole list.

5. `RunEnded`, the final event. It is the last line of every run's stream,
   written once, and says how the run ended:

   - `{"RunEnded":{"Succeeded":{"had_changes":true}}}` - every epoch was
     processed, or the plan parsed under `--parse-only`. `had_changes` says
     whether the run changed anything on the target. A preview changes
     nothing, so it ends with `had_changes` `false` whatever its change set
     holds. `lusid-apply` exits 0.
   - `{"RunEnded":{"Aborted":{"resource_epoch":0,"at":"Ask","by":"No"}}}` - the run was stopped in that epoch, zero-based. `lusid-apply` exits 130. Nothing was cut in the middle: every probe and every op the stream says started has its end in the stream too. Epochs before it stay applied, and so do the ops of this epoch that ran.
     - `at` is where in the epoch the run stood: `"Probes"`, before the epoch's probes, none of which was made; `"Ask"`, at the ask (4d), before any of the epoch's ops; or `{"Operation":{"index":[3,1]}}`, before the op at that index, which did not start, with each op of the epoch before it run to its end. Two more are of no epoch, each with `resource_epoch` as 0. `"SudoAsk"`, at the password's ask, before the run's first probe: nothing was probed or changed. `"Removals"`, in the run's removals, at their probes, their ask or before an operation of one: each removal a `Removal` event says was made stays made, no other was, and nothing of the plan was probed.
     - `by` is what stopped it: `"No"`, a front end said no to the ask; `"NotAnAnswer"`, a front end wrote a line that is no answer while the ask stood, so nobody said no outright; `"Cancel"`, a cancel that named the run; or `"Signal"`, `SIGTERM` or `SIGINT` to the producer's process.
     - A cancel is one line, `{"action":"cancel"}` (`CancelRun`), written where an answer is written. It names no ask, and the producer takes it wherever the run stands. [`lusid-apply`](../lusid-apply/README.md#canceling-a-run) says who may send one, and what a run that is canceled does with what it has out.
   - `{"RunEnded":{"NeedsApproval":{"resource_epoch":3,"ask":"Unknown","differences":[{"atom":"command:check","difference":{"WasUnknown":{}}}]}}}` - the run asked at that epoch, zero-based, and nobody was there to answer (4d), so it stopped before any op of the epoch. It is no failure and no abort. `ask` is which ask it was, and the `EpochReady` before this event shows what it asked. For `Unknown`, in a run that applies a change set, `differences` holds each atom the preview could not probe that turns out to change as `WasUnknown`, in the epoch's order, and after them each handler their changes fire as `Handlers`, in the shape a run that is not as approved holds its differences in, below. For `Epoch`, in an apply with no change set, `differences` is empty. For `Removals`, the ask about what the run would remove, which is of no epoch, `resource_epoch` is 0 and `differences` is empty: nothing was removed, and nothing of the plan was probed. For `Sudo`, the password's ask, which the `SudoAsks` before this event shows, `resource_epoch` is 0 and `differences` is empty: nobody was there to give the password, and nothing was probed or changed. Epochs before it stay applied. `lusid-apply` exits 4.
   - `{"RunEnded":{"Failed":{"error":{"kind":"Secrets","message":"..."}}}}` -
     the run stopped on an error, at any step above, the first included: a
     plan that does not load ends the stream with this event, straight
     after `RunStarted`. The `message` is the error's, with the run's
     secrets redacted as in an op's output.
     `lusid-apply` exits 2 for the kinds `Environment`, `Selection`,
     `ApplyInFlight` and `Session`, 3
     for the kinds `ChangeSet` and `NotAsApproved`, 5 for the kind
     `OffTheList`, and 1 for every other.

   The code beside each ending is `RunEnding::exit_code` of it, which the worker and every reader of the run's record exit by.

   The error's `kind` is one of:

   | `kind` | The error |
   | --- | --- |
   | `Plan` | The plan did not load, evaluate or validate. `file` and `span` beside `kind` say where, see below. A plan that names none of the keys the run's managed set records as made ends so too, with the run's plan file and no span. |
   | `KeyConflict` | Two or more items declare one thing and want different things for it. `key` and `places` beside `kind` say which, see below. |
   | `Dependencies` | `requires` and `required_by` make no order: a cycle, a duplicate id, or an entry of `requires` or `required_by` that names an id no item beside it has, or a key no atom has. The message names such an entry as the plan writes it and the item that holds it, by its path and its plan file, and for a key whose type no atom has, the types the plan holds. A cycle may come of items that agree on a key being one atom, and the message then names each such key and its items. |
   | `Secrets` | The secrets could not be loaded or decrypted. |
   | `HostPath` | A host-path source is missing or of the wrong type, or is one the run cannot link to: the source of a `linked` item, in a run that was staged a copy of the project. The message says which. `file` and `span` beside `kind` say where the plan writes the source, see below. |
   | `Probe` | An atom's state could not be probed. `atom` beside `kind` holds the key of that atom, as in `{"kind":"Probe","atom":"command:web/migrate","message":"..."}`. It was sent `ResourceStatesNodeStart`, and no event after. An apply ends so, at its first probe that fails. |
   | `Probes` | A preview went on past each probe that failed, and its change set, sent before this event, is not whole. `atoms` beside `kind` holds the key of each atom whose probe failed, in the order of the keys, as in `{"kind":"Probes","atoms":["command:web/migrate"],"message":"..."}`. The change set answers `Failed` for each. The message names the first eight with their messages. |
   | `Operation` | An operation failed. `atoms` beside `kind` holds the keys of the atoms it ran for, in the tree's order: the ones sent `ResourceApplyFailed`, and each atom that a handler the run carried in ran for with no change of its own. |
   | `Removal` | The removal of a thing lusid made failed: the read of what is there, or an operation that removes it. `key` beside `kind` holds the thing's key, which is of no atom of the tree, as in `{"kind":"Removal","key":"file:/etc/motd","message":"..."}`. Its entry stays in the run's set, removals that ended before it stay done, and no epoch was probed. |
   | `ChangeSet` | The change set the run was to apply cannot be applied: its file cannot be read, it does not read as a change set whose digest is its content's, or it is of another plan. Nothing was probed. The message says which. |
   | `NotAsApproved` | What the run found at an epoch is not what its change set approved, so it stopped before that epoch's first op. The kind names no cause, since the worker cannot always tell one: see below. `resource_epoch` beside `kind` holds the epoch, zero-based, and `differences` each atom that is not as approved, with how it differs, as in `{"kind":"NotAsApproved","resource_epoch":1,"differences":[{"atom":"file:/etc/motd","difference":{"OtherChange":{"predicted":true}}}],"message":"..."}`. Epochs before it stay applied. |
   | `OffTheList` | The machine holds a list of the kinds of change it takes, and the run holds what the list does not allow. `check` beside `kind` says which check refused the run: `{"Whole":{}}`, the whole change set's, before any removal and any op, `{"Removals":{}}`, an apply's removals as it read them again, with none made, or `{"Epoch":{"resource_epoch":1}}`, an epoch as the apply found it, zero-based, before that epoch's first op. `off` holds one entry for each thing off the list, never cut: `Change` and `Removal`, each with a `key` and a `kind`, `Taken`, with a `key` and the `by` whose change takes it, `Handlers`, with an `item` and its `atoms`, `Unknown`, with a `key` and what it `waits_on`, `Command` and `ListFile`, each with a `key`. As in `{"kind":"OffTheList","check":{"Whole":{}},"off":[{"Change":{"key":"file:/etc/motd","kind":"Added"}}],"message":"..."}`. A preview ends so after its change set, and one that covers a `command` atom before any probe, with none. |
   | `Selection` | A name of the run's selection names no atom of the plan. `names` beside `kind` holds each such name as it is written, a key or a path, the keys before the paths, as in `{"kind":"Selection","names":["web/ngnix"],"message":"..."}`. Nothing was probed. |
   | `Environment` | The worker's own environment is wrong: its directories, the system, its parameters, or its pipes. |
   | `ApplyInFlight` | An apply is in flight on the machine as the same user, so this apply did not begin, and nothing of the plan was read. `run` beside `kind` holds the name of the run in flight, as in `{"kind":"ApplyInFlight","run":"20261206-023643-123-apply","message":"..."}`. The machine is busy and not broken: a caller waits for that run, or follows it. |
   | `Session` | The worker was started with `--session` and refused the session in its opening. `part` beside `kind` says which part: `"Version"`, `"Directory"`, `"Request"`, `"Files"` or `"Begin"`, as in `{"kind":"Session","part":"Version","message":"..."}`. Nothing of the opening after that part was read, no run began and no record is kept. [`lusid-apply`](../lusid-apply/README.md#a-session) has the opening. |

   A plan error says where it is:

   ```json
   {"kind":"Plan","file":"plans/web.lusid","span":{"start":{"line":7,"column":14},"end":{"line":7,"column":22}},"message":"..."}
   ```

   - `file` is the plan file the place is in, by its name: its location
     within the project, with no `.` and no `..` in it, the same on every
     machine and by every way in. It is the file
     the span is in, which for a value a nested plan refuses is the plan
     that wrote the value. An error with no span names the plan it arose
     in, a nested plan's own file for an error in one.
   - `span` is the stretch of `file` the error points at, from `start` up
     to `end`, the position just past its last character. A `line` and a
     `column` each count from 1, and a column counts characters. The span
     of a block runs through its line's ending, so it ends at column 1 of
     the next line.
   - `span` is `null` for an error that points nowhere in the file, as when
     the file cannot be read. `file` is always there.

   A host-path error says where the plan writes the source, in the same
   two fields:

   ```json
   {"kind":"HostPath","file":"plans/web.lusid","span":{"start":{"line":9,"column":15},"end":{"line":9,"column":30}},"message":"..."}
   ```

   - `file` and `span` are a plan error's: the plan file, by its name, and
     the stretch of it that writes the source, an item's field. `span` is
     `null` where the file
     cannot be read again.
   - Both are `null` for a source written in no file. A value the plan
     reads by an expression, as `params.motd`, is written at that
     expression, and placed there. Both are `null` too for an error that
     reached no source, as a failure to read the disk.

   A key conflict names the key and every item that declares it:

   ```json
   {"kind":"KeyConflict","key":"file:/etc/motd","places":[{"path":"motd","file":"plan.lusid"},{"path":"web/motd","file":"plans/web.lusid"}],"message":"..."}
   ```

   - `key` is the key the items' atoms share, in its
     [written form](../docs/reference/resources.md#keys).
   - `places` holds one entry for each atom of that key, in the plan's
     order: the `path` of the item that declares it, and the plan `file` the
     item stands in, named as a plan error's is. Items that agree with
     another are among them, so there are two or more. Two items of one
     path are two places: a duplicate id whose items differ on a key ends
     as this kind, and as `Dependencies` where they agree.
   - The `message` names the key and each place too.
   - Nothing was probed: the conflict is found once the atoms are known, and
     the tree of atoms is not sent.

   A run that is not as approved holds each difference:

   - `differences` holds one entry for each difference, each with the
     atom's key under `atom` and how it differs under `difference`. First,
     in the epoch's order, the atoms of the epoch whose own change is not
     as approved. After them, the atoms whose changes fire an item's
     `on_change` where no approval covers that atom's firing of it, item
     by item in the tree's order and by key within an item. An atom is
     there twice where it differs itself and fires such a handler.
   - `{"Change":{"predicted":...}}`: the atom would change, and no change
     was approved. `{"OtherChange":{"predicted":...}}`: it would change
     another way than was approved. A predicted write of a file is
     another change only where it would leave the file other than was
     approved: what it replaces is not compared. After removals of files
     and of empty directories alone it is compared, and a write that
     replaces other bytes than approved is another change whose
     `predicted` is `false`.
   - `{"NoChange":{}}`: the atom would not change, and a change was
     approved on an answer that was no prediction, so the machine or the
     plan has changed since the preview. It has no mark: a predicted change
     that turns out not to be needed is as approved, and is no difference.
   - `predicted` is whether the difference is a prediction's: the
     approved answer was made ahead of an earlier change of the run, as
     the change set's `follows_a_change` marks it, and that change may
     have done other to the atom than the preview predicted. Where it is
     `false`, nothing the run did before it probed the atom can have
     caused the difference, so the machine or the plan has changed since
     the preview: the run made no change before the probe, or the
     difference is the file's write above.
   - `{"OtherUpgrade":{"predicted":...,"packages":[...]}}`: the atom is an upgrade, and what it would move or leave is not what was approved. An upgrade whose packages are not the approved ones is this, and never one of the three above. `packages` holds each package that is not as approved, in the order of the names, and is never empty, as in `{"package":"curl:amd64","approved":{"from":"8.14.1-1","to":"8.14.1-2","left":false},"found":{"from":"8.14.1-1","to":"8.14.1-3","left":false}}`. `package` is the name as the package manager gives it. `approved` is what the approved upgrade named for the package and `found` what the upgrade the run found names for it: `from`, the version installed, which is `null` for a package the upgrade adds, `to`, the version to install, and `left`, which is `true` for a package the upgrade leaves at `from` while `to` waits, and `false` for one it moves. So a package that has come to be left since the preview is `{"package":"tar:amd64","approved":null,"found":{"from":"1.35","to":"1.36","left":true}}`, though the upgrade found moves the packages that were approved. `approved` is `null` for a package that waits now and that the approved upgrade did not name, and `found` is `null` for one it named that waits no longer. Where no upgrade was approved, `packages` holds every package that waits, and where nothing waits now, every package that was approved. The list is never cut: it is as long as the packages that differ.
   - `{"Removal":{}}`, `{"NoRemoval":{}}` and `{"OtherRemoval":{}}` are of a removal, and `atom` then holds the thing's key, which is of no atom of the tree. The run's managed set gives the removal of a thing that is there and the change set holds none of it; the change set holds one the run would not make, since the set holds it no longer, another set came to hold it, nothing is there, or what is there is no longer what lusid wrote; or the run would remove the thing another way. None has a mark: a removal is made before the run's first change, so it is never a prediction. A run that stops on these stops before any removal and any operation, with `resource_epoch` as `0`, the epoch it had not begun, and every difference of a removal.
   - `{"WasUnknown":{}}`: the atom would change, and the preview could not probe it, so nothing approved the change. It has no mark. It is here only beside another difference: alone in its epoch it is asked about, or ends the run as `NeedsApproval`, and on a machine that is not booted it is applied with nothing asked (`UnknownsAppliedOffline`).
   - `{"Handlers":{"item":"web/conf"}}`: the atom's change fires the
     `on_change` of that item, and no approval covers that: the change set
     does not hold the handler for this atom with the operations it would
     fire with, and no yes to an ask covered the atom's change. An atom of
     the item whose firing is covered is not listed. The atom's own change
     may be as approved, and may be of an earlier epoch, already applied.
     It has no mark.
   - The message names the first eight differences, and the first eight
     packages of an upgrade's, counts the rest, and
     says what can have caused them, and no cause the worker does not know:
     [`lusid-apply`](../lusid-apply/README.md#an-approved-change-set) has
     the rules.

   A stream that ends with no final event is a run whose worker could not
   write one: it panicked, was killed, or could not read its own command
   line. A consumer reads that as a failed run.

`epoch_index` on `OperationsApplyEpochAdded` is a global monotonic counter
across both phases; multiple events can share a `resource_epoch`. Empty
resource epochs / empty phases emit no event and consume no index.

## The change set

A preview's stream holds one `ChangeSet` event, on the line before the
final event: what the plan would change on the machine, or what the part
of it that the run's selection covers would.

```json
{"ChangeSet":{"digest":"sha256:8101967993583f7a...","selection":[...],"answers":[...],"handlers":[...],"removals":[...]}}
```

`selection` holds the names of the run's selection, each as it is written,
a key or a path, each once: `["apt:curl","web"]`. Every key comes first,
in the order of the keys, then every path, in the order of the paths.
It is empty for a preview of the whole plan. The change set covers each
atom a name names and every atom those require, less each atom of the
other side where it holds a `side`.

`side` is there only in the change set of a run that was told a side:
`"side":"machine"` or `"side":"user"`, before `selection`. Such a change
set answers for no atom of the other side, and the side is under the
digest. A change set of a run told none has no such key.

`answers` holds one entry for every atom the change set covers, in the
order of the keys. Those are the atoms of the tree where `selection` is
empty, or those of its side where it holds a `side`:

```json
{"atom":"directory:/srv/data","paths":["data"],"resource_type":"directory","follows_a_change":false,"pulled_in":false,"answer":{"Change":{"kind":"Added","change":{"Directory":{"Create":{"path":"/srv/data"}}}}},"left_offline":null}
```

- `atom` is the atom's key and `paths` its paths, as the tree holds them.
- `resource_type` is the type of the key, as a plan names it after
  `@resource/`.
- `answer` is one of four:
  - `{"NoChange":{}}` for an atom that is as the plan wants it.
  - `{"Change":{"kind":...,"change":...}}` for one that would change. `kind` is `Added`, `Removed` or `Modified`. `change` is the change itself, as `ResourceChangesNode` (4b) holds it for the atom. A secret's content is redacted in it, to its length alone: `{"Redacted":{"len":7}}`, with nothing worked out from its bytes, so two secrets of one length are written alike.
  - `{"Unknown":{"waits_on":["apt:podman"]}}` for one the preview could not probe, with no kind and no change. `waits_on` holds the key of each atom it waits on, in the order of the keys, never empty: the nearest atoms it requires that would change, are unknown themselves or have a probe that failed. An atom that would not change is passed through and not named. An atom that is named says what it waits on itself, so a reader follows a chain an answer at a time. The atom's probe needs something that is not on the machine yet, such as a program it starts, and something the atom requires is still to be applied: an atom it requires would change or is unknown itself, or requires one that is. An apply probes the atom once that is applied. The [resources reference](../docs/reference/resources.md#probes-a-preview-cannot-make-yet) says when each type's atom can be unknown. An atom that requires one whose probe failed is unknown too, and was not probed.
  - `{"Failed":{"error":"..."}}` for one whose probe failed, with no kind and no change. `error` is the failure's message, with each secret the run holds redacted. The preview went on past it and ended as failed with the kind `Probes`. No apply is held to a change set that holds one: the worker refuses it before any probe.
- `follows_a_change` says whether an apply would probe this atom
  after it has made a change: the atom is in a later resource epoch than an
  atom that would change. The preview probed it before that change, so its
  answer is a prediction that the earlier change may alter, in either
  direction. It is `true` of every atom of such an epoch, whether or not
  the atom requires what would change. Where it is `false`, the answer is
  what an apply would find on a machine nothing else has moved.
- `pulled_in` says whether the atom is covered only because another
  requires it: no name of `selection` names it, and an atom that a name
  names requires it, directly or through other atoms. It is `false` of
  every atom where `selection` is empty.
- `left_offline` says what the atom wants that an apply would leave, and `null` for an atom with nothing left. Where the preview was told its machine is not booted it is `"Start"` for a unit wanted running. On any machine it is `{"Packages":[...]}` for an upgrade item that leaves a package where it is, as the event `ResourceLeftOffline` holds it. It stands beside `answer`, which says nothing of that part: an atom with `NoChange` and something left is not as the plan wants it.

`handlers` holds one entry for each plan item whose `on_change` would
fire, in the order of the items' paths: an atom of the item would change,
or an apply before left its handlers owed. An item none of whose atoms
would change, and whose handlers are not owed, has no entry.

An atom that is unknown fires nothing here: whether its item's handlers fire is known once an apply has probed it.

```json
{"item":"web/conf","atoms":["file:/etc/nginx/nginx.conf"],"operations":[{"Systemd":{"Reload":{"name":"nginx","user":false}}}],"left_offline":[]}
{"item":"web/site","atoms":["file:/etc/nginx/site.conf"],"operations":[{"Systemd":{"Reload":{"name":"nginx","user":false}}}],"left_offline":[],"owed":"20261206-023643-123-apply"}
```

- `item` is the path of the item.
- `atoms` holds the keys of its atoms that would change, in the order of
  the keys. For handlers that are `owed` it holds the atoms they would run for: those of the item that would change, or each atom of the item the preview covers where none would.
- `operations` holds its `on_change` operations, as the plan declares
  them. An apply may run fewer: equal operations of handlers that fire in
  one epoch run once, and it starts none of those in `left_offline`.
- `left_offline` holds those of `operations` that are nothing to do, where the preview was told its machine is not booted: an apply starts none of them. It is empty on a machine that is booted. `FiredHandler::runs` gives the others. An apply held to the change set holds a handler to both lists.
- `owed` is the mark of handlers that are owed: the name of the run that left them owed, which is the same from one preview to the next until they are settled. The field is left out of every other entry, so the digest of a change set with nothing owed is what it was.
  - A preview on a machine that is booted reads what the newest apply left owed, as an apply does ([What an apply carries in](#what-an-apply-carries-in)), and holds each item of its own plan file that the plan gives handlers and of which it covers an atom. It carries nothing: it sends no `HandlersCarriedIn` and no `HandlersDropped`, and its record leaves nothing owed. A preview told its machine is not booted reads no record.
  - Such handlers would fire in the on-change phase of the item's last epoch, so every atom of a later epoch has `follows_a_change` as `true`, as after any change.
  - An apply held to the change set fires them where it carried them in, though no atom changed, and the mark approves them for whichever atoms fire them. Where a run in between settled them, the apply fires nothing for the mark.
  - A preview beside an apply in flight reads that apply's record as far as it is written, so its change set may hold less than the apply leaves.

`removals` holds one entry for each thing lusid made that an apply would remove, in the order of the keys: the machine's managed set records the thing as made, no part of the plan names it, no other set of the machine holds it, its type's undo removes it, and the preview found it there, as lusid wrote it. It is empty where there is none.

```json
{"key":"file:/etc/old.conf","paths":["web/old"],"resource_type":"file","kind":"Removed","change":{"File":{"Remove":{"path":"/etc/old.conf"}}}}
```

- `key` is the thing's key, which is of no atom of the tree, so a reader keeps a removal beside the tree and looks none up in it. A change set that answers for a key and removes it too does not read.
- `paths` are where the plan declared the thing, as the apply that last applied it read the plan and the set recorded them. `resource_type` is the type of the key.
- `kind` and `change` are those of the type's undo, the atom that wants the thing gone, read against what the preview found: for a file, `Removed` and the file's removal.
- A thing the set gives that is already gone, or that is there and is not what lusid wrote, has no entry: an apply only drops its key from the set, which no approval covers. Of the second the preview sends a `Removal` whose `came` is `Left`. `removing` in `SetHoldsUnnamed` lists it all the same.
- A preview of a selection holds only the removals of keys the set recorded under the selection.
- An apply makes its removals before it probes the first atom of the plan. So where a change set holds a removal, every answer has `follows_a_change` as `true`.
- An apply held to the change set makes exactly these, with nothing asked, in the order its set gives, a thing before what it required. It compares each `change` as it compares an atom's, and stops before any removal where they differ: see `NotAsApproved` under [Events](#events).

`digest` names the change set, as `sha256:` and 64 hex digits. It is a
function of `side`, `selection`, `answers`, `handlers` and `removals` and of nothing else: two
previews of one side and one selection that found the same give one digest, and it
differs where the side differs, a name, the answer of any atom, any handler, or any removal. A
change and a handler's operation hold a source by its name ([Events](#events)),
so the digest holds nothing of where the project stood on the worker's
machine: two previews of one project give one digest from two
directories, as two starts in a dev VM or over SSH read it. It
is the SHA-256 of the JSON object
`{"selection":[...],"answers":[...],"handlers":[...],"removals":[...]}`, written with no
space between its parts, as [`ChangeSet`](src/change_set.rs) writes it. A
change set that holds a side has `"side":"machine"` or `"side":"user"` as
that object's first key, and one that holds none has no such key.

A `ChangeSet` is checked as it is read: one whose digest is not that of
what it holds does not read, and nor does one that answers twice for an
atom, holds an item's handlers twice, removes a thing twice, or removes a thing it answers for. The `StreamReader` refuses its
line as `NotAnEvent`.

`ChangeSetDiff::between` says what differs between two change sets, the
first and the second. It is no event: a front end that previews again after
an apply stopped calls it, to show the fresh change set as what changed
since the one that was approved.

- `atoms` holds each atom that differs, in the order of the keys,
  `handlers` each item whose handlers differ, in the order of the paths,
  and `removals` each thing whose removal differs, in the order of the keys.
  Each says how, as a `Differs`: `Changed` where both change sets hold it
  and say otherwise of it, `OnlyFirst` and `OnlySecond` where one of them
  alone does.
- Two answers are the same where their `answer` is written the same on the
  wire (`written_alike`), which is what an apply held to a change set
  compares, and where their `left_offline` is the same too. Such an apply
  compares the packages an upgrade leaves, and nothing else of it: what a
  machine that is not booted leaves is read off the atom alone. Two
  entries of `handlers` are the same where the whole entry is. Two
  removals are the same where their `change` is written the same. The
  bytes a file's write replaces are compared here always: an apply alone
  leaves them out, of a predicted write.
- `follows_a_change`, `pulled_in`, `paths` and `selection` are not
  compared: they say how an answer was come by, and not what an apply
  would do. So two change sets of different digests may differ in nothing.

## What a run leaves owed

A handler is the `on_change` of a plan item. It is **owed** from the start of the change phase that holds a change which fires it, until every operation that ran for its item has ended well. Two events say so, each of an item by its path, as a `FiredHandler` names one, and of no atom:

```json
{"HandlersOwed":{"items":["web/conf","db"]}}
{"HandlersSettled":{"items":["db"]}}
```

- **`HandlersOwed`** names each item whose handlers have come to be owed. It is sent as an epoch's change phase begins, ahead of its first operation: by then the epoch's changes are approved, or on a machine that is not booted said as applied with no approval (`UnknownsAppliedOffline`). It names an item once, in the first epoch that holds a change of it. An epoch that newly owes none sends nothing.
  - So a handler is owed before its change is made. A worker killed while the change is out leaves it owed, whether or not the change landed.
  - A handler may be due in a later epoch than its change, the last epoch that holds an atom of its item. It is owed through every epoch between.
- **`HandlersSettled`** names each item that is settled: no operation that runs for it is still to run, and each that ran ended well. It comes after the `OperationApplyComplete` of the last of them.
  - An operation counts for each item that has a handler written alike it. Two items' handlers that are alike are one operation where their kind merges, as commands and `systemd` operations do, and its end may settle several items.
  - No kind of operation an `on_change` takes is merged into one that is written another way. Were one to be, the worker could not tell which operation a handler went into, so each operation of that kind in its epoch of operations would count for the handler's item.
  - A handler whose operation failed is never settled, and neither is one the run stopped before.
- **What a run leaves owed** is each item of its plan file that it carried in or that a `HandlersOwed` named, less each a `HandlersSettled` or a `HandlersDropped` named. `AppView::owed` holds it, in the order the items came to be owed, folded by `fold_owed`, which a reader that keeps no view folds through too. It needs no final event, so it holds for the stream of a killed worker.
  - A handler fires at least once, and a reader may find one owed that ran: a worker killed between a handler's end and its `HandlersSettled` leaves it so.
- **On a machine that is not booted**, an item whose every `on_change` operation is nothing to do there is never named: the run starts none of them (`OperationsLeftOffline`). An item with any other operation, as a command, is owed as on any machine.
- A preview sends neither event: it makes no change.

## What an apply carries in

An apply begins by reading what the apply before it left owed, and says so on its own stream, ahead of anything it reads of the plan:

```json
{"HandlersCarriedIn":{"items":[{"item":"web/conf","run":"20261206-023643-123-apply"}],"of_other_plans":[{"plan":"plans/db.lusid","item":"db","run":"20261205-101500-000-apply"}],"not_read":null}}
{"HandlersDropped":{"items":[{"item":"web/conf","why":"NoOnChange"}]}}
```

- **`HandlersCarriedIn`** is sent once, by an apply on a machine that is booted. A preview on such a machine reads the same record and sends none: it carries nothing, and its [change set](#the-change-set) holds what an apply would fire. A parse and a run told its machine is not booted read no record.
  - `items` are the items of the run's own plan file whose handlers are owed, each with the `run` that left it: the run whose change came to fire them, however many applies have carried the item since.
  - `of_other_plans` are those of every other plan file, each with its `plan`. The run carries them on as they are, and nothing of them is in `AppView::owed`.
  - What a run carried in is owed from this line on. So the record of an apply that stops anywhere after it holds everything owed on its machine, by its worker's user, and the next apply reads that one record.
  - `not_read` names a record the apply could not read, by its `run`, with `why`: one of another stream version, one with a line that is no event or that names no run, or one whose file could not be read. Nothing is carried in from it, and what it left owed is forgotten. The run goes on.
- **`HandlersDropped`** names each item the run carried in whose handlers it drops, with `why`: the plan, read whole, gives the item's path no handlers to fire. `ItemGone`: the plan holds no item of that path. `NoOnChange`: the item has no `on_change` now. `NoAtom`: it has an `on_change` and no atom. It is sent once the plan is read, before the first probe. A dropped item is owed no longer.
- **A handler carried in fires as the plan has it now.** No operation is read out of a record. The handlers of an item the run carried in are due in the on-change phase of the last epoch that holds an atom of the item the run covers, once, with what this run's own changes fire. That epoch's `EpochReady` shows them, each with the run that left it under `owed`. Where no atom of the item changed in this run, `atoms` are the atoms of the item the run covers, and the operations run for those.
  - Once they have ended well the item is named by a `HandlersSettled`, as any is. A run never sends `HandlersOwed` for an item it has due as carried in.
  - Where such an operation fails, the final event names its atoms, and no `ResourceApplyFailed` is sent for an atom that did not change.
  - A run whose selection covers no atom of the item carries it on, with nothing said: it stays owed.
- **A run held to a change set fires those the change set holds as owed**, with nothing asked: the entry's `owed` is the approval. It drops an item the plan gives no handlers to fire, as any apply does.
  - One the change set does not hold as owed stays owed, and the run goes on: it is no difference, and the run does not end as `NotAsApproved` over it. Where one of the run's own approved changes fires that item's handlers, they run as approved: the run sends `HandlersOwed` for the item, though it was owed already, and `HandlersSettled` once they have ended well.
- **A run that fired a handler it carried in had changes**: its final event holds `had_changes: true`, though no atom changed.

## AppView

A per-leaf state machine over the atoms tree, plus the operations each op
epoch applies. Each resource atom advances through `Planned -> Probing -> Probed ->
NoChange | Changed { ops: None } -> Changed { ops: Some } -> Failed`;
per-leaf events trigger transitions and invalid (state, event) pairs return
`AppViewError::InvalidLeafTransition`. `Failed` is terminal and only
reachable from `Changed { ops: Some }`. See [`LeafState`](src/lib.rs).

A leaf holds what the run leaves of its atom, `left_offline`, once a `ResourceLeftOffline` names the atom, which the view takes between the atom's probe and its change. `AppView::left_offline_of_atom` reads it. A reader shows a `NoChange` leaf that holds one as not as wanted: the plain log gives it a `[left]` line in place of `[ok]`, and the TUI a badge of its own. The view keeps each `OperationsLeftOffline` under `operations_left_offline`, and each `UnknownsAppliedOffline` under `unknowns_applied_offline`. It keeps [what the run leaves owed](#what-a-run-leaves-owed) under `owed`.

An atom that several items declare is one leaf of the tree, so the view
holds it once, where it stands, and the TUI's tree and the plain log each
show it once. The TUI's detail of each item that declares it lists it.

A leaf keeps its atom's key and its paths beside its state. The view looks
each event's atom up by its key, and refuses, with an `AppViewError`:

- `NoSuchAtom`: an event that names a key the tree does not hold. The
  error names the event and the key.
- `KeyNamesTwoAtoms`: a tree in which one key names two leaves.
- `NoResourcesTree`: an event that names an atom before the tree.
- `CoveredTooLate`: a `RunCovers` that comes with an atom past `Planned`, see below.

An arena index is the view's own address for a node of its tree, which the
TUI keeps its selection by. It is on no line of the stream, and nothing
shows it to a person.

The final event ends every probe still out, so no atom is `Probing` once
it is folded. Both of these are terminal and only reachable from `Probing`:

- `ProbeFailed`: the atom the error of a run that failed on a probe names,
  with the error's message. A final event that names an atom in any other
  state is an invalid transition.
- `ProbeCut`: every other atom still `Probing`, whatever the ending. Its
  probe was started and the stream holds no answer for it, so its state is
  not known, and it is not failed. The stream does not say how that probe
  ended: the worker's README, "A failed probe", says what a worker does
  with one.

A preview's `ChangeSet` ends a probe too. An atom it answers `Unknown` for goes from `Probing` to `Unknown`, which is terminal: no state was read. An atom it answers `Failed` for goes from `Probing` to `ProbeFailed`, with the answer's message. In a change set that holds a failed probe, an atom answered `Unknown` may be `Planned`, since an atom behind a failed probe is not probed, and goes to `Unknown` from there. A change set that answers `Unknown` or `Failed` for an atom in any other state is an invalid transition.

`RunCovers` marks what a run of a part of the plan leaves out. Every atom it does not name goes from `Planned` to `LeftOut`, which is terminal: the run neither probes nor changes it, so it waits for nothing. `RunLeaves` marks what a run told a side leaves to the other: every atom it names goes from `Planned` to `LeftOut`, with that side under `to`. One that names an atom in any other state is an invalid transition.

- A reader reads that an atom is left out from its leaf, in a live run and in one folded from its record, in an apply and in a preview. No reader works it out from the selection's names or from a change set.
- The view of a run of the whole plan that was told no side holds no `LeftOut` leaf.
- A `RunCovers` comes before the first probe. One that comes with an atom past `Planned`, one it covers or one it leaves out, is refused as `CoveredTooLate`, which names that atom and its state: after a probe has started, or after an earlier `RunCovers` left an atom out.
- After it, an event that moves an atom that was left out is an invalid transition: the events of a probe, a change and an operation. So is a change set that answers for such an atom, or holds a handler that one fires.
- The states, changes and operations projections hold no node for a leaf that is left out.

The TUI navigates four per-stage projections (resources / states / changes /
operations) of the leaf states, built on demand by
[`AppView::resources_view`](src/lib.rs) and friends. Each projection is a
`ProjectedTree<T>` over the structured payload `T`; the TUI lowers nodes to
ratatui text by calling `lusid_render::Render::render`.

The view holds nothing of a screen. The epoch the TUI asks to confirm, the atom and the operation its follow-mode goes to, and whether follow-mode has armed are the TUI's own, read from each event beside the fold.

`AppView::change_set` holds a preview's change set once `ChangeSet` is
folded, and nothing in any other run. The view refuses a change set that
names a key the tree does not hold, as `NoSuchAtom`.

`AppView::set_holds_unnamed` holds what the run's managed set holds that the plan stopped naming once `SetHoldsUnnamed` is folded, and nothing in a run that sent none. Its keys are of things the plan names no more, so they are in no tree: the fold keeps them beside the tree and looks none of them up, where it refuses any other event's key that the tree does not hold.

`AppView::told_to_stop` holds what told the run to stop once `RunToldToStop` is folded, and stays so however the run ends. A view that holds it and no ending is of a run that is stopping.

`AppView::version_lists` holds, for each package manager a `VersionList` named, the list before until the list after is folded, and from then on the packages that moved between the two. A view that holds a list before and an ending is of a run whose list after could not be read. A fold that is handed a list after with none before it refuses nothing, and holds that list's count alone.

`AppView::ending` holds how the run ended once `RunEnded` is folded, with
the error of a failed run. The view cannot see its stream end: the
`StreamReader` does, and its `end` refuses a stream that ended with no
final event.

Folding `StreamVersion` changes nothing in the view. The reader has checked
the version by then.

`AppView::started` holds what the run said of itself once `RunStarted` is
folded: its name, its kind, its plan file and its selection. The view
holds no line's time: a consumer that wants one reads the `at` of the
`Sequenced` the reader gives it.

`AppView` also surfaces pipeline-level metadata from `PipelineInfo`
(`resource_epochs_total`, `epoch_of_atom`) and per-op-epoch metadata
(`resource_epoch`, `phase`) so the Epochs page can group ops without
re-running `compute_epochs`.
