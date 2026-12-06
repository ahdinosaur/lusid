# lusid-params

Parameter schemas, validation, and typed parsing for lusid plans.

## Components

- **Schema** (`ParamType`, `ParamField`, `ParamTypes`) - what shape of value is accepted. `ParamTypes` is either a `Struct` or a `Union` of struct cases. Parsed from the plan's Rimu source via `FromRimu`.
- **`validate()`** - checks user-supplied values against a plan's schema *and* coerces string-shaped paths into typed `Value::HostPath` / `Value::TargetPath` before forwarding to `setup`. Unions use first-match (declaration order).
- **Parser** (`ParseParams`, `StructFields`, the `parse_*` helpers) - resource-boundary, one-pass conversion from `Spanned<Value>` to a typed `Params` struct. `StructFields` keeps each key a parser asked for (`asked`), so what a parser takes can be read from the parser.
- **Declared params** (`DeclaredParams`, `Shape`, `Param`, `Kind`) - what a resource type's params are, as data a program can read, in one impl with the parser that reads them. Each `@resource/<id>` resource implements `DeclaredParams`, which gives it `ParseParams`. An `@operation/<id>` implements `ParseParams` itself.

## Path types

- `HostPath` - local-machine path. Accepts a typed `Value::HostPath` or a relative `Value::String`; strings are rewritten to a typed `Value::HostPath` resolved against the value's span source (or `ParamsContext::root_path` if the span has none - e.g. CLI-supplied `--params`). At the resource boundary, `parse_host_path` spells the path one way by its text (`resolve_by_text`): each `.` dropped and each `..` taken out with the part before it, and a `..` that follows a symlink refused. A parser reads a `host-path` field through `StructFields`, which gives the name of the source the path leads to, a `SourceName`: its place in the project `ParamsContext` holds the directory of, or the absolute path of a source outside it. The name is what a resource holds and sends, and `SourceName::location` says where a machine holds the source.
- `TargetPath` - absolute path on the managed host. Accepts a typed `Value::TargetPath` or an absolute `Value::String` (no resolution - target paths live on the managed host). `parse_target_path` also refuses a second spelling of one location: a `.` or `..` part, an empty part, or a `/` at the end. It holds both boundaries: a resource's params, and a plan's declared params in `validate()`, where the error is `ValidateValueError::TargetPath` at the value the caller wrote.

## Spans

Schemas, values, and errors carry `Spanned<T>` so diagnostics point at the offending plan line. When adding error variants, prefer `Spanned<Error>` over bare `Error`.
