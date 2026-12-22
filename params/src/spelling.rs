//! One spelling for a path a plan or `lusid.toml` writes relative to a file.

use std::path::{Component, Path, PathBuf};

use displaydoc::Display;
use thiserror::Error;

/// a ".." in {path:?} follows the symlink {symlink:?}, so the path's text and the disk lead to different places
#[derive(Debug, Clone, PartialEq, Eq, Error, Display)]
pub struct DotDotAfterSymlink {
    /// The path as it was handed in.
    pub path: PathBuf,

    /// The symlink the `..` follows.
    pub symlink: PathBuf,
}

/// `path` with each `.` dropped and each `..` taken out with the part
/// before it, by the path's text alone. A `..` with no part before it stays
/// in a relative path, and is dropped from an absolute one, where the
/// root's parent is the root.
///
/// The text and the disk agree on where a `..` leads unless the part before
/// it is a symlink, so that one case is refused: it is the one read of the
/// disk here. A part that cannot be read, as one that is not there, is
/// taken as no symlink: nothing can be read through it either.
pub fn resolve_by_text(path: &Path) -> Result<PathBuf, DotDotAfterSymlink> {
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match resolved.components().next_back() {
                Some(Component::Normal(_)) => {
                    if resolved.symlink_metadata().is_ok_and(|md| md.is_symlink()) {
                        return Err(DotDotAfterSymlink {
                            path: path.to_path_buf(),
                            symlink: resolved,
                        });
                    }
                    resolved.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                Some(Component::ParentDir | Component::CurDir) | None => resolved.push(".."),
            },
            Component::Normal(_) | Component::RootDir | Component::Prefix(_) => {
                resolved.push(component);
            }
        }
    }
    Ok(resolved)
}

/// Whether `path` leads outside the project at `root`, by its text alone:
/// it is not under `root` as it is written, or a `..` in it climbs above
/// `root`. No disk is read, so the answer is the same on every machine,
/// whatever lies above the project there and whether or not the project
/// is reached through a symlink.
///
/// `root` is absolute and spelled one way. `path` is a path joined under
/// it, with its `.` and `..` still in it.
pub fn leaves_project(root: &Path, path: &Path) -> bool {
    let Ok(below) = path.strip_prefix(root) else {
        return true;
    };
    let mut depth: usize = 0;
    for component in below.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(_) => depth += 1,
            Component::ParentDir => match depth.checked_sub(1) {
                Some(above) => depth = above,
                None => return true,
            },
            Component::RootDir | Component::Prefix(_) => return true,
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_leaves_the_project_where_its_text_climbs_above_the_root_or_is_not_under_it() {
        let leaves = |path: &str| leaves_project(Path::new("/project"), Path::new(path));
        assert!(!leaves("/project/files/motd"));
        assert!(!leaves("/project/plans/../files/./motd"));
        assert!(!leaves("/project/plans/.."));
        assert!(leaves("/project/plans/../../motd"));
        assert!(leaves("/project/../motd"));
        // It leaves though it comes back: the text names the directory
        // above the project, which is another on the next machine.
        assert!(leaves("/project/../project/motd"));
        assert!(leaves("/etc/motd"));
        // A directory beside the project whose name begins as the
        // project's does is outside it.
        assert!(leaves("/project-b/motd"));
    }

    // Rests on `/` as the separator of a path on the machine lusid runs on,
    // as the tests that use it do.
    #[cfg(unix)]
    fn resolved(path: &str) -> std::ffi::OsString {
        resolve_by_text(Path::new(path))
            .expect("no part of the test's path is there, so none is a symlink")
            .into_os_string()
    }

    // Rests on `/` as the separator of a path on the machine lusid runs on,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_dot_is_dropped_and_a_dot_dot_takes_out_the_part_before_it() {
        assert_eq!(resolved("/project/./files/zshrc"), "/project/files/zshrc");
        assert_eq!(
            resolved("/project/a/../shared/motd"),
            "/project/shared/motd"
        );
        assert_eq!(resolved("/project/a/b/../../c/./d"), "/project/c/d");
        assert_eq!(resolved("/project/plan.lusid"), "/project/plan.lusid");
    }

    // Rests on `/` as the separator of a path on the machine lusid runs on,
    // which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_dot_dot_with_no_part_before_it_stays_in_a_relative_path_alone() {
        assert_eq!(resolved("a/../../b"), "../b");
        assert_eq!(resolved("../../b"), "../../b");
        assert_eq!(resolved("/../b"), "/b");
    }

    // Rests on a symlink made with no rights asked, which Unix alone has.
    #[cfg(unix)]
    #[test]
    fn a_dot_dot_that_follows_a_symlink_is_refused_and_names_the_symlink() {
        let dir = tempfile::tempdir().expect("create the temp dir");
        let real = dir.path().join("real");
        std::fs::create_dir(&real).expect("create the real directory");
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).expect("create the symlink");

        let path = link.join("../motd");
        assert_eq!(
            resolve_by_text(&path),
            Err(DotDotAfterSymlink {
                path: path.clone(),
                symlink: link.clone(),
            })
        );
        // A symlink the path goes through, with no `..` after it, is as
        // any other part.
        assert_eq!(
            resolve_by_text(&link.join("sub/../motd")),
            Ok(link.join("motd"))
        );
        assert_eq!(
            resolve_by_text(&real.join("../motd")),
            Ok(dir.path().join("motd"))
        );
    }
}
