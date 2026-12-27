//! winget's own copy of its source's index, read for the newest version
//! the source holds of a package.
//!
//! No verb of winget v1.30.320 prints, as data, the version an upgrade
//! would install. The one reading of a package's newest version that is
//! data is the index winget keeps of its own source, a SQLite file.
//!
//! - **Where it lies.** winget's own source is a package of Windows's,
//!   of the family `Microsoft.Winget.Source_8wekyb3d8bbwe`, and its
//!   index is the file `Public\index.db` of that package
//!   (`s_PreIndexedPackageSourceFactory_IndexFilePath` in
//!   `src/AppInstallerRepositoryCore/Microsoft/PreIndexedPackageSourceFactory.cpp`
//!   of `microsoft/winget-cli` v1.30.320, line 28). The package's
//!   directory holds its version in its name, and each new index is a
//!   new version, so Windows is asked where the package lies at every
//!   reading (`located`). A Windows 11 machine with winget v1.30.320
//!   gave, on 2026-12-25,
//!   `C:\Program Files\WindowsApps\Microsoft.Winget.Source_2026.1224.1003.56_neutral__8wekyb3d8bbwe`.
//! - **Who reads it.** A standard user can. On that machine one read
//!   the file there, 9,744,384 bytes, in a session over SSH. So the
//!   reading is the worker's user's, whoever that is, and is never
//!   built through `sudo`.
//! - **What it starts and fetches.** One PowerShell, which asks Windows
//!   for the directory. It starts no `winget` and fetches nothing: it
//!   reads the copy the machine has, opened to be read alone, and
//!   writes nothing. Every `winget` that uses the source looks for a
//!   newer index first where its copy and its last look for one are
//!   both older than `source.autoUpdateIntervalInMinutes`, 15 by default
//!   (`doc/Settings.md` of `microsoft/winget-cli` v1.30.320). Nothing
//!   in the file says how old the machine's copy is: `lastwritetime`
//!   of its `metadata` is when the index was written at its source,
//!   and never when this machine fetched it. So it is not read.
//! - **What a version here is.** `latest_version` of the `packages`
//!   table (`src/AppInstallerRepositoryCore/Microsoft/Schema/2_0/PackagesTable.h`
//!   of `microsoft/winget-cli` v1.30.320, line 89): the newest version
//!   the source holds of the package. That is not always the version
//!   an upgrade would take. A pin, an installer's architecture and its
//!   scope each decide that too, and none of them is in the index.
//! - **The layout is winget's own.** No page of Microsoft's gives it as
//!   an interface, so winget may change it in any release. A layout
//!   this module does not know fails the reading by name
//!   (`read_index`), and is never guessed at.
//!
//! Note(cc): this reading stands in for a verb winget lacks. Trigger to
//! drop it: a release of winget that prints the version an upgrade
//! would install as data, as pull request 6346 of `microsoft/winget-cli`
//! would, "Add JSON format for list outputs", an open draft on
//! 2026-12-25.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use rusqlite::{Connection, OpenFlags, OptionalExtension};
use thiserror::Error;
use tracing::debug;

use lusid_cmd::{Command, CommandError};

/// The name of the package of Windows's that is winget's own source,
/// and the name of its family, which holds its publisher too. Another
/// publisher's package of the same name is of another family.
const PACKAGE: &str = "Microsoft.Winget.Source";
const FAMILY: &str = "Microsoft.Winget.Source_8wekyb3d8bbwe";

/// The major version of the one layout this module reads, as the
/// index's `metadata` writes it. A Windows machine's index gave `2`,
/// with a minor version of `1`, on 2026-12-25.
const MAJOR_VERSION: &str = "2";

/// Why the newest versions did not read from winget's index.
#[derive(Error, Debug)]
pub enum WingetIndexError {
    /// The PowerShell that asks Windows where winget's source package
    /// lies could not be started, or ended with a code other than 0.
    #[error("PowerShell did not say where winget's source package lies: {0}")]
    Command(#[from] CommandError),

    /// What PowerShell printed is no UTF-8 text, so it names no
    /// directory lusid can open.
    #[error("PowerShell named a directory of winget's source package that is no text: {said}")]
    NotText { said: String },

    /// PowerShell printed no line: Windows holds no package of the
    /// family for the user who asked.
    #[error("winget's source package, {FAMILY}, is not installed for this user")]
    NotInstalled,

    /// PowerShell printed more than one line, each a directory: lusid
    /// picks none of them.
    #[error("Windows holds winget's source package in more than one directory: {directories}")]
    SeveralDirectories { directories: String },

    /// SQLite did not open the file or did not read it: there is no
    /// file at the path, it is no SQLite database, or it lacks a table
    /// or a column this module reads.
    #[error("winget's index did not read: {}: {error}", .path.display())]
    Sqlite {
        path: PathBuf,
        #[source]
        error: rusqlite::Error,
    },

    /// The index's `metadata` holds no `majorVersion`, so the index
    /// does not say which layout it is of.
    #[error("winget's index does not say which layout it is of: {}", .path.display())]
    NoMajorVersion { path: PathBuf },

    /// The index is of another major version than the one this module
    /// reads.
    #[error(
        "winget's index is of major version {found}, and lusid reads the layout of index {MAJOR_VERSION} alone: {}",
        .path.display()
    )]
    AnotherLayout { path: PathBuf, found: String },

    /// A package that was asked for is on more than one row, so the
    /// index does not say which version is its newest.
    #[error("winget's index holds the package {id} on more than one row: {}", .path.display())]
    TwoRows { path: PathBuf, id: String },

    /// A package that was asked for is at a version of no text.
    #[error("winget's index holds the package {id} at an empty version: {}", .path.display())]
    EmptyVersion { path: PathBuf, id: String },
}

/// Every package id asked for that the index holds, with its newest
/// version. An id the index does not hold is left out.
///
/// An id is held as the index writes it, in its case: `git.git` is not
/// `Git.Git`.
///
/// Note(cc): the index is read on the run's own task, in one pass. A
/// table of 17,604 rows, as many as a Windows machine's index held on
/// 2026-12-25, read in 6 to 8 ms on a Linux machine, in a build with no
/// optimization. No read on a Windows machine was timed. Trigger to
/// move the read off the task: a reading that holds the run's other
/// work, a cancel's line among it.
pub(crate) async fn newest(
    of: &BTreeSet<String>,
) -> Result<BTreeMap<String, String>, WingetIndexError> {
    let stdout = located().run().await?;
    let index = index_in(&read_location(&stdout)?);
    let newest = read_index(&index, of)?;
    debug!(
        index = %index.display(),
        asked = of.len(),
        held = newest.len(),
        "read winget's index"
    );
    Ok(newest)
}

/// The PowerShell that asks Windows where winget's source package
/// lies: Windows PowerShell, which is Windows's own, started with no
/// profile and so that it asks nothing. It prints the `InstallLocation`
/// of each package of the name that is of winget's family, a line for
/// each, and changes nothing.
///
/// `$ErrorActionPreference = 'Stop'` has PowerShell end with a code
/// other than 0 where the listing fails: without it an error that does
/// not end the pipeline leaves the exit at 0 with no line printed,
/// which would read as a user with no such package. Read on a Windows
/// 11 machine on 2026-12-25: with it a cmdlet that fails exits 1.
///
/// `Get-AppxPackage` lists the packages of the user who runs it. So
/// the command is never built through [`Command::sudo`]: it asks as
/// the worker's user.
fn located() -> Command {
    let script = format!(
        "$ErrorActionPreference = 'Stop'; Get-AppxPackage -Name {PACKAGE} | Where-Object PackageFamilyName -eq '{FAMILY}' | ForEach-Object InstallLocation"
    );
    let mut cmd = Command::new("powershell");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", &script]);
    cmd
}

/// Read what [`located`] printed: the one line that is not empty is
/// the package's directory.
///
/// No line is a user with no such package, and fails by name. More
/// than one fails by name too, with each: which of two directories
/// winget reads is not lusid's to pick.
fn read_location(stdout: &[u8]) -> Result<PathBuf, WingetIndexError> {
    let Ok(said) = std::str::from_utf8(stdout) else {
        let said = String::from_utf8_lossy(stdout).into_owned();
        return Err(WingetIndexError::NotText { said });
    };
    let directories: Vec<&str> = said
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    match directories.as_slice() {
        [] => Err(WingetIndexError::NotInstalled),
        [directory] => Ok(PathBuf::from(directory)),
        several => {
            let directories = several.join(", ");
            Err(WingetIndexError::SeveralDirectories { directories })
        }
    }
}

/// The index of the source package that lies in `directory`.
fn index_in(directory: &Path) -> PathBuf {
    directory.join("Public").join("index.db")
}

/// Read the index at `path`: each id of `of` that the `packages` table
/// holds, with its `latest_version`.
///
/// The file is opened to be read alone. So nothing is written to it or
/// beside it, and a path with no file fails and makes none.
///
/// The index says which layout it is of in its `metadata`, as
/// `majorVersion`. Only the layout of [`MAJOR_VERSION`] is read: an
/// index of another, or one that says none, fails by name with what it
/// said. An index of that version that lacks the table or either
/// column fails as SQLite's own error.
///
/// The table is read whole, in one pass, and each row whose id was
/// asked for is kept: the index has no index over `id`, so a query for
/// each id would read the table once an id. An id that was asked for
/// and is on two rows fails by name, and so does one whose version is
/// empty. A row that was not asked for is held to nothing.
fn read_index(
    path: &Path,
    of: &BTreeSet<String>,
) -> Result<BTreeMap<String, String>, WingetIndexError> {
    let path_of = || path.to_owned();
    let failed = |error: rusqlite::Error| {
        let path = path_of();
        WingetIndexError::Sqlite { path, error }
    };
    let index =
        Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(failed)?;

    let major_version: Option<String> = index
        .query_row(
            "SELECT value FROM metadata WHERE name = 'majorVersion'",
            [],
            |row| row.get(0),
        )
        .optional()
        .map_err(failed)?;
    match major_version {
        Some(found) if found == MAJOR_VERSION => {}
        Some(found) => {
            let path = path_of();
            return Err(WingetIndexError::AnotherLayout { path, found });
        }
        None => return Err(WingetIndexError::NoMajorVersion { path: path_of() }),
    }

    let mut packages = index
        .prepare("SELECT id, latest_version FROM packages")
        .map_err(failed)?;
    let mut rows = packages.query([]).map_err(failed)?;
    let mut newest = BTreeMap::new();
    while let Some(row) = rows.next().map_err(failed)? {
        let id: String = row.get(0).map_err(failed)?;
        if !of.contains(&id) {
            continue;
        }
        let version: String = row.get(1).map_err(failed)?;
        if version.is_empty() {
            let path = path_of();
            return Err(WingetIndexError::EmptyVersion { path, id });
        }
        if newest.contains_key(&id) {
            let path = path_of();
            return Err(WingetIndexError::TwoRows { path, id });
        }
        newest.insert(id, version);
    }
    Ok(newest)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use rusqlite::params;
    use tempfile::tempdir;

    use super::*;

    /// The two tables the reading takes, each as the `sqlite_master` of
    /// a Windows machine's index gave it on 2026-12-25, with winget
    /// v1.30.320. That index holds nine more tables, which nothing here
    /// reads, and no index over `id`.
    const METADATA_TABLE: &str = "CREATE TABLE [metadata](\n    [name] TEXT PRIMARY KEY NOT NULL,\n    [value] TEXT NOT NULL) WITHOUT ROWID\n";
    const PACKAGES_TABLE: &str = "CREATE TABLE [packages](rowid INTEGER PRIMARY KEY, [id] TEXT NOT NULL, [name] TEXT NOT NULL, [moniker] TEXT, [latest_version] TEXT NOT NULL, [arp_min_version] TEXT, [arp_max_version] TEXT, [hash] BLOB)";

    /// Every row of that index's `metadata`, a name and its value.
    const METADATA: [(&str, &str); 6] = [
        (
            "databaseIdentifier",
            "{E06BBACF-D97C-4632-B0CE-3105BD4E05AA}",
        ),
        ("deltaBaselineSequence", "52628"),
        ("lastwritetime", "1798102916"),
        ("majorVersion", "2"),
        ("minorVersion", "1"),
        ("updateTrackingBase", "1798102640"),
    ];

    /// A row of `packages`: its id, name, moniker, newest version, and
    /// the two ends of the range of versions a program's own entry may
    /// hold. Its `hash`, which the reading never takes, is left null.
    type Row<'a> = (
        &'a str,
        &'a str,
        Option<&'a str>,
        &'a str,
        Option<&'a str>,
        Option<&'a str>,
    );

    /// Four of that index's 17,604 rows of `packages`, each as the
    /// machine gave it.
    const PACKAGES: [Row; 4] = [
        ("Git.Git", "Git", Some("git"), "2.56.1.2", None, None),
        ("MikeFarah.yq", "yq", Some("yq"), "4.55.1", None, None),
        (
            "Microsoft.AppInstaller",
            "App Installer",
            Some("winget"),
            "1.29.380",
            None,
            None,
        ),
        (
            "Python.Launcher",
            "Python Launcher",
            Some("python-launcher"),
            "3.15.3",
            Some("3.15.3150.0"),
            Some("3.15.3150.0"),
        ),
    ];

    /// An index written at `Public/index.db` under `directory`, of the
    /// machine's two tables, with `metadata` and `packages` as its
    /// rows. SQLite's own defaults give the journal mode and the page
    /// size the machine's index has, `delete` and 4096.
    fn an_index(directory: &Path, metadata: &[(&str, &str)], packages: &[Row]) -> PathBuf {
        let path = index_in(directory);
        fs::create_dir(directory.join("Public")).expect("a directory for the index");
        let index = Connection::open(&path).expect("a new index");
        index
            .execute_batch(METADATA_TABLE)
            .expect("the metadata table");
        index
            .execute_batch(PACKAGES_TABLE)
            .expect("the packages table");
        for (name, value) in metadata {
            index
                .execute(
                    "INSERT INTO metadata (name, value) VALUES (?1, ?2)",
                    params![name, value],
                )
                .expect("a row of metadata");
        }
        for (id, name, moniker, latest_version, arp_min_version, arp_max_version) in packages {
            index
                .execute(
                    "INSERT INTO packages (id, name, moniker, latest_version, arp_min_version, arp_max_version) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                    params![id, name, moniker, latest_version, arp_min_version, arp_max_version],
                )
                .expect("a row of packages");
        }
        index.close().expect("the index is written");
        path
    }

    /// The machine's `metadata` with `majorVersion` as `major_version`,
    /// or with no such row.
    fn metadata_of(major_version: Option<&'static str>) -> Vec<(&'static str, &'static str)> {
        let rest = METADATA
            .into_iter()
            .filter(|(name, _)| *name != "majorVersion");
        let major_version = major_version.map(|value| ("majorVersion", value));
        rest.chain(major_version).collect()
    }

    fn asked(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|id| (*id).to_owned()).collect()
    }

    fn held(packages: &[(&str, &str)]) -> BTreeMap<String, String> {
        let owned = |(id, version): &(&str, &str)| ((*id).to_owned(), (*version).to_owned());
        packages.iter().map(owned).collect()
    }

    /// An index of the rows a Windows machine's index gave reads as the
    /// newest version of each package asked for. A package the index
    /// does not hold is left out, and so is one that was not asked for,
    /// and one asked for in another case than the index writes its id
    /// in. Nothing asked for is nothing read.
    #[test]
    fn an_index_reads_as_the_newest_version_of_each_package_asked_for_and_leaves_out_one_it_does_not_hold_and_one_not_asked_for()
     {
        let dir = tempdir().expect("a scratch directory");
        let index = an_index(dir.path(), &METADATA, &PACKAGES);

        let of = asked(&[
            "Git.Git",
            "Python.Launcher",
            "Nobody.Nothing",
            "mikefarah.yq",
        ]);
        assert_eq!(
            read_index(&index, &of).expect("the index reads"),
            held(&[("Git.Git", "2.56.1.2"), ("Python.Launcher", "3.15.3")])
        );
        let every: Vec<&str> = PACKAGES.iter().map(|package| package.0).collect();
        assert_eq!(
            read_index(&index, &asked(&every)).expect("the index reads"),
            held(&[
                ("Git.Git", "2.56.1.2"),
                ("Microsoft.AppInstaller", "1.29.380"),
                ("MikeFarah.yq", "4.55.1"),
                ("Python.Launcher", "3.15.3"),
            ])
        );
        assert_eq!(
            read_index(&index, &asked(&[])).expect("the index reads"),
            held(&[])
        );
    }

    /// An index that says it is of major version 3 fails by name, with
    /// the version it said and its path, and so does one that says no
    /// major version: neither is read as the layout of index 2. Both
    /// are written from the layout, and no machine gave either.
    #[test]
    fn an_index_of_another_major_version_than_2_or_of_none_fails_the_reading_by_name() {
        let of = asked(&["Git.Git"]);

        let dir = tempdir().expect("a scratch directory");
        let index = an_index(dir.path(), &metadata_of(Some("3")), &PACKAGES);
        let error = read_index(&index, &of).expect_err("an index of major version 3");
        assert!(
            matches!(&error, WingetIndexError::AnotherLayout { found, .. } if found == "3"),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "winget's index is of major version 3, and lusid reads the layout of index 2 alone: {}",
                index.display()
            )
        );

        let dir = tempdir().expect("a scratch directory");
        let index = an_index(dir.path(), &metadata_of(None), &PACKAGES);
        let error = read_index(&index, &of).expect_err("an index of no major version");
        assert!(
            matches!(error, WingetIndexError::NoMajorVersion { .. }),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "winget's index does not say which layout it is of: {}",
                index.display()
            )
        );
    }

    /// A file that is no SQLite database fails by name, with its path,
    /// SQLite's own words and SQLite's error as the cause. So do a path
    /// with no file, which the reading does not make, and a database
    /// with neither table. Each is written here, and no machine gave
    /// it.
    #[test]
    fn a_file_that_is_no_sqlite_database_fails_the_reading_by_name_and_so_does_a_path_with_no_file_which_the_reading_does_not_make()
     {
        let of = asked(&["Git.Git"]);
        let dir = tempdir().expect("a scratch directory");
        let fails_as = |index: &Path, sqlite_s_words: &str| {
            let error = read_index(index, &of).expect_err(sqlite_s_words);
            assert!(matches!(error, WingetIndexError::Sqlite { .. }), "{error}");
            let cause = std::error::Error::source(&error).expect("a cause");
            assert!(cause.is::<rusqlite::Error>(), "{cause}");
            let said = error.to_string();
            let named = format!(
                "winget's index did not read: {}: {sqlite_s_words}",
                index.display()
            );
            assert!(said.starts_with(&named), "{said}");
        };

        let no_database = dir.path().join("no-database.db");
        fs::write(&no_database, "Name Id Version\r\n".repeat(64)).expect("a file of text");
        fails_as(&no_database, "file is not a database");

        let no_file = dir.path().join("no-file.db");
        fails_as(&no_file, "unable to open database file");
        assert!(!no_file.exists(), "the reading made {}", no_file.display());

        let no_table = dir.path().join("no-table.db");
        let other = Connection::open(&no_table).expect("a new database");
        other
            .execute_batch("CREATE TABLE other (name TEXT)")
            .expect("a table that is not the index's");
        other.close().expect("the database is written");
        fails_as(&no_table, "no such table: metadata");
    }

    /// A package asked for that is on two rows fails by name, with its
    /// id, whether or not the rows agree, and so does one at an empty
    /// version. A package on two rows or at an empty version that was
    /// not asked for fails nothing. Each index is written from the
    /// layout, and no machine gave it.
    #[test]
    fn a_package_asked_for_that_is_on_two_rows_fails_the_reading_by_name_and_so_does_one_at_an_empty_version()
     {
        let twice: Row = ("Git.Git", "Git", Some("git"), "2.56.1.1", None, None);
        let empty: Row = ("jqlang.jq", "jq", Some("jq"), "", None, None);
        let mut packages = PACKAGES.to_vec();
        packages.extend([twice, empty]);
        let dir = tempdir().expect("a scratch directory");
        let index = an_index(dir.path(), &METADATA, &packages);

        let error = read_index(&index, &asked(&["Git.Git"])).expect_err("an id on two rows");
        assert!(
            matches!(&error, WingetIndexError::TwoRows { id, .. } if id == "Git.Git"),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "winget's index holds the package Git.Git on more than one row: {}",
                index.display()
            )
        );

        let error = read_index(&index, &asked(&["jqlang.jq"])).expect_err("an empty version");
        assert!(
            matches!(&error, WingetIndexError::EmptyVersion { id, .. } if id == "jqlang.jq"),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "winget's index holds the package jqlang.jq at an empty version: {}",
                index.display()
            )
        );

        assert_eq!(
            read_index(&index, &asked(&["MikeFarah.yq"])).expect("the index reads"),
            held(&[("MikeFarah.yq", "4.55.1")])
        );
    }

    /// A reading leaves the index byte for byte as it was, and makes no
    /// file beside it: no journal, and no other file of SQLite's. A
    /// reading that fails leaves it so too.
    #[test]
    fn a_reading_leaves_the_index_byte_for_byte_as_it_was_and_makes_no_file_beside_it() {
        let dir = tempdir().expect("a scratch directory");
        let mut packages = PACKAGES.to_vec();
        packages.push(("jqlang.jq", "jq", Some("jq"), "", None, None));
        let index = an_index(dir.path(), &METADATA, &packages);
        let beside = || -> Vec<PathBuf> {
            let public = index.parent().expect("the index's directory");
            let entries = fs::read_dir(public).expect("the directory lists");
            entries
                .map(|entry| entry.expect("an entry").path())
                .collect()
        };
        let before = fs::read(&index).expect("the index's bytes");
        assert_eq!(beside(), [index.as_path()]);

        read_index(&index, &asked(&["Git.Git", "Nobody.Nothing"])).expect("the index reads");
        read_index(&index, &asked(&["jqlang.jq"])).expect_err("an empty version");

        assert!(fs::read(&index).expect("the index's bytes") == before);
        assert_eq!(beside(), [index.as_path()]);
    }

    /// What PowerShell printed on a Windows 11 machine with winget
    /// v1.30.320 on 2026-12-25, in a standard user's session over SSH:
    /// one line, with the line's end.
    const FROM_A_WINDOWS_MACHINE: &str = "C:\\Program Files\\WindowsApps\\Microsoft.Winget.Source_2026.1224.1003.56_neutral__8wekyb3d8bbwe\r\n";

    /// What a Windows machine's PowerShell printed reads as the source
    /// package's directory, with no line's end, and the index is
    /// `Public` and then `index.db` under it. No line reads as a user
    /// with no such package, and two lines as two directories, of
    /// which none is picked: both fail by name. Bytes that are no text
    /// fail by name too. No machine gave any of the three.
    #[test]
    fn the_one_line_powershell_printed_reads_as_the_source_package_s_directory_and_no_line_or_two_lines_fail_by_name()
     {
        let directory = read_location(FROM_A_WINDOWS_MACHINE.as_bytes()).expect("one directory");
        let named = r"C:\Program Files\WindowsApps\Microsoft.Winget.Source_2026.1224.1003.56_neutral__8wekyb3d8bbwe";
        assert_eq!(directory, Path::new(named));
        let index = index_in(&directory);
        assert!(index.starts_with(&directory), "{}", index.display());
        let under: Vec<_> = index
            .strip_prefix(&directory)
            .expect("the index is under the directory")
            .iter()
            .collect();
        assert_eq!(under, ["Public", "index.db"]);

        for nothing in ["", "\r\n", "  \r\n\r\n"] {
            let error = read_location(nothing.as_bytes()).expect_err("no line");
            assert!(
                matches!(error, WingetIndexError::NotInstalled),
                "{nothing:?}: {error}"
            );
            assert_eq!(
                error.to_string(),
                "winget's source package, Microsoft.Winget.Source_8wekyb3d8bbwe, is not installed for this user"
            );
        }

        let older = r"C:\Program Files\WindowsApps\Microsoft.Winget.Source_2026.1223.1001.12_neutral__8wekyb3d8bbwe";
        let two = format!("{older}\r\n{FROM_A_WINDOWS_MACHINE}");
        let error = read_location(two.as_bytes()).expect_err("two lines");
        assert!(
            matches!(error, WingetIndexError::SeveralDirectories { .. }),
            "{error}"
        );
        assert_eq!(
            error.to_string(),
            format!(
                "Windows holds winget's source package in more than one directory: {older}, {named}"
            )
        );

        let error = read_location(b"C:\\Program Files\\\xff\r\n").expect_err("no text");
        assert!(matches!(error, WingetIndexError::NotText { .. }), "{error}");
        assert_eq!(
            error.to_string(),
            "PowerShell named a directory of winget's source package that is no text: C:\\Program Files\\\u{fffd}\r\n"
        );
    }

    /// The PowerShell that asks where winget's source package lies is
    /// Windows's own, started with no profile and so that it asks
    /// nothing. It names the package and holds it to winget's family,
    /// and it is not the machine's side's: it asks as the worker's
    /// user.
    #[test]
    fn the_powershell_that_asks_where_winget_s_source_package_lies_names_winget_s_family_and_is_not_under_sudo()
     {
        assert_eq!(
            located().to_string(),
            r"powershell -NoProfile -NonInteractive -Command '$ErrorActionPreference = '\''Stop'\''; Get-AppxPackage -Name Microsoft.Winget.Source | Where-Object PackageFamilyName -eq '\''Microsoft.Winget.Source_8wekyb3d8bbwe'\'' | ForEach-Object InstallLocation'"
        );
    }
}

// Rests on a Windows machine's own winget: the package of winget's
// source, which Windows alone holds, and the PowerShell that names its
// directory.
#[cfg(all(test, windows))]
mod windows_tests {
    use std::time::Duration;

    use super::*;

    /// Far longer than one start of PowerShell and one read of the
    /// index are held to take on a busy machine. Neither was timed on
    /// a Windows machine.
    const READING_TIMEOUT: Duration = Duration::from_secs(120);

    /// This machine's own copy of winget's index, read as a run reads
    /// it, holds winget's own package at a version that is not empty,
    /// and no package that was not asked for. The test starts no
    /// `winget` and no worker, so it fetches nothing and makes no
    /// directory of lusid's.
    #[tokio::test]
    async fn this_machine_s_own_copy_of_winget_s_index_reads_and_holds_winget_s_own_package_at_a_version()
     {
        let winget_s_own = "Microsoft.AppInstaller";
        let of = BTreeSet::from([winget_s_own.to_owned()]);
        let read = tokio::time::timeout(READING_TIMEOUT, newest(&of))
            .await
            .expect("one start of PowerShell and one read end in time")
            .expect("this machine's copy of winget's index reads");

        let ids: Vec<&String> = read.keys().collect();
        assert_eq!(ids, [winget_s_own]);
        assert!(!read[winget_s_own].is_empty(), "{read:?}");
    }
}
