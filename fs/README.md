# lusid-fs

Async filesystem helpers for lusid operations and resources.

Each function wraps a `tokio::fs` / `nix` / `filetime` call and maps the underlying error into a rich [`FsError`] variant that always carries the offending path - so error messages don't need to re-construct context downstream.

- **`write_file_atomic` / `copy_file_atomic`** - write to a sibling temp file, copy metadata (from destination and source respectively), and rename. Readers never observe a partial write.
- **`write_file_durable` / `sync_dir_all` / `sync_path`** - the writes that hold across a machine that goes down: a temp file synced before its rename and the directory after, and a directory tree synced whole. The atomic writes sync nothing, so they hold across a process that is cut and no more. Each sync waits on the disk, so these are for the few files something else is read from, and no operation on a managed machine calls one.
- **`change_owner` / `change_owner_by_id`** - Unix-only uid/gid changes, resolving user/group names via `nix`.
- **`copy_dir`** - shells out to `cp`, with the flags `tools::copy_tree_flags` gives for the system.
- **`tools`** - what a system's own tools are handed for a copy of a tree and for a link made over a path: one function for each, with a case for Linux and one for macOS.
