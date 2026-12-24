//! A locked machine's install: every package file is downloaded first,
//! each is held to the SHA-256 its lock holds, and only then are those
//! files installed. `docs/reference/lock.md` has the lock, and what a
//! locked install promises.
//!
//! Three operations, in this order, share one directory of the worker's
//! own cache ([`dir`]):
//!
//! - The download reads apt's lists again, asks apt what the install
//!   would unpack, holds each such package to the lock's version, and
//!   fetches each file into `downloaded` with `apt-get download`.
//! - The comparison reads each of those files, and moves them into
//!   `compared` once every one has the digest its lock holds.
//! - The install names each file of `compared` by its path, to an apt
//!   that is shown no source ([`ONLY_THE_FILES`]). So it fetches
//!   nothing, and installs no file that was not compared.
//!
//! Read with apt 3.0.4 of Debian 13, over a scratch archive:
//! `apt-get download` writes a file as `<package>_<version>_<arch>.deb`
//! into its working directory, with a version's `:` as `%3a`, whatever
//! the source's scheme, a `file:` source among them, whose archives an
//! install reads in place and never copies into `/var/cache/apt/archives`.
//! An install of a file by its path marks its package as manually
//! installed, and keeps the mark of a package it upgrades.

use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};
use tokio::io::{AsyncWriteExt, DuplexStream};

use lusid_cmd::Command;
use lusid_ctx::{Locked, LockedFile};

use super::{AptApplyError, Simulated, simulation, streamed};

/// The directory of the worker's cache that a locked install's files
/// pass through, under `cache`, the worker's own cache directory.
pub fn dir(cache: &Path) -> PathBuf {
    cache.join("apt-lock")
}

/// Where the download leaves each file, under [`dir`].
const DOWNLOADED: &str = "downloaded";

/// Where the comparison moves each file it held to the lock, under
/// [`dir`]. The install reads no other directory.
const COMPARED: &str = "compared";

/// The file under [`dir`] that holds the packages an install is to mark
/// as automatically installed, a line each, from before the install to
/// the marking.
const CAME_WITH: &str = "came-with";

/// What tells apt of no source but the files it is handed: no source
/// list, and no cache of an earlier reading of one. So an install under
/// it can fetch nothing, and installs a package only from a file named
/// to it.
pub(super) const ONLY_THE_FILES: [&str; 8] = [
    "-o",
    "Dir::Etc::sourcelist=/dev/null",
    "-o",
    "Dir::Etc::sourceparts=/dev/null",
    "-o",
    "Dir::Cache::pkgcache=",
    "-o",
    "Dir::Cache::srcpkgcache=",
];

/// What turns off apt's check of how old a source's index is
/// (`sources.list(5)` of apt 3.0.4, `Check-Valid-Until`, which
/// "Defaults to the value of configuration option
/// Acquire::Check-Valid-Until").
pub(super) const NO_EXPIRY_CHECK: [&str; 2] = ["-o", "Acquire::Check-Valid-Until=false"];

/// The word that names a package at a version to apt: `curl=8.14.1-2`,
/// and `libc6:i386=2.41-12` for a package of one architecture.
pub fn word(package: &str, version: &str, arch: &str) -> String {
    match arch {
        "all" => format!("{package}={version}"),
        _ => format!("{package}:{arch}={version}"),
    }
}

/// The word that names a package to `apt-mark`, with no version.
fn mark_word(package: &str, arch: &str) -> String {
    match arch {
        "all" => package.to_owned(),
        _ => format!("{package}:{arch}"),
    }
}

/// One package a simulated install would unpack: an `Inst` line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Unpacked {
    /// The package's name, with no architecture.
    pub package: String,
    /// The version the install would unpack.
    pub version: String,
    /// The architecture, as `amd64` or `all`.
    pub arch: String,
    /// Whether the package is installed already, at another version.
    pub replaces: bool,
}

impl Unpacked {
    fn word(&self) -> String {
        word(&self.package, &self.version, &self.arch)
    }
}

/// Read every package `stdout`, what a simulated install printed, would
/// unpack. apt 3.0.4 writes one as `Inst lib-a (1.0 localhost [all])`,
/// as `Inst curl [8.14.1-1] (8.14.1-2 Debian:13.1/stable [amd64])` for
/// one it replaces, and as `Inst libc6:i386 (...)` for a package of an
/// architecture that is not the machine's own: the version opens the
/// parentheses and the architecture closes them. A line that opens with
/// `Inst` and reads otherwise is returned as the error.
pub(super) fn unpacks(stdout: &str) -> Result<Vec<Unpacked>, String> {
    let mut unpacked = Vec::new();
    for line in stdout.lines() {
        let Some(step) = line.strip_prefix("Inst ") else {
            continue;
        };
        let read = || -> Option<Unpacked> {
            let (name, rest) = step.split_once(' ')?;
            let (before, inside) = rest.split_once('(')?;
            let (inside, _) = inside.split_once(')')?;
            let (version, _) = inside.split_once(' ')?;
            let (_, arch) = inside.rsplit_once('[')?;
            let arch = arch.strip_suffix(']')?;
            let package = name.split_once(':').map_or(name, |(package, _)| package);
            let none_empty = !package.is_empty() && !version.is_empty() && !arch.is_empty();
            none_empty.then(|| Unpacked {
                package: package.to_owned(),
                version: version.to_owned(),
                arch: arch.to_owned(),
                replaces: before.starts_with('['),
            })
        };
        unpacked.push(read().ok_or_else(|| line.to_owned())?);
    }
    Ok(unpacked)
}

/// What one reading of a simulated install comes to, held to the lock.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Round {
    /// Every package the install would unpack is at the version its
    /// lock holds: these are the files to download.
    Settled(Vec<LockedFile>),
    /// The install would unpack packages at another version than their
    /// lock holds. Each is named here at the lock's version, to simulate
    /// again with.
    Again(Vec<String>),
}

/// Hold `steps`, what a simulated install of `words` would unpack, to
/// the lock.
///
/// A package the lock does not hold refuses the install, by its name: no
/// version of it is the machine's to hold. A package apt would take at
/// another version than the lock's is named at the lock's, for another
/// simulation. One that was named so already and still comes at another
/// version refuses the install too.
fn hold_steps(
    steps: &[Unpacked],
    words: &BTreeSet<String>,
    locked: &Locked,
) -> Result<Round, AptApplyError> {
    let mut files = Vec::new();
    let mut again = Vec::new();
    let mut not_held = Vec::new();
    let mut not_at_the_lock = Vec::new();
    for step in steps {
        let Some(file) = locked.file(&step.package, &step.arch) else {
            not_held.push(format!(
                "{} ({}) at {}",
                step.package, step.arch, step.version
            ));
            continue;
        };
        if file.version == step.version {
            files.push(file.clone());
            continue;
        }
        let held = word(&file.package, &file.version, &file.arch);
        match words.contains(&held) {
            true => not_at_the_lock.push(format!("{} in place of {held}", step.word())),
            false => again.push(held),
        }
    }
    if !not_held.is_empty() {
        return Err(AptApplyError::NotInLock { packages: not_held });
    }
    if !not_at_the_lock.is_empty() {
        return Err(AptApplyError::NotAtLock {
            packages: not_at_the_lock,
        });
    }
    Ok(match again.is_empty() {
        true => Round::Settled(files),
        false => Round::Again(again),
    })
}

/// Which of `words`, each a package at a version, apt's lists do not
/// hold, read from `shown`, what `apt-cache show` printed for them: it
/// prints a paragraph for each it holds, and nothing for one it does not
/// (apt 3.0.4). Each is returned as its package and its version.
fn gone(words: &[String], shown: &str) -> Vec<(String, String)> {
    let mut held = BTreeSet::new();
    for paragraph in shown.split("\n\n") {
        let field = |name: &str| {
            let lines = paragraph.lines();
            let mut values = lines.filter_map(|line| line.strip_prefix(name));
            values.next().map(str::trim)
        };
        let fields = (field("Package:"), field("Version:"), field("Architecture:"));
        if let (Some(package), Some(version), Some(arch)) = fields {
            held.insert(word(package, version, arch));
        }
    }
    let named = |word: &String| {
        let (package, version) = word.split_once('=')?;
        Some((package.to_owned(), version.to_owned()))
    };
    let missing = words.iter().filter(|word| !held.contains(*word));
    missing.filter_map(named).collect()
}

/// A file the download left, by the name apt gave it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Downloaded {
    /// The package's name.
    pub package: String,
    /// The version, as dpkg writes it.
    pub version: String,
    /// The architecture, as `amd64` or `all`.
    pub arch: String,
}

impl Downloaded {
    /// Read the name `apt-get download` gives a file,
    /// `<package>_<version>_<arch>.deb`, with a version's `:` as `%3a`.
    /// Neither a package's name nor a version holds a `_`.
    pub fn read(file_name: &str) -> Option<Self> {
        let stem = file_name.strip_suffix(".deb")?;
        let mut parts = stem.split('_');
        let (package, version, arch) = (parts.next()?, parts.next()?, parts.next()?);
        let whole = parts.next().is_none() && ![package, version, arch].contains(&"");
        whole.then(|| Downloaded {
            package: package.to_owned(),
            version: version.replace("%3a", ":").replace("%3A", ":"),
            arch: arch.to_owned(),
        })
    }
}

/// A downloaded file that is not the one its lock holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Differs {
    /// The file, as the download named it.
    pub file: Downloaded,
    /// The SHA-256 of the file that was downloaded.
    pub found: String,
    /// The SHA-256 the lock holds for that package at that version, and
    /// `None` where the lock holds no such package at that version.
    pub held: Option<String>,
}

/// Hold each downloaded file, by its name and its SHA-256, to the lock.
/// Every file that differs is returned, in the order given: one whose
/// digest is not the lock's, and one the lock holds no digest for. It
/// reads names and digests, and nothing else.
fn compare(files: &[(Downloaded, String)], locked: &Locked) -> Vec<Differs> {
    let mut differs = Vec::new();
    for (file, found) in files {
        let held = locked
            .file(&file.package, &file.arch)
            .filter(|held| held.version == file.version)
            .map(|held| held.sha256.clone());
        if held.as_ref() != Some(found) {
            differs.push(Differs {
                file: file.clone(),
                found: found.clone(),
                held,
            });
        }
    }
    differs
}

/// The command that reads apt's lists again, before `sudo`. The check
/// of an index's age is off where the lock holds a source at an
/// instant, whose index is as old as the instant: each file is held to
/// the lock, so an old index can bring in nothing the lock does not
/// hold.
fn update(locked: &Locked) -> Command {
    let mut command = Command::new("apt-get");
    command.env("DEBIAN_FRONTEND", "noninteractive");
    if locked.at_an_instant {
        command.args(NO_EXPIRY_CHECK);
    }
    command.arg("update");
    command
}

/// The command that installs `files`, each by its path, before `sudo`.
/// It names nothing else, and is shown no source.
fn install(files: &[PathBuf]) -> Command {
    let mut command = Command::new("apt-get");
    command.env("DEBIAN_FRONTEND", "noninteractive");
    command.args(ONLY_THE_FILES).arg("install").arg("-y");
    command.args(files);
    command
}

/// Say `line` on the operation's stdout. A stream the worker stopped
/// reading is the worker's to report.
async fn say(stdout: &mut DuplexStream, line: String) {
    let _ = stdout.write_all(line.as_bytes()).await;
}

fn io_error(what: &'static str, path: &Path) -> impl FnOnce(std::io::Error) -> AptApplyError {
    let path = path.to_path_buf();
    move |source| AptApplyError::Files { what, path, source }
}

/// Remove `dir` and what it holds. One that is not there is removed.
fn cleared(dir: &Path) -> Result<(), AptApplyError> {
    match std::fs::remove_dir_all(dir) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            Err(io_error("clear", dir)(error))
        }
        _ => Ok(()),
    }
}

/// The `.deb` files of `dir`, by their paths, in the order of their
/// names. A directory that is not there holds none.
fn files_of(dir: &Path) -> Result<Vec<PathBuf>, AptApplyError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(io_error("list", dir)(error)),
    };
    let mut files = Vec::new();
    for entry in entries {
        let path = entry.map_err(io_error("list", dir))?.path();
        if path.extension().is_some_and(|extension| extension == "deb") {
            files.push(path);
        }
    }
    files.sort();
    Ok(files)
}

/// The SHA-256 of the file at `path`, in lowercase hex.
fn sha256_of(path: &Path) -> Result<String, AptApplyError> {
    let mut file = std::fs::File::open(path).map_err(io_error("read", path))?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).map_err(io_error("read", path))?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hash
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Download the files a locked install of `packages` needs, each a
/// package named at its lock's version, into `dir`. Nothing is
/// installed.
///
/// apt's lists are read again first. A version the lists then do not
/// hold fails the download by the package's name and that version: its
/// source dropped it. Then apt is asked what the install would unpack,
/// and each such package is held to the lock ([`hold_steps`]), until
/// every one is at the lock's version. An install that would remove a
/// package is refused: no approval covers it.
pub(super) async fn download(
    packages: &[String],
    locked: &Locked,
    dir: &Path,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), AptApplyError> {
    cleared(dir)?;
    let downloaded = dir.join(DOWNLOADED);
    std::fs::create_dir_all(&downloaded).map_err(io_error("make", &downloaded))?;

    streamed(update(locked).sudo(), stdout, stderr).await?;

    let mut words: BTreeSet<String> = packages.iter().cloned().collect();
    let mut unchecked: Vec<String> = words.iter().cloned().collect();
    let files = loop {
        let shown = Command::new("apt-cache")
            .arg("show")
            .args(&unchecked)
            .outcome()
            .await?;
        let dropped = gone(&unchecked, &String::from_utf8_lossy(&shown.stdout));
        if !dropped.is_empty() {
            let said = String::from_utf8_lossy(&shown.stderr).into_owned();
            let packages = dropped;
            return Err(AptApplyError::Gone { packages, said });
        }
        let said = simulation().arg("install").args(&words).run().await?;
        let said = String::from_utf8_lossy(&said);
        let removes = Simulated::read(&said).removes;
        if !removes.is_empty() {
            return Err(AptApplyError::Removes { packages: removes });
        }
        let steps = unpacks(&said).map_err(|line| AptApplyError::Unread { line })?;
        match hold_steps(&steps, &words, locked)? {
            Round::Settled(files) => break files,
            Round::Again(more) => {
                words.extend(more.iter().cloned());
                unchecked = more;
            }
        }
    };
    if files.is_empty() {
        say(stdout, "lusid: apt would unpack nothing\n".to_owned()).await;
        return Ok(());
    }
    let named = |file: &LockedFile| word(&file.package, &file.version, &file.arch);
    let mut fetch = Command::new("apt-get");
    fetch.current_dir(&downloaded).arg("download");
    fetch.args(files.iter().map(named));
    Ok(streamed(fetch, stdout, stderr).await?)
}

/// Hold every file the download left in `dir` to the SHA-256 its lock
/// holds. Where each has it, they are moved to where the install reads
/// them. Where one differs, none is, and the error names each package
/// whose file differs.
pub(super) async fn compare_downloads(
    locked: &Locked,
    dir: &Path,
    stdout: &mut DuplexStream,
) -> Result<(), AptApplyError> {
    let downloaded = dir.join(DOWNLOADED);
    let paths = files_of(&downloaded)?;
    let read = move || -> Result<Vec<(PathBuf, Downloaded, String)>, AptApplyError> {
        let mut files = Vec::new();
        for path in paths {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let Some(file) = Downloaded::read(&name) else {
                return Err(AptApplyError::Unnamed { path });
            };
            let digest = sha256_of(&path)?;
            files.push((path, file, digest));
        }
        Ok(files)
    };
    // A file may be large, and its read blocks.
    let files =
        tokio::task::spawn_blocking(read)
            .await
            .map_err(|error| AptApplyError::Files {
                what: "read",
                path: downloaded.clone(),
                source: std::io::Error::other(error),
            })??;
    let read: Vec<(Downloaded, String)> = files
        .iter()
        .map(|(_, file, digest)| (file.clone(), digest.clone()))
        .collect();
    let differs = compare(&read, locked);
    if !differs.is_empty() {
        return Err(AptApplyError::Differs { files: differs });
    }
    let compared = dir.join(COMPARED);
    cleared(&compared)?;
    std::fs::create_dir_all(&compared).map_err(io_error("make", &compared))?;
    for (path, file, digest) in &files {
        let to = compared.join(path.file_name().unwrap_or_default());
        std::fs::rename(path, &to).map_err(io_error("move", path))?;
        let Downloaded {
            package,
            version,
            arch,
        } = file;
        say(
            stdout,
            format!(
                "lusid: {package} {version} ({arch}) is the file its lock holds, sha256 {digest}\n"
            ),
        )
        .await;
    }
    Ok(())
}

/// Install the files the comparison left in `dir`, and no other: each is
/// named to apt by its path, and apt is shown no source, so it fetches
/// nothing.
///
/// The command is simulated first. Where it would remove a package, or
/// unpack one that is no file of the comparison's, nothing is installed.
/// A package the install adds that is none of `packages`, the ones the
/// run's atoms named, came with one of them: it is marked as
/// automatically installed, as apt marks what an install pulls in, so a
/// later removal reads it as apt would. The files are removed once they
/// are installed.
pub(super) async fn install_compared(
    packages: &[String],
    dir: &Path,
    stdout: &mut DuplexStream,
    stderr: &mut DuplexStream,
) -> Result<(), AptApplyError> {
    let compared = dir.join(COMPARED);
    let files = files_of(&compared)?;
    if files.is_empty() {
        say(stdout, "lusid: no file was compared\n".to_owned()).await;
        return Ok(());
    }
    let mut simulated = simulation();
    simulated.args(ONLY_THE_FILES).arg("install").args(&files);
    let said = simulated.run().await?;
    let said = String::from_utf8_lossy(&said);
    let removes = Simulated::read(&said).removes;
    if !removes.is_empty() {
        return Err(AptApplyError::Removes { packages: removes });
    }
    let steps = unpacks(&said).map_err(|line| AptApplyError::Unread { line })?;
    let names = files.iter().filter_map(|path| path.file_name());
    let of_the_files: Vec<Downloaded> = names
        .filter_map(|name| Downloaded::read(&name.to_string_lossy()))
        .collect();
    let is_a_file = |step: &Unpacked| {
        of_the_files.iter().any(|file| {
            file.package == step.package && file.version == step.version && file.arch == step.arch
        })
    };
    let others: Vec<String> = steps
        .iter()
        .filter(|step| !is_a_file(step))
        .map(Unpacked::word)
        .collect();
    if !others.is_empty() {
        return Err(AptApplyError::NotCompared { packages: others });
    }

    // Which packages came with a named one is read before the install,
    // and kept beside the files: an operation that runs again after its
    // install finds nothing left to unpack, and still marks them.
    let marks = dir.join(CAME_WITH);
    if !marks.exists() {
        let came_with: Vec<String> = steps
            .iter()
            .filter(|step| !step.replaces && !packages.contains(&step.word()))
            .map(|step| mark_word(&step.package, &step.arch))
            .collect();
        std::fs::write(&marks, came_with.join("\n")).map_err(io_error("write", &marks))?;
    }

    streamed(install(&files).sudo(), stdout, stderr).await?;

    let came_with = std::fs::read_to_string(&marks).map_err(io_error("read", &marks))?;
    let came_with: Vec<&str> = came_with.lines().collect();
    if !came_with.is_empty() {
        let mut mark = Command::new("apt-mark");
        mark.arg("auto").args(&came_with);
        streamed(mark.sudo(), stdout, stderr).await?;
    }
    std::fs::remove_file(&marks).map_err(io_error("remove", &marks))?;
    cleared(&compared)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ONE: &str = "9f86d081884c7d659a2feaa0c55ad015a3bf4f1b2b0b822cd15d6c15b0f00a08";
    const OTHER: &str = "2c26b46b68ffc68ff99b453c1d30413413422d706483bfa0f98a5e886266e7ae";

    fn file(package: &str, version: &str, arch: &str, sha256: &str) -> LockedFile {
        LockedFile {
            package: package.to_owned(),
            version: version.to_owned(),
            arch: arch.to_owned(),
            sha256: sha256.to_owned(),
        }
    }

    fn locked(files: Vec<LockedFile>) -> Locked {
        Locked {
            files,
            at_an_instant: false,
        }
    }

    fn downloaded(name: &str) -> Downloaded {
        Downloaded::read(name).expect("a name apt gives a file")
    }

    /// The comparison is of names and digests alone. A file whose
    /// SHA-256 is not the one its lock holds is returned by its
    /// package's name, and so is a file the lock holds no digest for: a
    /// package it does not hold, and one it holds at another version.
    #[test]
    fn a_downloaded_file_that_differs_from_the_lock_s_sha256_is_named_by_its_package() {
        let lock = locked(vec![
            file("curl", "8.14.1-2", "amd64", ONE),
            file("tzdata", "2025b-4", "all", OTHER),
        ]);
        let as_held = [
            (downloaded("curl_8.14.1-2_amd64.deb"), ONE.to_owned()),
            (downloaded("tzdata_2025b-4_all.deb"), OTHER.to_owned()),
        ];
        assert_eq!(compare(&as_held, &lock), []);

        let differs = compare(
            &[
                (downloaded("curl_8.14.1-2_amd64.deb"), OTHER.to_owned()),
                (downloaded("tzdata_2025b-4_all.deb"), OTHER.to_owned()),
                (downloaded("tzdata_2025b-5_all.deb"), OTHER.to_owned()),
                (downloaded("vim_9.1_amd64.deb"), ONE.to_owned()),
            ],
            &lock,
        );
        let named: Vec<(&str, Option<&str>)> = differs
            .iter()
            .map(|differs| (differs.file.package.as_str(), differs.held.as_deref()))
            .collect();
        assert_eq!(
            named,
            [("curl", Some(ONE)), ("tzdata", None), ("vim", None)]
        );
        let said = AptApplyError::Differs { files: differs }.to_string();
        assert!(
            said.starts_with(
                "3 downloaded file(s) are not the files the machine's lock holds, so nothing was \
                 installed: curl 8.14.1-2 (amd64) has the sha256"
            ),
            "{said}"
        );
        assert!(
            said.contains(&format!("and the lock holds {ONE}")),
            "{said}"
        );
        assert!(
            said.contains("vim 9.1 (amd64), which the lock does not hold at that version"),
            "{said}"
        );
    }

    /// apt names a downloaded file by its package, its version and its
    /// architecture, with an epoch's colon written as `%3a`.
    #[test]
    fn a_downloaded_file_s_name_reads_as_its_package_its_version_and_its_architecture() {
        let read = downloaded("vim_2%3a9.1.1230-2_amd64.deb");
        assert_eq!(
            (
                read.package.as_str(),
                read.version.as_str(),
                read.arch.as_str()
            ),
            ("vim", "2:9.1.1230-2", "amd64")
        );
        for no_file in [
            "vim_9.1_amd64",
            "vim_9.1.deb",
            "vim_9.1_amd64_more.deb",
            "__.deb",
            "lock",
        ] {
            assert_eq!(Downloaded::read(no_file), None, "{no_file}");
        }
    }

    /// What `apt-get -s install app=1.0` printed with apt 3.0.4 of
    /// Debian 13 over a scratch archive, then the line of a package that
    /// is installed at another version, and one of another architecture.
    const INSTALL: &str = "\
Reading package lists...
The following NEW packages will be installed:
  app lib-a
Inst lib-a (1:0.5 localhost [all])
Inst app (1.0 localhost, local-deb [all])
Inst curl [8.14.1-1] (8.14.1-2 Debian:13.1/stable [amd64])
Inst libc6:i386 (2.41-12 Debian:13.1/stable [i386])
Conf lib-a (1:0.5 localhost [all])
";

    #[test]
    fn the_reading_of_a_simulated_install_gives_each_package_s_version_and_architecture() {
        let read = unpacks(INSTALL).expect("each line reads");
        let said: Vec<String> = read.iter().map(Unpacked::word).collect();
        assert_eq!(
            said,
            [
                "lib-a=1:0.5",
                "app=1.0",
                "curl:amd64=8.14.1-2",
                "libc6:i386=2.41-12"
            ]
        );
        let replaces: Vec<bool> = read.iter().map(|step| step.replaces).collect();
        assert_eq!(replaces, [false, false, true, false]);
        // A line that is no step as apt writes one is not passed over.
        assert_eq!(
            unpacks("Inst app\n"),
            Err("Inst app".to_owned()),
            "a step with no version"
        );
    }

    /// What an install pulls in is held to the lock: a package apt
    /// would take at another version is named at the lock's for another
    /// simulation, and one the lock does not hold refuses the install by
    /// its name.
    #[test]
    fn a_package_an_install_pulls_in_is_held_to_the_lock_s_version_and_refused_where_the_lock_holds_none()
     {
        let lock = locked(vec![
            file("app", "1.0", "all", ONE),
            file("lib-a", "1.0", "all", OTHER),
        ]);
        let words: BTreeSet<String> = ["app=1.0".to_owned()].into();
        let step = |package: &str, version: &str| Unpacked {
            package: package.to_owned(),
            version: version.to_owned(),
            arch: "all".to_owned(),
            replaces: false,
        };

        // apt picks a later lib-a than the lock holds.
        let picked = [step("lib-a", "2.0"), step("app", "1.0")];
        assert_eq!(
            hold_steps(&picked, &words, &lock).expect("held"),
            Round::Again(vec!["lib-a=1.0".to_owned()])
        );

        // Named at the lock's version, every step is the lock's.
        let words: BTreeSet<String> = ["app=1.0".to_owned(), "lib-a=1.0".to_owned()].into();
        let held = [step("lib-a", "1.0"), step("app", "1.0")];
        assert_eq!(
            hold_steps(&held, &words, &lock).expect("held"),
            Round::Settled(vec![
                file("lib-a", "1.0", "all", OTHER),
                file("app", "1.0", "all", ONE)
            ])
        );

        // Named at the lock's version and still at another: refused.
        let error = hold_steps(&picked, &words, &lock).expect_err("refused");
        assert!(
            matches!(&error, AptApplyError::NotAtLock { packages } if packages == &["lib-a=2.0 in place of lib-a=1.0"]),
            "{error}"
        );

        // A package the lock does not hold.
        let more = [step("lib-b", "3.0"), step("app", "1.0")];
        let error = hold_steps(&more, &words, &lock).expect_err("refused");
        let said = error.to_string();
        assert!(
            said.starts_with(
                "the install would add 1 package(s) that the machine's lock does not hold: \
                 lib-b (all) at 3.0."
            ),
            "{said}"
        );
    }

    /// What `apt-cache show lib-a=1.0 lib-a=9.9 app=1.0` printed with
    /// apt 3.0.4 over a scratch archive that holds no `lib-a` at 9.9: a
    /// paragraph for each version the lists hold, and nothing for the
    /// other.
    const SHOWN: &str = "\
Package: lib-a
Version: 1.0
Architecture: all
Maintainer: A Test <test@example.invalid>
Description: a package of the scratch archive

Package: app
Version: 1.0
Architecture: all
Depends: lib-a
Description: a package of the scratch archive

";

    /// A version its source no longer holds fails the run by the
    /// package's name and that version.
    #[test]
    fn a_version_its_source_no_longer_holds_fails_by_the_package_s_name_and_version() {
        let words = [
            "lib-a=1.0".to_owned(),
            "lib-a=9.9".to_owned(),
            "app=1.0".to_owned(),
            "curl:amd64=8.14.1-2".to_owned(),
        ];
        let dropped = gone(&words, SHOWN);
        assert_eq!(
            dropped,
            [
                ("lib-a".to_owned(), "9.9".to_owned()),
                ("curl:amd64".to_owned(), "8.14.1-2".to_owned())
            ]
        );
        assert!(gone(&words[..1], SHOWN).is_empty());
        let said = AptApplyError::Gone {
            packages: dropped,
            said: "E: No packages found\n".to_owned(),
        }
        .to_string();
        assert!(
            said.ends_with(". apt-cache said: E: No packages found"),
            "{said}"
        );
        assert!(
            said.starts_with(
                "apt's sources no longer hold 2 package(s) at the version the machine's lock \
                 holds: lib-a at 9.9, curl:amd64 at 8.14.1-2."
            ),
            "{said}"
        );
    }

    /// The fetch of a lock that holds a source at an instant has apt's
    /// expiry check off, and the fetch of a lock that holds none keeps
    /// it.
    #[test]
    fn the_download_of_a_lock_that_holds_a_source_at_an_instant_has_its_expiry_check_off_and_one_of_a_lock_that_holds_none_does_not()
     {
        let at_an_instant = Locked {
            files: Vec::new(),
            at_an_instant: true,
        };
        assert_eq!(
            update(&at_an_instant).to_string(),
            "apt-get -o 'Acquire::Check-Valid-Until=false' update"
        );
        assert_eq!(update(&locked(Vec::new())).to_string(), "apt-get update");
    }

    /// The install names each compared file by its path and nothing
    /// else, to an apt that is shown no source.
    #[test]
    fn the_install_names_each_compared_file_by_its_path_to_an_apt_that_is_shown_no_source() {
        let files = [
            PathBuf::from("/cache/apt-lock/compared/app_1.0_all.deb"),
            PathBuf::from("/cache/apt-lock/compared/lib-a_1.0_all.deb"),
        ];
        assert_eq!(
            install(&files).to_string(),
            "apt-get -o 'Dir::Etc::sourcelist=/dev/null' -o 'Dir::Etc::sourceparts=/dev/null' -o \
             'Dir::Cache::pkgcache=' -o 'Dir::Cache::srcpkgcache=' install -y \
             /cache/apt-lock/compared/app_1.0_all.deb /cache/apt-lock/compared/lib-a_1.0_all.deb"
        );
    }

    /// The comparison moves the files it held to the lock to where the
    /// install reads, and moves none where one differs: so the install
    /// finds only files that were compared.
    #[tokio::test]
    async fn the_install_is_of_the_files_that_were_compared() {
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let dir = scratch.path();
        let downloaded = dir.join(DOWNLOADED);
        std::fs::create_dir_all(&downloaded).unwrap();
        std::fs::write(downloaded.join("app_1.0_all.deb"), "app").unwrap();
        std::fs::write(downloaded.join("lib-a_1.0_all.deb"), "lib-a").unwrap();
        let digest = |path: &str| sha256_of(&downloaded.join(path)).unwrap();
        let app = file("app", "1.0", "all", &digest("app_1.0_all.deb"));
        let lib_a = file("lib-a", "1.0", "all", &digest("lib-a_1.0_all.deb"));
        let (mut stdout, _kept) = tokio::io::duplex(64 * 1024);

        // One file differs: no file reaches the install.
        let other = locked(vec![app.clone(), file("lib-a", "1.0", "all", ONE)]);
        let error = compare_downloads(&other, dir, &mut stdout)
            .await
            .expect_err("refused");
        assert!(
            matches!(&error, AptApplyError::Differs { files } if files.len() == 1 && files[0].file.package == "lib-a"),
            "{error}"
        );
        assert_eq!(
            files_of(&dir.join(COMPARED)).unwrap(),
            Vec::<PathBuf>::new()
        );

        // Each is the lock's: the install finds those files, and the
        // download's directory holds none.
        let lock = locked(vec![app, lib_a]);
        compare_downloads(&lock, dir, &mut stdout)
            .await
            .expect("compared");
        let found = files_of(&dir.join(COMPARED)).unwrap();
        assert_eq!(
            found,
            [
                dir.join(COMPARED).join("app_1.0_all.deb"),
                dir.join(COMPARED).join("lib-a_1.0_all.deb")
            ]
        );
        assert_eq!(files_of(&downloaded).unwrap(), Vec::<PathBuf>::new());
        assert_eq!(std::fs::read(&found[0]).unwrap(), b"app");
    }
}
