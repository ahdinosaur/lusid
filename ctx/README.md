# lusid-ctx

Shared runtime context for a lusid invocation.

A `Context` bundles:

- **`root`**: the plan root directory - resolved against when params declare relative `HostPath` inputs.
- **`Paths`**: platform-aware data / cache / runtime / state directories (XDG on Linux, `~/Library` on macOS, `%LOCALAPPDATA%` on Windows). On Windows, read from `%LOCALAPPDATA%` alone: data in `%LOCALAPPDATA%\lusid`, cache and runtime in `%LOCALAPPDATA%\lusid\cache`, and state in `%LOCALAPPDATA%\lusid\state`, for an administrator as for any user. The variable is refused by its name where it is not set, and where it is no path from a drive's root with its parts joined by one `\`. The machine's own directory there is another function, `Paths::windows_machines_dir`: `lusid` under the directory `%ProgramData%` names, held to the same rule, which the worker keeps the machine's sets under. On macOS, read from `$HOME` alone: data in `~/Library/Application Support/lusid`, cache and runtime in `~/Library/Caches/lusid`, and state in `~/Library/Application Support/lusid/state`, or in `/Library/Application Support/lusid` for root, whatever `$HOME` is. With no `$XDG_RUNTIME_DIR`, the Linux runtime directory is `/run/user/<uid>` from the real uid. With no `$XDG_STATE_HOME`, the Linux state directory is `/var/lib/lusid` for root, whatever `$HOME` is, and `$HOME/.local/state/lusid` for any other user. The worker keeps the records of its runs there. On Linux, an XDG variable that is empty counts as not set, and one that is no absolute path is refused, with an error that names it, where the XDG Base Directory Specification has it ignored. `$HOME` is read only where a directory needs it, and one that is not set, or is no absolute path, is refused by name too.
- **`HttpClient`**: a reusable HTTP client for resources that fetch remote content.
- **`Secrets`**: the run's decrypted secrets.
- **`Locked`**: what the machine's lock holds, each package's file and whether a source is at an instant, for the operations of a locked install. None on a machine that floats.

Construct once at the top of a run and hand it through to planning and apply.
