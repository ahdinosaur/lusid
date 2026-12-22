//! The name of a source: a file or a directory a plan reads on the machine
//! its plan is read on.

use std::{
    fmt::Display,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use lusid_system::{OsKind, name_in_project};

/// A source a `host-path` names, by its name.
///
/// `InProject` holds the source's location within the project, relative to
/// the directory that holds `lusid.toml`, with no `.` and no `..` in it and
/// a `/` between its parts on every system, as `files/motd`
/// ([`name_in_project`]). The project's own directory is the empty path. So
/// a source has the same name on every machine, by every way in and in
/// every start of a run, and the name is what lusid sends and shows. Where
/// the source is read from is another thing: [`location`](Self::location),
/// under the project's directory as this machine holds it.
///
/// `Outside` holds a source that is not in the project: the absolute path
/// it is read at. No plan gives one: a `host-path` that leads outside the
/// project is a plan error ([`parse_host_path`](crate::parse_host_path)).
///
/// TODO(cc): remove `Outside`, and have `within` refuse a location that is
/// not under the root, with the next change that raises the stream's
/// version: the variant is on the wire.
///
/// Each holds its path as text, so two names are equal where they are
/// written the same, which is how an atom and an approved change are
/// compared. A path that is no UTF-8 is held with its other bytes replaced,
/// and is then read at a path that is not there. A name is never edited,
/// so the text is a `Box<str>`, which keeps a name as small as a `String`
/// in each params type that holds one.
///
/// Note(cc): the variants are public and read off the wire, so nothing
/// holds a value to the rule above but the two functions that make one,
/// `within` and `directory`. Nothing reads a file at a name that came off
/// the wire: an approved change set is compared with what the run finds,
/// as it is written. Make the fields private before anything does.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SourceName {
    /// A source in the project, by its location within it.
    InProject(Box<str>),

    /// A source outside the project, by its absolute path.
    Outside(Box<str>),
}

impl SourceName {
    /// The name of the source at `location`, for the project at `root`.
    /// Both are absolute and spelled one way, by their text
    /// ([`resolve_by_text`](crate::resolve_by_text)).
    pub fn within(root: &Path, location: &Path) -> Self {
        let text = |path: &Path| Box::from(path.to_string_lossy());
        match location.strip_prefix(root) {
            Ok(name) => SourceName::InProject(text(&name_in_project(OsKind::BUILT_FOR, name))),
            Err(_) => SourceName::Outside(text(location)),
        }
    }

    /// Where this machine holds the source: under `root`, the project's
    /// directory here, for a source in the project.
    pub fn location(&self, root: &Path) -> PathBuf {
        match self {
            // `join` of an empty path would leave a `/` at the end, which
            // is another text than the root's.
            SourceName::InProject(name) if name.is_empty() => root.to_path_buf(),
            SourceName::InProject(name) => root.join(&**name),
            SourceName::Outside(path) => PathBuf::from(&**path),
        }
    }
}

/// The name as it is shown: `files/motd` in the project, with `.` for the
/// project's own directory, and the absolute path outside it.
impl Display for SourceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SourceName::InProject(name) if name.is_empty() => write!(f, "."),
            SourceName::InProject(name) | SourceName::Outside(name) => write!(f, "{name}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(root: &str, location: &str) -> SourceName {
        SourceName::within(Path::new(root), Path::new(location))
    }

    #[test]
    fn a_source_in_the_project_is_named_by_its_location_within_it_whatever_the_root() {
        let in_project = SourceName::InProject("files/motd".into());
        assert_eq!(named("/project", "/project/files/motd"), in_project);
        assert_eq!(
            named(
                "/var/lib/lusid/stage/runs/a/project",
                "/var/lib/lusid/stage/runs/a/project/files/motd"
            ),
            in_project
        );
        assert_eq!(in_project.to_string(), "files/motd");
        assert_eq!(
            in_project.location(Path::new("/var/lib/lusid/stage/runs/b/project")),
            PathBuf::from("/var/lib/lusid/stage/runs/b/project/files/motd")
        );
    }

    /// The location is put together as this machine joins a path, which
    /// is with `\` on Windows, and the name holds `/` all the same: in
    /// the text lusid shows and in what it sends.
    #[test]
    fn a_source_in_a_directory_of_the_project_is_named_with_a_slash_on_every_system() {
        let root = Path::new("repos").join("desk");
        let location = root.join("files").join("motd");

        let name = SourceName::within(&root, &location);

        assert_eq!(name, SourceName::InProject("files/motd".into()));
        assert_eq!(name.to_string(), "files/motd");
        let sent = serde_json::to_string(&name).expect("a name");
        assert_eq!(sent, r#"{"InProject":"files/motd"}"#);
        // The name leads back to the source as this machine holds it.
        assert_eq!(name.location(&root), location);
    }

    #[test]
    fn the_project_s_own_directory_is_a_source_in_it_and_is_read_at_the_root_as_it_is_written() {
        let project = named("/project", "/project");
        assert_eq!(project, SourceName::InProject("".into()));
        assert_eq!(project.to_string(), ".");
        assert_eq!(
            project.location(Path::new("/project")),
            PathBuf::from("/project")
        );
        assert_eq!(
            project.location(Path::new("/project")).as_os_str(),
            "/project"
        );
    }

    #[test]
    fn a_source_outside_the_project_keeps_its_path_whatever_the_root() {
        let outside = SourceName::Outside("/etc/motd".into());
        assert_eq!(named("/project", "/etc/motd"), outside);
        // A directory beside the project whose name begins as the
        // project's does is outside it.
        assert_eq!(
            named("/project", "/project-b/motd"),
            SourceName::Outside("/project-b/motd".into())
        );
        assert_eq!(outside.to_string(), "/etc/motd");
        assert_eq!(
            outside.location(Path::new("/anywhere")),
            PathBuf::from("/etc/motd")
        );
    }

    #[test]
    fn two_names_are_equal_where_they_are_written_the_same() {
        let named = |name: &str| SourceName::InProject(name.into());
        assert_eq!(named("files/motd"), named("files/motd"));
        // As paths these two are one. A name is made spelled one way, and
        // one that is not is another name.
        assert_ne!(named("files/./motd"), named("files/motd"));
        assert_ne!(named("files/motd/"), named("files/motd"));
    }

    #[test]
    fn a_name_is_written_on_the_wire_with_no_root_in_it() {
        let written = serde_json::to_string(&named("/project", "/project/files/motd"));
        assert_eq!(written.expect("a name"), r#"{"InProject":"files/motd"}"#);
    }
}
