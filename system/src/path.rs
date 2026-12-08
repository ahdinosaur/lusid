//! How a path on a machine is spelled.

/// Whether the absolute `path` is the one spelling of its location that its
/// text alone can settle: no `.` or `..` part, no empty part, so no `//`,
/// and no `/` at its end, but for `/` itself.
///
/// The other spellings are refused, not rewritten. Taking a `..` out by the
/// text names another file where the part before it is a symlink, and a `/`
/// at the end asks that the path be a directory. No symlink is followed, so
/// two paths that pass may still reach one file.
pub fn is_one_spelling(path: &str) -> bool {
    path == "/"
        || path.strip_prefix('/').is_some_and(|parts| {
            parts
                .split('/')
                .all(|part| !matches!(part, "" | "." | ".."))
        })
}
