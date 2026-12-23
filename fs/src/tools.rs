//! What lusid hands a system's own tools for a copy of a tree and for a
//! link made over a path, by system.
//!
//! GNU's `cp` and `mv` take flags the tools macOS ships do not, so each
//! command's arguments come from one function with a case for each
//! system. A case is a plain function of the system, built on every
//! system, and [`OsKind::BUILT_FOR`] picks the one a build runs.

use lusid_system::{NoWindowsCase, OsKind};

/// Whether a read or a write of a file or a directory whose item is
/// marked `sudo` goes to the system's tools, started under `sudo`, or is
/// this process's own.
pub fn starts_a_tool_under_sudo(sudo: bool) -> bool {
    starts_a_tool_under_sudo_on(OsKind::BUILT_FOR, sudo)
}

/// [`starts_a_tool_under_sudo`] for `os`.
///
/// Linux and macOS: the mark says it. The worker is some user's, and
/// what only root reaches is reached by a tool that `sudo` starts.
///
/// Windows: never. Lusid starts no `sudo` there, and no tool for a file
/// or a directory. A worker holds the rights it was started with, and
/// its run takes the side they give, so a marked item is reached by an
/// administrator's worker alone, which reads and writes it itself.
pub fn starts_a_tool_under_sudo_on(os: OsKind, sudo: bool) -> bool {
    match os {
        OsKind::Linux | OsKind::Macos => sudo,
        OsKind::Windows => false,
    }
}

/// The flags `cp` takes for a copy of a directory tree, before its two
/// paths: the tree whole, with each link in it copied as a link.
pub fn copy_tree_flags() -> Result<&'static [&'static str], NoWindowsCase> {
    copy_tree_flags_on(OsKind::BUILT_FOR)
}

/// [`copy_tree_flags`] for `os`.
///
/// macOS: cp(1) there has `-R` and no `--recursive`. Under `-R` its `-P`
/// follows no link, which the page says is the default, and it is said
/// here so the links hold by the arguments. Of a source that ends in `/`
/// the page copies what the directory holds, where GNU's copies the
/// directory.
///
/// Windows: lusid starts no `cp` there. Its copy of a tree is this
/// crate's own, with no tool of the machine's (`copy_dir`), so the case
/// takes neither of the others, and refuses by name.
pub fn copy_tree_flags_on(os: OsKind) -> Result<&'static [&'static str], NoWindowsCase> {
    match os {
        OsKind::Linux => Ok(&["--recursive"]),
        OsKind::Macos => Ok(&["-R", "-P"]),
        OsKind::Windows => Err(NoWindowsCase {
            piece: "a tree's copy by `cp`",
        }),
    }
}

/// The `sh -c` script that makes a link to `$0` at `$2`: it makes the
/// link at `$1`, a path beside `$2`, and renames it over `$2`. So `$2`
/// is the old thing or the new link at every instant, and never
/// nothing. The rename is rename(2)'s: over a link, a link to a
/// directory among them, and over a file. A directory at `$2` fails it,
/// and nothing is put inside that directory.
pub fn link_over_script() -> Result<&'static str, NoWindowsCase> {
    link_over_script_on(OsKind::BUILT_FOR)
}

/// [`link_over_script`] for `os`.
///
/// Linux: GNU's `mv -T` never takes the target as a directory to move
/// into.
///
/// macOS: mv(1) there has no `-T`. Its `-h` keeps a move from following
/// a link to a directory at the target, and a directory itself at the
/// target still takes the source inside it. No flag of that page gives
/// the rename alone, so the script asks `perl` for its `rename`, which
/// perlfunc(1) sends to rename(2). A machine with no `perl` fails the
/// operation by the shell's own word for it, and leaves the link at
/// `$1`.
///
/// Windows: lusid makes no link there. The case takes neither of the
/// others, and refuses by name.
pub fn link_over_script_on(os: OsKind) -> Result<&'static str, NoWindowsCase> {
    match os {
        OsKind::Linux => Ok(r#"ln -s -- "$0" "$1" && mv -Tf "$1" "$2""#),
        OsKind::Macos => Ok(
            r#"ln -s -- "$0" "$1" && perl -e 'rename($ARGV[0], $ARGV[1]) or die "$ARGV[1]: $!\n"' -- "$1" "$2""#,
        ),
        OsKind::Windows => Err(NoWindowsCase {
            piece: "a link made over a path",
        }),
    }
}

#[cfg(test)]
mod tests {
    // Rests on a system's own `cp` and `sh`, which Unix alone has: the
    // tests that run a case's command.
    #[cfg(unix)]
    use std::path::Path;
    // Rests on a system's own `cp` and `sh`, as the tests that use it do.
    #[cfg(unix)]
    use std::process::Command;

    use super::*;

    #[test]
    fn a_marked_item_goes_to_a_tool_under_sudo_on_linux_and_on_macos_and_is_this_process_s_own_on_windows()
     {
        for os in [OsKind::Linux, OsKind::Macos] {
            assert!(starts_a_tool_under_sudo_on(os, true), "{os}");
            assert!(!starts_a_tool_under_sudo_on(os, false), "{os}");
        }
        for sudo in [true, false] {
            assert!(!starts_a_tool_under_sudo_on(OsKind::Windows, sudo));
            assert_eq!(
                starts_a_tool_under_sudo(sudo),
                starts_a_tool_under_sudo_on(OsKind::BUILT_FOR, sudo)
            );
        }
    }

    #[test]
    fn the_copy_of_a_tree_takes_each_system_s_own_flags() {
        assert_eq!(copy_tree_flags_on(OsKind::Linux).unwrap(), ["--recursive"]);
        assert_eq!(copy_tree_flags_on(OsKind::Macos).unwrap(), ["-R", "-P"]);
        assert_eq!(copy_tree_flags(), copy_tree_flags_on(OsKind::BUILT_FOR));
    }

    #[test]
    fn the_copy_of_a_tree_for_macos_takes_no_flag_gnu_alone_has() {
        for flag in copy_tree_flags_on(OsKind::Macos).unwrap() {
            assert!(!flag.starts_with("--"), "{flag}");
        }
    }

    #[test]
    fn a_tree_s_copy_by_cp_and_a_link_over_a_path_are_each_refused_for_windows_by_name() {
        let copy = copy_tree_flags_on(OsKind::Windows).unwrap_err();
        assert_eq!(
            copy.to_string(),
            "lusid has no Windows case of a tree's copy by `cp` yet"
        );
        let link = link_over_script_on(OsKind::Windows).unwrap_err();
        assert_eq!(
            link.to_string(),
            "lusid has no Windows case of a link made over a path yet"
        );
    }

    #[test]
    fn the_link_over_a_path_takes_each_system_s_own_script() {
        assert_eq!(
            link_over_script_on(OsKind::Linux).unwrap(),
            r#"ln -s -- "$0" "$1" && mv -Tf "$1" "$2""#
        );
        assert_eq!(
            link_over_script_on(OsKind::Macos).unwrap(),
            r#"ln -s -- "$0" "$1" && perl -e 'rename($ARGV[0], $ARGV[1]) or die "$ARGV[1]: $!\n"' -- "$1" "$2""#
        );
        assert_eq!(link_over_script(), link_over_script_on(OsKind::BUILT_FOR));
    }

    #[test]
    fn the_link_over_a_path_for_macos_runs_no_mv_and_takes_no_flag_gnu_alone_has() {
        let script = link_over_script_on(OsKind::Macos).unwrap();
        for word in script.split_whitespace() {
            assert_ne!(word, "mv");
            assert_ne!(word, "--no-target-directory");
            assert!(!word.starts_with("-T"), "{word}");
        }
    }

    /// The copy `os`'s flags give, run with this machine's `cp`.
    // Rests on `cp` and on a link, which Unix alone has.
    #[cfg(unix)]
    fn copies_a_tree_whole_with_its_links_as_links(os: OsKind) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir_all(source.join("nested")).unwrap();
        std::fs::write(source.join("nested/inner"), b"x").unwrap();
        std::os::unix::fs::symlink("nested/inner", source.join("link")).unwrap();
        std::os::unix::fs::symlink("/nowhere", source.join("dangling")).unwrap();
        let target = dir.path().join("target");

        let status = Command::new("cp")
            .args(copy_tree_flags_on(os).unwrap())
            .arg(&source)
            .arg(&target)
            .status()
            .unwrap();

        assert!(status.success(), "{os}");
        assert_eq!(std::fs::read(target.join("nested/inner")).unwrap(), b"x");
        assert_eq!(
            std::fs::read_link(target.join("link")).unwrap(),
            Path::new("nested/inner")
        );
        assert_eq!(
            std::fs::read_link(target.join("dangling")).unwrap(),
            Path::new("/nowhere")
        );
    }

    // Rests on GNU's `cp`, which alone takes `--recursive`.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_copy_for_linux_copies_a_tree_whole_with_its_links_as_links() {
        copies_a_tree_whole_with_its_links_as_links(OsKind::Linux);
    }

    // Rests on `cp` and on a link, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_copy_for_macos_copies_a_tree_whole_with_its_links_as_links() {
        copies_a_tree_whole_with_its_links_as_links(OsKind::Macos);
    }

    /// The link `os`'s script makes at `path`, by way of a stage beside it.
    // Rests on `sh` and on a link, which Unix alone has.
    #[cfg(unix)]
    fn link_over(os: OsKind, source: &Path, path: &Path) -> bool {
        let stage = format!("{}.stage.tmp", path.display());
        Command::new("sh")
            .arg("-c")
            .arg(link_over_script_on(os).unwrap())
            .arg(source)
            .arg(stage)
            .arg(path)
            .status()
            .unwrap()
            .success()
    }

    /// The script of `os`, run with this machine's tools, over each thing
    /// a path can hold.
    // Rests on `sh` and on a link, which Unix alone has.
    #[cfg(unix)]
    fn renames_over_the_path_and_never_into_a_directory_at_it(os: OsKind) {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source");
        std::fs::create_dir(&source).unwrap();
        let entries = |at: &Path| std::fs::read_dir(at).unwrap().count();

        let missing = dir.path().join("missing");
        assert!(link_over(os, &source, &missing), "{os}");
        assert_eq!(std::fs::read_link(&missing).unwrap(), source);

        let file = dir.path().join("file");
        std::fs::write(&file, b"x").unwrap();
        assert!(link_over(os, &source, &file), "{os}");
        assert_eq!(std::fs::read_link(&file).unwrap(), source);

        let other = dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let led = dir.path().join("led");
        std::os::unix::fs::symlink(&other, &led).unwrap();
        assert!(link_over(os, &source, &led), "{os}");
        assert_eq!(std::fs::read_link(&led).unwrap(), source);
        assert_eq!(entries(&other), 0, "{os}: nothing went where the link led");

        let directory = dir.path().join("directory");
        std::fs::create_dir(&directory).unwrap();
        assert!(!link_over(os, &source, &directory), "{os}");
        assert!(std::fs::symlink_metadata(&directory).unwrap().is_dir());
        assert_eq!(entries(&directory), 0, "{os}: nothing went inside");
    }

    // Rests on GNU's `mv`, which alone takes `-T`.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_link_for_linux_renames_over_the_path_and_never_into_a_directory_at_it() {
        renames_over_the_path_and_never_into_a_directory_at_it(OsKind::Linux);
    }

    // Rests on `sh` and on a link, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn the_link_for_macos_renames_over_the_path_and_never_into_a_directory_at_it() {
        renames_over_the_path_and_never_into_a_directory_at_it(OsKind::Macos);
    }
}
