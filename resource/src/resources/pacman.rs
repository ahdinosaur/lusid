use std::{fmt::Display, process::ExitStatus};

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError, CommandOutcome};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::pacman::{PacmanOperation, listed, print, printed, refused_memory},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use lusid_system::OsKind;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::debug;

use super::apt::named_by_a_removal;
use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo, UndoReach,
    versions::{PackageManager, Versions, VersionsError, listed as listed_by},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanParams {
    Package {
        package: String,
    },
    Packages {
        packages: Vec<String>,
    },
    /// An item with `state: "absent"`: each of `packages` is wanted
    /// gone, whichever of `package` and `packages` named it.
    Absent {
        packages: Vec<String>,
    },
}

/// The `state` of an item of a package pacman holds, a `pacman` item's
/// and an `aur` item's: a param of each shape and no shape's pick, since
/// an item names its packages one way or the other whatever its `state`,
/// and most items leave the word out.
pub(crate) const STATE: Param = Param::new(
    "state",
    Kind::String,
    "`\"present\"` to have each package installed, which it is where the word is left out. `\"absent\"` to have each removed, with what needs it. A configuration file that was changed is kept, as `<file>.pacsave`.",
);

/// Whether such an item's `state` asks for its packages to be gone: one
/// of the two words, and nothing else.
pub(crate) fn parse_state(value: Spanned<Value>) -> Result<bool, Spanned<ParseError>> {
    let (value, span) = value.take();
    match value {
        Value::String(word) if word == "present" => Ok(false),
        Value::String(word) if word == "absent" => Ok(true),
        got => Err(Spanned::new(
            ParseError::InvalidValue {
                reason: "a package's `state` is \"present\" or \"absent\"",
                got: QuotedValue::new(got),
            },
            span,
        )),
    }
}

/// The packages such an item names, by `packages` where it is there and
/// by `package` where it is not, and whether its `state` wants them
/// gone.
pub(crate) fn parse_packages(
    fields: &mut StructFields,
) -> Result<(Vec<String>, bool), Spanned<ParseError>> {
    let absent = fields.optional("state", parse_state)?.unwrap_or(false);
    let packages = if fields.has("packages") {
        fields.required_string_list("packages")?
    } else {
        vec![fields.required_string("package")?]
    };
    Ok((packages, absent))
}

impl DeclaredParams for PacmanParams {
    const MEANS: &'static str = "Arch Linux packages, installed with pacman.";

    const SHAPES: &'static [Shape] = &[
        Shape::of(
            &[Param::new(
                "package",
                Kind::String,
                "The package to install, or to remove, by its own name. An install of a group's name, or of one another package only provides, fails the item, and a removal of one does nothing.",
            )],
            &[STATE],
        ),
        Shape::of(
            &[Param::new(
                "packages",
                Kind::StringList,
                "The packages to install, or to remove, each by its own name and each an atom of its own.",
            )],
            &[STATE],
        ),
    ];

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let one = !fields.has("packages");
        let (mut packages, absent) = parse_packages(fields)?;
        Ok(match (absent, one) {
            (true, _) => PacmanParams::Absent { packages },
            (false, true) => PacmanParams::Package {
                package: packages.remove(0),
            },
            (false, false) => PacmanParams::Packages { packages },
        })
    }
}

impl Display for PacmanParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanParams::Package { package } => write!(f, "Pacman(package = {package})"),
            PacmanParams::Packages { packages } => {
                write!(f, "Pacman(packages = [{}])", packages.join(", "))
            }
            PacmanParams::Absent { packages } => {
                write!(
                    f,
                    "Pacman(packages = [{}], state = absent)",
                    packages.join(", ")
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PacmanResource {
    /// The package is installed.
    Present { package: String },

    /// The package is not installed: an item's `state: "absent"`, and
    /// the undo of a package lusid installed.
    ///
    /// `with` are the other packages to take with it where nothing left
    /// needs them: those the install of lusid's added beside it, as a
    /// managed set's entry holds them. An item gives none, since a plan
    /// reads no set.
    Absent { package: String, with: Vec<String> },
}

impl PacmanResource {
    /// The same atom, taking with its package none of those `kept`
    /// says the machine keeps. Only an atom that wants its package gone
    /// takes any.
    pub fn taking_none_of(mut self, kept: impl Fn(&str) -> bool) -> Self {
        if let PacmanResource::Absent { with, .. } = &mut self {
            with.retain(|package| !kept(package));
        }
        self
    }

    /// The package the atom is of.
    pub fn package(&self) -> &str {
        match self {
            PacmanResource::Present { package } | PacmanResource::Absent { package, .. } => package,
        }
    }
}

impl Display for PacmanResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanResource::Present { package } => write!(f, "Pacman({package})"),
            PacmanResource::Absent { package, with } if with.is_empty() => {
                write!(f, "Pacman::Absent({package})")
            }
            PacmanResource::Absent { package, with } => {
                write!(f, "Pacman::Absent({package}, with = [{}])", with.join(", "))
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PacmanState {
    /// The package is not installed. `adds` are the packages pacman
    /// says an install of it would add, the package itself among them,
    /// read for an atom that wants it installed. Empty where pacman
    /// could not say, as before its databases hold the package, and for
    /// an atom that wants the package gone.
    NotInstalled { adds: Vec<String> },

    /// The package is installed, read for an atom that wants it so.
    Installed,

    /// The package is installed, read for an atom that wants it gone:
    /// the removal pacman was read to make ([`Removal`]).
    Removable(Removal),
}

/// The removal of a package pacman holds, as a probe read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Removal {
    /// The packages lusid asks to have removed: the package, then each
    /// of the atom's `with` that nothing left would need.
    pub packages: Vec<String>,
    /// Every package that removal takes: those, and each package that
    /// requires one of them, which cannot stay without it.
    pub takes: Vec<String>,
}

impl Removal {
    /// Every package the removal takes, each once: those it names, then
    /// those that go with them.
    pub fn every_package(&self) -> impl Iterator<Item = &str> {
        let Removal { packages, takes } = self;
        let more = takes.iter().filter(|taken| !packages.contains(taken));
        packages.iter().chain(more).map(String::as_str)
    }

    /// The one operation that makes the removal: a remove that names
    /// every package it takes, so that pacman takes no other.
    pub(crate) fn operations(&self) -> Vec<CausalityTree<Operation>> {
        vec![CausalityTree::Leaf {
            node: Operation::Pacman(PacmanOperation::Remove {
                packages: self.every_package().map(str::to_owned).collect(),
            }),
            meta: CausalityMeta::default(),
        }]
    }

    /// Read from pacman the removal of `package`, which is installed,
    /// with those of `with` that nothing left would need. Both readings
    /// only print, and change nothing ([`print`]).
    ///
    /// The first, where there is a `with`, prints a removal that also
    /// takes each dependency no other package requires and that was not
    /// installed explicitly. It is only read: of what it prints, the
    /// removal names those `with` holds, so never a package lusid did
    /// not add. The second prints what the removal of those names
    /// takes: each, and every package that requires one.
    pub(crate) async fn read(package: &str, with: &[String]) -> Result<Self, PacmanStateError> {
        let package = package.to_owned();
        let packages = if with.is_empty() {
            vec![package]
        } else {
            let alone = std::slice::from_ref(&package);
            let unneeded = read_print(&["-R", "--cascade", "--recursive"], alone).await?;
            named_by_a_removal(&package, with, &unneeded)
        };
        let takes = read_print(&["-R", "--cascade"], &packages).await?;
        Ok(Removal { packages, takes })
    }
}

/// The removal as a change says it, after the change's name:
/// `(app, lib-a; pacman takes with them: plugin)`.
impl Display for Removal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let named = self.packages.len();
        write!(f, "({}", self.packages.join(", "))?;
        let more: Vec<&str> = self.every_package().skip(named).collect();
        if !more.is_empty() {
            write!(f, "; pacman takes with them: {}", more.join(", "))?;
        }
        write!(f, ")")
    }
}

/// Held by the one atom whose probe asks pacman, of all the worker has
/// out: [`Pacman::state`] and the `aur` type's take it first.
///
/// The probes of an epoch start together, and each starts a `pacman`
/// for its package: a query, and a print where the package would
/// change. A print of an install holds every package of pacman's
/// databases in its own memory: one of pacman 7.0.0 over Arch's `core`
/// and `extra` took 57 MB and a fifth of a second, whatever it
/// installed, and 16 at once took about 750 MB. So a machine that lacks
/// n packages would run n of them at once. One probe at a time, they
/// take the memory of one `pacman`.
///
/// Note(cc): the upgrade item's probe starts each `pacman` of its own
/// outside this (`pacman_upgrade.rs`), one after another. So one more
/// may be at work beside these, and never more, a run having one such
/// atom. Trigger: a second probe that prints for each package, or a
/// machine that runs out of memory with two.
pub(crate) static PROBING: Mutex<()> = Mutex::const_new(());

/// The code pacman exits with where it read its databases and could not
/// do as it was asked. No page of pacman's gives its codes. pacman 7.0.0 exited so at a print of a
/// name its databases do not hold (`target not found`), of a package
/// that needs one they do not hold, and at a query of a package it does
/// not hold. It exited with 255 where it could not start on its
/// databases (`failed to initialize alpm library`).
const PACMAN_ERROR: i32 = 1;

/// What a `pacman` that only prints names, by [`print`], as
/// [`read_ended_print`] reads it.
async fn read_print(words: &[&str], packages: &[String]) -> Result<Vec<String>, PacmanStateError> {
    let mut command = print(words, packages);
    let outcome = command.outcome().await?;
    read_ended_print(&command.to_string(), &outcome)
}

/// Read the packages `command`, a print of pacman's, named, from how it
/// ended, and from what it printed where it ran to its end well.
///
/// One that exited with [`PACMAN_ERROR`] was refused by pacman,
/// whatever the error. Any other ending is no answer: a signal, which
/// is how the kernel ends a process where the machine runs out of
/// memory, or another code, as the 130 it exited with at a `SIGINT`.
///
/// A print that says it was refused memory is no answer either,
/// whatever its code ([`refused_memory`], with what it does not see).
fn read_ended_print(
    command: &str,
    outcome: &CommandOutcome,
) -> Result<Vec<String>, PacmanStateError> {
    let command = command.to_owned();
    let stderr = String::from_utf8_lossy(&outcome.stderr).into_owned();
    match outcome.status.code() {
        Some(0) if !refused_memory(&stderr) => {
            Ok(printed(&String::from_utf8_lossy(&outcome.stdout)))
        }
        Some(PACMAN_ERROR) if !refused_memory(&stderr) => {
            Err(PacmanStateError::PrintRefused { command, stderr })
        }
        _ => Err(PacmanStateError::GaveNoAnswer {
            command,
            status: outcome.status,
            stderr,
        }),
    }
}

/// What a print of an install says for an atom that wants the package
/// installed: `None` where pacman refused it, which says nothing of the
/// install and is no failure of the probe. pacman knows no package its
/// databases do not hold, and the install refreshes them first. Any
/// other failure fails the probe: a print that gave no answer is never
/// read as an install that adds nothing.
fn install_print(
    read: Result<Vec<String>, PacmanStateError>,
) -> Result<Option<Vec<String>>, PacmanStateError> {
    match read {
        Ok(adds) => Ok(Some(adds)),
        Err(PacmanStateError::PrintRefused { command, stderr }) => {
            debug!(%command, %stderr, "[pacman] a printed install said nothing");
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

impl Display for PacmanState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanState::NotInstalled { .. } => write!(f, "Pacman::NotInstalled"),
            PacmanState::Installed | PacmanState::Removable(_) => write!(f, "Pacman::Installed"),
        }
    }
}

#[derive(Error, Debug)]
pub enum PacmanStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error("failed to determine package status: {output}")]
    ParseStatus { output: String },

    /// A line of pacman's list of packages is not a name and a version.
    #[error("failed to parse a line of pacman's packages: {line:?}")]
    ParseInstalled { line: String },

    /// The item's name is no package's own: the machine holds a package
    /// that provides it, `by` at `version`, and pacman would install no
    /// package of that name, so no install makes the item true
    /// ([`install_adds`]).
    #[error(
        "pacman holds no package named {package} and would install none of that name: {by} \
         {version}, which the machine holds, provides it, and an item names a package by its own \
         name"
    )]
    ProvidedAlone {
        package: String,
        by: String,
        version: String,
    },

    /// The item's name is a group's: the machine holds nothing under
    /// it, and pacman's print of its install names each of `members`,
    /// the packages pacman's databases list in the group
    /// ([`another_name`]).
    #[error(
        "pacman holds no package named {package}: it is a group, of {}, and an item names a \
         package by its own name, so name each of them",
        members.join(", ")
    )]
    Group {
        package: String,
        members: Vec<String>,
    },

    /// The item's name is no package's own and no group's: the machine
    /// holds nothing under it, and pacman's print of its install names
    /// `adds`, with no package of that name among them
    /// ([`another_name`]).
    #[error(
        "pacman holds no package named {package} and would install none of that name: its print \
         of the install names {}, and an item names a package by its own name",
        adds.join(", ")
    )]
    AnotherName { package: String, adds: Vec<String> },

    /// An atom wants a name gone that is no package's own, `by` at
    /// `version` provides it, and the machine still holds `still`, which
    /// an install of the name added: pacman removes no package by such
    /// a name ([`added_still_held`]).
    #[error(
        "pacman holds no package named {package} to remove, where {by} {version} provides that \
         name, and still holds what its install added: {}, so name each in an item to keep it, \
         or remove it by hand",
        still.join(", ")
    )]
    AddedUnderAnotherName {
        package: String,
        by: String,
        version: String,
        still: Vec<String>,
    },

    /// A print of pacman's exited with [`PACMAN_ERROR`], with pacman's
    /// words for it in `stderr`: any error that has that code, as a
    /// package its databases do not hold. Those words say
    /// what to mend.
    #[error("pacman's print failed: {command}\n{stderr}")]
    PrintRefused { command: String, stderr: String },

    /// A `pacman` that prints, or the query of a package, gave no
    /// answer: a signal ended it, it said it was refused memory, or it
    /// exited in a way that is not one of its answers
    /// ([`read_ended_print`], [`read_query`]). Nothing is read from what
    /// it printed, and `stderr` holds what it wrote there for a person.
    /// The kernel ends a process by a signal where the machine runs out
    /// of memory, and says so in its log: run again once the machine
    /// has memory to spare.
    #[error("pacman gave no answer: {command}: {status}: {stderr}")]
    GaveNoAnswer {
        command: String,
        status: ExitStatus,
        stderr: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum PacmanChange {
    Install {
        package: String,
    },

    /// Remove the packages the probe read: what an approval of the
    /// change covers.
    Remove(Removal),
}

impl Display for PacmanChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PacmanChange::Install { package } => write!(f, "Pacman::Install({package})"),
            PacmanChange::Remove(removal) => write!(f, "Pacman::Remove{removal}"),
        }
    }
}

impl PacmanChange {
    /// Every package the change removes. None for an install.
    pub fn takes(&self) -> Vec<&str> {
        match self {
            PacmanChange::Install { .. } => Vec::new(),
            PacmanChange::Remove(removal) => removal.every_package().collect(),
        }
    }
}

impl ResourceChangeTrait for PacmanChange {
    fn kind(&self) -> ChangeKind {
        match self {
            PacmanChange::Install { .. } => ChangeKind::Added,
            PacmanChange::Remove(_) => ChangeKind::Removed,
        }
    }
}

/// What pacman's database of this machine holds under a package's name,
/// as `pacman -Q <package>` answers ([`read_held`]).
#[derive(Debug, Clone, PartialEq, Eq)]
enum Held {
    /// The package itself. A package an AUR helper built is held there
    /// too.
    Package,

    /// No package of that name, and another that provides the name:
    /// `by`, at `version`.
    Provided { by: String, version: String },

    /// Neither.
    Nothing,
}

/// A line of `pacman -Q`: a package's name and its version, with a
/// space between.
fn name_and_version(line: &str) -> Option<(&str, &str)> {
    let fields: Vec<&str> = line.split(' ').collect();
    match fields[..] {
        [name, version] if !name.is_empty() && !version.is_empty() => Some((name, version)),
        _ => None,
    }
}

/// The name of the package an item names, ahead of a version it may
/// hold the package to, as `bash>=3.2`.
///
/// pacman(8) gives that form to `-S`, and PKGBUILD(5) holds a package's
/// name to alphanumerics and `@ . _ + -`, so the first `<`, `=` or `>`
/// ends the name. Run with pacman 7.0.0 over a scratch root that holds
/// `jack2` at 1.0-1: `pacman -Q 'jack2>=1'` printed `jack2 1.0-1`, and
/// `pacman -S --print --print-format %n -- 'jack2>=1'` printed `jack2`.
/// For `jack2>=5` each failed, as for a package that is not there.
fn own_name(package: &str) -> &str {
    let end = package.find(['<', '=', '>']).unwrap_or(package.len());
    &package[..end]
}

/// Read what `pacman -Q <package>` printed where it exited 0: one line
/// of a package's name and its version.
///
/// The line may be another package's. Run with pacman 7.0.0 over a
/// scratch root that holds `jack2`, which provides `jack`, and no
/// `jack`: `pacman -Q jack` printed `jack2 1.0-1` and exited 0, and so
/// it answered for a package that provides the name at a version, as
/// `jack=1.5`. Over a root that holds both a `foo` and a package that
/// provides `foo` it printed `foo 1.0-1`. So a package is installed
/// where the line names it, and a line that names another says which
/// package provides the name.
///
/// Note(cc): pacman(8) does not say that `-Q` finds a package by a name
/// it provides, so that half of the reading rests on those runs. Under
/// a pacman whose `-Q` finds none, such a name reads as held by
/// nothing, and the atom's install is offered. Trigger: a pacman that
/// answers a provided name another way, which a run of it over a
/// scratch root shows.
fn read_held(package: &str, stdout: &str) -> Result<Held, PacmanStateError> {
    let line = stdout.strip_suffix('\n').unwrap_or(stdout);
    match name_and_version(line) {
        Some((name, version)) if !line.contains('\n') => Ok(if name == own_name(package) {
            Held::Package
        } else {
            Held::Provided {
                by: name.to_owned(),
                version: version.to_owned(),
            }
        }),
        _ => Err(PacmanStateError::ParseStatus {
            output: stdout.to_owned(),
        }),
    }
}

/// What pacman's database of this machine holds under `package`'s name.
/// That it holds nothing is read from pacman's words, which pacman
/// gives in the locale's language, so it is asked under `LC_ALL=C`.
async fn held(package: &str) -> Result<Held, PacmanStateError> {
    let mut command = Command::new("pacman");
    command.env("LC_ALL", "C").args(["-Q", package]);
    let outcome = command.outcome().await?;
    read_query(package, &command.to_string(), &outcome)
}

/// Read what `command`, the `pacman -Q` of `package`, says the machine
/// holds under that name, from how it ended and what it wrote.
///
/// One that was refused memory fails the reading, whatever it wrote
/// beside that ([`refused_memory`]). Over a database that holds the
/// package and under a limit on its address space, pacman 7.0.0 wrote
/// `alloc failure:` and then `package '<package>' was not found`.
fn read_query(
    package: &str,
    command: &str,
    outcome: &CommandOutcome,
) -> Result<Held, PacmanStateError> {
    let stderr = String::from_utf8_lossy(&outcome.stderr);
    match outcome.status.code() {
        Some(0) if !refused_memory(&stderr) => {
            read_held(package, &String::from_utf8_lossy(&outcome.stdout))
        }
        Some(PACMAN_ERROR) if !refused_memory(&stderr) && stderr.contains("was not found") => {
            Ok(Held::Nothing)
        }
        _ => Err(PacmanStateError::GaveNoAnswer {
            command: command.to_owned(),
            status: outcome.status,
            stderr: stderr.into_owned(),
        }),
    }
}

/// Whether pacman's database of this machine holds `package` as
/// installed, by its own name: a package that only provides the name
/// is another package.
pub(crate) async fn is_installed(package: &str) -> Result<bool, PacmanStateError> {
    Ok(held(package).await? == Held::Package)
}

/// The packages an install of `package` would add, where pacman does
/// not hold it by its own name: what its print named, and none where
/// pacman refused the print (`None`, by [`install_print`]).
///
/// Where the machine holds a package that provides the name, and the
/// print names no package of that name, the reading fails by both
/// names: pacman's databases, as it last fetched them, hold no such
/// package, so no install makes the atom as wanted. Run with pacman
/// 7.0.0 over scratch roots that hold a package that provides the
/// name, with no package of that name in the databases, `pacman -S
/// --noconfirm --print --print-format %n -- <name>` named a package
/// the databases hold that provides it:
///
/// - The one the machine holds, at its version. `pacman -S --noconfirm
///   --needed -- virt` then said `prov-1.0-1 is up to date -- skipping`
///   and exited 0. An install offered there would be a change on every
///   run that installs nothing.
/// - Another, where the databases do not hold the one the machine
///   does. The install then failed on the conflict of the two.
///
/// Where the databases hold no package that provides the name either,
/// the print failed with `target not found`, which is the print that
/// says nothing: the install is offered, since its refresh may bring
/// the package.
///
/// Where the machine holds nothing under the name, and the print names
/// packages and none of that name, the reading fails by what the print
/// named: [`another_name`] has the readings, and says a group's name
/// by the group's packages.
///
/// Where the print names the package, the install is offered. Run over
/// a root that holds `jack2`, which provides `jack` and conflicts with
/// it, with a `jack` in the databases: the print named `jack`, and the
/// install failed with `unresolvable package conflicts detected`, with
/// nothing changed. Over a root whose provider conflicts with nothing,
/// pacman installed the package beside it.
///
/// Note(cc): so an install's conflict is not read, with the package
/// that provides the name or with any other, and the install then fails
/// by pacman's words. The print does not look for one, and a provider's
/// own `conflicts` is in no print. Trigger: a reading of an installed
/// package's `conflicts` that a page of pacman's gives a layout.
fn install_adds(
    package: &str,
    held: Held,
    printed: Option<Vec<String>>,
) -> Result<Vec<String>, PacmanStateError> {
    match (held, printed) {
        (Held::Provided { by, version }, Some(adds)) if !names(&adds, package) => {
            Err(PacmanStateError::ProvidedAlone {
                package: package.to_owned(),
                by,
                version,
            })
        }
        (Held::Nothing, Some(adds)) if !adds.is_empty() && !names(&adds, package) => {
            Err(PacmanStateError::AnotherName {
                package: package.to_owned(),
                adds,
            })
        }
        (_, printed) => Ok(printed.unwrap_or_default()),
    }
}

/// Whether a print of an install names `package`, by its own name.
fn names(printed: &[String], package: &str) -> bool {
    printed.iter().any(|named| named == own_name(package))
}

/// Why an atom that wants `package` installed fails its probe, where
/// the machine holds nothing under the name and pacman's print of the
/// install names `adds` and none of that name, as [`install_adds`]
/// found: by the group's packages where the name is a group's, and
/// else by what the print named. `members` are the packages `pacman
/// -Sgq -- <package>` named.
///
/// An item names a package by its own name, since its atom is one
/// package: its key, its undo and what a removal keeps are each of one.
/// For such a name pacman installs other packages, so no install makes
/// the atom as wanted, and one made here would leave packages that
/// fail this probe on the next run. Run with pacman 7.0.0 over scratch
/// roots:
///
/// - **A group.** With `ga`, which depends on `lib`, and `gb` of the
///   group `grp`: `pacman -Q grp` failed with `package 'grp' was not
///   found`, with both installed too. The print named `lib`, `ga` and
///   `gb`, and with each of them held it still named `ga` and `gb`.
///   `pacman -Sgq -- grp` printed `ga` and `gb`. pacman(8) has `-g`
///   under `-S` "display all the members for each package group
///   specified", and `-q` have it "only show package names and omit
///   group names". The failure names those, which are what a plan
///   names in the group's place.
/// - **A name a package provides, on a machine that holds no such
///   package.** The print of `virt` named `prov`, which provides it,
///   and `-Sgq` printed nothing and exited 1, with nothing on its
///   stderr. The failure names what the print did.
/// - **A name with a repository before it.** `pacman -Q scratch/ga`
///   failed, with `ga` installed too, and the print named `ga`.
/// - **A name a package provides and that is a group's too.** With a
///   `pv` that provides `dual` and a group `dual` of `da` and `db`, the
///   print of `dual` named `pv` alone: the package comes first. So a
///   name reads as a group's only where the print names each package
///   of the group.
///
/// Note(cc): a print pacman refuses says nothing of the name, and the
/// install is offered ([`install_adds`]). On a machine whose databases
/// were never fetched pacman then installs a group's packages, or a
/// package that provides the name, and the next probe fails here or
/// there. Where the print failed since a package of the group needs
/// one the databases do not hold, the install fails by pacman's words.
/// Trigger: an install that reads its targets once more after its
/// `pacman -Syu`, as an upgrade's operation reads its print.
fn another_name(package: String, adds: Vec<String>, members: Vec<String>) -> PacmanStateError {
    let a_group = !members.is_empty() && members.iter().all(|member| adds.contains(member));
    match a_group {
        true => PacmanStateError::Group { package, members },
        false => PacmanStateError::AnotherName { package, adds },
    }
}

/// The packages pacman's databases list in the group `name`: what
/// `pacman -Sgq -- <name>` printed, one to a line, whatever its exit.
/// It prints none where they list no such group, and pacman 7.0.0 then
/// exited 1, with a warning of its own on its stderr where it had one
/// to give, as of a directive `pacman.conf` holds that it does not
/// know. The reading only picks the words of a probe that fails, so a
/// warning is no failure of it.
async fn group_s_packages(name: &str) -> Result<Vec<String>, CommandError> {
    let mut command = Command::new("pacman");
    let outcome = command.args(["-Sgq", "--", name]).outcome().await?;
    if !outcome.status.success() {
        let stderr = String::from_utf8_lossy(&outcome.stderr);
        debug!(%name, %stderr, "[pacman] the databases list no such group");
    }
    Ok(printed(&String::from_utf8_lossy(&outcome.stdout)))
}

/// Whether an atom that wants `package` gone, with `with`, may read
/// nothing there, where pacman holds no package of that name and `by`
/// provides it. `listed` is what `pacman -Q` wrote.
///
/// The package that provides the name is not the atom's to remove:
/// `pacman -R --print -- jack` over a root that holds `jack2` alone
/// failed with `target not found: jack`. So an item's `state: "absent"`
/// has nothing to do there.
///
/// An undo may not read nothing there while the machine holds a
/// package of `with`: an install of the name added it, as pacman
/// installs a package that provides a name no package has. A probe
/// fails such an install ([`another_name`]), and a set holds one from
/// a lusid whose probe did not. Nothing there would have the managed
/// set forget a package lusid installed.
/// The reading then fails, by each such package. It reads the whole
/// list and not `by` alone: over a root that holds three packages that
/// provide one name, `pacman -Q <name>` printed one of them, which was
/// not the one the install had added.
///
/// Note(cc): an undo whose `with` is empty reads as an item's word
/// does, nothing there, and its entry is forgotten with the package
/// that provides the name left. That is an entry whose probe could not
/// read what the install would add, and every `aur` entry. Trigger: an
/// undo that is told apart from an item's word, which is the atom's
/// own variant, as a file's undo has.
fn added_still_held(
    package: &str,
    with: &[String],
    (by, version): (String, String),
    listed: &str,
) -> Result<(), PacmanStateError> {
    let mut held = Vec::new();
    for line in listed.lines() {
        match name_and_version(line) {
            Some((name, _)) => held.push(name),
            None => {
                return Err(PacmanStateError::ParseInstalled {
                    line: line.to_owned(),
                });
            }
        }
    }
    let added = with.iter().filter(|added| held.contains(&added.as_str()));
    let still: Vec<String> = added.cloned().collect();
    if still.is_empty() {
        return Ok(());
    }
    Err(PacmanStateError::AddedUnderAnotherName {
        package: package.to_owned(),
        by,
        version,
        still,
    })
}

/// What `pacman -Q` wrote: a line for each installed package. It reads
/// the database and writes nothing.
async fn list() -> Result<String, CommandError> {
    let mut command = Command::new("pacman");
    command.arg("-Q");
    listed(command).await
}

/// pacman's version list: every package its database holds as installed
/// with its version, a package an AUR helper built among them
/// ([`list`]).
pub(crate) async fn versions() -> Result<Versions, VersionsError> {
    let listed = list()
        .await
        .map_err(|error| VersionsError::Pacman(error.into()))?;
    read_versions(&listed)
}

/// Read what `pacman -Q` wrote: a line for each package, its name and
/// its version with a space between.
fn read_versions(listed: &str) -> Result<Versions, VersionsError> {
    let packages = listed
        .lines()
        .map(|line| match name_and_version(line) {
            Some((package, version)) => Ok((package.to_owned(), version.to_owned())),
            None => Err(VersionsError::Pacman(PacmanStateError::ParseInstalled {
                line: line.to_owned(),
            })),
        })
        .collect::<Result<Vec<_>, _>>()?;
    listed_by(PackageManager::Pacman, packages)
}

/// The undo of a package pacman holds that lusid installed: its key's
/// package, and beside it the packages the entry says the install
/// added. `None` for a package lusid did not install.
pub(crate) fn undone(made: &Made<'_>) -> Option<(String, Vec<String>)> {
    if !made.first.made() {
        return None;
    }
    let package = made.key.name().to_owned();
    let with = made.added.iter().filter(|added| **added != package);
    Some((package.clone(), with.cloned().collect()))
}

#[derive(Debug, Clone)]
pub struct Pacman;

#[async_trait]
impl ResourceType for Pacman {
    const ID: &'static str = "pacman";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = PacmanParams;
    type Resource = PacmanResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let leaf = |resource| CausalityTree::leaf(CausalityMeta::default(), resource);
        let present = |package| leaf(PacmanResource::Present { package });
        let absent = |package| {
            let with = Vec::new();
            leaf(PacmanResource::Absent { package, with })
        };
        match params {
            PacmanParams::Package { package } => vec![present(package)],
            PacmanParams::Packages { packages } => packages.into_iter().map(present).collect(),
            PacmanParams::Absent { packages } => packages.into_iter().map(absent).collect(),
        }
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::PlanError
    }

    /// No lock holds a pacman package yet, so an install is never
    /// pinned.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            PacmanResource::Present { .. } => {
                crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
            }
            PacmanResource::Absent { .. } => crate::Fetch::Nothing,
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed.
        let nothing_there = matches!(state, PacmanState::NotInstalled { .. });
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A package lusid installed is removed, by the atom that wants it
    /// gone, with the packages the entry says its install added beside
    /// it. An entry that holds none is of the package alone.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        match undone(made) {
            Some((package, with)) => Undo::Remove(PacmanResource::Absent { package, with }),
            None => Undo::Wait,
        }
    }

    /// `pacman -R` deletes each file the package shipped, and runs its
    /// hooks.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The packages an install of the atom's adds, as its probe read
    /// them.
    fn added(resource: &Self::Resource, state: &Self::State) -> Vec<String> {
        match (resource, state) {
            (PacmanResource::Present { .. }, PacmanState::NotInstalled { adds }) => adds.clone(),
            _ => Vec::new(),
        }
    }

    /// The package, whether the atom wants it there or gone.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        AtomKey::new(Self::ID, resource.package())
    }

    type State = PacmanState;
    type StateError = PacmanStateError;

    /// The probe starts `pacman`.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        matches!(error, PacmanStateError::Command(error) if error.program_not_found())
    }

    /// Whether pacman holds the package as installed, by its own name
    /// ([`held`]), and then what it says of the change the atom may
    /// want, by a print, which changes nothing ([`print`]).
    ///
    /// For an atom that wants the package installed and finds it is
    /// not: what an install would add ([`install_adds`]). A print
    /// pacman refused says nothing, and is no failure of the probe, and
    /// one that gave no answer fails it ([`install_print`]). Where the
    /// machine holds nothing under the name and the print names other
    /// packages alone, the probe fails by what pacman would install: a
    /// group's packages, read from one command more, or another package
    /// ([`another_name`]).
    ///
    /// For an atom that wants the package gone and finds it installed:
    /// the removal ([`Removal::read`]). A package that only provides
    /// the name is not the atom's to remove, and an undo there fails
    /// while the machine holds a package its install added
    /// ([`added_still_held`]).
    ///
    /// One probe is at work at a time, with each `pacman` it starts
    /// ([`PROBING`]).
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let _at_work = PROBING.lock().await;
        let held = held(resource.package()).await?;
        match (resource, held) {
            (PacmanResource::Present { .. }, Held::Package) => Ok(PacmanState::Installed),
            (PacmanResource::Present { package }, held) => {
                let read = read_print(&["-S"], std::slice::from_ref(package)).await;
                match install_adds(package, held, install_print(read)?) {
                    Err(PacmanStateError::AnotherName { package, adds }) => {
                        let members = group_s_packages(&package).await?;
                        Err(another_name(package, adds, members))
                    }
                    adds => Ok(PacmanState::NotInstalled { adds: adds? }),
                }
            }
            (PacmanResource::Absent { package, with }, Held::Package) => {
                Ok(PacmanState::Removable(Removal::read(package, with).await?))
            }
            (PacmanResource::Absent { package, with }, Held::Provided { by, version }) => {
                debug!(%package, %by, "[pacman] no removal by a name another package provides");
                // An item's word has no `with`, and reads no list.
                if !with.is_empty() {
                    added_still_held(package, with, (by, version), &list().await?)?;
                }
                Ok(PacmanState::NotInstalled { adds: Vec::new() })
            }
            // Note(cc): an undo of a group's name, or of one with a
            // repository before it, reads nothing there too, and its
            // entry is forgotten with the packages it holds as added
            // left. A lusid that installed such a name recorded the
            // whole print, a package the machine held before among it,
            // so nothing says which of them are lusid's to remove.
            // Trigger: a group as an item of its own, whose entry holds
            // what its install added and no more.
            (PacmanResource::Absent { .. }, Held::Nothing) => {
                Ok(PacmanState::NotInstalled { adds: Vec::new() })
            }
        }
    }

    type Change = PacmanChange;
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (PacmanResource::Present { .. }, PacmanState::Installed) => None,
            (PacmanResource::Present { package }, PacmanState::NotInstalled { .. }) => {
                Some(PacmanChange::Install {
                    package: package.clone(),
                })
            }
            (PacmanResource::Absent { .. }, PacmanState::NotInstalled { .. }) => None,
            (PacmanResource::Absent { .. }, PacmanState::Removable(removal)) => {
                Some(PacmanChange::Remove(removal.clone()))
            }
            (PacmanResource::Present { .. }, PacmanState::Removable(_))
            | (PacmanResource::Absent { .. }, PacmanState::Installed) => {
                panic!("Unmatched resource and state")
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            PacmanChange::Install { package } => {
                vec![
                    CausalityTree::Leaf {
                        node: Operation::Pacman(PacmanOperation::RefreshAndUpgrade),
                        meta: CausalityMeta::id("upgrade".into()),
                    },
                    CausalityTree::Leaf {
                        node: Operation::Pacman(PacmanOperation::Install {
                            packages: vec![package],
                        }),
                        meta: CausalityMeta::requires(vec!["upgrade".into()]),
                    },
                ]
            }
            PacmanChange::Remove(removal) => removal.operations(),
        }
    }
}

#[cfg(test)]
mod print_tests {
    use lusid_cmd::exited_with;

    use super::*;

    const COMMAND: &str = "pacman -S --print -- app";

    /// What a print of an install of `app` names.
    const INSTALL: &str = "lib-a\napp\n";

    /// How pacman 7.0.0 says that it was refused memory.
    const NO_MEMORY: &str = "alloc failure: could not allocate 40 bytes\n";

    fn ended(code: i32, stdout: &str, stderr: &str) -> CommandOutcome {
        CommandOutcome {
            status: exited_with(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    fn read(code: i32, stdout: &str, stderr: &str) -> Result<Vec<String>, PacmanStateError> {
        read_ended_print(COMMAND, &ended(code, stdout, stderr))
    }

    /// A query of a package the machine does not hold says so. One that
    /// was refused memory writes the same words of a package it does
    /// hold, and fails the reading, as one that was cut does.
    #[test]
    fn a_query_that_was_refused_memory_or_cut_does_not_read_as_a_package_that_is_not_installed() {
        let query = |code, stdout: &str, stderr: &str| {
            read_query("app", "pacman -Q app", &ended(code, stdout, stderr))
        };
        let unknown = "error: package 'app' was not found\n";
        assert_eq!(query(1, "", unknown).expect("it answered"), Held::Nothing);
        let held = query(0, "app 1.0-1\n", "").expect("it answered");
        assert_eq!(held, Held::Package);

        let refused = format!("{NO_MEMORY}{unknown}");
        for (code, stdout, stderr) in [
            (1, "", refused.as_str()),
            (0, "app 1.0-1\n", NO_MEMORY),
            (137, "", unknown),
        ] {
            let error = query(code, stdout, stderr).expect_err("no answer");
            let message = error.to_string();
            assert!(message.contains("pacman -Q app"), "{message}");
            assert!(message.contains(stderr), "{message}");
        }
    }

    /// A print that exited well is read for what its install adds, a
    /// warning beside it or none. One pacman refused, as of a package
    /// its databases do not hold, says nothing of the install and fails
    /// no probe.
    #[test]
    fn a_print_that_ran_to_its_end_names_what_it_printed_and_one_pacman_refused_says_nothing() {
        let warning = "warning: config file line 3: directive 'X' not recognized\n";
        for stderr in ["", warning] {
            let said = install_print(read(0, INSTALL, stderr)).expect("it answered");
            assert_eq!(said, Some(vec!["lib-a".to_owned(), "app".to_owned()]));
        }

        let unknown = "error: target not found: app\n";
        let refused = read(1, "", unknown);
        assert!(
            matches!(
                &refused,
                Err(PacmanStateError::PrintRefused { command, stderr })
                    if command == COMMAND && stderr == unknown
            ),
            "{refused:?}"
        );
        assert_eq!(install_print(refused).expect("pacman's answer"), None);
    }

    /// A print that exited with a code that is none of its answers, as
    /// at an interrupt or a shell's for a program a signal ended, gave
    /// no answer. Nor did one that was refused memory,
    /// whatever its code. The probe fails, whatever it printed first,
    /// by the command and what it wrote on its stderr.
    #[test]
    fn a_print_that_was_cut_or_refused_memory_fails_its_probe() {
        let cut = [(127, "cut\n"), (130, "cut\n"), (137, "cut\n")];
        for (code, stderr) in cut.into_iter().chain([(0, NO_MEMORY), (1, NO_MEMORY)]) {
            let error = install_print(read(code, INSTALL, stderr)).expect_err("no answer");
            assert!(
                matches!(error, PacmanStateError::GaveNoAnswer { .. }),
                "{code}: {error}"
            );
            let message = error.to_string();
            assert!(message.contains(COMMAND), "{message}");
            assert!(message.contains(stderr), "{message}");
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    #[test]
    fn a_pacman_atom_s_key_is_its_package() {
        let package = PacmanParams::Package {
            package: "curl".into(),
        };
        assert_eq!(written_keys::<Pacman>(package), ["pacman:curl"]);

        let packages = PacmanParams::Packages {
            packages: vec!["curl".into(), "git".into()],
        };
        assert_eq!(
            written_keys::<Pacman>(packages),
            ["pacman:curl", "pacman:git"]
        );
    }

    /// A pacman atom is its package and whether it is wanted there: two of
    /// one key that want it installed agree, and one that wants it gone
    /// agrees with neither.
    #[test]
    fn two_pacman_atoms_of_one_package_agree_where_both_want_it_installed_and_differ_where_one_wants_it_gone()
     {
        let one = || {
            ResourceParams::Pacman(PacmanParams::Package {
                package: "curl".into(),
            })
        };
        let other = ResourceParams::Pacman(PacmanParams::Packages {
            packages: vec!["git".into(), "curl".into()],
        });
        let gone = ResourceParams::Pacman(PacmanParams::Absent {
            packages: vec!["curl".into()],
        });

        assert_eq!(agreement(one(), other), ["pacman:curl agrees"]);
        assert_eq!(agreement(one(), gone), ["pacman:curl differs"]);
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn a_pacman_atom_cannot_be_probed_yet_where_pacman_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Pacman::cannot_probe_yet(&error.into())).await;
    }

    #[test]
    fn a_pacman_atom_is_a_plan_error_offline() {
        let params = PacmanParams::Package {
            package: "curl".into(),
        };
        assert_eq!(
            crate::key::offline_answers::<Pacman>(params),
            [Offline::PlanError]
        );
    }

    #[test]
    fn a_pacman_atom_s_fetch_is_not_pinned_and_one_that_wants_its_package_gone_fetches_nothing() {
        let present = PacmanResource::Present {
            package: "curl".into(),
        };
        assert_eq!(
            Pacman::fetch(&present),
            crate::Fetch::NotPinned(crate::NotPinned::PackageOfNoLock)
        );
        let gone = PacmanResource::Absent {
            package: "curl".into(),
            with: Vec::new(),
        };
        assert_eq!(Pacman::fetch(&gone), crate::Fetch::Nothing);
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn a_pacman_package_that_is_not_installed_reads_as_made_and_one_installed_as_found() {
        let atom = PacmanResource::Present {
            package: "curl".into(),
        };
        let first = |state| Pacman::first(&atom, &state);
        assert_eq!(
            first(PacmanState::NotInstalled { adds: Vec::new() }),
            First::Thing(Did::Made)
        );
        assert_eq!(first(PacmanState::Installed), First::Thing(Did::Found));

        // An atom that wants the package gone made nothing: it finds the
        // package gone, or changes what was there.
        let gone = PacmanResource::Absent {
            package: "curl".into(),
            with: Vec::new(),
        };
        let removable = PacmanState::Removable(Removal {
            packages: vec!["curl".into()],
            takes: vec!["curl".into()],
        });
        assert_eq!(
            Pacman::first(&gone, &PacmanState::NotInstalled { adds: Vec::new() }),
            First::Thing(Did::Found)
        );
        assert_eq!(Pacman::first(&gone, &removable), First::Thing(Did::Changed));
    }
}

#[cfg(test)]
mod word_tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span, Value};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;
    use crate::key::written_keys;

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn parsed(fields: &[(&str, Value)]) -> Result<PacmanParams, ParseError> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        PacmanParams::parse_params(
            s(Value::Object(map)),
            &ParamsContext::new("/project", OsKind::Linux),
        )
        .map_err(Spanned::into_inner)
    }

    fn word(word: &str) -> (&'static str, Value) {
        ("state", Value::String(word.into()))
    }

    fn atoms(params: PacmanParams) -> Vec<PacmanResource> {
        let leaves = Pacman::resources(params).into_iter();
        leaves
            .map(|tree| match tree {
                CausalityTree::Leaf { node, .. } => node,
                CausalityTree::Branch { .. } => panic!("the item gives leaves"),
            })
            .collect()
    }

    /// `state: "absent"` is the word that asks for a package's removal,
    /// for `package` and for each of `packages`. Left out, and as
    /// `"present"`, the item installs. Any other value is refused.
    #[test]
    fn a_pacman_item_s_state_is_present_where_it_is_left_out_and_absent_asks_for_each_package_to_be_gone()
     {
        let app = ("package", Value::String("app".into()));
        let both = (
            "packages",
            Value::List(vec![
                s(Value::String("app".into())),
                s(Value::String("git".into())),
            ]),
        );
        let present = |package: &str| PacmanResource::Present {
            package: package.into(),
        };
        let absent = |package: &str| PacmanResource::Absent {
            package: package.into(),
            with: Vec::new(),
        };

        for left_out_or_present in [vec![app.clone()], vec![app.clone(), word("present")]] {
            let params = parsed(&left_out_or_present).expect("the item parses");
            assert_eq!(params.to_string(), "Pacman(package = app)");
            assert_eq!(atoms(params), [present("app")]);
        }
        let installed = parsed(std::slice::from_ref(&both)).expect("the item parses");
        assert_eq!(atoms(installed), [present("app"), present("git")]);
        let gone = parsed(&[app.clone(), word("absent")]).expect("the item parses");
        assert_eq!(gone.to_string(), "Pacman(packages = [app], state = absent)");
        assert_eq!(atoms(gone), [absent("app")]);
        let gone = parsed(&[both, word("absent")]).expect("the item parses");
        assert_eq!(atoms(gone.clone()), [absent("app"), absent("git")]);
        // The key is the package's, whichever the item wants.
        assert_eq!(written_keys::<Pacman>(gone), ["pacman:app", "pacman:git"]);

        for refused in [word("purged"), ("state", Value::Boolean(false))] {
            let error = parsed(&[app.clone(), refused]).expect_err("refused");
            let ParseError::Field { key, error } = error else {
                panic!("the error is the field's: {error}");
            };
            assert_eq!(key, "state");
            assert!(
                matches!(error.inner(), ParseError::InvalidValue { .. }),
                "{error}"
            );
        }
    }

    /// The word's atom gives a `removed` change where the package is
    /// installed, which holds the packages the removal names and every
    /// package pacman was read to take with them, and no change where
    /// the package is not installed. Its one operation is pacman's
    /// removal, and names every one of them.
    #[test]
    fn a_pacman_item_with_the_word_gives_a_removed_change_where_the_package_is_installed_and_none_where_it_is_not()
     {
        let params = parsed(&[("package", Value::String("app".into())), word("absent")])
            .expect("the item parses");
        let [atom] = &atoms(params)[..] else {
            panic!("one package, one atom");
        };

        assert!(Pacman::change(atom, &PacmanState::NotInstalled { adds: Vec::new() }).is_none());

        let installed = PacmanState::Removable(Removal {
            packages: vec!["app".into()],
            takes: vec!["plugin".into(), "app".into()],
        });
        let change = Pacman::change(atom, &installed).expect("a change");
        assert_eq!(change.kind(), ChangeKind::Removed);
        assert_eq!(
            change.to_string(),
            "Pacman::Remove(app; pacman takes with them: plugin)"
        );
        assert_eq!(change.takes(), ["app", "plugin"]);
        let operations = Pacman::operations(change);
        let [CausalityTree::Leaf { node, .. }] = &operations[..] else {
            panic!("a removal is one operation");
        };
        assert_eq!(node.to_string(), "Pacman::Remove(packages = [app, plugin])");
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn made(key: &AtomKey, did: Did, added: &[String]) -> Undo<PacmanResource> {
        Pacman::undo(&Made {
            key,
            sudo: false,
            first: First::Thing(did),
            wrote: None,
            key_file: None,
            added,
        })
    }

    /// The undo of a package lusid installed is the atom that wants it
    /// gone, with the packages the entry says its install added beside
    /// it. An entry that holds none is of the package alone, and never
    /// of no package. A package lusid found has no undo.
    #[test]
    fn the_undo_of_a_pacman_package_lusid_installed_wants_it_gone_with_what_its_install_added() {
        let key = AtomKey::new("pacman", "app");
        let added = ["lib-a", "app", "lib-shared"].map(str::to_owned);
        let Undo::Remove(undo) = made(&key, Did::Made, &added) else {
            panic!("an installed package has an undo");
        };
        assert_eq!(
            undo,
            PacmanResource::Absent {
                package: "app".into(),
                with: vec!["lib-a".into(), "lib-shared".into()],
            }
        );
        assert_eq!(Pacman::key(&undo, &""), key);
        assert_eq!(
            undo.to_string(),
            "Pacman::Absent(app, with = [lib-a, lib-shared])"
        );
        // It takes none of those the machine keeps.
        let kept = undo.taking_none_of(|package| package == "lib-shared");
        assert_eq!(kept.to_string(), "Pacman::Absent(app, with = [lib-a])");

        let Undo::Remove(alone) = made(&key, Did::Made, &[]) else {
            panic!("an entry that holds no package is of its own package");
        };
        // What an item's word gives: the two are one atom.
        let worded = Pacman::resources(PacmanParams::Absent {
            packages: vec!["app".into()],
        });
        assert!(matches!(&worded[..], [CausalityTree::Leaf { node, .. }] if *node == alone));

        for did in [Did::Found, Did::Changed] {
            assert_eq!(made(&key, did, &added), Undo::Wait);
        }
    }

    /// What the set's entry holds of a package: the packages its
    /// install adds, as the probe read them from pacman. An atom that
    /// finds the package installed, and one that wants it gone, add
    /// none.
    #[test]
    fn a_pacman_atom_s_install_adds_the_packages_its_probe_read() {
        let wanted = PacmanResource::Present {
            package: "app".into(),
        };
        let adds = ["lib-a", "lib-shared", "app"].map(str::to_owned).to_vec();
        let not_installed = PacmanState::NotInstalled { adds: adds.clone() };
        assert_eq!(Pacman::added(&wanted, &not_installed), adds);
        assert!(Pacman::added(&wanted, &PacmanState::Installed).is_empty());
        let gone = PacmanResource::Absent {
            package: "app".into(),
            with: Vec::new(),
        };
        assert!(Pacman::added(&gone, &not_installed).is_empty());
    }
}

#[cfg(test)]
mod removal_tests {
    use super::*;

    /// Of what pacman prints for a remove with `--cascade --recursive`,
    /// a removal names the package and those the entry holds: never a
    /// dependency lusid did not add, and never one of the entry's that
    /// pacman left out, since something left needs it.
    #[test]
    fn a_pacman_removal_names_no_dependency_lusid_did_not_add_and_none_something_left_needs() {
        let with = ["lib-a".to_owned(), "lib-shared".to_owned()];
        let unneeded = printed("app\nlib-a\nlib-by-hand\n");

        assert_eq!(
            named_by_a_removal("app", &with, &unneeded),
            ["app", "lib-a"]
        );
    }
}

#[cfg(test)]
mod held_tests {
    use super::*;

    /// What `pacman -Q <package>` printed, with pacman 7.0.0 run as a
    /// user over a scratch root. The package is installed where the
    /// line names it. A line that names another package, as pacman
    /// printed for a name that package provides, is not the package
    /// installed, and says which package provides the name.
    #[test]
    fn a_recorded_answer_that_names_another_package_is_not_the_package_installed() {
        let read = |package, stdout| read_held(package, stdout).expect("the answer reads");
        // Over a root that holds `jack2`, which provides `jack`.
        let provided = Held::Provided {
            by: "jack2".into(),
            version: "1.0-1".into(),
        };
        assert_eq!(read("jack", "jack2 1.0-1\n"), provided);
        assert_eq!(read("jack2", "jack2 1.0-1\n"), Held::Package);
        // Over a root that holds `foo` and a package that provides it.
        assert_eq!(read("foo", "foo 1.0-1\n"), Held::Package);
        // A name with a version the package meets is that package, and
        // one a package provides at a version is not.
        assert_eq!(read("jack2>=1", "jack2 1.0-1\n"), Held::Package);
        assert_eq!(read("jack2=1.0-1", "jack2 1.0-1\n"), Held::Package);
        assert_eq!(read("jack<2", "jack2 1.0-1\n"), provided);

        // Nothing, a name with no version and two lines, whole or cut:
        // each fails the reading with what pacman printed.
        for stdout in [
            "",
            "\n",
            "jack2\n",
            "jack 1.0-1\njack2 1.0-1\n",
            "jack\njack2 1.0-1\n",
        ] {
            let error = read_held("jack", stdout).expect_err("the reading fails");
            assert_eq!(
                error.to_string(),
                format!("failed to determine package status: {stdout}")
            );
        }
    }

    /// An install is offered where pacman's print names the package,
    /// whatever provides its name, and where the print failed. Where
    /// the machine holds a package that provides the name and the
    /// print names no package of that name, the reading fails by both
    /// names: pacman would install none.
    #[test]
    fn an_install_pacman_would_not_make_of_a_name_an_installed_package_provides_fails_by_both_names()
     {
        let provided = || Held::Provided {
            by: "jack2".into(),
            version: "1.0-1".into(),
        };
        let names = |names: &[&str]| Some(names.iter().map(|name| (*name).to_owned()).collect());
        let adds = |held, printed| install_adds("jack", held, printed).expect("an install");

        assert_eq!(
            adds(Held::Nothing, names(&["lib-a", "jack"])),
            ["lib-a", "jack"]
        );
        assert_eq!(
            adds(provided(), names(&["lib-a", "jack"])),
            ["lib-a", "jack"]
        );
        // The print names a package by its name alone.
        let versioned = install_adds("jack>=1", provided(), names(&["jack"]));
        assert_eq!(versioned.expect("an install"), ["jack"]);
        // The databases do not hold the package yet.
        assert!(adds(Held::Nothing, None).is_empty());
        assert!(adds(provided(), None).is_empty());
        // A print that names nothing says nothing of the name.
        assert!(adds(Held::Nothing, names(&[])).is_empty());
        // A name nothing installed provides, which pacman would install
        // another package for, is no install either.
        let error = install_adds("jack", Held::Nothing, names(&["pipewire-jack"]));
        assert!(
            matches!(&error, Err(PacmanStateError::AnotherName { adds, .. }) if adds == &["pipewire-jack"]),
            "{error:?}"
        );

        // pacman 7.0.0 printed a package the databases hold that
        // provides the name: the one the machine holds, or another. A
        // print that names nothing is no install of the package either.
        for printed in [names(&["jack2"]), names(&["pipewire-jack"]), names(&[])] {
            let error = install_adds("jack", provided(), printed).expect_err("no install");
            assert_eq!(
                error.to_string(),
                "pacman holds no package named jack and would install none of that name: jack2 \
                 1.0-1, which the machine holds, provides it, and an item names a package by \
                 its own name"
            );
        }
    }

    /// An atom that wants a name gone that another package provides
    /// reads nothing there where the machine holds no package its
    /// install added: one removed by hand, and one the plan has come to
    /// name, which is then none of the atom's. While the machine holds
    /// one, the reading fails by each, whichever package pacman named
    /// as the one that provides the name.
    #[test]
    fn an_undo_of_a_provided_name_fails_while_the_machine_holds_a_package_its_install_added() {
        // `pacman -Q` over a root where three packages provide `jack`,
        // and `pacman -Q jack` named the first.
        let listed = "ajack 1.0-1\njack2 1.0-1\nlib-a 2.0-1\nzjack 1.0-1\n";
        let named = || ("ajack".to_owned(), "1.0-1".to_owned());
        let with =
            |with: &[&str]| -> Vec<String> { with.iter().map(|w| (*w).to_owned()).collect() };

        assert!(added_still_held("jack", &with(&["gone-by-hand"]), named(), listed).is_ok());

        let added = with(&["lib-a", "gone-by-hand", "jack2"]);
        let error = added_still_held("jack", &added, named(), listed).expect_err("no forgetting");
        assert_eq!(
            error.to_string(),
            "pacman holds no package named jack to remove, where ajack 1.0-1 provides that \
             name, and still holds what its install added: lib-a, jack2, so name each in an \
             item to keep it, or remove it by hand"
        );

        // A line that is no package and version fails the reading.
        let error = added_still_held("jack", &added, named(), "jack2\n").expect_err("no list");
        assert_eq!(
            error.to_string(),
            "failed to parse a line of pacman's packages: \"jack2\""
        );
    }
}

#[cfg(test)]
mod another_name_tests {
    use super::*;

    fn names(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn fails(package: &str, printed: &[&str], members: &[&str]) -> String {
        another_name(package.to_owned(), names(printed), names(members)).to_string()
    }

    /// What an item of a group reads as, over what pacman 7.0.0 printed
    /// for the group `grp` of `ga`, which depends on `lib`, and `gb`:
    /// the print of the install and `pacman -Sgq -- grp`. It fails by
    /// the group's packages, whether the machine holds none of them or
    /// each, where the print names them still.
    #[test]
    fn an_item_of_a_group_fails_by_the_packages_of_the_group() {
        let by_its_packages = "pacman holds no package named grp: it is a group, of ga, gb, and \
                               an item names a package by its own name, so name each of them";

        assert_eq!(
            fails("grp", &["lib", "ga", "gb"], &["ga", "gb"]),
            by_its_packages
        );
        assert_eq!(fails("grp", &["ga", "gb"], &["ga", "gb"]), by_its_packages);
    }

    /// A name that is no group's fails by what the print named: one a
    /// package of the databases provides, one with a repository before
    /// it, and one that a package provides and that is a group's too,
    /// where pacman's print names the package and none of the group.
    /// Each is as pacman 7.0.0 printed.
    #[test]
    fn a_name_that_is_no_package_s_own_and_no_group_s_fails_by_what_pacman_s_print_names() {
        assert_eq!(
            fails("virt", &["prov"], &[]),
            "pacman holds no package named virt and would install none of that name: its print \
             of the install names prov, and an item names a package by its own name"
        );
        let with_a_repository = fails("scratch/ga", &["lib", "ga"], &[]);
        assert!(
            with_a_repository.contains("named scratch/ga and would install none of that name"),
            "{with_a_repository}"
        );
        assert!(
            with_a_repository.contains("the install names lib, ga, and"),
            "{with_a_repository}"
        );
        let both = fails("dual", &["pv"], &["da", "db"]);
        assert!(both.contains("the install names pv, and"), "{both}");
    }
}

#[cfg(test)]
mod versions_tests {
    use super::*;
    use lusid_operation::operations::pacman::listing;

    /// What `pacman -Q` printed, with pacman 7.0.0 run as a user over a
    /// scratch root whose database holds these four packages, reads as
    /// a version list: each package with its version, an epoch and a
    /// release among it, and a package an AUR helper built as any other.
    #[test]
    fn a_recorded_pacman_list_reads_as_a_version_list_and_a_line_that_is_no_package_and_version_fails_the_reading_by_name()
     {
        let recorded = "acl 2.3.2-1\n\
                        gcc-libs 15.2.1+r22+gc4e96a094636-1\n\
                        paru 2.1.0-1\n\
                        vi 1:070224-6\n";

        let versions = read_versions(recorded).expect("the list reads");

        let held: Vec<(&str, &str)> = versions
            .iter()
            .map(|(package, version)| (package.as_str(), version.as_str()))
            .collect();
        assert_eq!(
            held,
            [
                ("acl", "2.3.2-1"),
                ("gcc-libs", "15.2.1+r22+gc4e96a094636-1"),
                ("paru", "2.1.0-1"),
                ("vi", "1:070224-6"),
            ]
        );

        // Over a database that holds no package that pacman wrote
        // nothing and exited 1, which reads as a list of no package. A
        // failure that says why is one.
        let nothing = listing(Some(1), "", "").expect("a list of no package");
        assert!(read_versions(nothing).expect("it reads").is_empty());
        assert_eq!(listing(Some(0), recorded, ""), Some(recorded));
        assert_eq!(
            listing(Some(1), "", "error: failed to initialize alpm library"),
            None
        );
        assert_eq!(listing(Some(1), recorded, ""), None);
        // A signal ended it: it says nothing of what is installed.
        assert_eq!(listing(None, "", ""), None);
        // Refused memory, it lists the packages it had memory for.
        let no_memory = "alloc failure: could not allocate 40 bytes\n";
        assert_eq!(listing(Some(0), recorded, no_memory), None);

        // A name with no version, a line of three words and pacman's own
        // warning: each fails the reading, by pacman's name and with the
        // line.
        for line in [
            "acl",
            "acl 2.3.2-1 [installed]",
            "warning: database file for 'core' does not exist",
        ] {
            let error =
                read_versions(&format!("vi 1:070224-6\n{line}\n")).expect_err("the reading fails");
            assert_eq!(
                error.to_string(),
                format!(
                    "pacman's list of installed packages could not be read: \
                     failed to parse a line of pacman's packages: {line:?}"
                )
            );
        }
    }
}
