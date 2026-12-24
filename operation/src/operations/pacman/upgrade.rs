//! An upgrade of every package pacman holds, held to the versions that
//! were approved. `docs/reference/resources.md`, `@resource/pacman-upgrade`,
//! has what a plan's author is promised.
//!
//! Every reading here is of pacman 7.0.0 with libalpm 15.0.0: read in
//! `pacman(8)` and `pacman.conf(5)`, and run as a user who is not root,
//! over a scratch root and a scratch repository. An upgrade itself was
//! run there under `fakeroot`.
//!
//! - **The command is `pacman -Su`**, with no `-y`: "Upgrades all
//!   packages that are out-of-date. Each currently-installed package
//!   will be examined and upgraded if a newer package exists", and
//!   "Dependencies are automatically resolved at this level and will be
//!   installed/upgraded if necessary". So it may add a package a new
//!   version depends on. It reads the databases pacman last fetched and
//!   fetches none: `-y` is what has pacman "Download a fresh copy of
//!   the master package databases".
//! - **What it would install is its own print** ([`simulated`]):
//!   `--print` has pacman "Only print the targets instead of performing
//!   the actual operation", and `--print-format` gives each target's
//!   "pkgname" as `%n`, its "pkgver" as `%v` and its "replaces" as `%R`.
//!   Run so, pacman printed a line for each package the upgrade
//!   installs, a package a new version depends on among them: the name,
//!   the version, and each entry of the package's `replaces`, with one
//!   space between. Where nothing waits it printed nothing and exited
//!   0. It wrote nothing under the root, and printed the same while
//!   another process held the database's lock.
//! - **`--noconfirm` replaces a package, and removes none for a
//!   conflict.** `pacman(8)` says of it only that it will bypass "any
//!   and all" of pacman's questions. Run so, pacman took each
//!   question's own answer:
//!   - Where a package of the databases names an installed one in its
//!     `replaces`, pacman asks "Replace other with scratch/newother?
//!     [Y/n]", takes the yes, removes `other` and installs `newother`.
//!     The print names `newother` and no removal.
//!   - Where a package the upgrade installs conflicts with an installed
//!     one, pacman asks "newlib-1.0-1 and other-1.0-1 are in conflict.
//!     Remove other? [y/N]", takes the no, and fails with "unresolvable
//!     package conflicts detected". Nothing was changed. The print
//!     does not look for conflicts: it named the packages and exited 0.
//! - **A replacement is left out by `--ignore`**, which "Directs pacman
//!   to ignore upgrades of package even if there is one available".
//!   Told to ignore the installed package, pacman 7.0.0 said "ignoring
//!   package replacement (other-1.0-1 => newother-2.0-1)", and left the
//!   package where it was: not replaced, and not taken to a newer
//!   version of its own either. So lusid has pacman ignore each
//!   installed package that a package of the upgrade names in its
//!   `replaces` ([`Reading`]), and an upgrade of lusid's removes none.
//! - **A changed configuration file stays.** "HANDLING CONFIG FILES" of
//!   `pacman(8)`: where the file a package first installed, the file on
//!   the machine and the file of the new version all differ, pacman
//!   will "install the new file with a .pacnew extension and warn the
//!   user". Run so, the changed file was as it was, and the new one lay
//!   beside it as `<file>.pacnew`.
//! - **What is out of date and not in the upgrade** is what `IgnorePkg`
//!   or `IgnoreGroup` of `pacman.conf` holds back: `pacman.conf(5)` has
//!   `IgnorePkg` instruct "pacman to ignore any upgrades for this
//!   package when performing a --sysupgrade". The print leaves such a
//!   package out and says nothing of it. `pacman -Qqu` names it
//!   ([`out_of_date`]): `-u` filters a query "to packages that are
//!   out-of-date on the local system. Only package versions are used to
//!   find outdated packages; replacements are not checked here", and
//!   under `-q` "a bare query will only show package names". Its
//!   version to come is what a print of its own install names
//!   ([`named`]), which pacman gave for an ignored package too.
//!
//! - **Where the rest of an upgrade needs what lusid or `pacman.conf`
//!   leaves out, pacman cannot make it.** With a package ignored whose
//!   newer version another package of the upgrade depends on, the print
//!   exited 1: it wrote "unable to satisfy dependency 'lib-a>=2'
//!   required by app" to its stdout and "failed to prepare transaction"
//!   to its stderr. A reading that fails holds both ([`printed_by`]).
//!
//! - **The print names what a package replaces, and not whether this
//!   upgrade would replace it.** `%R` is the package's own `replaces`.
//!   Where the replacing package is in the upgrade for another reason,
//!   as a new version of a package the machine holds or one that
//!   another package depends on, the print was the same with `--ignore
//!   other` and without, in each of these: a package merged into
//!   another, which pacman replaced; a package a repository ahead of
//!   the replacing one still holds, which pacman left and asked
//!   nothing; and a package of `IgnorePkg`, which pacman left with
//!   "ignoring package replacement". No reading under `--print` told
//!   them apart. So lusid ignores the package in each, since in one of
//!   them pacman would remove it, and the upgrade then installs the
//!   replacing package beside it, or fails on their conflict by
//!   pacman's words.
//!
//! How old the databases are, pacman does not tell: no page gives a
//! reading of when `-y` last ran. Over a root whose databases were
//! never fetched the print named nothing and exited 0, and `pacman
//! -Qqu` exited 1 with a warning, "database file for 'scratch' does not
//! exist (use '-Sy' to download)": to pacman nothing waits there, and
//! so the item reads. A database pacman could not open is another
//! matter, which [`said_error`] has.
//!
//! - **An entry of `replaces` may hold a version**, as `other<2`, and
//!   pacman replaces nothing for one the installed package does not
//!   meet. With `other` at 3.0-1 and a new `app` whose `replaces` holds
//!   `other<2`, the print named `app 1.1-1 other<2` with `--ignore
//!   other` and without, and the upgrade moved `app` and asked nothing.
//!   So lusid asks pacman which such entries the machine does not meet
//!   ([`unmet_of`]), and takes none of those for a replacement.
//!
//! Note(cc): `pacman -T` counts what a package provides, and a
//! replacement does not. So where another installed package provides
//! the name at a version an entry meets, the entry reads as met though
//! the named package's own version does not meet it, and that package
//! is left, or the probe refused, where pacman would replace nothing.
//! Nothing is removed either way. Trigger: the first report of one.
//!
//! Note(cc): a replacement `pacman.conf` itself holds back may be named
//! nowhere. With the replaced package or the replacing one in
//! `IgnorePkg`, and the replacing one in the upgrade for the
//! replacement alone, pacman passes the replacement over, and neither
//! the print nor `pacman -Qqu` names either package: the item then
//! reads as up to date. Trigger to read it: a reading of pacman's that
//! names a replacement it ignores.
//!
//! Note(cc): no reading names a conflict. `%H` of the print gives each
//! package's `conflicts`, and whether pacman counts one against an
//! installed package rests on its version and on what each package
//! provides. Such an upgrade shows in a preview as a change, and fails
//! in its apply by pacman's own words, with nothing changed. Trigger to
//! read it: the first report of one.

use std::collections::{BTreeMap, BTreeSet};

use lusid_cmd::{Command, CommandError};
use thiserror::Error;
use tracing::warn;

use super::{PacmanApplyError, listed};
use crate::Waiting;

/// What each line of a printed upgrade holds: the package, its version,
/// and each entry of its `replaces`.
const UPGRADE_FORMAT: &str = "%n %v %R";

/// What each line of a printed install holds: the package and its
/// version.
const NAMED_FORMAT: &str = "%n %v";

/// A `pacman` that says what it says in its own words, whatever the
/// worker's locale: [`said_error`] reads the label of a line.
fn pacman() -> Command {
    let mut command = Command::new("pacman");
    command.env("LC_ALL", "C");
    command
}

/// Whether pacman wrote an error to its stderr: a line that opens
/// `error:`, as pacman 7.0.0 labels one under `LC_ALL=C`.
///
/// pacman exits 0 where it could not open a database. Over a database
/// cut short, and over one the user may not read, the print of an
/// upgrade printed nothing and exited 0, and `pacman -Qqu` exited 1 as
/// it does where nothing is out of date. Each wrote "error: could not
/// open file .../sync/scratch.db" to its stderr, and no exit code and no
/// query told that machine from one that is up to date. A warning opens
/// `warning:`, and stands beside an answer that holds.
///
/// Note(cc): no page of pacman's gives the label. A pacman that words
/// it another way would have a database that cannot be read pass as
/// one that holds nothing new. The trigger to drop this is a pacman
/// that exits with a failure for a database it cannot open.
fn said_error(stderr: &str) -> bool {
    stderr.lines().any(|line| line.starts_with("error:"))
}

/// The `pacman` that upgrades every package but `ignored`, as far as
/// its words go: `--noconfirm` has it ask nothing, and no `-y` is among
/// them, so it reads the databases as they are.
fn upgrade(ignored: &BTreeSet<String>) -> Command {
    let mut command = pacman();
    command.args(["-Su", "--noconfirm"]);
    if !ignored.is_empty() {
        let ignored: Vec<&str> = ignored.iter().map(String::as_str).collect();
        command.arg("--ignore").arg(ignored.join(","));
    }
    command
}

/// The `pacman` that only says what an upgrade would install, and
/// changes nothing: a line for each package, by [`read_printed`]. It
/// runs as the worker's user.
pub fn simulated(ignored: &BTreeSet<String>) -> Command {
    let mut command = upgrade(ignored);
    command.args(["--print", "--print-format", UPGRADE_FORMAT]);
    command
}

/// The `pacman` that upgrades every package but `ignored`, before
/// `sudo`.
pub fn command(ignored: &BTreeSet<String>) -> Command {
    let mut command = upgrade(ignored);
    command.arg("--color=never");
    command
}

/// The `pacman` that names each installed package, one to a line.
fn installed_names() -> Command {
    let mut command = pacman();
    command.arg("-Qq");
    command
}

/// The `pacman` that names each installed package the databases hold a
/// newer version of, one to a line, a package `pacman.conf` has it
/// ignore among them.
fn names_out_of_date() -> Command {
    let mut command = pacman();
    command.arg("-Qqu");
    command
}

/// The names [`names_out_of_date`] listed, from how it exited and what
/// it wrote, and `None` where it failed.
///
/// pacman 7.0.0 exits 1 and prints nothing where no package is out of
/// date, and a warning on its stderr then says nothing of that: it
/// exited so with a warning of a directive of `pacman.conf` it does not
/// know, and with one of a database that was never fetched. So an exit
/// of 1 with nothing printed is a list of none beside a warning. Beside
/// an error it is a failure ([`said_error`]), and so is a list.
pub fn read_out_of_date(succeeded: bool, stdout: &str, stderr: &str) -> Option<Vec<String>> {
    match (succeeded, stdout.trim().is_empty(), said_error(stderr)) {
        (_, _, true) | (false, false, false) => None,
        (true, _, false) => Some(read_names(stdout)),
        (false, true, false) => Some(Vec::new()),
    }
}

/// The name of each installed package pacman's databases hold a newer
/// version of, as the worker's user.
pub async fn out_of_date() -> Result<Vec<String>, CommandError> {
    let mut command = names_out_of_date();
    let outcome = command.outcome().await?;
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    if !stderr.trim().is_empty() {
        warn!(%stderr, "[pacman] the query of what is out of date wrote to its stderr");
    }
    let read = read_out_of_date(outcome.status.success(), &stdout, &stderr);
    read.ok_or_else(|| CommandError::Failure {
        command: command.to_string(),
        stderr: stderr.into_owned(),
    })
}

/// The `pacman` that prints the version an install of each of
/// `packages` would bring, and changes nothing: a line for each, by
/// [`read_printed`]. It looks at no dependency, so it names `packages`
/// alone.
fn named(packages: &[String]) -> Command {
    let mut command = pacman();
    command
        .args(["-S", "--noconfirm", "--nodeps", "--nodeps"])
        .args(["--print", "--print-format", NAMED_FORMAT, "--"])
        .args(packages);
    command
}

/// Each name of `listed`, what a query printed under `-q`: one to a
/// line.
pub fn read_names(listed: &str) -> Vec<String> {
    let names = listed.lines().map(str::trim);
    names
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A line of a print that is no package at a version.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error("what pacman printed for `--print` holds a line that is no package at a version: {line:?}")]
pub struct NotAList {
    pub line: String,
}

/// One package of a print: what pacman would install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Printed {
    /// The package, as pacman's version list names it.
    pub package: String,

    /// The version pacman would install.
    pub version: String,

    /// Each entry of the package's `replaces`, as pacman printed it: a
    /// name, or a name with a version it holds the name to, as
    /// `other<2`.
    pub replaces: Vec<String>,
}

/// The name of an entry of a package's `replaces`, which may hold the
/// name to a version: `other` of `other<2`.
fn replaced_name(entry: &str) -> &str {
    let end = entry.find(['<', '>', '=']).unwrap_or(entry.len());
    &entry[..end]
}

/// Whether `name` is made of the characters a package's name holds.
fn is_name(name: &str) -> bool {
    let of_a_name = |c: char| c.is_ascii_alphanumeric() || "@._+-".contains(c);
    !name.is_empty() && name.chars().all(of_a_name)
}

/// Each package of `stdout`, what a `pacman --print` printed, in
/// pacman's order: a line is a name, a version, and then each entry of
/// the package's `replaces` where the format asks for them. Nothing
/// printed is no package.
///
/// A line that is no such thing fails the reading by the line: a name
/// holds a package's characters alone, and a version holds the `-` that
/// stands before a package's release, as every package `makepkg` builds
/// has one. So a line of pacman's prose is no package.
pub fn read_printed(stdout: &str) -> Result<Vec<Printed>, NotAList> {
    let lines = stdout.lines().filter(|line| !line.trim().is_empty());
    let read = lines.map(|line| {
        let mut fields = line.split_whitespace();
        let (Some(package), Some(version)) = (fields.next(), fields.next()) else {
            return Err(NotAList { line: line.into() });
        };
        let replaces: Vec<String> = fields.map(str::to_owned).collect();
        let named = |entry: &String| is_name(replaced_name(entry));
        if !is_name(package) || !version.contains('-') || !replaces.iter().all(named) {
            return Err(NotAList { line: line.into() });
        }
        Ok(Printed {
            package: package.to_owned(),
            version: version.to_owned(),
            replaces,
        })
    });
    read.collect()
}

/// What an upgrade of lusid's would do, read from pacman's prints: the
/// packages it installs, and the installed packages it has pacman
/// ignore so that none is replaced.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Reading {
    /// Each package the upgrade installs, in pacman's order: the last
    /// print, made with `ignored`.
    pub installs: Vec<Printed>,

    /// Each installed package pacman is told to ignore: one that a
    /// package of a print names in its `replaces`.
    pub ignored: BTreeSet<String>,

    /// For each of `ignored`, the packages that would replace it, each
    /// as its name and its version: `newother 2.0-1`.
    pub replaced_by: BTreeMap<String, Vec<String>>,

    /// Each entry of a `replaces` that holds a version the machine
    /// does not meet, as `other<2` where `other` is at 3.0-1: pacman
    /// replaces nothing for it, so it is no replacement.
    pub unmet: BTreeSet<String>,
}

impl Reading {
    /// Take `printed`, what pacman printed with `self.ignored`, as what
    /// the upgrade installs, and add to `ignored` each of `installed`
    /// that one of its packages replaces. Whether the reading is
    /// settled: no package was added, so `printed` is what an upgrade
    /// with `ignored` installs.
    fn take(&mut self, printed: Vec<Printed>, installed: &BTreeSet<String>) -> bool {
        let mut settled = true;
        for package in &printed {
            for name in self.replaces_of(package) {
                if !installed.contains(name) {
                    continue;
                }
                let by = format!("{} {}", package.package, package.version);
                let replacers = self.replaced_by.entry(name.to_owned()).or_default();
                if !replacers.contains(&by) {
                    replacers.push(by);
                }
                settled &= !self.ignored.insert(name.to_owned());
            }
        }
        self.installs = printed;
        settled
    }

    /// The name of each other package that `package` replaces: each
    /// entry of its `replaces` but its own name and an entry the
    /// machine does not meet.
    fn replaces_of<'a>(&self, package: &'a Printed) -> Vec<&'a str> {
        let met = package
            .replaces
            .iter()
            .filter(|entry| !self.unmet.contains(*entry));
        let names = met.map(|entry| replaced_name(entry));
        names.filter(|name| *name != package.package).collect()
    }

    /// Each entry of a `replaces` among `printed` that holds a version
    /// and names one of `installed`: what [`unmet`] is asked.
    fn versioned(printed: &[Printed], installed: &BTreeSet<String>) -> BTreeSet<String> {
        let entries = printed.iter().flat_map(|package| &package.replaces);
        let versioned = entries.filter(|entry| {
            let name = replaced_name(entry);
            name != entry.as_str() && installed.contains(name)
        });
        versioned.cloned().collect()
    }
}

/// Why an upgrade could not be read.
#[derive(Error, Debug)]
pub enum ReadError {
    /// A `pacman` could not be run, or failed.
    #[error("{0}")]
    Command(#[from] CommandError),

    /// What pacman printed is no list of packages.
    #[error("{0}")]
    NotAList(#[from] NotAList),
}

/// What a `pacman --print` printed, from how it exited and what it
/// wrote, and where it failed its words: what it wrote to its stderr
/// and then to its stdout. pacman 7.0.0 names the dependency it could
/// not satisfy on its stdout, and says only that it failed on its
/// stderr. A print that exited 0 and wrote an error is a failure too
/// ([`said_error`]).
fn read_print(succeeded: bool, stdout: String, stderr: &str) -> Result<String, String> {
    match succeeded && !said_error(stderr) {
        true => Ok(stdout),
        false => Err(format!("{stderr}{stdout}")),
    }
}

/// What `command`, a `pacman --print`, printed, by [`read_print`].
async fn printed_by(mut command: Command) -> Result<String, CommandError> {
    let outcome = command.outcome().await?;
    let stdout = String::from_utf8_lossy(&outcome.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    if outcome.status.success() && !stderr.trim().is_empty() {
        warn!(%stderr, "[pacman] a print wrote to its stderr");
    }
    read_print(outcome.status.success(), stdout, &stderr).map_err(|words| CommandError::Failure {
        command: command.to_string(),
        stderr: words,
    })
}

/// The `pacman` that says which of `entries` the machine does not
/// meet: each an entry of a package's `replaces` that holds a version,
/// as `other<2`. `pacman(8)`, `-T`: it returns "a list of dependencies
/// that are not currently satisfied on the system". pacman 7.0.0
/// printed each such entry on a line of its own and exited 127, and
/// printed nothing and exited 0 where the machine meets them all.
fn unmet_of(entries: &BTreeSet<String>) -> Command {
    let mut command = pacman();
    command.arg("-T").arg("--").args(entries);
    command
}

/// Each of `asked` that pacman's `-T` printed as one the machine does
/// not meet, from its exit code and what it printed, and `None` where
/// that is no such answer.
fn read_unmet(
    code: Option<i32>,
    stdout: &str,
    asked: &BTreeSet<String>,
) -> Option<BTreeSet<String>> {
    let unmet: BTreeSet<String> = read_names(stdout).into_iter().collect();
    match code {
        Some(0) if unmet.is_empty() => Some(unmet),
        Some(127) if !unmet.is_empty() && unmet.is_subset(asked) => Some(unmet),
        _ => None,
    }
}

/// Each of `asked` that the machine does not meet, by [`unmet_of`], as
/// the worker's user. With nothing asked it starts no `pacman`.
async fn unmet(asked: &BTreeSet<String>) -> Result<BTreeSet<String>, CommandError> {
    if asked.is_empty() {
        return Ok(BTreeSet::new());
    }
    let mut command = unmet_of(asked);
    let outcome = command.outcome().await?;
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    read_unmet(outcome.status.code(), &stdout, asked).ok_or_else(|| CommandError::Failure {
        command: command.to_string(),
        stderr: format!("{}{stdout}", String::from_utf8_lossy(&outcome.stderr)),
    })
}

/// The version an install of each of `packages` would bring, by
/// [`named`], as the worker's user.
pub async fn versions_to_come(packages: &[String]) -> Result<Vec<Printed>, ReadError> {
    Ok(read_printed(&printed_by(named(packages)).await?)?)
}

/// Read what an upgrade would do on a machine that holds `installed`,
/// by pacman's own print, which changes nothing.
///
/// A print is made again with each installed package that the one
/// before would replace ignored, until one names no more: what it
/// prints is then what the upgrade with those ignored installs. Each
/// print but the last adds a package to the ignored ones, of the
/// packages the machine holds, so there are no more prints than those
/// and one. Most machines take one, and a machine with a replacement
/// two.
pub async fn read(installed: &BTreeSet<String>) -> Result<Reading, ReadError> {
    let mut reading = Reading::default();
    loop {
        let stdout = printed_by(simulated(&reading.ignored)).await?;
        let printed = read_printed(&stdout)?;
        reading.unmet = unmet(&Reading::versioned(&printed, installed)).await?;
        if reading.take(printed, installed) {
            return Ok(reading);
        }
    }
}

/// The name of each package pacman holds as installed, for an
/// operation, which has no version list.
pub(super) async fn installed() -> Result<BTreeSet<String>, CommandError> {
    let names = listed(installed_names()).await?;
    Ok(read_names(&names).into_iter().collect())
}

/// The command of an upgrade whose change named `approved`, where `now`
/// is a reading made just before it runs: `pacman -Su` with the
/// packages of that reading ignored. An error, and so no command, where
/// `now` would have the upgrade do more than was approved
/// ([`does_more`]). `None` where nothing waits by now: no `pacman` is
/// started for nothing.
pub(super) fn checked(
    approved: &[Waiting],
    now: &Reading,
) -> Result<Option<Command>, PacmanApplyError> {
    if let Some(more) = does_more(approved, &now.installs) {
        return Err(more);
    }
    Ok((!now.installs.is_empty()).then(|| command(&now.ignored)))
}

/// What `now`, the packages a print made just before an upgrade names,
/// would have it do beyond `approved`, the packages its change named: a
/// package at another version than the one approved, and a package the
/// change did not name. `None` where it does no more.
///
/// An upgrade that would do less is as approved: each version it
/// installs is one the change named. That is a package someone upgraded
/// since, and one that has come to be ignored.
fn does_more(approved: &[Waiting], now: &[Printed]) -> Option<PacmanApplyError> {
    let approved: BTreeMap<&str, &str> = approved
        .iter()
        .map(|waiting| (waiting.package.as_str(), waiting.to.as_str()))
        .collect();
    let mut moved = Vec::new();
    let mut added = Vec::new();
    for Printed {
        package, version, ..
    } in now
    {
        match approved.get(package.as_str()) {
            Some(to) if to == version => {}
            Some(to) => moved.push(format!("{package} {version}, where {to} was approved")),
            None => added.push(format!("{package} {version}")),
        }
    }
    (!moved.is_empty() || !added.is_empty())
        .then_some(PacmanApplyError::UpgradeDoesMore { moved, added })
}

pub(super) fn format_does_more(moved: &[String], added: &[String]) -> String {
    let mut more = Vec::new();
    if !moved.is_empty() {
        more.push(format!("install {}", moved.join(", ")));
    }
    if !added.is_empty() {
        more.push(format!(
            "install {}, which the upgrade's change did not name",
            added.join(", ")
        ));
    }
    format!(
        "pacman would now {}, so nothing was upgraded: pacman's databases or the machine's \
         packages have changed since the upgrade was read. Preview again",
        more.join(", and ")
    )
}

/// Readings of pacman 7.0.0, each as it printed over a scratch root
/// that held `app`, `lib-a` and `other` at 1.0-1, for the tests.
#[cfg(test)]
pub(crate) mod readings {
    /// `pacman -Su --noconfirm --print --print-format '%n %v %R'` where
    /// nothing waits: nothing, and pacman exited 0.
    pub const NOTHING_WAITS: &str = "";

    /// The same where the databases hold `app` at 1.1-1, which depends
    /// on a `lib-b` the machine does not hold, and `other` at 1.0-2.
    /// No package replaces one, so each line ends in the space that
    /// stands before an empty `%R`.
    pub const TWO_WAIT: &str = "lib-b 1.0-1 \napp 1.1-1 \nother 1.0-2 \n";

    /// The same once the databases also hold `newother` at 2.0-1, which
    /// replaces `other`: pacman names the package that replaces, and no
    /// newer version of `other`.
    pub const ONE_IS_REPLACED: &str = "lib-b 1.0-1 \napp 1.1-1 \nnewother 2.0-1 other\n";

    /// The same with `--ignore other`: `other` is neither replaced nor
    /// taken to its own newer version.
    pub const THE_REPLACED_ONE_IGNORED: &str = "lib-b 1.0-1 \napp 1.1-1 \n";

    /// A line of a package with an epoch that replaces three: one by
    /// its name, one held to a version, and one the machine does not
    /// hold.
    pub const REPLACES_SEVERAL: &str = "multi 1:2.0-1 lib-a other<2 gone\n";

    /// `pacman -S --noconfirm --nodeps --nodeps --print --print-format
    /// '%n %v' -- app`, where `pacman.conf` holds `IgnorePkg = app`.
    pub const AN_IGNORED_ONE_NAMED: &str = "app 1.1-1\n";

    /// `pacman -Qqu` there, with `IgnorePkg = app`: the ignored package
    /// is named with the rest.
    pub const OUT_OF_DATE: &str = "app\nother\n";

    /// What the print and `pacman -Qqu` each wrote to their stderr over
    /// a database cut short, with a path of the scratch root's cut to
    /// its end. The print exited 0.
    pub const AN_ERROR: &str =
        "error: could not open file /var/lib/pacman/sync/scratch.db: truncated gzip input\n";

    /// What `pacman -Qqu` wrote to its stderr with a directive in
    /// `pacman.conf` that pacman does not know, and nothing out of
    /// date. It exited 1.
    pub const A_WARNING: &str = "warning: config file /etc/pacman.conf, line 10: directive \
                                 'NoSuchDirective' in section 'options' not recognized.\n";
}

#[cfg(test)]
mod tests {
    use super::*;

    fn printed(package: &str, version: &str, replaces: &[&str]) -> Printed {
        Printed {
            package: package.to_owned(),
            version: version.to_owned(),
            replaces: replaces.iter().map(|entry| (*entry).to_owned()).collect(),
        }
    }

    fn waiting(package: &str, from: Option<&str>, to: &str) -> Waiting {
        Waiting {
            package: package.to_owned(),
            from: from.map(str::to_owned),
            to: to.to_owned(),
        }
    }

    fn names(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    /// The readings pacman gave: nothing waiting reads as no package,
    /// and each line of a print as a package with the version to come,
    /// a package a new version depends on among them. A package that
    /// replaces others is read with each entry, an epoch stays in its
    /// version, and a print with no `replaces` in its format reads the
    /// same way.
    #[test]
    fn a_reading_pacman_printed_gives_each_package_the_upgrade_installs_with_the_version_to_come_and_nothing_waiting_gives_none()
     {
        assert_eq!(read_printed(readings::NOTHING_WAITS), Ok(vec![]));
        assert_eq!(
            read_printed(readings::TWO_WAIT),
            Ok(vec![
                printed("lib-b", "1.0-1", &[]),
                printed("app", "1.1-1", &[]),
                printed("other", "1.0-2", &[]),
            ])
        );
        assert_eq!(
            read_printed(readings::ONE_IS_REPLACED),
            Ok(vec![
                printed("lib-b", "1.0-1", &[]),
                printed("app", "1.1-1", &[]),
                printed("newother", "2.0-1", &["other"]),
            ])
        );
        assert_eq!(
            read_printed(readings::REPLACES_SEVERAL),
            Ok(vec![printed(
                "multi",
                "1:2.0-1",
                &["lib-a", "other<2", "gone"]
            )])
        );
        assert_eq!(
            read_printed(readings::AN_IGNORED_ONE_NAMED),
            Ok(vec![printed("app", "1.1-1", &[])])
        );
        assert_eq!(read_names(readings::OUT_OF_DATE), ["app", "other"]);
        assert_eq!(read_names(""), [] as [&str; 0]);
    }

    /// `pacman -Qqu` exits 1 and prints nothing where no package is out
    /// of date, a warning on its stderr or none: that is a list of
    /// none. What it printed and exited 0 on is a list, and what it
    /// printed and failed on is none.
    #[test]
    fn a_query_of_what_is_out_of_date_that_exits_1_and_prints_nothing_is_a_list_of_none() {
        let names = |names: &[&str]| -> Option<Vec<String>> {
            Some(names.iter().map(|name| (*name).to_owned()).collect())
        };
        assert_eq!(
            read_out_of_date(true, readings::OUT_OF_DATE, ""),
            names(&["app", "other"])
        );
        assert_eq!(read_out_of_date(false, "", ""), names(&[]));
        assert_eq!(
            read_out_of_date(false, "\n", readings::A_WARNING),
            names(&[])
        );
        assert_eq!(read_out_of_date(true, "", ""), names(&[]));
        assert_eq!(read_out_of_date(false, readings::OUT_OF_DATE, ""), None);
    }

    /// pacman exits 0 where it could not open a database, and says so
    /// on its stderr alone. A print that wrote an error is no print,
    /// and a query of what is out of date that wrote one is no list: a
    /// machine whose database cannot be read never reads as up to date.
    /// A warning fails neither. A print that failed holds what pacman
    /// wrote to both streams, since the dependency it could not satisfy
    /// is named on its stdout.
    #[test]
    fn a_reading_beside_which_pacman_wrote_an_error_fails_though_pacman_exited_0() {
        assert!(said_error(readings::AN_ERROR));
        assert!(!said_error(readings::A_WARNING));
        assert!(!said_error(""));

        let printed = readings::TWO_WAIT.to_owned();
        assert_eq!(read_print(true, printed.clone(), ""), Ok(printed.clone()));
        let warned = read_print(true, printed.clone(), readings::A_WARNING);
        assert_eq!(warned, Ok(printed));
        let unread = read_print(true, String::new(), readings::AN_ERROR);
        assert_eq!(unread, Err(readings::AN_ERROR.to_owned()));
        let unmet = ":: unable to satisfy dependency 'lib-a>=2' required by app\n";
        let failed = "error: failed to prepare transaction (could not satisfy dependencies)\n";
        assert_eq!(
            read_print(false, unmet.to_owned(), failed),
            Err(format!("{failed}{unmet}"))
        );

        assert_eq!(read_out_of_date(false, "", readings::AN_ERROR), None);
        assert_eq!(
            read_out_of_date(true, readings::OUT_OF_DATE, readings::AN_ERROR),
            None
        );
    }

    /// An entry of `replaces` that holds a version the machine does not
    /// meet is no replacement: pacman replaces nothing for it, so
    /// nothing is ignored, nothing is left, and the upgrade is not
    /// refused. One the machine meets is a replacement, as a bare name
    /// is. What pacman's `-T` printed is each entry the machine does
    /// not meet, with exit 127, and nothing with exit 0.
    #[test]
    fn an_entry_of_replaces_whose_version_the_machine_does_not_meet_is_no_replacement() {
        let installed = names(&["app", "other"]);
        let print = || vec![printed("app", "1.1-1", &["other<2"])];
        let asked = Reading::versioned(&print(), &installed);
        assert_eq!(asked, names(&["other<2"]));
        let bare = [printed("app", "1.1-1", &["other", "gone<2"])];
        assert_eq!(Reading::versioned(&bare, &installed), BTreeSet::new());
        assert_eq!(unmet_of(&asked).to_string(), "pacman -T -- 'other<2'");

        assert_eq!(
            read_unmet(Some(127), "other<2\n", &asked),
            Some(asked.clone())
        );
        assert_eq!(read_unmet(Some(0), "", &asked), Some(BTreeSet::new()));
        assert_eq!(read_unmet(Some(127), "", &asked), None);
        assert_eq!(read_unmet(Some(127), "another<2\n", &asked), None);
        assert_eq!(read_unmet(Some(1), "", &asked), None);
        assert_eq!(read_unmet(None, "", &asked), None);

        let mut not_met = Reading {
            unmet: asked,
            ..Reading::default()
        };
        assert!(not_met.take(print(), &installed));
        assert_eq!(not_met.ignored, BTreeSet::new());
        assert_eq!(not_met.replaced_by, BTreeMap::new());

        let mut met = Reading::default();
        assert!(!met.take(print(), &installed));
        assert_eq!(met.ignored, names(&["other"]));
    }

    /// What is no such list fails the reading by its line: pacman's
    /// prose, an error's words, a name with no version, and a version
    /// with no release.
    #[test]
    fn a_reading_that_is_no_list_of_packages_fails_by_the_line_that_is_none() {
        for line in [
            " there is nothing to do",
            ":: Starting full system upgrade...",
            "error: target not found: app",
            "warning: database file for 'core' does not exist (use '-Sy' to download)",
            "app",
            "app 1.1",
            "app 1.1-1 other<2 (and more)",
        ] {
            let reading = format!("lib-b 1.0-1 \n{line}\n");
            let error = read_printed(&reading).expect_err("it is no list");
            assert_eq!(error.line, line);
            assert_eq!(
                error.to_string(),
                format!(
                    "what pacman printed for `--print` holds a line that is no package at a \
                     version: {line:?}"
                )
            );
        }
    }

    /// Each command: the print that reads an upgrade and the upgrade
    /// itself are one `pacman -Su` that asks nothing and refreshes
    /// nothing, with each ignored package named once, and only the
    /// print is told to print. The queries change nothing, and the
    /// print of named packages looks at no dependency.
    #[test]
    fn each_command_of_an_upgrade_is_a_pacman_that_asks_nothing_and_refreshes_nothing() {
        let none = BTreeSet::new();
        assert_eq!(
            simulated(&none).to_string(),
            "pacman -Su --noconfirm --print --print-format '%n %v %R'"
        );
        assert_eq!(
            command(&none).to_string(),
            "pacman -Su --noconfirm '--color=never'"
        );
        let ignored = names(&["other", "lib-a"]);
        assert_eq!(
            simulated(&ignored).to_string(),
            "pacman -Su --noconfirm --ignore lib-a,other --print --print-format '%n %v %R'"
        );
        assert_eq!(
            command(&ignored).to_string(),
            "pacman -Su --noconfirm --ignore lib-a,other '--color=never'"
        );
        assert_eq!(names_out_of_date().to_string(), "pacman -Qqu");
        assert_eq!(installed_names().to_string(), "pacman -Qq");
        assert_eq!(
            named(&["app".to_owned(), "linux".to_owned()]).to_string(),
            "pacman -S --noconfirm --nodeps --nodeps --print --print-format '%n %v' -- app linux"
        );
    }

    /// A print that names no replacement is the upgrade, at once. One
    /// that names a package which replaces an installed one has pacman
    /// ignore the installed one, and is read again: the second print is
    /// what the upgrade installs. A package the machine does not hold
    /// is not ignored, an entry held to a version is read by its name,
    /// and a package that names itself replaces nothing.
    #[test]
    fn a_package_the_upgrade_would_replace_is_ignored_and_the_print_made_again_is_what_it_installs()
    {
        let installed = names(&["app", "lib-a", "other"]);
        let read = |reading: &str| read_printed(reading).expect("it reads");

        let mut plain = Reading::default();
        assert!(plain.take(read(readings::TWO_WAIT), &installed));
        assert_eq!(plain.ignored, BTreeSet::new());
        assert_eq!(plain.installs.len(), 3);

        let mut reading = Reading::default();
        assert!(!reading.take(read(readings::ONE_IS_REPLACED), &installed));
        assert_eq!(reading.ignored, names(&["other"]));
        assert!(reading.take(read(readings::THE_REPLACED_ONE_IGNORED), &installed));
        assert_eq!(
            reading.installs,
            [printed("lib-b", "1.0-1", &[]), printed("app", "1.1-1", &[])]
        );
        assert_eq!(reading.ignored, names(&["other"]));
        assert_eq!(
            reading.replaced_by,
            BTreeMap::from([("other".to_owned(), vec!["newother 2.0-1".to_owned()])])
        );

        let mut several = Reading::default();
        let both = format!(
            "{}{}",
            readings::ONE_IS_REPLACED,
            readings::REPLACES_SEVERAL
        );
        assert!(!several.take(read(&both), &installed));
        assert_eq!(several.ignored, names(&["lib-a", "other"]));
        assert_eq!(
            several.replaced_by["other"],
            ["newother 2.0-1", "multi 1:2.0-1"]
        );
        // The same print again adds none: the reading is settled.
        assert!(several.take(read(&both), &installed));

        let mut own = Reading::default();
        assert!(own.take(
            vec![printed("app", "1.1-1", &["app", "app-old"])],
            &installed
        ));
        assert_eq!(own.ignored, BTreeSet::new());
    }

    /// An upgrade runs only where a print made just before it names no
    /// version the change did not: a newer version of a package it
    /// named and a package it did not name each run nothing. A package
    /// that waits no longer is no difference, and nothing waiting
    /// starts no `pacman`. The command ignores what the print made just
    /// before it would replace.
    #[test]
    fn an_upgrade_that_would_now_install_another_version_or_a_package_its_change_did_not_name_runs_nothing()
     {
        let approved = [
            waiting("app", Some("1.0-1"), "1.1-1"),
            waiting("lib-b", None, "1.0-1"),
            waiting("other", Some("1.0-1"), "1.0-2"),
        ];
        let now = |installs: &[Printed], ignored: &[&str]| Reading {
            installs: installs.to_vec(),
            ignored: names(ignored),
            replaced_by: BTreeMap::new(),
            unmet: BTreeSet::new(),
        };
        let all = [
            printed("lib-b", "1.0-1", &[]),
            printed("app", "1.1-1", &[]),
            printed("other", "1.0-2", &[]),
        ];
        let runs = |reading: &Reading| -> Option<String> {
            let command = checked(&approved, reading).expect("as approved");
            command.map(|command| command.to_string())
        };
        let upgrade = "pacman -Su --noconfirm '--color=never'";
        assert_eq!(runs(&now(&all, &[])).as_deref(), Some(upgrade));
        // Someone upgraded `other` since: what is left is as approved.
        assert_eq!(runs(&now(&all[..2], &[])).as_deref(), Some(upgrade));
        assert_eq!(runs(&now(&[], &[])), None);
        // A package has come to replace `other` since: it is ignored.
        assert_eq!(
            runs(&now(&all[..2], &["other"])).as_deref(),
            Some("pacman -Su --noconfirm --ignore other '--color=never'")
        );

        let said = |installs: &[Printed]| {
            let error = checked(&approved, &now(installs, &[])).expect_err("refused");
            error.to_string()
        };
        assert_eq!(
            said(&[printed("app", "1.2-1", &[]), all[2].clone()]),
            "pacman would now install app 1.2-1, where 1.1-1 was approved, so nothing was \
             upgraded: pacman's databases or the machine's packages have changed since the \
             upgrade was read. Preview again"
        );
        let added = said(&[all[1].clone(), printed("lib-c", "3.0-1", &[])]);
        assert!(
            added.starts_with(
                "pacman would now install lib-c 3.0-1, which the upgrade's change did not name, \
                 so nothing was upgraded"
            ),
            "{added}"
        );
    }
}
