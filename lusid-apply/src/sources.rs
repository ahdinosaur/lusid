//! The sources of apt's that a machine holds, as its own files name
//! them.
//!
//! A locked machine's worker reads them as the run begins, to hold them
//! against its lock (`Lock::not_held`). It reads the files apt reads,
//! and fetches nothing: the one-line file and the directory of parts,
//! each where `apt-config` says apt looks. apt's own listing of what an
//! update would fetch, `apt-get indextargets`, names a source only once
//! its index is fetched, so a machine that has run no update would read
//! as one with no source.
//!
//! The two formats are those of `sources.list(5)` of apt 3.0.4: the
//! one-line style of a `.list` file, and the deb822 style of a
//! `.sources` file. A source is one archive and one suite, so an entry
//! of two URIs and two suites is four sources.

use std::{
    fmt, io,
    path::{Path, PathBuf},
};

use thiserror::Error;

use lusid_cmd::{Command, CommandError};

use crate::lock::is_instant;

/// One source of apt's: an archive and a suite of it, each as the
/// machine's entry writes it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Source {
    /// The archive, as the entry's `URIs` names it.
    pub uri: String,

    /// The suite, as the entry's `Suites` names it.
    pub suite: String,

    /// The instant the entry has apt read the source at: its `Snapshot`,
    /// or the `snapshot` among a one-line entry's options, where that is
    /// an instant as a lock writes one. `None` for an entry with none,
    /// and for one that only turns snapshots on, as `enable`, and names
    /// no instant.
    pub snapshot: Option<String>,
}

impl fmt::Display for Source {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} {}", self.uri, self.suite)
    }
}

/// Why the machine's sources could not be read.
#[derive(Debug, Error)]
pub enum SourcesError {
    /// `apt-config` could not be asked where apt reads its sources.
    #[error("apt-config could not say where apt reads its sources: {0}")]
    Asked(#[from] CommandError),

    /// `apt-config` answered with something other than the two places.
    #[error("apt-config did not say where apt reads its sources: it wrote {wrote:?}")]
    Answer { wrote: String },

    /// A sources file, or the directory of parts, could not be read.
    #[error("{} could not be read: {source}", path.display())]
    Read { path: PathBuf, source: io::Error },

    /// A sources file holds an entry that names no archive and suite.
    #[error("{} holds an entry that is no source: {entry:?}", path.display())]
    Entry { path: PathBuf, entry: String },
}

/// The sources of a file in the one-line style: `deb [options] uri
/// suite components`, a line for each. `Err` holds the first line that
/// is none.
pub(crate) fn read_list(text: &str) -> Result<Vec<Source>, String> {
    let mut sources = Vec::new();
    for line in text.lines() {
        // A `#` anywhere on a line comments out the rest of it.
        let entry = line.split('#').next().unwrap_or_default().trim();
        if entry.is_empty() {
            continue;
        }
        let no_source = || entry.to_owned();
        let (kind, rest) = entry
            .split_once(char::is_whitespace)
            .ok_or_else(no_source)?;
        if !matches!(kind, "deb" | "deb-src") {
            return Err(no_source());
        }
        let rest = rest.trim_start();
        // The options stand in one pair of brackets, and may hold spaces.
        let (options, rest) = match rest.strip_prefix('[') {
            Some(options) => options.split_once(']').ok_or_else(no_source)?,
            None => ("", rest),
        };
        let snapshot = options
            .split_whitespace()
            .find_map(|option| option.strip_prefix("snapshot="));
        let mut words = rest.split_whitespace();
        let (Some(uri), Some(suite)) = (words.next(), words.next()) else {
            return Err(no_source());
        };
        sources.push(Source {
            uri: uri.to_owned(),
            suite: suite.to_owned(),
            snapshot: instant(snapshot),
        });
    }
    Ok(sources)
}

/// `snapshot`, what an entry gives as its snapshot, where it names an
/// instant.
fn instant(snapshot: Option<&str>) -> Option<String> {
    snapshot
        .filter(|snapshot| is_instant(snapshot))
        .map(str::to_owned)
}

/// The sources of a file in the deb822 style: stanzas with a blank line
/// between, each with its `URIs` and its `Suites`. A stanza with
/// `Enabled: no` is no source of apt's. `Err` holds the first stanza
/// that names no archive or no suite.
pub(crate) fn read_deb822(text: &str) -> Result<Vec<Source>, String> {
    let mut sources = Vec::new();
    let mut stanza: Vec<&str> = Vec::new();
    // A last blank line ends the last stanza.
    for line in text.lines().chain([""]) {
        if line.starts_with('#') {
            continue;
        }
        if !line.trim().is_empty() {
            stanza.push(line);
            continue;
        }
        if !stanza.is_empty() {
            sources.extend(read_stanza(&stanza)?);
            stanza.clear();
        }
    }
    Ok(sources)
}

/// The sources of one deb822 stanza, its lines as written.
fn read_stanza(lines: &[&str]) -> Result<Vec<Source>, String> {
    let no_source = || lines.join("\n");
    // Each field's name, in lowercase, and its value, with the lines
    // that continue it.
    let mut fields: Vec<(String, String)> = Vec::new();
    for line in lines {
        if line.starts_with([' ', '\t']) {
            let (_, value) = fields.last_mut().ok_or_else(no_source)?;
            value.push(' ');
            value.push_str(line.trim());
            continue;
        }
        let (name, value) = line.split_once(':').ok_or_else(no_source)?;
        fields.push((name.trim().to_ascii_lowercase(), value.trim().to_owned()));
    }
    let field = |name: &str| {
        let found = fields.iter().find(|(field, _)| field == name);
        found.map(|(_, value)| value.as_str())
    };
    // The words apt reads as a no, in either case. Each was tried
    // against apt 3.0.4: a stanza with it gives `apt-get update
    // --print-uris` no line.
    let disabled = field("enabled").is_some_and(|enabled| {
        let enabled = enabled.to_ascii_lowercase();
        ["no", "false", "without", "off", "disable", "0"].contains(&enabled.as_str())
    });
    if disabled {
        return Ok(Vec::new());
    }
    let words = |name: &str| -> Result<Vec<&str>, String> {
        let words: Vec<&str> = field(name).unwrap_or_default().split_whitespace().collect();
        match words.is_empty() {
            true => Err(no_source()),
            false => Ok(words),
        }
    };
    let (uris, suites) = (words("uris")?, words("suites")?);
    let snapshot = instant(field("snapshot"));
    let mut sources = Vec::new();
    for uri in &uris {
        for suite in &suites {
            sources.push(Source {
                uri: (*uri).to_owned(),
                suite: (*suite).to_owned(),
                snapshot: snapshot.clone(),
            });
        }
    }
    Ok(sources)
}

/// Where apt reads its sources: the one-line file, and the directory of
/// parts, as `apt-config shell` writes the two, a `NAME='value'` line
/// for each.
fn read_places(wrote: &str) -> Option<(PathBuf, PathBuf)> {
    let place = |name: &str| {
        let value = wrote.lines().find_map(|line| {
            let value = line.strip_prefix(name)?.strip_prefix("='")?;
            value.strip_suffix('\'')
        })?;
        // `apt-config` closes and opens the quotes around a quote in a
        // value. A path that holds one is read as no answer.
        (!value.is_empty() && !value.contains('\'')).then(|| PathBuf::from(value))
    };
    Some((place("LIST")?, place("PARTS")?))
}

/// Whether apt reads the file at `path` in its parts directory, by its
/// name: letters, digits, `_`, `-` and `.` alone.
fn is_a_part_s_name(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str());
    name.is_some_and(|name| {
        let mut bytes = name.bytes();
        bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
    })
}

/// The text of the file at `path`, and `None` where there is none.
async fn text_of(path: &Path) -> Result<Option<String>, SourcesError> {
    match tokio::fs::read_to_string(path).await {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(source) => Err(SourcesError::Read {
            path: path.to_owned(),
            source,
        }),
    }
}

/// Every source of apt's the machine holds, each once, in order. It
/// reads apt's configuration and its sources files, and fetches nothing.
pub(crate) async fn of_the_machine() -> Result<Vec<Source>, SourcesError> {
    let wrote = Command::new("apt-config")
        .args([
            "shell",
            "LIST",
            "Dir::Etc::sourcelist/f",
            "PARTS",
            "Dir::Etc::sourceparts/d",
        ])
        .run()
        .await?;
    let wrote = String::from_utf8_lossy(&wrote).into_owned();
    let Some((list, parts)) = read_places(&wrote) else {
        return Err(SourcesError::Answer { wrote });
    };

    let entry = |path: &Path| {
        let path = path.to_owned();
        move |entry| SourcesError::Entry { path, entry }
    };
    let mut sources = Vec::new();
    if let Some(text) = text_of(&list).await? {
        sources.extend(read_list(&text).map_err(entry(&list))?);
    }
    // apt reads a part by its extension, and no other file there, nor
    // one whose name holds more than letters, digits, `_`, `-` and `.`
    // (`sources.list(5)`).
    let mut files = Vec::new();
    match tokio::fs::read_dir(&parts).await {
        Ok(mut held) => {
            let unread = |source| SourcesError::Read {
                path: parts.clone(),
                source,
            };
            while let Some(file) = held.next_entry().await.map_err(unread)? {
                files.push(file.path());
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(source) => {
            return Err(SourcesError::Read {
                path: parts,
                source,
            });
        }
    }
    files.sort();
    for file in files {
        if !is_a_part_s_name(&file) {
            continue;
        }
        let read = match file.extension().and_then(|extension| extension.to_str()) {
            Some("list") => read_list,
            Some("sources") => read_deb822,
            _ => continue,
        };
        if let Some(text) = text_of(&file).await? {
            sources.extend(read(&text).map_err(entry(&file))?);
        }
    }
    Ok(each_once(sources))
}

/// `sources` in order, each archive and suite once. Where two entries
/// name one source, as a `deb` and a `deb-src` entry do, it is at an
/// instant only where each names the same one: apt reads each entry as
/// that entry says, so a source one entry reads live is at no instant.
fn each_once(mut sources: Vec<Source>) -> Vec<Source> {
    sources.sort();
    sources.dedup_by(|later, kept| {
        let same = later.uri == kept.uri && later.suite == kept.suite;
        if same && kept.snapshot != later.snapshot {
            kept.snapshot = None;
        }
        same
    });
    sources
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(uri: &str, suite: &str) -> Source {
        Source {
            uri: uri.into(),
            suite: suite.into(),
            snapshot: None,
        }
    }

    #[test]
    fn a_source_is_at_the_instant_its_own_entry_names_and_at_none_where_it_names_none() {
        let at = |uri: &str, suite: &str, snapshot: &str| Source {
            snapshot: Some(snapshot.into()),
            ..source(uri, suite)
        };
        let list = "\
deb [snapshot=20250311T030104Z arch=amd64] http://deb.debian.org/debian trixie main
deb [snapshot=enable] http://deb.debian.org/debian trixie-updates main
deb https://apt.example.com/tools stable main
";
        assert_eq!(
            read_list(list),
            Ok(vec![
                at("http://deb.debian.org/debian", "trixie", "20250311T030104Z"),
                source("http://deb.debian.org/debian", "trixie-updates"),
                source("https://apt.example.com/tools", "stable"),
            ])
        );
        let deb822 = "\
Types: deb deb-src
URIs: http://deb.debian.org/debian
Suites: trixie trixie-updates
Components: main
Snapshot: 20250311T030104Z

Types: deb
URIs: http://security.debian.org/debian-security
Suites: trixie-security
Components: main
Snapshot: yes
";
        assert_eq!(
            read_deb822(deb822),
            Ok(vec![
                at("http://deb.debian.org/debian", "trixie", "20250311T030104Z"),
                at(
                    "http://deb.debian.org/debian",
                    "trixie-updates",
                    "20250311T030104Z"
                ),
                source(
                    "http://security.debian.org/debian-security",
                    "trixie-security"
                ),
            ])
        );
        // Two entries of one source are one source, at an instant only
        // where each names the same one.
        let twice = vec![
            at("http://deb.debian.org/debian", "trixie", "20250311T030104Z"),
            at("http://deb.debian.org/debian", "trixie", "20250311T030104Z"),
            source("http://deb.example.com/live", "stable"),
            at("http://deb.example.com/live", "stable", "20250311T030104Z"),
            at("http://deb.example.com/two", "stable", "20250311T030104Z"),
            at("http://deb.example.com/two", "stable", "20260101T000000Z"),
            at("http://deb.example.com/two", "stable", "20260101T000000Z"),
        ];
        assert_eq!(
            each_once(twice),
            [
                at("http://deb.debian.org/debian", "trixie", "20250311T030104Z"),
                source("http://deb.example.com/live", "stable"),
                source("http://deb.example.com/two", "stable"),
            ]
        );
    }

    #[test]
    fn a_one_line_file_gives_each_entry_s_archive_and_suite() {
        let text = "\
# deb http://old.example.com/debian bookworm main
deb http://deb.debian.org/debian trixie main contrib # the base

deb-src [ arch=amd64 signed-by=/etc/apt/keyrings/tools.asc ] https://apt.example.com/tools stable main
deb [trusted=yes] file:///srv/archive ./
";
        assert_eq!(
            read_list(text),
            Ok(vec![
                source("http://deb.debian.org/debian", "trixie"),
                source("https://apt.example.com/tools", "stable"),
                source("file:///srv/archive", "./"),
            ])
        );
    }

    #[test]
    fn a_one_line_entry_that_names_no_archive_and_suite_is_named() {
        for entry in [
            "deb http://deb.debian.org/debian",
            "rpm http://example.com/x stable",
            "deb [arch=amd64 http://example.com/x stable main",
            "deb",
        ] {
            assert_eq!(read_list(entry), Err(entry.to_owned()), "{entry}");
        }
    }

    #[test]
    fn a_deb822_file_gives_each_archive_with_each_suite_and_no_stanza_that_is_off() {
        let text = "\
# The vendor's tools.
Types: deb deb-src
uris: https://apt.example.com/tools/
 https://mirror.example.com/tools
Suites: stable testing
Components: main

Types: deb
URIs: https://off.example.com/x
Suites: stable
Enabled: no


Types: deb
URIs: http://deb.debian.org/debian
# A comment inside a stanza.
Suites: trixie-updates
Snapshot: 20261201T000000Z
Enabled: yes";
        assert_eq!(
            read_deb822(text),
            Ok(vec![
                source("https://apt.example.com/tools/", "stable"),
                source("https://apt.example.com/tools/", "testing"),
                source("https://mirror.example.com/tools", "stable"),
                source("https://mirror.example.com/tools", "testing"),
                // The stanza names its instant, and the source is at it.
                Source {
                    snapshot: Some("20261201T000000Z".into()),
                    ..source("http://deb.debian.org/debian", "trixie-updates")
                },
            ])
        );
    }

    #[test]
    fn a_deb822_stanza_that_names_no_archive_or_no_suite_is_named() {
        for stanza in [
            "Types: deb\nSuites: stable",
            "Types: deb\nURIs: https://example.com/x",
            "Types: deb\nURIs:\nSuites: stable",
            " https://example.com/x\nSuites: stable",
            "no field here",
        ] {
            assert_eq!(read_deb822(stanza), Err(stanza.to_owned()), "{stanza}");
        }
    }

    #[test]
    fn a_part_apt_skips_by_its_name_is_no_part() {
        for (name, read) in [
            ("docker.sources", true),
            ("ubuntu-esm_apps.list", true),
            ("docker.sources~", false),
            ("old tools.list", false),
        ] {
            let path = Path::new("/etc/apt/sources.list.d").join(name);
            assert_eq!(is_a_part_s_name(&path), read, "{name}");
        }
    }

    #[test]
    fn the_places_apt_reads_its_sources_are_read_as_apt_config_writes_them() {
        let wrote = "LIST='/etc/apt/sources.list'\nPARTS='/etc/apt/sources.list.d/'\n";
        assert_eq!(
            read_places(wrote),
            Some((
                PathBuf::from("/etc/apt/sources.list"),
                PathBuf::from("/etc/apt/sources.list.d/")
            ))
        );
        for unread in [
            "",
            "LIST='/etc/apt/sources.list'\n",
            "LIST='/etc/apt/it'\\''s.list'\nPARTS='/etc/apt/sources.list.d/'\n",
            "LIST=''\nPARTS='/etc/apt/sources.list.d/'\n",
        ] {
            assert_eq!(read_places(unread), None, "{unread:?}");
        }
    }
}
