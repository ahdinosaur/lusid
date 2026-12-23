# lusid-params

Parameter schemas, validation, and typed parsing for lusid plans.

## Components

- **Schema** (`ParamType`, `ParamField`, `ParamTypes`) - what shape of value is accepted. `ParamTypes` is either a `Struct` or a `Union` of struct cases. Parsed from the plan's Rimu source via `FromRimu`.
- **`validate()`** - checks user-supplied values against a plan's schema *and* coerces string-shaped paths into typed `Value::HostPath` / `Value::TargetPath` before forwarding to `setup`. Unions use first-match (declaration order). Its error names each param that failed and says why, as a resource's parse error says it for the same value. A value of the wrong type is said by the type it wants and the value it got. A union that took no case says what each case refused.
- **Parser** (`ParseParams`, `StructFields`, the `parse_*` helpers) - resource-boundary, one-pass conversion from `Spanned<Value>` to a typed `Params` struct. `StructFields` keeps each key a parser asked for (`asked`), so what a parser takes can be read from the parser.
- **Declared params** (`DeclaredParams`, `Shape`, `Param`, `Kind`) - what a resource type's params are, as data a program can read, in one impl with the parser that reads them. Each `@resource/<id>` resource implements `DeclaredParams`, which gives it `ParseParams`. An `@operation/<id>` implements `ParseParams` itself.

## Path types

- `HostPath` - local-machine path. Accepts a typed `Value::HostPath` or a relative `Value::String`; strings are rewritten to a typed `Value::HostPath` resolved against the value's span source (or `ParamsContext::root_path` if the span has none - e.g. CLI-supplied `--params`). A string that leads outside the project `ParamsContext` holds the directory of is refused (`leaves_project`). At the resource boundary, `parse_host_path` refuses a path that leads outside the project, typed or a string, and spells the path one way by its text (`resolve_by_text`): each `.` dropped and each `..` taken out with the part before it, and a `..` that follows a symlink refused. A parser reads a `host-path` field through `StructFields`, which gives the name of the source the path leads to, a `SourceName`: its place in the project. The name is what a resource holds and sends, and `SourceName::location` says where a machine holds the source.
- `TargetPath` - absolute path on the managed host. Accepts a typed `Value::TargetPath` or an absolute `Value::String` (no resolution - target paths live on the managed host). `parse_target_path` takes the system the plan is for, which `ParamsContext` holds beside the project's directory (`ParamsContext::os`), and holds the path to that system's rule (`is_one_spelling` in [`lusid-system`](../system)): a Unix path for Linux and macOS, and a path from a drive's root, as `C:\Users\ada`, for Windows. The other system's path is refused. It also refuses a second spelling of one location: a `.` or `..` part, an empty part, or a separator at the end. It holds both boundaries: a resource's params, and a plan's declared params in `validate()`, where the error is `ValidateValueError::Parse` at the value the caller wrote. That variant holds a resource's own `ParseError` for a path param, so a plan's param and a resource's are refused in the same words: an absolute string for a `host-path` too.

## Spans

Schemas, values, and errors carry `Spanned<T>` so diagnostics point at the offending plan line. When adding error variants, prefer `Spanned<Error>` over bare `Error`.
