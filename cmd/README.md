# lusid-cmd

Thin wrapper around `tokio::process::Command` used by lusid operations.

- **Stdio routing.** `stdout(bool)` / `stderr(bool)` flip between piped (captured) and inherited (streamed to parent).
- **`sudo()`.** Rewraps as `sudo -A <cmd>`, forwarding explicitly-set env vars and the working dir. With `-A`, `sudo` reads no terminal: where it wants a password it runs the askpass helper the process named with `sudo_asks_through`, handed to it as `SUDO_ASKPASS` with `LUSID_ASKPASS` set beside it, and where it wants none it runs no helper. The mark's value tells the helper what it has to give: `1` under `sudo()`, nothing. `sudo_given_its_password()` wraps the same way with the mark `stdin`, for the one command a run authenticates with: there the helper takes the password from the stdin the command was started with, which whoever started it writes. A process that named none hands `sudo` no `SUDO_ASKPASS`, its own environment's included, so a `sudo` that wants a password refuses by name, unless the machine's `sudo.conf` names a helper of its own (`Path askpass`).
- **`handle()`.** Returns the exit status as a value, for commands where a non-zero exit is meaningful (e.g. an `is_installed` probe).
- **`FromStr` via `shell-words`.** Plan authors write command strings; lusid parses them into program + args.
- **`new_sh()`.** Shortcut for `sh -c "..."` when shell features are needed.
