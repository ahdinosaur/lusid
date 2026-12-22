//! How a path on a machine is spelled, by the machine's system.
//!
//! Each rule reads a path's text and a system, and nothing of the machine
//! lusid runs on: a check on Linux holds a Windows entry's paths to the
//! Windows case. A path of the project is of the machine lusid runs on,
//! so its rules are asked with the build's own system
//! ([`is_relative`], [`name_in_project`]).

use std::path::{Path, PathBuf};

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

/// Whether `path` is relative, as a machine of `os` reads one: joined to
/// a directory, it leads from that directory.
///
/// Linux and macOS: it does not start with `/`.
///
/// Windows: it starts with no `\` and no `/`, and with no drive, a letter
/// and `:`. So a path from a drive's root as `C:\x`, one from a drive's
/// current directory as `C:x`, one from the current drive's root as `\x`
/// or `/x`, a UNC path and a device path are each not relative: joined to
/// a directory, each leads from elsewhere.
pub fn is_relative(os: OsKind, path: &str) -> bool {
    match os {
        OsKind::Linux | OsKind::Macos => !path.starts_with('/'),
        OsKind::Windows => {
            let from_a_drive = matches!(
                path.as_bytes(),
                [letter, b':', ..] if letter.is_ascii_alphabetic()
            );
            !from_a_drive && !path.starts_with(['\\', '/'])
        }
    }
}

/// The name of a file within a project, from `location`: where it lies
/// under the project's directory, as a machine of `os` writes a path. One
/// file has one name on every system, its parts joined by `/`.
///
/// Linux and macOS: as written. `/` joins a path's parts there, and a `\`
/// is a character of a part.
///
/// Windows: each `\` is a `/`. Either joins a path's parts there, and no
/// part holds one. A location that is no unicode is named with its other
/// units replaced.
pub fn name_in_project(os: OsKind, location: &Path) -> PathBuf {
    match os {
        OsKind::Linux | OsKind::Macos => location.to_path_buf(),
        OsKind::Windows => PathBuf::from(location.to_string_lossy().replace('\\', "/")),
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
    fn a_path_that_leads_from_a_root_or_a_drive_is_not_relative_by_its_system_s_own_rule() {
        for os in [OsKind::Linux, OsKind::Macos] {
            for path in [
                "",
                "motd",
                "files/motd",
                "./motd",
                "../motd",
                r"C:\motd",
                r"\motd",
            ] {
                assert!(is_relative(os, path), "{os}: {path:?}");
            }
            for path in ["/", "/etc/motd", "//etc"] {
                assert!(!is_relative(os, path), "{os}: {path:?}");
            }
        }
        let windows = OsKind::Windows;
        for path in [
            "",
            "motd",
            "files/motd",
            r"files\motd",
            r".\motd",
            r"..\motd",
            "1:motd",
        ] {
            assert!(is_relative(windows, path), "{path:?}");
        }
        for (path, named) in [
            (r"C:\motd", "a path from a drive's root"),
            ("c:/motd", "a path from a drive's root"),
            ("C:motd", "a path from a drive's current directory"),
            ("C:", "a drive"),
            (r"\motd", "a path from the current drive's root"),
            ("/motd", "a path from the current drive's root"),
            (r"\\server\share\motd", "a UNC path"),
            (r"\\?\C:\motd", "a device path"),
        ] {
            assert!(!is_relative(windows, path), "{named}: {path:?}");
        }
    }

    #[test]
    fn a_file_in_a_project_is_named_with_a_slash_between_its_parts_whichever_system_wrote_its_location()
     {
        let named = |os, location: &str| name_in_project(os, Path::new(location));
        let name = PathBuf::from("plans/web.lusid");
        assert_eq!(named(OsKind::Windows, r"plans\web.lusid").as_os_str(), name);
        assert_eq!(named(OsKind::Windows, "plans/web.lusid").as_os_str(), name);
        assert_eq!(
            named(OsKind::Windows, r"plans\site/web.lusid").as_os_str(),
            "plans/site/web.lusid"
        );
        for os in [OsKind::Linux, OsKind::Macos] {
            assert_eq!(named(os, "plans/web.lusid").as_os_str(), name, "{os}");
            // A `\` is a character of a file's name there.
            assert_eq!(
                named(os, r"plans/we\b.lusid").as_os_str(),
                r"plans/we\b.lusid",
                "{os}"
            );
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
