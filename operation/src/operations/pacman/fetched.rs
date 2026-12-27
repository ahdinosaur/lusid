//! pacman's databases, fetched into a directory of lusid's own, for a
//! `pacman-upgrade` item. Its probe reads what waits from such a
//! directory, so a preview names the versions the servers hold and
//! leaves the machine's own databases as they were. Its operation
//! fetches into another, checks what it reads there, and puts those
//! databases in place as the machine's own before it upgrades.
//!
//! **The machine's databases** are pacman's own: the `sync` directory
//! under the path `pacman-conf DBPath` gives. **A fetch's directory**
//! is the one a fetch of lusid's is made into.
//!
//! Every reading here is of pacman 7.1.0 with libalpm 16.0.1, as Arch
//! ships it, with `DownloadUser = alpm` in its `pacman.conf`: read in
//! `pacman(8)` and `pacman.conf(5)`, and run in a virtual machine made
//! from Arch's cloud image, as a user whose `sudo` asks nothing.
//!
//! - **The fetch is `pacman -Sy --dbpath <directory>`, under `sudo`**
//!   ([`fetch`]). `--dbpath` has pacman "Specify an alternative database
//!   location". Into a directory of root's whose `local` is a link to
//!   the machine's, it exited 0 and left `sync/core.db` and
//!   `sync/extra.db` there, root's and readable by all, under a umask
//!   of 077 too: `sync` was 755 and each database 644. The machine's
//!   own databases had the checksums and the times they had before.
//! - **A user is refused it**: "you cannot perform this operation
//!   unless you are root". Under `fakeroot` and under `unshare -r`
//!   pacman's download sandbox failed, and the fetch held only with
//!   the sandbox switched off. So the fetch runs under `sudo`, with
//!   pacman as Arch ships it.
//! - **`--logfile /dev/null` keeps it out of pacman's log.** Without it
//!   the fetch wrote two lines to `/var/log/pacman.log`, the second
//!   "synchronizing package lists": the log would say that the
//!   machine's databases were fetched, which they were not.
//! - **A user reads what waits from there.** `pacman -Su --print` and
//!   `pacman -Qqu`, each with `--dbpath <directory>`, named the 47
//!   packages the servers held newer, where the same two with no
//!   `--dbpath` named none.
//! - **A fetch that reaches no server exits 1**, with "failed
//!   retrieving file" for each server and "failed to synchronize all
//!   databases (failed to retrieve some files)" on its stderr. Into a
//!   new directory it left `sync` empty, and a print from there named
//!   nothing and exited 0. So nothing is read after a fetch that
//!   failed.
//! - **A fetch whose first server is dead and whose second answers
//!   exits 0**, with both databases there and an "error: failed
//!   retrieving file" line on its stderr for each database of the dead
//!   server. So a fetch fails by its exit code alone
//!   ([`read_fetch`]), where a reading fails on such a line.
//! - **A repository pacman does not refresh brings no database.** With
//!   `Usage = Install Upgrade` on `extra`, `pacman-conf --repo-list`
//!   still named it, the fetch exited 0 and brought `core.db` alone,
//!   and `pacman -Qqu` from there exited 0 with a warning. So a fetch
//!   fails where a repository of the list has no database after it
//!   ([`missing`]).
//! - **`pacman-conf DBPath`** printed `/var/lib/pacman/`, and
//!   `pacman-conf --repo-list` each repository, one to a line.
//! - **Databases copied into place are read as fetched ones.** Each
//!   `<repo>.db` was copied beside the machine's own with `cp -p` and
//!   renamed over it. A print with no `--dbpath` was then byte for byte
//!   the print from the fetch's directory, and `pacman -Su` upgraded
//!   what it named.
//! - **The machine's own lock.** With `/var/lib/pacman/db.lck` there,
//!   `pacman -Su` exited 1 with "unable to lock database", and named
//!   the file. So where it is there nothing is copied
//!   ([`Fetched::put_in_place`]).
//!
//! Note(cc): Arch's own repositories sign no database, so no
//! `<repo>.db.sig` was fetched, copied or removed in any reading. A
//! database and its signature are two renames here, so a `pacman` that
//! reads between them may refuse the pair. Trigger: the first machine
//! with a repository whose `SigLevel` requires a signed database.
//!
//! Note(cc): a run that is killed leaves its directory, with its
//! databases, until a person removes it. Trigger to have the next run
//! remove one nobody holds, as the stage does by a lock: the first
//! report of a machine that gathered them.

use std::path::{Path, PathBuf};

use lusid_cmd::{Command, CommandError};
use lusid_system::{OsKind, is_absolute};
use thiserror::Error;
use tracing::warn;

/// Where each fetch's directory is made: beside the machine's sets,
/// under lusid's own directory of the machine's state.
const FETCHES: &str = "/var/lib/lusid/pacman";

/// The name of pacman's lock, under the path of its databases.
const LOCK: &str = "db.lck";

/// Why pacman's databases could not be fetched into a directory of
/// lusid's own.
#[derive(Error, Debug)]
pub enum FetchError {
    /// A command of the fetch could not be run, or failed. Where it is
    /// pacman's own fetch, it holds what pacman wrote.
    #[error("{0}")]
    Command(#[from] CommandError),

    /// `pacman-conf DBPath` printed no path from the root.
    #[error("`pacman-conf DBPath` printed no path of pacman's databases: {said:?}")]
    NoDbPath { said: String },

    /// `pacman-conf --repo-list` printed a name that is no file's.
    #[error(
        "`pacman-conf --repo-list` names a repository whose database lusid cannot name a file \
         for: {repository:?}"
    )]
    NotARepository { repository: String },

    /// The system gave no random bytes for the directory's name.
    #[error("no name could be made up for the directory of a fetch: {0}")]
    NoName(#[source] getrandom::Error),

    /// Whether the fetch left a file could not be read.
    #[error("whether pacman's fetch left {} could not be read: {error}", path.display())]
    Unread {
        path: PathBuf,
        #[source]
        error: std::io::Error,
    },

    /// The fetch ended well and left no database for a repository
    /// pacman lists: pacman does not refresh it.
    #[error(
        "pacman's fetch ended well and left no database for the repository {repository}, which \
         `pacman-conf --repo-list` names, so what waits there cannot be read. pacman refreshes \
         no repository whose `Usage` in `pacman.conf` holds no `Sync`: where that is why, give \
         it `Sync`, or drop the item from the plan"
    )]
    NotFetched { repository: String },
}

/// Why the databases of a fetch could not be put in place as the
/// machine's own.
#[derive(Error, Debug)]
pub enum PutError {
    /// pacman's lock is there. Nothing was copied.
    #[error(
        "pacman's lock is there, {}: a pacman is running, or one was killed, so the machine's \
         databases are as they were and nothing was upgraded. Where no pacman is running, remove \
         the file, and apply again",
        lock.display()
    )]
    Locked { lock: PathBuf },

    /// Whether a file is there could not be read: pacman's lock, or a
    /// signature the fetch may have left. Nothing was copied.
    #[error(
        "whether {} is there could not be read, so the machine's databases are as they were and \
         nothing was upgraded: {error}",
        path.display()
    )]
    Unread {
        path: PathBuf,
        #[source]
        error: std::io::Error,
    },

    /// A copy or a rename failed. Some of the machine's databases may
    /// be the fetched ones, and a copy that was not renamed may lie
    /// beside them.
    #[error(
        "the databases lusid fetched and checked could not all be put in place as the machine's \
         own, and nothing was upgraded: {0}. The machine's databases may now be newer than its \
         packages, which Arch does not support: install nothing there until `sudo pacman -Syu`, \
         typed on the machine, has made the upgrade or said why it cannot. A file of lusid's, \
         `.lusid.<repository>.db`, may lie beside them, and is safe to remove"
    )]
    Copy(#[from] CommandError),
}

/// A `pacman-conf` that prints `word` of pacman's configuration, in
/// pacman's own words whatever the worker's locale.
fn configured(word: &str) -> Command {
    let mut command = Command::new("pacman-conf");
    command.env("LC_ALL", "C").arg(word);
    command
}

/// The path of pacman's databases, from what `pacman-conf DBPath`
/// printed: its one line, a path from the root.
///
/// The text is held to Linux's rule by name, as pacman writes it there,
/// so a build for any system reads it the same way.
fn read_dbpath(stdout: &str) -> Result<PathBuf, FetchError> {
    let path = stdout.trim();
    match is_absolute(OsKind::Linux, path) {
        true => Ok(PathBuf::from(path)),
        false => Err(FetchError::NoDbPath {
            said: stdout.to_owned(),
        }),
    }
}

/// Each repository `pacman-conf --repo-list` printed, one to a line. A
/// name that holds a `/` names no file of a directory, and fails the
/// reading.
fn read_repositories(stdout: &str) -> Result<Vec<String>, FetchError> {
    let names = stdout.lines().map(str::trim);
    let read = names.filter(|name| !name.is_empty()).map(|name| {
        let repository = name.to_owned();
        match name.contains('/') {
            true => Err(FetchError::NotARepository { repository }),
            false => Ok(repository),
        }
    });
    read.collect()
}

/// What `command` printed, as text.
async fn printed(mut command: Command) -> Result<String, CommandError> {
    Ok(String::from_utf8_lossy(&command.run().await?).into_owned())
}

/// A name for a fetch's directory, made up at random: 16 letters.
fn random_name() -> Result<String, FetchError> {
    let mut drawn = [0u8; 8];
    getrandom::fill(&mut drawn).map_err(FetchError::NoName)?;
    Ok(drawn.iter().map(|byte| format!("{byte:02x}")).collect())
}

/// The `mkdir` that makes the directory of a fetch, before `sudo`:
/// root's, written by root alone and read by all, so the worker's user
/// reads the databases there and cannot change them. Each directory
/// above it that is not there yet is made the same way, and one that is
/// there is left as it is.
fn made(dbpath: &Path) -> Command {
    let mut command = Command::new("mkdir");
    command.args(["-p", "-m", "755", "--"]);
    command.args(Path::new(FETCHES).parent());
    command.arg(FETCHES).arg(dbpath);
    command
}

/// The `ln` that makes `local` of a fetch's directory a link to the
/// machine's own, before `sudo`: pacman reads what is installed there.
fn linked(machine: &Path, dbpath: &Path) -> Command {
    let mut command = Command::new("ln");
    command.args(["-s", "--"]);
    command.arg(machine.join("local")).arg(dbpath.join("local"));
    command
}

/// The `pacman` that fetches each database into `dbpath`, before
/// `sudo`. It asks nothing, and writes no line to pacman's log.
fn fetch(dbpath: &Path) -> Command {
    let mut command = Command::new("pacman");
    command.env("LC_ALL", "C");
    command.args(["-Sy", "--noconfirm", "--dbpath"]).arg(dbpath);
    command.args(["--logfile", "/dev/null"]);
    command
}

/// What a fetch came to, from how it exited and what it wrote: nothing
/// where it exited well, and where it failed its words, what it wrote
/// to its stderr and then to its stdout.
///
/// An `error:` line beside an exit of 0 fails nothing: pacman writes
/// one for each server it gave up on before one answered.
fn read_fetch(succeeded: bool, stdout: &str, stderr: &str) -> Result<(), String> {
    match succeeded {
        true => Ok(()),
        false => Err(format!("{stderr}{stdout}")),
    }
}

/// The first of `repositories` that `fetched` says has no database.
fn missing(
    repositories: &[String],
    fetched: impl Fn(&str) -> Result<bool, FetchError>,
) -> Result<Option<&String>, FetchError> {
    for repository in repositories {
        if !fetched(repository)? {
            return Ok(Some(repository));
        }
    }
    Ok(None)
}

/// Whether something is at `path`. Where the system would not say, as
/// in a directory this user may not enter, that is an error: a path
/// that cannot be read is never taken for one that is not there.
fn there(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

/// The `rm` that removes the directory of a fetch, before `sudo`.
fn removed(dbpath: &Path) -> Command {
    let mut command = Command::new("rm");
    command.args(["-rf", "--"]).arg(dbpath);
    command
}

/// The file of `repository`'s database, in a `sync` directory.
fn database(repository: &str) -> String {
    format!("{repository}.db")
}

/// The file of the signature of `repository`'s database, in a `sync`
/// directory.
fn signature(repository: &str) -> String {
    format!("{repository}.db.sig")
}

/// The two commands that put `file` of the directory `from` in place
/// in the directory `to`, each before `sudo`: a copy beside its place
/// that keeps the file's time, as a fetch of pacman's own leaves it,
/// and a rename over it, so no `pacman` reads half a file.
fn placed(from: &Path, to: &Path, file: &str) -> [Command; 2] {
    let beside = to.join(format!(".lusid.{file}"));
    let mut copy = Command::new("cp");
    copy.args(["-p", "--"]).arg(from.join(file)).arg(&beside);
    let mut rename = Command::new("mv");
    rename.args(["-f", "--"]).arg(&beside).arg(to.join(file));
    [copy, rename]
}

/// The `rm` that removes `file` of the directory `sync`, there or not,
/// before `sudo`.
fn dropped(sync: &Path, file: &str) -> Command {
    let mut command = Command::new("rm");
    command.args(["-f", "--"]).arg(sync.join(file));
    command
}

/// pacman's databases as a fetch of lusid's own brought them, in a
/// directory of that fetch alone.
#[derive(Debug)]
pub struct Fetched {
    /// The fetch's directory.
    dbpath: PathBuf,

    /// The path of the machine's own databases, by `pacman-conf DBPath`.
    machine: PathBuf,

    /// Each repository `pacman-conf --repo-list` names.
    repositories: Vec<String>,
}

impl Fetched {
    /// Fetch pacman's databases into a new directory of lusid's own.
    ///
    /// `pacman-conf` is asked for the machine's path and its
    /// repositories, as the worker's user. The directory, its link and
    /// the fetch are each made under `sudo`. A fetch that fails, and
    /// one that leaves no database for a repository of the list, is an
    /// error, and its directory is removed.
    async fn fetch() -> Result<Self, FetchError> {
        let machine = read_dbpath(&printed(configured("DBPath")).await?)?;
        let repositories = read_repositories(&printed(configured("--repo-list")).await?)?;
        let dbpath = Path::new(FETCHES).join(random_name()?);
        made(&dbpath).sudo().run().await?;
        let fetched = Self {
            dbpath,
            machine,
            repositories,
        };
        match fetched.fill().await {
            Ok(()) => Ok(fetched),
            Err(error) => {
                fetched.remove().await;
                Err(error)
            }
        }
    }

    /// Fetch pacman's databases, hand the fetch to `read`, and remove
    /// its directory however `read` ended: the one way a fetch is used,
    /// so that no early return between the two leaves a directory of
    /// root's behind.
    pub async fn with<T, E>(read: impl AsyncFnOnce(&Fetched) -> Result<T, E>) -> Result<T, E>
    where
        E: From<FetchError>,
    {
        let fetched = Self::fetch().await?;
        let read = read(&fetched).await;
        fetched.remove().await;
        read
    }

    /// Link the machine's `local` into the directory, and fetch.
    ///
    /// The fetch's output is read whole and not passed on as it comes:
    /// a probe has no stream to pass it into, and the probe and the
    /// operation share this one fetch. Where it fails its words are the
    /// error's, and where it ends well what it wrote to its stderr is
    /// logged.
    ///
    /// Note(cc): so an apply shows nothing while its operation fetches,
    /// about 9 MB for Arch's `core` and `extra`. Trigger to pass the
    /// operation's fetch on into its stream: the first report of an
    /// apply that sat silent at it.
    async fn fill(&self) -> Result<(), FetchError> {
        linked(&self.machine, &self.dbpath).sudo().run().await?;
        let mut command = fetch(&self.dbpath).sudo();
        let outcome = command.outcome().await?;
        let stdout = String::from_utf8_lossy(&outcome.stdout);
        let stderr = String::from_utf8_lossy(&outcome.stderr);
        read_fetch(outcome.status.success(), &stdout, &stderr).map_err(|words| {
            CommandError::Failure {
                command: command.to_string(),
                stderr: words,
            }
        })?;
        if !stderr.trim().is_empty() {
            warn!(%stderr, "[pacman] a fetch that ended well wrote to its stderr");
        }
        let sync = self.dbpath.join("sync");
        let fetched = |repository: &str| {
            let path = sync.join(database(repository));
            there(&path).map_err(|error| FetchError::Unread { path, error })
        };
        match missing(&self.repositories, fetched)? {
            Some(repository) => Err(FetchError::NotFetched {
                repository: repository.clone(),
            }),
            None => Ok(()),
        }
    }

    /// The fetch's directory: what a reading of what waits is given as
    /// its `--dbpath`.
    pub fn dbpath(&self) -> &Path {
        &self.dbpath
    }

    /// Put the databases of this fetch in place as the machine's own,
    /// under `sudo`: each repository's database, and its signature
    /// where the fetch left one. Where it left none, the machine's own
    /// signature of that database is removed: it is the old database's.
    ///
    /// Where pacman's lock is there nothing is copied: a `pacman` is
    /// running, or one was killed, and the upgrade behind this would be
    /// refused for the lock. Which signatures the fetch left is read
    /// before the first copy too, so a path that cannot be read copies
    /// nothing.
    pub async fn put_in_place(&self) -> Result<(), PutError> {
        let is_there = |path: PathBuf| match there(&path) {
            Ok(is_there) => Ok(is_there),
            Err(error) => Err(PutError::Unread { path, error }),
        };
        let lock = self.machine.join(LOCK);
        if is_there(lock.clone())? {
            return Err(PutError::Locked { lock });
        }
        let from = self.dbpath.join("sync");
        let to = self.machine.join("sync");
        let mut signed = Vec::new();
        for repository in &self.repositories {
            signed.push(is_there(from.join(signature(repository)))?);
        }
        for (repository, signed) in self.repositories.iter().zip(signed) {
            for command in placed(&from, &to, &database(repository)) {
                command.sudo().run().await?;
            }
            let signature = signature(repository);
            match signed {
                true => {
                    for command in placed(&from, &to, &signature) {
                        command.sudo().run().await?;
                    }
                }
                false => {
                    dropped(&to, &signature).sudo().run().await?;
                }
            }
        }
        Ok(())
    }

    /// Remove the fetch's directory, under `sudo`. A removal that fails
    /// fails nothing: the directory stays, as a killed run's does, and
    /// the log says so.
    async fn remove(self) {
        if let Err(error) = removed(&self.dbpath).sudo().run().await {
            warn!(
                directory = %self.dbpath.display(),
                %error,
                "[pacman] the directory of a fetch could not be removed, and stays"
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `pacman-conf DBPath` printed on Arch, with pacman 7.1.0.
    const DBPATH: &str = "/var/lib/pacman/\n";

    /// What `pacman-conf --repo-list` printed there.
    const REPOSITORIES: &str = "core\nextra\n";

    /// What a fetch that reached no server wrote to its stderr there,
    /// for one database and one server, and its last line. It exited 1.
    const NO_SERVER: &str = "error: failed retrieving file 'core.db' from \
                             fastly.mirror.pkgbuild.com : Failed to connect to \
                             fastly.mirror.pkgbuild.com:443 after 1 ms: Could not connect to \
                             server\nerror: failed to synchronize all databases (failed to \
                             retrieve some files)\n";

    /// What a fetch whose first server was dead and whose second
    /// answered wrote to its stderr there, for one database. It exited
    /// 0, with each database fetched.
    const FIRST_SERVER_DEAD: &str = "error: failed retrieving file 'core.db' from \
                                     fastly.mirror.pkgbuild.com : Failed to connect to \
                                     fastly.mirror.pkgbuild.com:443 after 1 ms: Could not \
                                     connect to server\n";

    /// What a fetch that ended well wrote to its stdout there.
    const FETCHING: &str =
        ":: Synchronizing package databases...\n core downloading...\n extra downloading...\n";

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// `pacman-conf` gives the path of the machine's databases and each
    /// repository, one to a line. What is no path from the root is no
    /// answer, and neither is a repository's name that names no file
    /// of a directory.
    #[test]
    fn pacman_conf_gives_the_path_of_the_machine_s_databases_and_each_repository() {
        assert_eq!(configured("DBPath").to_string(), "pacman-conf DBPath");
        assert_eq!(
            configured("--repo-list").to_string(),
            "pacman-conf --repo-list"
        );
        let path = read_dbpath(DBPATH).expect("it is a path");
        assert_eq!(path, Path::new("/var/lib/pacman/"));
        for said in ["", "\n", "var/lib/pacman\n"] {
            let error = read_dbpath(said).expect_err("it is no path from the root");
            assert!(matches!(error, FetchError::NoDbPath { .. }), "{error}");
        }

        let repositories = read_repositories(REPOSITORIES).expect("they are names");
        assert_eq!(repositories, ["core", "extra"]);
        assert_eq!(read_repositories("").expect("none"), [] as [&str; 0]);
        let error = read_repositories("core\n../extra\n").expect_err("it names no file");
        assert!(
            matches!(&error, FetchError::NotARepository { repository } if repository == "../extra"),
            "{error}"
        );
    }

    /// Each command of a fetch: the directory is root's to write and
    /// everyone's to read, with each directory above it, its `local` is
    /// a link to the machine's, and the fetch asks nothing, is told the
    /// directory, and writes no line to pacman's log. The removal names
    /// the directory after `--`.
    // Rests on `/` as the separator of a path on the machine lusid runs
    // on: each `local` is put together by `Path::join`.
    #[cfg(unix)]
    #[test]
    fn each_command_of_a_fetch_names_the_directory_of_that_fetch() {
        let dbpath = Path::new("/var/lib/lusid/pacman/0123456789abcdef");
        assert_eq!(
            made(dbpath).to_string(),
            "mkdir -p -m 755 -- /var/lib/lusid /var/lib/lusid/pacman \
             /var/lib/lusid/pacman/0123456789abcdef"
        );
        assert_eq!(
            linked(Path::new("/var/lib/pacman/"), dbpath).to_string(),
            "ln -s -- /var/lib/pacman/local /var/lib/lusid/pacman/0123456789abcdef/local"
        );
        assert_eq!(
            fetch(dbpath).to_string(),
            "pacman -Sy --noconfirm --dbpath /var/lib/lusid/pacman/0123456789abcdef --logfile \
             /dev/null"
        );
        // It says what it says in pacman's own words, under `sudo` too.
        let in_c = ("LC_ALL".to_owned(), Some("C".to_owned()));
        assert_eq!(fetch(dbpath).get_envs(), [in_c]);
        assert_eq!(
            removed(dbpath).to_string(),
            "rm -rf -- /var/lib/lusid/pacman/0123456789abcdef"
        );
    }

    /// A file that is there is there, and one that is not is not. A
    /// path the system refuses to look under is neither: it is an
    /// error, so no caller takes it for a file that is absent.
    // Rests on the error a Unix gives for a path under a file, `ENOTDIR`:
    // Windows says there that nothing is found.
    #[cfg(unix)]
    #[test]
    fn a_path_that_cannot_be_read_is_never_taken_for_one_that_is_not_there() {
        let dir = tempfile::tempdir().expect("a scratch directory");
        let file = dir.path().join("core.db");
        assert!(!there(&file).expect("it was looked for"));
        std::fs::write(&file, "").expect("write the file");
        assert!(there(&file).expect("it was looked for"));
        // A file is no directory to look under.
        let under_a_file = file.join("core.db.sig");
        assert!(there(&under_a_file).is_err());
    }

    /// A name is 16 letters that are a file's, and two are not the
    /// same.
    #[test]
    fn a_fetch_s_directory_has_a_name_made_up_at_random() {
        let one = random_name().expect("a name");
        let other = random_name().expect("a name");
        assert_eq!(one.len(), 16);
        assert!(one.chars().all(|c| c.is_ascii_hexdigit()), "{one}");
        assert_ne!(one, other);
    }

    /// A fetch fails by its exit code, and is shown with what pacman
    /// wrote to both streams. One that exited 0 fails nothing, though
    /// pacman wrote an `error:` line for a server it gave up on.
    #[test]
    fn a_fetch_fails_by_its_exit_code_and_an_error_line_beside_an_exit_of_0_fails_nothing() {
        assert_eq!(read_fetch(true, FETCHING, ""), Ok(()));
        assert_eq!(read_fetch(true, FETCHING, FIRST_SERVER_DEAD), Ok(()));
        assert_eq!(
            read_fetch(false, FETCHING, NO_SERVER),
            Err(format!("{NO_SERVER}{FETCHING}"))
        );
    }

    /// A repository of the list with no database after the fetch is
    /// found by its name, and the words say what to do.
    #[test]
    fn a_repository_of_the_list_with_no_database_after_a_fetch_is_found_by_its_name() {
        let repositories = names(&["core", "extra"]);
        let found = |fetched: &dyn Fn(&str) -> bool| {
            let missing = missing(&repositories, |repository| Ok(fetched(repository)));
            missing.expect("each was read").cloned()
        };
        assert_eq!(found(&|_| true), None);
        assert_eq!(
            found(&|repository| repository == "core"),
            Some("extra".to_owned())
        );
        assert!(matches!(missing(&[], |_| Ok(false)), Ok(None)));
        // A database that could not be looked for is no database that
        // is not there: the reading fails by its path.
        let unread = |_: &str| {
            Err(FetchError::Unread {
                path: PathBuf::from("/var/lib/lusid/pacman/0123456789abcdef/sync/core.db"),
                error: std::io::ErrorKind::PermissionDenied.into(),
            })
        };
        let error = missing(&repositories, unread).expect_err("it was not read");
        assert!(
            error.to_string().starts_with(
                "whether pacman's fetch left \
                 /var/lib/lusid/pacman/0123456789abcdef/sync/core.db could not be read"
            ),
            "{error}"
        );

        let error = FetchError::NotFetched {
            repository: "extra".to_owned(),
        };
        assert_eq!(
            error.to_string(),
            "pacman's fetch ended well and left no database for the repository extra, which \
             `pacman-conf --repo-list` names, so what waits there cannot be read. pacman \
             refreshes no repository whose `Usage` in `pacman.conf` holds no `Sync`: where that \
             is why, give it `Sync`, or drop the item from the plan"
        );
    }

    /// A file is copied beside its place with its time kept, and then
    /// renamed over it. A signature the fetch did not leave is removed,
    /// there or not.
    // Rests on `/` as the separator of a path on the machine lusid runs
    // on: each file's path is put together by `Path::join`.
    #[cfg(unix)]
    #[test]
    fn a_database_is_copied_beside_the_machine_s_own_with_its_time_kept_and_renamed_over_it() {
        let from = Path::new("/var/lib/lusid/pacman/0123456789abcdef/sync");
        let to = Path::new("/var/lib/pacman/sync");
        assert_eq!(database("core"), "core.db");
        assert_eq!(signature("core"), "core.db.sig");
        let [copy, rename] = placed(from, to, "core.db");
        assert_eq!(
            copy.to_string(),
            "cp -p -- /var/lib/lusid/pacman/0123456789abcdef/sync/core.db \
             /var/lib/pacman/sync/.lusid.core.db"
        );
        assert_eq!(
            rename.to_string(),
            "mv -f -- /var/lib/pacman/sync/.lusid.core.db /var/lib/pacman/sync/core.db"
        );
        assert_eq!(
            dropped(to, "core.db.sig").to_string(),
            "rm -f -- /var/lib/pacman/sync/core.db.sig"
        );
    }

    /// The lock's refusal names the file and says that nothing was
    /// copied, and a copy that failed says what state the machine may
    /// stand in and the way out.
    #[test]
    fn a_refusal_to_put_the_databases_in_place_says_what_state_the_machine_s_own_are_in() {
        let locked = PutError::Locked {
            lock: PathBuf::from("/var/lib/pacman/db.lck"),
        };
        assert_eq!(
            locked.to_string(),
            "pacman's lock is there, /var/lib/pacman/db.lck: a pacman is running, or one was \
             killed, so the machine's databases are as they were and nothing was upgraded. Where \
             no pacman is running, remove the file, and apply again"
        );
        let copy = PutError::Copy(CommandError::Failure {
            command: "cp".to_owned(),
            stderr: "cp: no space left".to_owned(),
        });
        let said = copy.to_string();
        assert!(
            said.contains("may now be newer than its packages") && said.contains("pacman -Syu"),
            "{said}"
        );
        assert!(said.contains("`.lusid.<repository>.db`"), "{said}");
        let unread = PutError::Unread {
            path: PathBuf::from("/var/lib/pacman/db.lck"),
            error: std::io::ErrorKind::PermissionDenied.into(),
        };
        assert!(
            unread.to_string().starts_with(
                "whether /var/lib/pacman/db.lck is there could not be read, so the machine's \
                 databases are as they were and nothing was upgraded"
            ),
            "{unread}"
        );
    }
}
