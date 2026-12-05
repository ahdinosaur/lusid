# lusid-ctx

Shared runtime context for a lusid invocation.

A `Context` bundles:

- **`root`**: the plan root directory - resolved against when params declare relative `HostPath` inputs.
- **`Paths`**: platform-aware data / cache / runtime / state directories (XDG on Linux, `~/Library` on macOS, `%LOCALAPPDATA%` / `%TEMP%` on Windows). With no `$XDG_RUNTIME_DIR`, the Linux runtime directory is `/run/user/<uid>` from the real uid. With no `$XDG_STATE_HOME`, the Linux state directory is `/var/lib/lusid` for root, whatever `$HOME` is, and `$HOME/.local/state/lusid` for any other user. The worker keeps the records of its runs there.
- **`HttpClient`**: a reusable HTTP client for resources that fetch remote content.

Construct once at the top of a run and hand it through to planning and apply.
