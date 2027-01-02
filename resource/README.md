# lusid-resource

User-facing resource types - the "thing I want on my machine" layer.

Each resource implements [`ResourceType`], a five-step pipeline:

1. **Params** - user-facing struct, parsed from the plan's Rimu value.
2. **Resource** - one or more atoms produced from Params. A single `apt { packages: [a, b] }` expands to two atoms. Atoms sit in a [`CausalityTree`] so intra-resource ordering (e.g. `chmod` after `write`) can be declared. One atom is told something of another: the atom that writes a file is told what its file's mode, user and group atoms ask (`Resource::aspect_of_its_thing` and `Resource::told`), by `lusid_plan::merge_atoms`, so that its write lands the file at that mode and as that user and group's.
3. **State** - observed state for an atom (e.g. `Installed` / `NotInstalled`).
4. **Change** - delta from State to Resource. `None` means already correct.
5. **Operations** - concrete actions derived from Change. Defined in [`lusid-operation`](../operation).

`ResourceParams`, `Resource`, `ResourceState`, `ResourceChange` are dispatch enums; each variant delegates to the per-type trait impl.

## Keys

Every atom has a key, an [`AtomKey`](./src/key.rs): its resource type, what names the thing on the machine, the scope where one name can be two things there, and the aspect where one item makes several atoms. `ResourceType::key` gives it for one type, and `Resource::key` for any atom.

- A key is a pure function of the atom. It reads nothing of the machine, so it is the same in two runs and on two machines.
- A type whose atoms nothing on the machine names, as `command`, keys them by the path of the item that declared them. That path is the second argument, and every other type leaves it unread.
- The [resources reference](../docs/reference/resources.md#keys) has the written form, every type's keys and what a key leaves out.

## The catalog

`catalog()` in [`src/catalog.rs`](./src/catalog.rs) lists every resource type with the systems it is for (`ResourceType::SYSTEMS`) and the shapes its params take, as data: for each shape its required and its optional params, and for each param its type and a line that says what it means. The MCP tool `resource_types` returns it.

- A type declares its shapes beside its parser, in one impl of `DeclaredParams` ([`lusid-params`](../params)).
- The parser decides what a plan may write. `StructFields` keeps each key the parser asks for and how, and `the_catalog_and_the_parser_agree_for_every_type` holds every shape to that: a param the parser takes and the shape lacks fails, and so does a param the shape holds that the parser does not take, a required param declared optional, and a `state` with no shape.
- The words are a plan author's to read. Say what a param means on the machine, and what it is where it is left out.

## Adding a new resource

1. New module under `src/resources/`.
2. Implement `ResourceType` for a zero-sized marker (`struct MyResource;`).
3. Say which systems it is for, in `ResourceType::SYSTEMS`, which has no default:
   - Each is an `OsKind` ([`lusid-system`](../system)), the `type` of an `os`: `OsKind::Linux`, `OsKind::Macos` or `OsKind::Windows`. Name each system the type is to run on, and no other. `file`, `directory`, `registry`, `scheduled-task`, `user`, `windows-service`, `winget` and `winget-upgrade` name Windows, and no other type does yet. A type whose probe or operations differ on a system gets that system's case and its tests in the change that names the system, as `user` has: each case is a plain function built on every system, and `OsKind::BUILT_FOR` picks one where the command is started (`lusid_operation::operations::user`). What a plan for one system may not write is refused as the plan is read, from the declared OS: the type says so in `ResourceType::refused_on`, which gives the param and what to say of it (`Refused`, in [`src/refused.rs`](./src/refused.rs)), and `lusid-plan` places the error where the item writes that param. `user` refuses a `system` for macOS so, and for Windows each param an account there has nothing for, and `file` and `directory` a `mode`, a `user`, a `group` and `state: "linked"` for Windows. The default refuses nothing.
   - No kind stands for every system, so a system lusid learns later is refused until the type names it.
   - `lusid-plan` refuses an item of the type for a declared OS of none of them, before the item's params are read (`resource_module_for_resource`). The type does nothing more for it.
   - Give it its line in `each_type_says_the_systems_it_is_for` in [`src/catalog.rs`](./src/catalog.rs), and its row in the table of the [resources reference](../docs/reference/resources.md#systems).
4. Give its atoms a key in `ResourceType::key`, with a test beside it that holds the key of each kind of atom the type makes:
   - The name is what names the thing on the machine, and nothing the item only asks of it.
   - A name that can be two things on one machine takes a `Scope`, where the two are the machine's and the user's, as a setting of macOS is: `defaults@user:com.apple.dock/autohide`. Where they are two kinds of thing, as a Homebrew formula and a cask, the kind opens the name: `brew:cask/docker`.
   - Each atom beyond the thing itself takes an aspect.
   - A location comes from a `target-path` field, which is spelled one way.
5. Derive `PartialEq` and `Eq` on its atom, with a test beside the key's that holds when two atoms of one key agree. Two atoms of one key that are not equal are a key conflict, so an atom holds only what its item asks and how the thing is reached.
6. Say when its atom cannot be probed yet, in `ResourceType::cannot_probe_yet`, with a test beside it for each case in which it says so:
   - It is true of a probe's error that says something the atom rests on is not on the machine, such as the program the probe starts: `CommandError::program_not_found`.
   - It reads the error's variants and never a message's text. Where only a message could tell, it says no, and the probe has failed.
   - One type says yes where only a message could tell: `apt`, where apt refused an install's simulation and then could not build its package cache (`AptStateError::CacheNotBuilt`). That is a sources file an earlier item may mend, and memory apt was refused, which no item mends, and apt's code is one for both. A new type takes the rule above.
     - A no would fail the preview of a plan that mends the sources ahead of its packages, and `lusid apply` on a terminal starts no apply after a failed preview.
     - A yes has a cost where no item mends it. The preview answers unknown, so an apply may start. It applies the items ahead of the package, and then fails at the package's probe, by apt's words.
   - A probe under `sudo` that reads its answer from how a program exited asks with `Command::ask_under_sudo`, never with `Command::sudo`: `sudo` exits 1 where it ran nothing, so a plain exit of 1 says nothing of the program. A `sudo` that ran nothing is then the probe's error, and a program that is not there is a `program_not_found`. A type for Windows alone is the exception, as `winget` is: nothing starts `sudo` there, `Command::sudo` gives an administrator's worker the command as it is, and `ask_under_sudo` asks through `sh`, which Windows has none of. Its probe reads the outcome of the command `Command::sudo` gives.
   - A probe that can answer for a machine without the thing answers, with a state, and returns no error.
   - It decides nothing more. The run makes the atom unknown only in a preview, and only where something the atom requires is still to be applied.
7. Say what its atom does on a machine that is not booted, in `ResourceType::offline`, with a test beside it that holds the answer:
   - It is a pure function of the atom: `Offline::AsLive` where the probe and the operations only read and write files, or run a program that needs nothing running; `Offline::PlanError` where they need a running machine, or would leave in a root what must differ on every machine made from it.
   - `Offline::InPart` is for a type whose probe and operations themselves do less offline. Its `left` is what the atom wants of the part that is not applied, a `Left`, and `None` where the atom wants nothing of it. The run shows it beside the atom, so that an atom with no change and something left never reads as one that is as wanted. The probe asks `lusid_cmd::is_told_offline` and reads what a machine that is not booted can answer, and its state says what it did not read.
   - Give it its place in the table of the [resources reference](../docs/reference/resources.md#offline).
8. Say what its atom fetches, in `ResourceType::fetch`, with a test beside it that holds the answer for each kind of atom the type makes:
   - It is a pure function of the atom: `Fetch::Nothing` where the atom is made from the plan and the machine alone, and for an atom that wants its thing gone; `Fetch::Pinned` where what it fetches is named by its content or held to a digest, a fingerprint or the machine's lock.
   - `Fetch::NotPinned` refuses the run on a locked machine, with a `NotPinned` that says why and what would pin the fetch. An item that upgrades every package its manager holds answers so, as `apt-upgrade` does with `NotPinned::Upgrade`: an update of a locked machine is a new lock. So does an item that refreshes its manager's lists, as `apt-refresh` does with `NotPinned::Refresh`. An upgrade item and a refresh item of a manager whose packages no lock holds answer `NotPinned::PackageOfNoLock`, as `brew-upgrade`, `brew-refresh`, `pacman-upgrade` and `winget-upgrade` do. `Fetch::Floats` is a fetch that nothing pins and no lock refuses yet. A new type that fetches what nothing pins answers `NotPinned`, unless a decision says a locked machine takes it.
   - Give it its place in the table of the [resources reference](../docs/reference/resources.md#what-an-atom-fetches).
9. Say what lusid did first to the thing its atom manages, in `ResourceType::first`, with a test beside it that holds which probed states read as made:
   - It is a pure function of the atom and its first probe: `Did::Found` where `change` gives none, `Did::Made` where the change starts from nothing, and `Did::Changed` otherwise. `First::thing` holds that rule: the type hands it whether `change` gives none and whether the state is one of those it counts as nothing there.
   - A state that cannot say that nothing was there is not nothing there: the atom reads as changed.
   - An atom that wants a thing gone never reads as made, and the test holds what it reads.
   - A type whose one atom manages two things, as a unit's atom manages its enabling and its starting, gives a reading for each, as a variant of `First`.
   - Give it its row in the table of the [resources reference](../docs/reference/resources.md#what-lusid-did-first).
10. Say what undoes a thing of the type that lusid made, in `ResourceType::undo`, with a test beside it that holds the answer:
   - It is a pure function of what a managed set's entry says of the thing, a `Made`: its key, whether its item reached it under `sudo`, what lusid did first, what lusid last wrote, where the type says ([`Resource::wrote`]), and the packages an install added, for a package ([`ResourceType::added`], which a type whose things are packages gives).
   - It is one of three answers, an `Undo`.
   - `Undo::Remove` holds the atom that wants the thing gone, built from the entry, its key and for a package what its install added: a removal probes that atom and makes its change, so it does what an item that wants the thing gone does. The test holds that the atom's key is the entry's, and that its change of a thing that is there is a remove.
   - `Undo::Leave` where lusid is never to take a thing of the type back, since it may hold what lusid did not write, as a user's home does: the thing stays with no probe and no operation, the run says so, and an apply drops its entry.
   - `Undo::Wait` where the type's undo is not built, and for a key that is never made, as an aspect of a thing: the thing stays, and its entry waits.
   - Say beside it how far the removal reaches, in `ResourceType::undo_reach`, which has no default, and name the type in `ResourceChange::undo_reach`. `UndoReach::PathAlone` where the removal changes nothing but the one path the key names, as a file's and an empty directory's does. `UndoReach::Beyond` for every other, and for a type whose undo removes nothing. An apply held to a change set reads it: after a removal that reaches beyond its path, a file the run then writes is held to what it leaves alone (`lusid-apply/README.md`, "An approved change set").
   - An undo deletes on a reading of made, so its atom's probe reads the thing itself, and never through a link to something else.
   - An undo whose probe may find the thing there and not lusid's to take says so in `ResourceType::left`, and one that holds the thing against what lusid wrote has `ResourceType::wrote` say what to record. Each answers `None` unless the type gives it.
   - On a machine that is not booted the core asks the undo's atom `ResourceType::offline`: one that answers `Offline::PlanError` waits there, and one that applies in part has a probe that reads nothing of the part it leaves, so its change makes no operation that is nothing to do there.
   - Give it its row in the table of the [resources reference](../docs/reference/resources.md#a-types-undo).
11. Declare its params in its impl of `DeclaredParams`, beside the parser: `MEANS`, what the type manages, and `SHAPES`, each shape its params take, with a line for every param. This is the type's entry in the catalog:
   - A shape is what one arm of the parser reads: the params it asks for as required, and those it asks for as optional.
   - A shape that a param's value picks, as `state: "present"`, says so with `Shape::when`.
   - A type that takes no param declares one shape that holds none, as `apt-upgrade`, `apt-refresh`, `brew-refresh`, `brew-upgrade` and `pacman-upgrade` do. An item of a type with a shape that requires none may leave its `params` out (`takes_no_required_param` in `lusid-plan`): a shape that holds none, or one that holds optional params alone, as `winget-upgrade`'s holds `sudo`.
   - The parser asks for every key through the `StructFields` it is handed, and never calls `finish`: `ParseParams::parse_params` does.
12. Give it its line in `each_type` in [`src/catalog.rs`](./src/catalog.rs), in the order of the ids. That lists it in the catalog and puts it under the test that holds its shapes to its parser.
13. Give it its section in the [resources reference](../docs/reference/resources.md), which names every param and every state.
14. Add a variant to each of: `ResourceParams`, `Resource`, `ResourceState`, `ResourceStateError`, `ResourceChange`.
15. Thread it through the match arms in `src/lib.rs`, `Resource::key`, `Resource::offline`, `Resource::fetch`, `Resource::first`, `Resource::undo` and `ResourceStateError::cannot_probe_yet` among them. `Resource::leaves` and `ResourceChange::upgrades` each name every type, so a new one joins those that leave nothing and those whose change is no upgrade. An item that upgrades every package its manager holds says what it leaves in `ResourceType::leaves`, with an arm of its own in `Resource::leaves`, and gives its change's packages in `ResourceChange::upgrades`: the stop of an apply held to a change set then names each package with no more code. A type that reads a `host-path` holds it as the `SourceName` its `StructFields` gives, in its params, its atom, its change and its operation, and joins the name to the project's directory only where it reads the source (`SourceName::location`, with `Context::root` in a probe or an operation): a path on the worker's machine in any of those would make the change another change in the next start. It checks the source in `ResourceParams::validate_host_paths` and lists it in `ResourceParams::host_sources`, as a file or as a directory: a run in a dev VM or over SSH is staged the sources listed there, and finds no other.
16. Say where its atom starts `sudo`, in `Resource::under_sudo`, and its operations in `Operation::under_sudo`. That is the atom's side too. A type whose tool refuses root, as `brew`, `brew-refresh` and `brew-upgrade` do, answers neither there and says so in `Resource::never_as_root`: a worker that is root then refuses the atom by name before any probe.
17. Register the module in [`lusid-plan`](../plan) so plans can reference `@resource/<id>`.

## Notes

- Resource types implement `Display` for human-facing text. [`lusid-render`](../render) attaches a `Render` impl per type via its `display_render!` macro so the TUI can lower the structured wire to ratatui output.
