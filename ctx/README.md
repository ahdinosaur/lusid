# lusid-ctx

Shared runtime context for a lusid invocation.

A `Context` bundles:

- **`root`**: the plan root directory - resolved against when params declare relative `HostPath` inputs.
- **`Paths`**: platform-aware data / cache / runtime directories (XDG on Linux, `~/Library` on macOS, `%LOCALAPPDATA%` / `%TEMP%` on Windows). With no `$XDG_RUNTIME_DIR`, the Linux runtime directory is `/run/user/<uid>` from the real uid.
- **`HttpClient`**: a reusable HTTP client for resources that fetch remote content.

Construct once at the top of a run and hand it through to planning and apply.
