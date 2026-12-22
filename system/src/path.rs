//! How a path on a machine is spelled, by the machine's system.
//!
//! Each rule reads a path's text and a system, and nothing of the machine
//! lusid runs on: a check on Linux holds a Windows entry's paths to the
//! Windows case.

use crate::OsKind;

/// Whether `path` starts at a root, as a machine of `os` writes one.
///
/// Linux and macOS: it starts with `/`.
///
/// Windows: it starts with a drive's root, a letter, `:` and `\`, as
/// `C:\`. So a path with no drive, a path from a drive's current
/// directory as `C:x`, a UNC path as `\\server\share`, and a device path
/// as `\\?\C:\x` or `\\.\C:\x`, each start at none.
pub fn is_absolute(os: OsKind, path: &str) -> bool {
    match os {
        OsKind::Linux | OsKind::Macos => path.starts_with('/'),
        OsKind::Windows => after_a_drive_s_root(path).is_some(),
    }
}

/// Whether `path` is absolute ([`is_absolute`]) and is the one spelling
/// of its location that its text alone can settle, on a machine of `os`.
///
/// Linux and macOS: no `.` or `..` part, no empty part, so no `//`, and no
/// `/` at its end, but for `/` itself.
///
/// Windows: after the drive's root, parts joined by one `\`. No `/`, no
/// `.` or `..` part, no empty part, so no `\\`, and no `\` at its end, but
/// for the drive's root itself.
///
/// The other spellings are refused, not rewritten. Taking a `..` out by the
/// text names another file where the part before it is a symlink, and a
/// separator at the end asks that the path be a directory. No symlink is
/// followed, so two paths that pass may still reach one file. On Windows
/// two paths that pass may also differ by case alone, the drive's letter
/// among them, and the text does not settle whether they are one file.
pub fn is_one_spelling(os: OsKind, path: &str) -> bool {
    let no_other_spelling = |part: &str| !matches!(part, "" | "." | "..");
    match os {
        OsKind::Linux | OsKind::Macos => {
            path == "/"
                || path
                    .strip_prefix('/')
                    .is_some_and(|parts| parts.split('/').all(no_other_spelling))
        }
        OsKind::Windows => after_a_drive_s_root(path).is_some_and(|parts| {
            parts.is_empty() || (!parts.contains('/') && parts.split('\\').all(no_other_spelling))
        }),
    }
}

/// What follows the drive's root `path` starts with, or `None` where it
/// starts with none.
fn after_a_drive_s_root(path: &str) -> Option<&str> {
    match path.as_bytes() {
        [letter, b':', b'\\', ..] if letter.is_ascii_alphabetic() => Some(&path[3..]),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_unix_path_is_spelled_one_way_on_linux_and_on_macos_alike() {
        for os in [OsKind::Linux, OsKind::Macos] {
            for path in ["/", "/srv", "/srv/deploy", "/srv/a.b/..c", r"/srv/a\b"] {
                assert!(is_absolute(os, path), "{os}: {path:?}");
                assert!(is_one_spelling(os, path), "{os}: {path:?}");
            }
            for path in ["/srv/", "//srv", "/srv//x", "/srv/./x", "/srv/../x", "/.."] {
                assert!(is_absolute(os, path), "{os}: {path:?}");
                assert!(!is_one_spelling(os, path), "{os}: {path:?}");
            }
            for path in ["", "srv", "./srv", r"C:\Users\ada", r"\srv"] {
                assert!(!is_absolute(os, path), "{os}: {path:?}");
                assert!(!is_one_spelling(os, path), "{os}: {path:?}");
            }
        }
    }

    #[test]
    fn a_windows_path_it_takes_starts_at_a_drive_s_root_with_its_parts_joined_by_one_backslash() {
        let windows = OsKind::Windows;
        for path in [
            r"C:\",
            r"C:\Users",
            r"C:\Users\ada",
            r"d:\Program Files\lusid\a.b",
            r"C:\Users\..ada\...",
        ] {
            assert!(is_absolute(windows, path), "{path:?}");
            assert!(is_one_spelling(windows, path), "{path:?}");
        }
    }

    #[test]
    fn a_windows_path_is_refused_for_each_thing_the_rule_names() {
        let windows = OsKind::Windows;
        // Each starts at a drive's root, and is another spelling.
        for (path, named) in [
            (r"C:\Users/ada", "a `/`"),
            (r"C:\Users\.\ada", "a `.` part"),
            (r"C:\Users\..\ada", "a `..` part"),
            (r"C:\..", "a `..` part"),
            (r"C:\Users\\ada", "an empty part"),
            (r"C:\\Users", "an empty part"),
            (r"C:\Users\ada\", "a `\\` at its end"),
        ] {
            assert!(is_absolute(windows, path), "{named}: {path:?}");
            assert!(!is_one_spelling(windows, path), "{named}: {path:?}");
        }
        // Each starts at no drive's root.
        for (path, named) in [
            (r"\\server\share\ada", "a UNC path"),
            (r"\\?\C:\Users\ada", "a device path"),
            (r"\\.\C:\Users\ada", "a device path"),
            (r"\\?\UNC\server\share", "a device path"),
            ("C:/Users/ada", "a `/` after the drive"),
            (r"C:Users\ada", "a path from a drive's current directory"),
            ("C:", "a drive with no root"),
            (r"\Users\ada", "a path with no drive"),
            (r"Users\ada", "a relative path"),
            (r"1:\Users", "a drive that is no letter"),
            (r"CD:\Users", "a drive of two letters"),
            ("/home/ada", "a Unix path"),
            ("", "the empty path"),
        ] {
            assert!(!is_absolute(windows, path), "{named}: {path:?}");
            assert!(!is_one_spelling(windows, path), "{named}: {path:?}");
        }
    }

    #[test]
    fn the_case_that_holds_a_path_is_the_system_named_and_never_the_one_the_test_runs_on() {
        let (unix, windows) = ("/home/ada", r"C:\Users\ada");
        for os in OsKind::all() {
            let takes_windows = *os == OsKind::Windows;
            assert_eq!(is_one_spelling(*os, windows), takes_windows, "{os}");
            assert_eq!(is_one_spelling(*os, unix), !takes_windows, "{os}");
        }
    }
}
