//! An upgrade of every package pacman holds, held to the versions that
//! were approved. `docs/reference/resources.md`, `@resource/pacman-upgrade`,
//! has what a plan's author is promised.
//!
//! Every reading here is of pacman 7.0.0 with libalpm 15.0.0: read in
//! `pacman(8)` and `pacman.conf(5)`, and run as a user who is not root,
//! over a scratch root and a scratch repository. An upgrade itself was
//! run there under `fakeroot`. The fetch each reading follows, and what
//! pacman 7.1.0 on Arch made of a reading under `--dbpath`, are in
//! [`super::fetched`].
//!
//! - **Each reading of what waits is of databases lusid fetched**, into
//!   a directory of that reading's own ([`Fetched`]), by `--dbpath`: the
//!   print of the upgrade, `pacman -Qqu`, and the print that names a
//!   held-back package's version. They run as the worker's user. A
//!   reading of what is installed alone, `pacman -Q`, `pacman -T` and
//!   `pacman -Qq -- <entry>`, takes no `--dbpath`: it reads `local`,
//!   which is the machine's either way.
//! - **The command is `pacman -Su`**, with no `-y`: "Upgrades all
//!   packages that are out-of-date. Each currently-installed package
//!   will be examined and upgraded if a newer package exists", and
//!   "Dependencies are automatically resolved at this level and will be
//!   installed/upgraded if necessary". So it may add a package a new
//!   version depends on. It reads the machine's own databases and
//!   fetches none: `-y` is what has pacman "Download a fresh copy of
//!   the master package databases". The operation puts the databases
//!   it checked in place as the machine's own before it
//!   ([`Fetched::put_in_place`]), so the upgrade installs from the very
//!   databases the check read.
//! - **What it would install is its own print** ([`simulated`]):
//!   `--print` has pacman "Only print the targets instead of performing
//!   the actual operation", and `--print-format` gives each target's
//!   "pkgname" as `%n`, its "pkgver" as `%v`, its "replaces" as `%R`,
//!   its "conflicts" as `%H` and its "provides" as `%P`. Run so, pacman
//!   printed a line for each package the upgrade installs, a package a
//!   new version depends on among them: the name, the version, and each
//!   entry of the package's `replaces`, with one space between, and
//!   then its `conflicts` and what it provides the same way, each after
//!   the ` / ` the format holds. Where nothing waits it printed nothing
//!   and exited 0. It wrote nothing under the root, and printed the
//!   same while another process held the database's lock.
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
//!     So lusid reads one itself, below.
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
//!   replacing package beside it. Where the two conflict, the reading
//!   fails by both, as below.
//!
//! Over a root whose databases were never fetched the print named
//! nothing and exited 0, and `pacman -Qqu` exited 1 with a warning,
//! "database file for 'scratch' does not exist (use '-Sy' to
//! download)": to pacman nothing waits there. No reading of lusid's is
//! made over such a directory: a fetch that leaves no database for a
//! repository fails before one (`super::fetched`). A database pacman
//! could not open is another matter, which [`said_error`] has.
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
//! - **A conflict fails the reading, by both packages**
//!   ([`conflicts`]). `PKGBUILD(5)` has a package's `conflicts` as the
//!   packages that "cannot both be installed at the same time", in "the
//!   same format as depends". Run over the scratch root, pacman counted
//!   an entry against the machine as the upgrade would leave it:
//!   - **A package the machine holds and the upgrade does not
//!     install**, by its name or by a name it provides, where it meets
//!     the entry's version: `other<2` beside `other` at 1.0-1, and
//!     `jack` or `jack<2` beside a `jack2` that provides `jack=1.5`.
//!     `other<2` beside `other` at 3.0-1 was no conflict, and neither
//!     was `jack<2` beside a `jack2` that provides `jack` at no version.
//!     A package lusid or `pacman.conf` has pacman ignore counts as any
//!     other: with a new `app` whose `replaces` and `conflicts` both
//!     name `other`, and `--ignore other`, pacman failed on the two.
//!   - **Another package the upgrade installs**, as the upgrade leaves
//!     it. Two new packages, one of which conflicts with the other's
//!     name or with a name it provides, failed with no question asked,
//!     and so did a new package beside a new version of a package the
//!     machine holds. `other<2` was no conflict where the same upgrade
//!     took `other` to 3.0-1, and `other>=2` was one there. `jack` was
//!     none where the upgrade took `jack2` to a version that provides
//!     it no more.
//!   - **Never the package's own older version**: a `foo-git` that
//!     provides `foo` and conflicts with it was upgraded.
//!   - **Not a package pacman drops from the upgrade.** Where two
//!     packages of the upgrade conflict and one provides the other's
//!     name, pacman wrote "warning: removing 'newdep-1.0-1' from target
//!     list because it conflicts with 'newlib-1.0-1'", and made the
//!     upgrade without the package whose name is provided, though its
//!     print had named it. A conflict of that package with one the
//!     machine holds then failed nothing. A package whose name another
//!     provides, with no conflict between the two, was not dropped: its
//!     conflict with a package the machine holds failed the upgrade.
//!
//!   So lusid asks pacman which entries the machine meets, with the
//!   `pacman -T` of a `replaces` ([`unmet_of`]), which counts a name a
//!   package provides as a conflict does. For each one met it asks
//!   which installed package meets it ([`holder_of`]): `pacman -Qq --
//!   'jack<2'` printed `jack2`. That package is in conflict unless it
//!   is the entry's own, or one the upgrade installs, which is judged
//!   at the version it comes to ([`Printed::meets`]). No conflict is
//!   read for or against a package pacman may drop
//!   ([`may_be_dropped`]).
//!
//! Note(cc): no page of pacman's says that `pacman -Q` finds a package
//! by a name it provides, or by a version: `pacman(8)` has only that it
//! queries the database. A pacman that does neither fails the reading
//! of a machine that meets an entry, by its "was not found". Trigger to
//! drop the query: a reading of pacman's that gives an installed
//! package's `provides` as data.
//!
//! Note(cc): four conflicts are not read, and such an upgrade still
//! shows in a preview as a change and fails in its apply by pacman's
//! own words, with no package changed. The apply's copy has run by
//! then, so the machine stands fetched and not upgraded
//! (`PacmanApplyError::FetchedAndNotUpgraded`). Trigger to read each:
//! the first report of one.
//! - A conflict of a package pacman may drop from the upgrade, above,
//!   where the upgrade fails all the same. Three were run. With a new
//!   `app` that provides `other` and conflicts with it, and a new
//!   version of `other` in the same upgrade, pacman dropped that
//!   version and then failed on the `other` the machine holds. A
//!   package whose `conflicts` named a third package of the upgrade
//!   ahead of the one that provides its name was not dropped, and
//!   failed on the third. A package pacman dropped that another needs
//!   at a version, where the provision holds none, failed on the
//!   dependency. And no version is compared here, so two packages
//!   that name each other at a version neither meets read as two
//!   that conflict, where pacman would drop neither. Where
//!   pacman drops a package and goes on, the change names a package
//!   the upgrade does not install, which the operation's check passes
//!   as an upgrade that does less.
//! - An entry with a version against another package of the same
//!   upgrade, as `other>=2` above: lusid compares no two versions of
//!   pacman's. `vercmp(8)` does.
//! - An entry in the `conflicts` of a package the machine holds, which
//!   names one the upgrade installs, or a name it provides. pacman
//!   counts it, and no reading gives an installed package's `conflicts`
//!   as data.
//! - A second package that meets an entry. `pacman -Qq` names one, so
//!   where that one is the entry's own package or one the upgrade
//!   installs, another the machine holds is not looked for.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Display,
    path::Path,
};

use lusid_cmd::{Command, CommandError};
use thiserror::Error;
use tracing::warn;

use super::{PacmanApplyError, fetched::Fetched, listed, refused_memory};
use crate::Waiting;

/// What each line of a printed upgrade holds: the package, its version,
/// and then three lists, each entry of its `replaces`, of its
/// `conflicts` and of what it provides, with [`BETWEEN_LISTS`] between
/// two of them.
const UPGRADE_FORMAT: &str = "%n %v %R / %H / %P";

/// The word that stands between two lists of a printed line. It is no
/// entry of one: `PKGBUILD(5)` allows no `/` in a package's name or in
/// its version.
const BETWEEN_LISTS: &str = "/";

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
/// `error:`, as pacman 7.0.0 labels one under `LC_ALL=C`, or one that
/// says it was refused memory ([`refused_memory`]).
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
    refused_memory(stderr) || stderr.lines().any(|line| line.starts_with("error:"))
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

/// Have `command`, a reading of what waits, read the databases of the
/// fetch's directory `dbpath`, and what is installed through its link
/// to the machine's own.
fn from_the_fetch(command: &mut Command, dbpath: &Path) {
    command.arg("--dbpath").arg(dbpath);
}

/// The `pacman` that only says what an upgrade would install, by the
/// databases of the fetch's directory `dbpath`, and changes nothing: a
/// line for each package, by [`read_printed`]. It runs as the worker's
/// user.
pub fn simulated(ignored: &BTreeSet<String>, dbpath: &Path) -> Command {
    let mut command = upgrade(ignored);
    command.args(["--print", "--print-format", UPGRADE_FORMAT]);
    from_the_fetch(&mut command, dbpath);
    command
}

/// The `pacman` that upgrades every package but `ignored`, before
/// `sudo`. It is told no `--dbpath`: it reads the machine's own
/// databases, and takes the machine's own lock.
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

/// The `pacman` that names each installed package the databases of
/// the fetch's directory `dbpath` hold a newer version of, one to a
/// line, a package `pacman.conf` has it ignore among them.
fn names_out_of_date(dbpath: &Path) -> Command {
    let mut command = pacman();
    command.arg("-Qqu");
    from_the_fetch(&mut command, dbpath);
    command
}

/// The names [`names_out_of_date`] listed, from the code it exited with
/// and what it wrote, and `None` where it failed. It has no code where
/// a signal ended it, which is a failure whatever it wrote.
///
/// pacman 7.0.0 exits 1 and prints nothing where no package is out of
/// date, and a warning on its stderr then says nothing of that: it
/// exited so with a warning of a directive of `pacman.conf` it does not
/// know, and with one of a database that was never fetched. So an exit
/// of 1 with nothing printed is a list of none beside a warning. Beside
/// an error it is a failure ([`said_error`]), and so is a list.
pub fn read_out_of_date(code: Option<i32>, stdout: &str, stderr: &str) -> Option<Vec<String>> {
    if said_error(stderr) {
        return None;
    }
    match (code, stdout.trim().is_empty()) {
        (Some(0), _) => Some(read_names(stdout)),
        (Some(1), true) => Some(Vec::new()),
        _ => None,
    }
}

/// The name of each installed package the databases of `fetched` hold
/// a newer version of, as the worker's user.
pub async fn out_of_date(fetched: &Fetched) -> Result<Vec<String>, CommandError> {
    let mut command = names_out_of_date(fetched.dbpath());
    let outcome = command.outcome().await?;
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    if !stderr.trim().is_empty() {
        warn!(%stderr, "[pacman] the query of what is out of date wrote to its stderr");
    }
    let read = read_out_of_date(outcome.status.code(), &stdout, &stderr);
    read.ok_or_else(|| CommandError::Failure {
        command: command.to_string(),
        stderr: stderr.into_owned(),
    })
}

/// The `pacman` that prints the version an install of each of
/// `packages` would bring, by the databases of the fetch's directory
/// `dbpath`, and changes nothing: a line for each, by [`read_printed`].
/// It looks at no dependency, so it names `packages` alone.
fn named(packages: &[String], dbpath: &Path) -> Command {
    let mut command = pacman();
    command
        .args(["-S", "--noconfirm", "--nodeps", "--nodeps"])
        .args(["--print", "--print-format", NAMED_FORMAT]);
    from_the_fetch(&mut command, dbpath);
    command.arg("--").args(packages);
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
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Printed {
    /// The package, as pacman's version list names it.
    pub package: String,

    /// The version pacman would install.
    pub version: String,

    /// Each entry of the package's `replaces`, as pacman printed it: a
    /// name, or a name with a version it holds the name to, as
    /// `other<2`.
    pub replaces: Vec<String>,

    /// Each entry of the package's `conflicts`, in the form of an
    /// entry of `replaces`. Empty where the format asks for none.
    pub conflicts: Vec<String>,

    /// Each name the package provides, as pacman printed it: a name,
    /// or a name at a version, as `jack=1.5`. Empty where the format
    /// asks for none.
    ///
    /// An entry of these two lists is held to no characters, where one
    /// of `replaces` is held to a name's: `makepkg.conf(5)` has
    /// `LIB_DIRS` add a library to `provides` under a "prefix", and
    /// pacman upgraded a package that provides `lib:libfoo.so.1`.
    pub provides: Vec<String>,
}

impl Printed {
    /// Whether this package, as the upgrade installs it, is known to
    /// meet `entry`, an entry of another package's `conflicts`: by its
    /// name, or by a name it provides. An entry that holds a version is
    /// never known to be met here: the module's `Note(cc)` has it.
    fn meets(&self, entry: &str) -> bool {
        self.package == entry || self.provides_name(entry)
    }

    /// Whether this package provides `name`, at a version or at none.
    fn provides_name(&self, name: &str) -> bool {
        let mut provided = self.provides.iter().map(|provided| entry_name(provided));
        provided.any(|provided| provided == name)
    }

    /// Whether an entry of this package's `conflicts` names `other`,
    /// or a name it provides, at any version or at none.
    fn names_in_its_conflicts(&self, other: &Printed) -> bool {
        let mut named = self.conflicts.iter().map(|entry| entry_name(entry));
        named.any(|name| other.meets(name))
    }
}

/// Whether pacman may drop `package` from an upgrade that installs
/// `installs`, and make the upgrade without it: another package of the
/// upgrade provides its name, and one of the two names the other in
/// its `conflicts`. No version is compared, so this holds for more
/// packages than pacman drops, and a conflict is read for fewer.
fn may_be_dropped(installs: &[Printed], package: &Printed) -> bool {
    let mut others = installs
        .iter()
        .filter(|other| other.package != package.package);
    others.any(|other| {
        other.provides_name(&package.package)
            && (other.names_in_its_conflicts(package) || package.names_in_its_conflicts(other))
    })
}

/// The name of an entry of a package's `replaces`, of its `conflicts`
/// or of what it provides, which may hold the name to a version:
/// `other` of `other<2`.
fn entry_name(entry: &str) -> &str {
    let end = entry.find(['<', '>', '=']).unwrap_or(entry.len());
    &entry[..end]
}

/// Whether `name` is made of the characters a package's name holds.
fn is_name(name: &str) -> bool {
    let of_a_name = |c: char| c.is_ascii_alphanumeric() || "@._+-".contains(c);
    !name.is_empty() && name.chars().all(of_a_name)
}

/// Each package of `stdout`, what a `pacman --print` printed, in
/// pacman's order: a line is a name, a version, and then, where the
/// format asks for them, each entry of the package's `replaces`, of its
/// `conflicts` and of what it provides, with [`BETWEEN_LISTS`] between
/// two lists. Nothing printed is no package.
///
/// A line that is no such thing fails the reading by the line: a name
/// holds a package's characters alone, and a version holds the `-` that
/// stands before a package's release, as every package `makepkg` builds
/// has one. So a line of pacman's prose is no package.
pub fn read_printed(stdout: &str) -> Result<Vec<Printed>, NotAList> {
    let lines = stdout.lines().filter(|line| !line.trim().is_empty());
    let read = lines.map(|line| read_line(line).ok_or_else(|| NotAList { line: line.into() }));
    read.collect()
}

/// The package of `line`, one line of a print, and `None` where the
/// line is no package at a version with its lists.
fn read_line(line: &str) -> Option<Printed> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let mut lists = words.split(|word| *word == BETWEEN_LISTS);
    let [package, version, replaces @ ..] = lists.next()? else {
        return None;
    };
    let conflicts = lists.next().unwrap_or_default();
    let provides = lists.next().unwrap_or_default();
    let is_a_package = lists.next().is_none()
        && is_name(package)
        && version.contains('-')
        && replaces.iter().all(|entry| is_name(entry_name(entry)));
    let owned = |list: &[&str]| list.iter().map(|entry| (*entry).to_owned()).collect();
    is_a_package.then(|| Printed {
        package: (*package).to_owned(),
        version: (*version).to_owned(),
        replaces: owned(replaces),
        conflicts: owned(conflicts),
        provides: owned(provides),
    })
}

/// A package the upgrade installs that cannot stand beside another: its
/// `conflicts` holds an entry the other meets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The package whose `conflicts` holds the entry.
    pub package: String,

    /// The version the upgrade installs it at.
    pub version: String,

    /// The package that meets the entry.
    pub with: String,

    /// The version the upgrade installs `with` at, and `None` where it
    /// installs no version of it: `with` is one the machine holds.
    pub with_at: Option<String>,

    /// The entry, as pacman printed it: `other`, or `jack<2`.
    pub entry: String,
}

impl Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Conflict {
            package,
            version,
            with,
            with_at,
            entry,
        } = self;
        write!(f, "{package} {version} conflicts with {with}")?;
        match with_at {
            Some(at) => write!(f, " {at}, which the upgrade installs too")?,
            None => write!(f, ", which the machine holds")?,
        }
        match entry == with {
            true => Ok(()),
            false => write!(f, " (`{entry}`)"),
        }
    }
}

/// The conflicts of an upgrade that would fail: under `--noconfirm`
/// pacman removes no package for one, lusid has it replace none, and
/// no package would be changed.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
pub struct Conflicts(pub Vec<Conflict>);

impl Display for Conflicts {
    /// Each conflict, and then the way out pacman gives, where each is
    /// with a package the machine holds: it asks about such a package,
    /// and about no two packages the upgrade installs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let conflicts: Vec<String> = self.0.iter().map(Conflict::to_string).collect();
        write!(
            f,
            "this upgrade would fail: {}. pacman removes no package for a conflict unless a \
             person says yes, and lusid has it replace none, so nothing would be changed",
            conflicts.join("; ")
        )?;
        match self.0.iter().all(|conflict| conflict.with_at.is_none()) {
            true => write!(
                f,
                ". `sudo pacman -Syu`, typed on the machine, asks before it removes or replaces \
                 a package the machine holds"
            ),
            false => Ok(()),
        }
    }
}

/// Each conflict of an upgrade that installs `installs`, in pacman's
/// order: a package whose `conflicts` holds an entry that another
/// package of the upgrade meets ([`Printed::meets`]), or that a package
/// the machine holds and the upgrade does not install meets.
///
/// `holders` gives, for each entry the machine meets, the installed
/// package pacman names for it ([`holder_of`]). That package is no
/// conflict where it is the entry's own, since pacman counts no package
/// against its older version, or one the upgrade installs, which is
/// judged as the upgrade leaves it.
///
/// A package pacman may drop from the upgrade ([`may_be_dropped`]) is
/// on neither side of a conflict here: the upgrade may be made without
/// it.
fn conflicts(installs: &[Printed], holders: &BTreeMap<String, String>) -> Vec<Conflict> {
    let stays = |package: &&Printed| !may_be_dropped(installs, package);
    let with_conflicts = installs
        .iter()
        .filter(|package| !package.conflicts.is_empty());
    let mut found = Vec::new();
    for package in with_conflicts.filter(stays) {
        let others = || {
            installs
                .iter()
                .filter(|other| other.package != package.package)
        };
        for entry in &package.conflicts {
            let conflict = |with: &str, with_at: Option<&str>| Conflict {
                package: package.package.clone(),
                version: package.version.clone(),
                with: with.to_owned(),
                with_at: with_at.map(str::to_owned),
                entry: entry.clone(),
            };
            let installed_too = others().filter(|other| other.meets(entry)).filter(stays);
            found.extend(installed_too.map(|other| conflict(&other.package, Some(&other.version))));
            let held = holders.get(entry).filter(|holder| {
                **holder != package.package && others().all(|other| other.package != **holder)
            });
            found.extend(held.map(|holder| conflict(holder, None)));
        }
    }
    found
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
        let names = met.map(|entry| entry_name(entry));
        names.filter(|name| *name != package.package).collect()
    }

    /// Each entry of a `replaces` among `printed` that holds a version
    /// and names one of `installed`: what [`unmet`] is asked.
    fn versioned(printed: &[Printed], installed: &BTreeSet<String>) -> BTreeSet<String> {
        let entries = printed.iter().flat_map(|package| &package.replaces);
        let versioned = entries.filter(|entry| {
            let name = entry_name(entry);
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

    /// pacman cannot make the upgrade: two packages conflict.
    #[error("{0}")]
    Conflicts(#[from] Conflicts),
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
/// as `other<2`, or an entry of its `conflicts`. `pacman(8)`, `-T`: it
/// returns "a list of dependencies that are not currently satisfied on
/// the system". pacman 7.0.0 printed each such entry on a line of its
/// own and exited 127, and printed nothing and exited 0 where the
/// machine meets them all. It counts a name a package provides.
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

/// What a query of pacman's answered: what `read` makes of its exit
/// code and its stdout, and `None` where that is nothing, or where
/// pacman wrote an error beside it ([`said_error`]).
fn read_answer<T>(
    code: Option<i32>,
    stdout: &str,
    stderr: &str,
    read: impl FnOnce(Option<i32>, &str) -> Option<T>,
) -> Option<T> {
    match said_error(stderr) {
        true => None,
        false => read(code, stdout),
    }
}

/// What `command`, a query of pacman's, answered, as the worker's
/// user, by [`read_answer`], and a failure that holds what it wrote to
/// both streams where that is no answer.
async fn answered<T>(
    mut command: Command,
    read: impl FnOnce(Option<i32>, &str) -> Option<T>,
) -> Result<T, CommandError> {
    let outcome = command.outcome().await?;
    let stdout = String::from_utf8_lossy(&outcome.stdout);
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    let answer = read_answer(outcome.status.code(), &stdout, &stderr, read);
    if answer.is_some() && !stderr.trim().is_empty() {
        warn!(%command, %stderr, "[pacman] a query wrote to its stderr");
    }
    answer.ok_or_else(|| CommandError::Failure {
        command: command.to_string(),
        stderr: format!("{stderr}{stdout}"),
    })
}

/// Each of `asked` that the machine does not meet, by [`unmet_of`].
/// With nothing asked it starts no `pacman`.
async fn unmet(asked: &BTreeSet<String>) -> Result<BTreeSet<String>, CommandError> {
    if asked.is_empty() {
        return Ok(BTreeSet::new());
    }
    answered(unmet_of(asked), |code, stdout| {
        read_unmet(code, stdout, asked)
    })
    .await
}

/// The `pacman` that names the installed package that meets `entry`,
/// an entry of a package's `conflicts` that the machine meets. pacman
/// 7.0.0 printed the one name: of the package the entry names, or of
/// one that provides the name, at a version the entry holds it to. For
/// an entry the machine does not meet it wrote "error: package
/// 'other>=5' was not found" and exited 1.
fn holder_of(entry: &str) -> Command {
    let mut command = pacman();
    command.arg("-Qq").arg("--").arg(entry);
    command
}

/// The one package [`holder_of`] named, from its exit code and what
/// it printed, and `None` where that is no one name.
fn read_holder(code: Option<i32>, stdout: &str) -> Option<String> {
    match (code, read_names(stdout).as_slice()) {
        (Some(0), [name]) if is_name(name) => Some(name.clone()),
        _ => None,
    }
}

/// Each entry of a `conflicts` among `installs`: what [`unmet`] is
/// asked.
fn conflict_entries(installs: &[Printed]) -> BTreeSet<String> {
    let entries = installs.iter().flat_map(|package| &package.conflicts);
    entries.cloned().collect()
}

/// Each conflict of an upgrade that installs `installs`, by
/// [`conflicts`]: pacman is asked which entries the machine meets, and
/// then for the package that meets each. With no entry it starts no
/// `pacman`.
async fn conflicts_of(installs: &[Printed]) -> Result<Vec<Conflict>, CommandError> {
    let entries = conflict_entries(installs);
    let unmet = unmet(&entries).await?;
    let mut holders = BTreeMap::new();
    for entry in entries.difference(&unmet) {
        let holder = answered(holder_of(entry), read_holder).await?;
        holders.insert(entry.clone(), holder);
    }
    Ok(conflicts(installs, &holders))
}

/// The version an install of each of `packages` would bring, by
/// [`named`] over the databases of `fetched`, as the worker's user.
pub async fn versions_to_come(
    packages: &[String],
    fetched: &Fetched,
) -> Result<Vec<Printed>, ReadError> {
    let named = named(packages, fetched.dbpath());
    Ok(read_printed(&printed_by(named).await?)?)
}

/// Read what an upgrade would do on a machine that holds `installed`,
/// by pacman's own print over the databases of `fetched`, which changes
/// nothing.
///
/// A print is made again with each installed package that the one
/// before would replace ignored, until one names no more: what it
/// prints is then what the upgrade with those ignored installs. Each
/// print but the last adds a package to the ignored ones, of the
/// packages the machine holds, so there are no more prints than those
/// and one. Most machines take one, and a machine with a replacement
/// two.
///
/// The print pacman would act on is then read for a conflict
/// ([`conflicts_of`]), and one fails the reading by both packages: the
/// upgrade would fail, so it is no change to show or to start.
pub async fn read(installed: &BTreeSet<String>, fetched: &Fetched) -> Result<Reading, ReadError> {
    let mut reading = Reading::default();
    loop {
        let stdout = printed_by(simulated(&reading.ignored, fetched.dbpath())).await?;
        let printed = read_printed(&stdout)?;
        reading.unmet = unmet(&Reading::versioned(&printed, installed)).await?;
        if reading.take(printed, installed) {
            let conflicts = conflicts_of(&reading.installs).await?;
            return match conflicts.is_empty() {
                true => Ok(reading),
                false => Err(Conflicts(conflicts).into()),
            };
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
/// is a reading made just before it runs, of databases fetched for it:
/// `pacman -Su` with the packages of that reading ignored. An error,
/// and so no command, where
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
        "pacman would now {}, so nothing was upgraded, and the machine's databases are as they \
         were: what pacman's servers hold or the machine's packages have changed since the \
         upgrade was read. Preview again",
        more.join(", and ")
    )
}

/// Readings of pacman 7.0.0, each as it printed over a scratch root
/// that held `app`, `lib-a` and `other` at 1.0-1, for the tests.
#[cfg(test)]
pub(crate) mod readings {
    /// `pacman -Su --noconfirm --print --print-format '%n %v %R / %H /
    /// %P'` where nothing waits: nothing, and pacman exited 0.
    pub const NOTHING_WAITS: &str = "";

    /// The same where the databases hold `app` at 1.1-1, which depends
    /// on a `lib-b` the machine does not hold, and `other` at 1.0-2.
    /// No package holds an entry in any of its three lists, so a space
    /// stands on each side of an empty one.
    pub const TWO_WAIT: &str = "lib-b 1.0-1  /  / \napp 1.1-1  /  / \nother 1.0-2  /  / \n";

    /// The same once the databases also hold `newother` at 2.0-1, which
    /// replaces `other`: pacman names the package that replaces, and no
    /// newer version of `other`.
    pub const ONE_IS_REPLACED: &str =
        "lib-b 1.0-1  /  / \napp 1.1-1  /  / \nnewother 2.0-1 other /  / \n";

    /// The same with `--ignore other`: `other` is neither replaced nor
    /// taken to its own newer version.
    pub const THE_REPLACED_ONE_IGNORED: &str = "lib-b 1.0-1  /  / \napp 1.1-1  /  / \n";

    /// A line of a package with an epoch and entries in each list, as
    /// a print of its install in that format gave it. It replaces
    /// three: one by its name, one held to a version, and one the
    /// machine does not hold. It conflicts with two and provides two.
    pub const REPLACES_SEVERAL: &str =
        "multi 1:2.0-1 lib-a other<2 gone / lib-a gone>=1 / gone=1:2.0 multi.so\n";

    /// The upgrade's print over a root that holds `app` and `other`,
    /// where the databases hold `app` at 1.1-1, which depends on a
    /// `newlib` whose `conflicts` names `other`. The upgrade itself
    /// failed there: "newlib-1.0-1 and other-1.0-1 are in conflict".
    pub const A_CONFLICT_WAITS: &str = "newlib 1.0-1  / other / \napp 1.1-1  /  / \n";

    /// The same over a root that holds a `jack2` which provides
    /// `jack=1.5` in place of `other`, with `jack<2` in the `conflicts`
    /// of `newlib`. The upgrade failed: "newlib-1.0-1 and jack2-1.0-1
    /// are in conflict (jack<2)".
    pub const A_PROVIDED_NAME_CONFLICTS: &str = "newlib 1.0-1  / jack<2 / \napp 1.1-1  /  / \n";

    /// The print of a new version of `foo-git`, which provides `foo`
    /// and conflicts with it, as the version the machine holds does.
    /// The upgrade was made.
    pub const ITS_OWN_NAME_PROVIDED: &str = "foo-git 1.1-1  / foo / foo\n";

    /// The print where a new `app` depends on a `newlib` that conflicts
    /// with `virt` and on a `newdep` that provides `virt=3`. The upgrade
    /// failed: "newlib-1.0-1 and newdep-1.0-1 are in conflict".
    pub const TWO_OF_THE_UPGRADE_CONFLICT: &str =
        "newlib 1.0-1  / virt / \nnewdep 1.0-1  /  / virt=3\napp 1.1-1  /  / \n";

    /// The print where a new `app` depends on a `newdep` that conflicts
    /// with `newlib` and on a `newlib` that provides `newdep`. pacman
    /// wrote "warning: removing 'newdep-1.0-1' from target list because
    /// it conflicts with 'newlib-1.0-1'", and installed the other two.
    pub const ONE_OF_THE_UPGRADE_IS_DROPPED: &str =
        "newdep 1.0-1  / newlib / \nnewlib 1.0-1  /  / newdep\napp 1.1-1  /  / \n";

    /// The print where a new version of `app` provides `lib:libfoo.so.1`
    /// and conflicts with `lib:libbar.so.1`. The upgrade was made.
    pub const A_NAME_WITH_A_PREFIX: &str = "app 1.1-1  / lib:libbar.so.1 / lib:libfoo.so.1\n";

    /// The print where `newlib` conflicts with `other<2`, the machine
    /// holds `other` at 1.0-1, and the same upgrade takes it to 3.0-1.
    /// The upgrade was made.
    pub const THE_UPGRADE_PASSES_THE_VERSION: &str =
        "newlib 1.0-1  / other<2 / \napp 1.1-1  /  / \nother 3.0-1  /  / \n";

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

    fn owned(entries: &[&str]) -> Vec<String> {
        entries.iter().map(|entry| (*entry).to_owned()).collect()
    }

    fn printed(package: &str, version: &str, replaces: &[&str]) -> Printed {
        Printed {
            package: package.to_owned(),
            version: version.to_owned(),
            replaces: owned(replaces),
            ..Printed::default()
        }
    }

    fn conflict(package: &str, with: &str, with_at: Option<&str>, entry: &str) -> Conflict {
        Conflict {
            package: package.to_owned(),
            version: "1.0-1".to_owned(),
            with: with.to_owned(),
            with_at: with_at.map(str::to_owned),
            entry: entry.to_owned(),
        }
    }

    /// For each entry, the installed package pacman named for it.
    fn holders(named: &[(&str, &str)]) -> BTreeMap<String, String> {
        let owned = |(entry, holder): &(&str, &str)| ((*entry).to_owned(), (*holder).to_owned());
        named.iter().map(owned).collect()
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
    /// a package a new version depends on among them. A package with
    /// entries in its three lists is read with each, an epoch stays in
    /// its version, and a print with no list in its format reads the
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
            Ok(vec![Printed {
                conflicts: owned(&["lib-a", "gone>=1"]),
                provides: owned(&["gone=1:2.0", "multi.so"]),
                ..printed("multi", "1:2.0-1", &["lib-a", "other<2", "gone"])
            }])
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
            read_out_of_date(Some(0), readings::OUT_OF_DATE, ""),
            names(&["app", "other"])
        );
        assert_eq!(read_out_of_date(Some(1), "", ""), names(&[]));
        assert_eq!(
            read_out_of_date(Some(1), "\n", readings::A_WARNING),
            names(&[])
        );
        assert_eq!(read_out_of_date(Some(0), "", ""), names(&[]));
        assert_eq!(read_out_of_date(Some(1), readings::OUT_OF_DATE, ""), None);
        // A signal ended it: it says nothing of what is out of date.
        assert_eq!(read_out_of_date(None, "", ""), None);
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
        assert!(said_error("alloc failure: could not allocate 40 bytes\n"));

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

        assert_eq!(read_out_of_date(Some(1), "", readings::AN_ERROR), None);
        assert_eq!(
            read_out_of_date(Some(0), readings::OUT_OF_DATE, readings::AN_ERROR),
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

    /// A print gives each package's `conflicts`, and a package the
    /// upgrade installs that conflicts with one the machine holds is
    /// found by both names. pacman is asked which entries the machine
    /// meets, and which installed package meets each: one that it names
    /// and the upgrade does not install is in conflict. An entry the
    /// machine does not meet is none. The reading then fails by words
    /// that name both packages.
    #[test]
    fn a_print_gives_each_package_s_conflicts_and_one_with_a_package_the_machine_holds_is_found_by_both_names()
     {
        let installs = read_printed(readings::A_CONFLICT_WAITS).expect("it reads");
        assert_eq!(installs[0].conflicts, ["other"]);
        assert_eq!(installs[1].conflicts, [] as [&str; 0]);

        let asked = conflict_entries(&installs);
        assert_eq!(asked, names(&["other"]));
        assert_eq!(unmet_of(&asked).to_string(), "pacman -T -- other");
        assert_eq!(holder_of("other<2").to_string(), "pacman -Qq -- 'other<2'");
        assert_eq!(read_holder(Some(0), "other\n"), Some("other".to_owned()));
        assert_eq!(read_holder(Some(1), ""), None);
        assert_eq!(read_holder(Some(0), ""), None);
        assert_eq!(read_holder(Some(0), "aaa\napp\n"), None);
        assert_eq!(read_holder(Some(0), "there is nothing to do\n"), None);

        let found = conflicts(&installs, &holders(&[("other", "other")]));
        assert_eq!(found, [conflict("newlib", "other", None, "other")]);
        assert_eq!(conflicts(&installs, &holders(&[])), []);
        let said = "this upgrade would fail: newlib 1.0-1 conflicts with other, which the machine \
                    holds. pacman removes no package for a conflict unless a person says yes, and \
                    lusid has it replace none, so nothing would be changed. `sudo pacman -Syu`, \
                    typed on the machine, asks before it removes or replaces a package the \
                    machine holds";
        assert_eq!(Conflicts(found.clone()).to_string(), said);
        // The operation's reading fails by the same words.
        let unread = PacmanApplyError::from(ReadError::Conflicts(Conflicts(found)));
        assert_eq!(unread.to_string(), said);

        // An answer beside which pacman wrote an error is none.
        let all_unmet = |code, stdout: &str| read_unmet(code, stdout, &asked);
        assert_eq!(
            read_answer(Some(127), "other\n", "", all_unmet),
            Some(asked.clone())
        );
        assert_eq!(
            read_answer(Some(127), "other\n", readings::AN_ERROR, all_unmet),
            None
        );
        let warned = read_answer(Some(0), "other\n", readings::A_WARNING, read_holder);
        assert_eq!(warned, Some("other".to_owned()));
    }

    /// pacman counts a conflict against the machine as the upgrade
    /// would leave it. A package the machine holds that provides the
    /// entry's name is in conflict, and the words hold the entry. The
    /// package's own older version is not, and neither is a package
    /// the upgrade installs too, which is judged as the upgrade leaves
    /// it: in conflict where it has the entry's name or provides it,
    /// and not where the entry holds a version or the new version
    /// provides the name no more. A package whose name another package
    /// of the upgrade provides, where one of the two conflicts with the
    /// other, is in no conflict, with a package of the upgrade or with
    /// one the machine holds: pacman may drop it. An entry of
    /// `conflicts` or of `provides` is held to no characters.
    #[test]
    fn a_conflict_is_counted_against_the_machine_as_the_upgrade_would_leave_it() {
        let read = |reading: &str| read_printed(reading).expect("it reads");

        let provided = read(readings::A_PROVIDED_NAME_CONFLICTS);
        let found = conflicts(&provided, &holders(&[("jack<2", "jack2")]));
        assert_eq!(found, [conflict("newlib", "jack2", None, "jack<2")]);
        assert_eq!(
            found[0].to_string(),
            "newlib 1.0-1 conflicts with jack2, which the machine holds (`jack<2`)"
        );

        let own = read(readings::ITS_OWN_NAME_PROVIDED);
        assert_eq!(conflicts(&own, &holders(&[("foo", "foo-git")])), []);

        let two = read(readings::TWO_OF_THE_UPGRADE_CONFLICT);
        let found = conflicts(&two, &holders(&[]));
        assert_eq!(found, [conflict("newlib", "newdep", Some("1.0-1"), "virt")]);
        assert_eq!(
            Conflicts(found).to_string(),
            "this upgrade would fail: newlib 1.0-1 conflicts with newdep 1.0-1, which the upgrade \
             installs too (`virt`). pacman removes no package for a conflict unless a person \
             says yes, and lusid has it replace none, so nothing would be changed"
        );
        let by_name = [
            Printed {
                conflicts: owned(&["newdep"]),
                ..printed("newlib", "1.0-1", &[])
            },
            printed("newdep", "1.0-1", &[]),
        ];
        assert_eq!(
            conflicts(&by_name, &holders(&[])),
            [conflict("newlib", "newdep", Some("1.0-1"), "newdep")]
        );

        let dropped = read(readings::ONE_OF_THE_UPGRADE_IS_DROPPED);
        assert!(may_be_dropped(&dropped, &dropped[0]));
        assert!(!may_be_dropped(&dropped, &dropped[1]));
        assert_eq!(conflicts(&dropped, &holders(&[])), []);
        let dropped_beside_a_held_one = [
            Printed {
                conflicts: owned(&["other"]),
                ..printed("newlib", "1.0-1", &[])
            },
            Printed {
                conflicts: owned(&["newlib"]),
                provides: owned(&["newlib"]),
                ..printed("prov", "1.0-1", &[])
            },
        ];
        let held = holders(&[("other", "other")]);
        assert_eq!(conflicts(&dropped_beside_a_held_one, &held), []);
        // No version of an entry between the two is compared.
        let mut named_at_a_version = dropped_beside_a_held_one.clone();
        named_at_a_version[1].conflicts = owned(&["newlib<2"]);
        assert_eq!(conflicts(&named_at_a_version, &held), []);
        // One conflict with a package of the upgrade beside one with a
        // package the machine holds: the words name no `pacman -Syu`.
        let mut mixed = read(readings::TWO_OF_THE_UPGRADE_CONFLICT);
        mixed[2].conflicts = owned(&["other"]);
        let said = Conflicts(conflicts(&mixed, &held)).to_string();
        assert!(said.contains("app 1.1-1 conflicts with other, which the machine holds"));
        assert!(said.ends_with("so nothing would be changed"), "{said}");
        // Its name is provided by a package it is in no conflict with:
        // pacman drops nothing, so its conflict stands.
        let stays_beside_a_held_one = [
            Printed {
                conflicts: owned(&["other"]),
                ..printed("newlib", "1.0-1", &[])
            },
            Printed {
                provides: owned(&["newlib"]),
                ..printed("prov", "1.0-1", &[])
            },
        ];
        assert!(!may_be_dropped(
            &stays_beside_a_held_one,
            &stays_beside_a_held_one[0]
        ));
        assert_eq!(
            conflicts(&stays_beside_a_held_one, &held),
            [conflict("newlib", "other", None, "other")]
        );

        let prefixed = read(readings::A_NAME_WITH_A_PREFIX);
        assert_eq!(prefixed[0].conflicts, ["lib:libbar.so.1"]);
        assert_eq!(prefixed[0].provides, ["lib:libfoo.so.1"]);

        let passed = read(readings::THE_UPGRADE_PASSES_THE_VERSION);
        assert_eq!(conflicts(&passed, &holders(&[("other<2", "other")])), []);
        let provides_no_more = [
            Printed {
                conflicts: owned(&["jack"]),
                ..printed("newlib", "1.0-1", &[])
            },
            printed("jack2", "1.1-1", &[]),
        ];
        assert_eq!(
            conflicts(&provides_no_more, &holders(&[("jack", "jack2")])),
            []
        );
    }

    /// What is no such list fails the reading by its line: pacman's
    /// prose, an error's words, a name with no version, a version with
    /// no release, and a line with a fourth list.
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
            "app 1.1-1 other / other / virt / more",
            "app 1.1-1 a/b /  / ",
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
    /// itself are one `pacman -Su` that asks nothing and holds no `-y`,
    /// with each ignored package named once, and only the print is told
    /// to print. Each reading of what waits is told the fetch's
    /// directory, and the upgrade itself and each reading of what is
    /// installed alone are told none. The queries change nothing, and
    /// the print of named packages looks at no dependency.
    #[test]
    fn each_reading_of_what_waits_is_told_the_fetch_s_directory_and_the_upgrade_itself_is_told_none()
     {
        let none = BTreeSet::new();
        let dbpath = Path::new("/var/lib/lusid/pacman/0123456789abcdef");
        assert_eq!(
            simulated(&none, dbpath).to_string(),
            "pacman -Su --noconfirm --print --print-format '%n %v %R / %H / %P' --dbpath \
             /var/lib/lusid/pacman/0123456789abcdef"
        );
        assert_eq!(
            command(&none).to_string(),
            "pacman -Su --noconfirm '--color=never'"
        );
        let ignored = names(&["other", "lib-a"]);
        assert_eq!(
            simulated(&ignored, dbpath).to_string(),
            "pacman -Su --noconfirm --ignore lib-a,other --print --print-format '%n %v %R / %H \
             / %P' --dbpath /var/lib/lusid/pacman/0123456789abcdef"
        );
        assert_eq!(
            command(&ignored).to_string(),
            "pacman -Su --noconfirm --ignore lib-a,other '--color=never'"
        );
        assert_eq!(
            names_out_of_date(dbpath).to_string(),
            "pacman -Qqu --dbpath /var/lib/lusid/pacman/0123456789abcdef"
        );
        assert_eq!(installed_names().to_string(), "pacman -Qq");
        assert_eq!(
            named(&["app".to_owned(), "linux".to_owned()], dbpath).to_string(),
            "pacman -S --noconfirm --nodeps --nodeps --print --print-format '%n %v' --dbpath \
             /var/lib/lusid/pacman/0123456789abcdef -- app linux"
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
             upgraded, and the machine's databases are as they were: what pacman's servers hold \
             or the machine's packages have changed since the upgrade was read. Preview again"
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
