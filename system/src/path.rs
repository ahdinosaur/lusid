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
/// for the drive's root itself. Each part is a name Windows takes as it is
/// written ([`is_windows_name`]): a part that ends in a period is the part
/// without it there, so a second spelling, and a part that holds a `:`
/// names a stream of a file and no file.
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
        OsKind::Windows => after_a_drive_s_root(path)
            .is_some_and(|parts| parts.is_empty() || parts.split('\\').all(is_windows_name)),
    }
}

/// Whether `name` is a name Windows gives a file or a directory as it is
/// written: one part of a path.
///
/// It is not empty, `.` or `..`. It holds none of `< > : " / \ | ? *` and
/// no character below U+0020. It does not end in a space or a period,
/// which Windows drops from a name. And it is no device's name, with an
/// extension or without: `CON`, `PRN`, `AUX`, `NUL`, and `COM` or `LPT`
/// before one of the digits `1` to `9` or of the superscripts `¹`, `²`
/// and `³`, in any case. The list is Microsoft's, of "Naming Files,
/// Paths, and Namespaces".
///
/// Read on Windows 11 26H2: each character and each ending refused here
/// made no file of that name, and a device's name at the end of a full
/// path, as `CON`, made a plain file. The rule refuses a device's name
/// all the same: Microsoft's page keeps it for every release, and an
/// entry may declare Windows 10.
///
/// Two names that pass may differ by case alone, which names one file
/// there by default.
pub fn is_windows_name(name: &str) -> bool {
    const NOT_IN_A_NAME: [char; 9] = ['<', '>', ':', '"', '/', '\\', '|', '?', '*'];
    const DEVICES: [&str; 4] = ["CON", "PRN", "AUX", "NUL"];
    // A device's name stands before the first period, and spaces that
    // end it there do not count.
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let is_a_port = |port: &str| {
        let mut letters = stem.chars();
        let number = letters.next_back();
        matches!(number, Some('1'..='9' | '¹' | '²' | '³'))
            && letters.as_str().eq_ignore_ascii_case(port)
    };
    let is_a_device = DEVICES
        .iter()
        .any(|device| stem.eq_ignore_ascii_case(device))
        || is_a_port("COM")
        || is_a_port("LPT");
    !matches!(name, "" | "." | "..")
        && !name.contains(|character| NOT_IN_A_NAME.contains(&character) || character < ' ')
        && !name.ends_with([' ', '.'])
        && !is_a_device
}

/// Whether `one` and `other` name one entry of a directory on a machine
/// of `os`. On Linux two names are one where their text is the same. On
/// Windows a name is read in any case by default, so two that differ by
/// case alone are one there.
///
/// Note(cc): macOS is held to Linux's rule here, as it was before this
/// function. A Mac's default volume reads a name in any case too, so a
/// `keep_only` there removes an entry that differs from a kept name by
/// case alone. Give macOS the Windows case once that is read on a Mac.
///
/// Windows folds case by a table of its own, which this does not hold:
/// two names are one here where their capitals or their small letters
/// are the same, as Unicode gives them. It is for a caller that must not
/// take one entry for another's absence, as a list of entries to keep.
pub fn is_same_name(os: OsKind, one: &str, other: &str) -> bool {
    match os {
        OsKind::Linux | OsKind::Macos => one == other,
        OsKind::Windows => {
            one == other
                || one.to_uppercase() == other.to_uppercase()
                || one.to_lowercase() == other.to_lowercase()
        }
    }
}

/// The separator between the parts of a path, as a machine of `os` writes
/// one that passes [`is_one_spelling`].
fn separator(os: OsKind) -> char {
    match os {
        OsKind::Linux | OsKind::Macos => '/',
        OsKind::Windows => '\\',
    }
}

/// The parts of `path` that follow `directory`, where `path` lies under
/// it, as a machine of `os` writes the two: each in its one spelling
/// ([`is_one_spelling`]). `None` for a path that is not under the
/// directory, and for the directory itself.
///
/// The two are compared by their text. On Windows two spellings that
/// pass may differ by case alone, and such a path reads here as not
/// under the directory.
fn parts_under<'path>(os: OsKind, directory: &str, path: &'path str) -> Option<&'path str> {
    let separator = separator(os);
    // A root ends in the separator, and any other directory does not.
    let under = path.strip_prefix(directory.trim_end_matches(separator))?;
    under
        .strip_prefix(separator)
        .filter(|parts| !parts.is_empty())
}

/// The first of the parts [`parts_under`] gives, and whether it is the
/// only one: the entry of `directory` that `path` is, or lies under.
pub fn entry_under<'path>(
    os: OsKind,
    directory: &str,
    path: &'path str,
) -> Option<(&'path str, bool)> {
    let parts = parts_under(os, directory, path)?;
    let entry = parts.split(separator(os)).next()?;
    (!entry.is_empty()).then_some((entry, entry.len() == parts.len()))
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
            r"C:\Users\..ada\...b",
            r"C:\Users\ada\.config",
            r"C:\Users\a b\c$d",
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
            (r"C:\Users\D:\me", "a part that names a drive"),
            (r"C:\Users\ada\motd:stream", "a part that names a stream"),
            (r"C:\Users\ada.", "a part that ends in a period"),
            (r"C:\Users\ada \motd", "a part that ends in a space"),
            (r"C:\Users\ada\...", "a part of periods alone"),
            (r"C:\Users\ada\a*b", "a part with a wildcard"),
            (r"C:\Users\ada\NUL", "a part that is a device's name"),
            (r"C:\Users\ada\con.txt", "a device's name with an extension"),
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
    fn a_windows_name_holds_no_character_windows_keeps_for_itself_ends_in_no_space_or_period_and_is_no_device_s()
     {
        for name in [
            "motd", "a b", ".config", "..ada", "a.b.c", "c$d", "motd.CON", "COM0", "COM10", "LPT",
            "COM⁴", "¹", "CONSOLE", "nul1", "é",
        ] {
            assert!(is_windows_name(name), "{name:?}");
        }
        for name in [
            "",
            ".",
            "..",
            "...",
            "a<b",
            "a>b",
            "a:b",
            "D:",
            "a\"b",
            "a/b",
            r"a\b",
            "a|b",
            "a?b",
            "a*b",
            "a\0b",
            "a\tb",
            "a\u{1f}b",
            "motd.",
            "motd ",
            "CON",
            "con",
            "PRN",
            "AUX",
            "NUL",
            "nul.txt",
            "NUL .txt",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt9",
            "COM¹",
            "com².txt",
            "LPT³",
        ] {
            assert!(!is_windows_name(name), "{name:?}");
        }
    }

    // Rests on what Windows makes of a name, which a Windows machine alone
    // shows.
    #[cfg(windows)]
    #[test]
    fn windows_makes_a_file_under_a_name_the_rule_takes_and_under_no_name_the_rule_refuses_for_a_character_or_for_its_end()
     {
        let dir = tempfile::tempdir().expect("make the scratch directory");
        let dir = dir.path();
        let names_there = || -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(dir)
                .expect("read the scratch directory")
                .map(|entry| entry.expect("an entry").file_name())
                .map(|name| name.to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        let taken = [
            "motd", "a b", ".config", "..ada", "a.b.c", "c$d", "motd.CON",
        ];
        for name in taken {
            assert!(is_windows_name(name), "{name:?}");
            std::fs::write(dir.join(name), b"x")
                .unwrap_or_else(|error| panic!("{name:?}: {error}"));
        }
        let mut expected: Vec<String> = taken.iter().map(|name| (*name).to_owned()).collect();
        expected.sort();
        assert_eq!(names_there(), expected);

        // Each of these fails, or writes a file of another name, one of
        // those above: none adds its own name to the directory. A device's
        // name is not among them: this machine made a plain file of
        // `CON`, and the rule refuses it for the releases that do not.
        for name in [
            "a<b",
            "a>b",
            "motd:stream",
            "a\"b",
            "a|b",
            "a?b",
            "a*b",
            "a\tb",
            "motd.",
            "motd ",
            "...",
        ] {
            assert!(!is_windows_name(name), "{name:?}");
            let _ = std::fs::write(dir.join(name), b"x");
            assert_eq!(names_there(), expected, "{name:?}");
        }
    }

    #[test]
    fn two_names_that_differ_by_case_alone_are_one_entry_on_windows_and_two_on_linux_and_on_macos()
    {
        for (one, other) in [
            ("Notes", "notes"),
            ("MOTD.TXT", "motd.txt"),
            ("Ärger", "ÄRGER"),
        ] {
            assert!(is_same_name(OsKind::Windows, one, other), "{one} {other}");
            for os in [OsKind::Linux, OsKind::Macos] {
                assert!(!is_same_name(os, one, other), "{os}: {one} {other}");
            }
        }
        for os in [OsKind::Linux, OsKind::Macos, OsKind::Windows] {
            assert!(is_same_name(os, "notes", "notes"), "{os}");
            assert!(!is_same_name(os, "notes", "note"), "{os}");
            assert!(!is_same_name(os, "notes", "notes.txt"), "{os}");
        }
    }

    #[test]
    fn a_path_under_a_directory_gives_its_parts_beyond_it_by_its_system_s_separator() {
        for os in [OsKind::Linux, OsKind::Macos] {
            assert_eq!(parts_under(os, "/srv", "/srv/a/b"), Some("a/b"), "{os}");
            assert_eq!(
                entry_under(os, "/srv", "/srv/a/b"),
                Some(("a", false)),
                "{os}"
            );
            assert_eq!(entry_under(os, "/srv", "/srv/a"), Some(("a", true)), "{os}");
            assert_eq!(entry_under(os, "/", "/srv"), Some(("srv", true)), "{os}");
            for not_under in ["/srv", "/srvx/a", "/other/a", "/srv/", r"/srv\a"] {
                assert_eq!(
                    entry_under(os, "/srv", not_under),
                    None,
                    "{os}: {not_under}"
                );
            }
        }
        let windows = OsKind::Windows;
        assert_eq!(parts_under(windows, r"C:\srv", r"C:\srv\a\b"), Some(r"a\b"));
        assert_eq!(
            entry_under(windows, r"C:\srv", r"C:\srv\a\b"),
            Some(("a", false))
        );
        assert_eq!(
            entry_under(windows, r"C:\srv", r"C:\srv\a"),
            Some(("a", true))
        );
        assert_eq!(entry_under(windows, r"C:\", r"C:\srv"), Some(("srv", true)));
        for not_under in [
            r"C:\srv",
            r"C:\srvx\a",
            r"D:\srv\a",
            r"C:\srv\",
            "C:\\srv/a",
            // Another spelling of a path under it, by case alone.
            r"c:\SRV\a",
        ] {
            assert_eq!(
                entry_under(windows, r"C:\srv", not_under),
                None,
                "{not_under}"
            );
        }
        // The other system's separator joins no parts.
        assert_eq!(entry_under(windows, "/srv", "/srv/a"), None);
        assert_eq!(entry_under(OsKind::Linux, r"C:\srv", r"C:\srv\a"), None);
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
