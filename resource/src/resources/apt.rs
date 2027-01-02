use std::{cmp::Ordering, fmt::Display, process::ExitStatus};

use async_trait::async_trait;
use lusid_causality::{CausalityMeta, CausalityTree};
use lusid_cmd::{Command, CommandError, CommandOutcome};
use lusid_ctx::Context;
use lusid_operation::{
    Operation,
    operations::apt::{AptOperation, REMOVES_NO_MORE, Simulated, cache_build, locked, simulation},
};
use lusid_params::{DeclaredParams, Kind, Param, ParseError, QuotedValue, Shape, StructFields};
use lusid_system::OsKind;
use rimu::{Spanned, Value};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::Mutex;
use tracing::debug;

use crate::{
    AtomKey, ChangeKind, First, Made, Offline, ResourceChangeTrait, ResourceType, Undo, UndoReach,
    versions::{PackageManager, Versions, VersionsError, listed as listed_by},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptParams {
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

/// What an item's `state` says where it is left out.
const PRESENT: &str = "present";

/// The word that asks for a package to be removed.
const ABSENT: &str = "absent";

impl DeclaredParams for AptParams {
    const MEANS: &'static str = "Debian packages, installed with apt.";

    const SHAPES: &'static [Shape] = {
        // A param of each shape and no shape's pick: an item names its
        // packages one way or the other whatever its `state`, and most
        // items leave the word out.
        const STATE: Param = Param::new(
            "state",
            Kind::String,
            "`\"present\"` to have each package installed, which it is where the word is left out. `\"absent\"` to have each removed, with what needs it. Its configuration files stay.",
        );
        &[
            Shape::of(
                &[Param::new(
                    "package",
                    Kind::String,
                    "The package to install, or to remove.",
                )],
                &[STATE],
            ),
            Shape::of(
                &[Param::new(
                    "packages",
                    Kind::StringList,
                    "The packages to install, or to remove, each an atom of its own.",
                )],
                &[STATE],
            ),
        ]
    };

    fn parse_fields(fields: &mut StructFields) -> Result<Self, Spanned<ParseError>> {
        let absent = fields.optional("state", parse_state)?.unwrap_or(false);
        // Untagged dispatch: `packages` (the more specific list form) wins
        // when present; otherwise we read the singular `package` field.
        let packages = if fields.has("packages") {
            fields.required_string_list("packages")?
        } else {
            let package = fields.required_string("package")?;
            return Ok(match absent {
                true => AptParams::Absent {
                    packages: vec![package],
                },
                false => AptParams::Package { package },
            });
        };
        Ok(match absent {
            true => AptParams::Absent { packages },
            false => AptParams::Packages { packages },
        })
    }
}

/// Whether an item's `state` asks for its packages to be gone: one of
/// the two words, and nothing else.
fn parse_state(value: Spanned<Value>) -> Result<bool, Spanned<ParseError>> {
    let (value, span) = value.take();
    match value {
        Value::String(word) if word == PRESENT => Ok(false),
        Value::String(word) if word == ABSENT => Ok(true),
        got => Err(Spanned::new(
            ParseError::InvalidValue {
                reason: "an apt item's `state` is \"present\" or \"absent\"",
                got: QuotedValue::new(got),
            },
            span,
        )),
    }
}

impl Display for AptParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptParams::Package { package } => write!(f, "Apt(package = {package})"),
            AptParams::Packages { packages } => {
                write!(f, "Apt(packages = [{}])", packages.join(", "))
            }
            AptParams::Absent { packages } => {
                write!(
                    f,
                    "Apt(packages = [{}], state = absent)",
                    packages.join(", ")
                )
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AptResource {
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

    /// The package is installed, at the version its machine's lock
    /// holds it at. No item gives it: on a locked machine the worker
    /// tells each atom that wants its package installed what the lock
    /// holds for it, once the atoms of each key agree.
    PresentAt(Held),

    /// Each of `packages` that is installed is at the version the lock
    /// holds it at: the packages of a machine's lock that no item of
    /// the plan names. It installs none of them. No item gives it: the
    /// worker makes it from the lock.
    Held { packages: Vec<Held> },
}

/// A package as a machine's lock holds it: its name, the version the
/// machine is held to, and the architecture, as dpkg writes each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    /// The package's name.
    pub package: String,
    /// The version the lock holds.
    pub version: String,
    /// The architecture, as `amd64` or `all`.
    pub arch: String,
}

impl Held {
    /// The word that names the package at its version to `apt-get
    /// install`: `curl=8.14.1-2`, and `libc6:i386=2.41-12` for a package
    /// of one architecture, which a machine may hold beside the same
    /// package of another.
    pub fn word(&self) -> String {
        let Held {
            package,
            version,
            arch,
        } = self;
        locked::word(package, version, arch)
    }
}

/// A package dpkg holds as installed: its name, its version and its
/// architecture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    /// The package's name.
    pub package: String,
    /// The version that is installed.
    pub version: String,
    /// The architecture, as `amd64` or `all`.
    pub arch: String,
}

/// An installed package that is not at the version its lock holds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Differs {
    /// What the lock holds.
    pub held: Held,
    /// The version dpkg holds as installed.
    pub installed: String,
}

impl Display for Differs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Held {
            package,
            version,
            arch,
        } = &self.held;
        write!(
            f,
            "{package} ({arch}) is installed at {}, and the lock holds {version}",
            self.installed
        )
    }
}

/// What a comparison of the installed packages with a lock found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Compared {
    /// Installed at an earlier version than the lock holds, in the
    /// lock's order: each is a change, to the lock's version.
    pub behind: Vec<Differs>,
    /// Installed at a later version than the lock holds, in the lock's
    /// order. Lusid never takes a package back, so each refuses its run.
    pub ahead: Vec<Differs>,
}

/// Hold `installed`, the packages dpkg holds as installed, against
/// `held`, what a lock holds: a package is looked up by its name and
/// its architecture. One the lock holds that is not installed is in
/// neither list, and so is an installed one the lock does not hold. It
/// reads two lists and nothing else: no index of apt's, so no fetch.
pub fn compared(held: &[Held], installed: &[Installed]) -> Compared {
    let mut compared = Compared::default();
    for held in held {
        let found = installed
            .iter()
            .find(|found| found.package == held.package && found.arch == held.arch);
        let Some(found) = found else { continue };
        let differs = || Differs {
            held: held.clone(),
            installed: found.version.clone(),
        };
        match compare_versions(&found.version, &held.version) {
            Ordering::Less => compared.behind.push(differs()),
            Ordering::Greater => compared.ahead.push(differs()),
            Ordering::Equal => {}
        }
    }
    compared
}

/// Which of two Debian versions is the later, as dpkg orders them.
///
/// Written from `deb-version(7)` of dpkg 1.22.22, "Sorting algorithm".
/// A version is `[epoch:]upstream-version[-debian-revision]`: the epoch
/// is a number, and none is 0; the revision is what follows the last
/// hyphen, and none sorts as 0. The epochs are compared as numbers, then
/// the upstream versions and then the revisions as text
/// ([`compare_text`]).
pub fn compare_versions(one: &str, other: &str) -> Ordering {
    fn parts(version: &str) -> (u64, &str, &str) {
        let (epoch, rest) = match version.split_once(':') {
            Some((epoch, rest)) => (epoch.parse().unwrap_or(0), rest),
            None => (0, version),
        };
        let (upstream, revision) = rest.rsplit_once('-').unwrap_or((rest, ""));
        (epoch, upstream, revision)
    }
    let (one_epoch, one_upstream, one_revision) = parts(one);
    let (other_epoch, other_upstream, other_revision) = parts(other);
    one_epoch
        .cmp(&other_epoch)
        .then_with(|| compare_text(one_upstream, other_upstream))
        .then_with(|| compare_text(one_revision, other_revision))
}

/// Compare two upstream versions, or two revisions. Each is read as
/// runs of non-digits and runs of digits in turn, the first of
/// non-digits, which may be empty. Two runs of non-digits are compared
/// a character at a time: a `~` sorts before everything, the end of
/// the run included, then the end, then the letters, then every other
/// character. Two runs of digits are compared as numbers, and an empty
/// one counts as 0.
fn compare_text(one: &str, other: &str) -> Ordering {
    /// Where a character of a run of non-digits sorts, and `None` for
    /// the run's end.
    fn weight(character: Option<char>) -> u32 {
        match character {
            Some('~') => 0,
            None => 1,
            Some(letter) if letter.is_ascii_alphabetic() => 2 + letter as u32,
            Some(other) => 2 + 256 + other as u32,
        }
    }
    /// `text` cut after its first run of characters that `is_in` holds.
    fn run(text: &str, is_in: impl Fn(char) -> bool) -> (&str, &str) {
        let end = text.find(|character| !is_in(character));
        text.split_at(end.unwrap_or(text.len()))
    }
    let is_digit = |character: char| character.is_ascii_digit();
    let (mut one, mut other) = (one, other);
    while !one.is_empty() || !other.is_empty() {
        let (one_text, one_rest) = run(one, |character| !is_digit(character));
        let (other_text, other_rest) = run(other, |character| !is_digit(character));
        let (mut one_chars, mut other_chars) = (one_text.chars(), other_text.chars());
        loop {
            let (left, right) = (one_chars.next(), other_chars.next());
            if left.is_none() && right.is_none() {
                break;
            }
            let ordering = weight(left).cmp(&weight(right));
            if ordering != Ordering::Equal {
                return ordering;
            }
        }
        let (one_digits, one_rest) = run(one_rest, is_digit);
        let (other_digits, other_rest) = run(other_rest, is_digit);
        // A number of any length: the longer is the greater, once
        // neither opens with a zero.
        let (left, right) = (
            one_digits.trim_start_matches('0'),
            other_digits.trim_start_matches('0'),
        );
        let ordering = left.len().cmp(&right.len()).then_with(|| left.cmp(right));
        if ordering != Ordering::Equal {
            return ordering;
        }
        (one, other) = (one_rest, other_rest);
    }
    Ordering::Equal
}

impl AptResource {
    /// The same atom, taking with its package none of those `kept`
    /// says the machine keeps. Only an atom that wants its package gone
    /// takes any.
    pub fn taking_none_of(mut self, kept: impl Fn(&str) -> bool) -> Self {
        if let AptResource::Absent { with, .. } = &mut self {
            with.retain(|package| !kept(package));
        }
        self
    }

    /// The same atom, held to `held`, what its machine's lock holds for
    /// its package. Only an atom that wants its package installed is
    /// told: one that wants it gone is held to no version.
    pub fn held_to(self, held: Held) -> Self {
        match self {
            AptResource::Present { .. } => AptResource::PresentAt(held),
            other => other,
        }
    }
}

/// What names the atom that holds the packages no item names to their
/// lock, after its aspect.
const HELD_NAME: &str = "packages";

/// The aspect of the atom that holds the packages no item names to
/// their lock.
const HELD_ASPECT: &str = "lock";

impl Display for AptResource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptResource::Present { package } => write!(f, "Apt({package})"),
            AptResource::Absent { package, with } if with.is_empty() => {
                write!(f, "Apt::Absent({package})")
            }
            AptResource::Absent { package, with } => {
                write!(f, "Apt::Absent({package}, with = [{}])", with.join(", "))
            }
            AptResource::PresentAt(held) => write!(f, "Apt({})", held.word()),
            AptResource::Held { packages } => {
                write!(f, "Apt::Held({} package(s) of the lock)", packages.len())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum AptState {
    /// The package is not installed. `adds` are the packages apt says
    /// an install of it would add, the package itself among them, read
    /// for an atom that wants it installed. Empty where apt could not
    /// say, as before its lists hold the package, and for an atom that
    /// wants the package gone.
    NotInstalled { adds: Vec<String> },

    /// The package is installed, read for an atom that wants it so.
    Installed,

    /// The package is installed, read for an atom that wants it gone.
    /// `packages` are those a removal names: the package, then each of
    /// the atom's `with` that nothing left would need. `takes` is every
    /// package apt says that removal would remove: those, and each
    /// package that needs one of them.
    Removable {
        packages: Vec<String>,
        takes: Vec<String>,
    },

    /// Read on a locked machine: `behind` are the atom's packages that
    /// are installed at an earlier version than the lock holds, never
    /// empty.
    Behind { behind: Vec<Differs> },
}

impl Display for AptState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptState::NotInstalled { .. } => write!(f, "Apt::NotInstalled"),
            AptState::Installed | AptState::Removable { .. } => write!(f, "Apt::Installed"),
            AptState::Behind { behind } => {
                write!(f, "Apt::Behind({} package(s))", behind.len())
            }
        }
    }
}

#[derive(Error, Debug)]
pub enum AptStateError {
    #[error(transparent)]
    Command(#[from] CommandError),

    #[error("failed to parse status: {status}")]
    ParseStatus { status: String },

    /// A line of dpkg's list of packages is not a name, a version, an
    /// architecture and a status.
    #[error("failed to parse a line of dpkg's packages: {line:?}")]
    ParseInstalled { line: String },

    /// On a locked machine, a package of the atom's is installed at a
    /// later version than the lock holds. A run is held to its lock as
    /// it begins, so the package came to be ahead since.
    #[error("{}", format_came_ahead(ahead))]
    AheadOfLock { ahead: Vec<Differs> },

    /// A simulated `apt-get` exited with its code for an error, with
    /// apt's words for it in `stderr`: any error apt reports itself, as
    /// a package its lists do not hold. Those words say what to mend.
    #[error("apt's simulation failed: {command}\n{stderr}")]
    SimulationRefused { command: String, stderr: String },

    /// apt refused the simulation of an install, and then `command`,
    /// which only builds its package cache, with the words in `stderr`:
    /// the machine as it stands stops apt, whatever the install names.
    /// Those words say what to mend, as a sources file or a list apt
    /// cannot read, or memory apt was refused. An item of the plan that
    /// mends it goes ahead of the package's item, which requires it.
    #[error(
        "apt refused to simulate an install, and cannot build its package cache: \
         {command}\n{stderr}"
    )]
    CacheNotBuilt { command: String, stderr: String },

    /// A simulated `apt-get`, or the `apt-cache` that builds apt's
    /// cache, gave no answer: a signal ended it, or it exited with a
    /// code that is not apt's, which are 0 and 100. Nothing is read from
    /// what it printed, and `stderr` holds what it wrote there for a
    /// person. The kernel ends a process by a signal where the machine
    /// runs out of memory, and says so in its log: run again once the
    /// machine has memory to spare.
    #[error("apt's `{command}` gave no answer: {status}: {stderr}")]
    SimulationGaveNoAnswer {
        command: String,
        status: ExitStatus,
        stderr: String,
    },
}

/// The message of a run refused as it begins because `ahead` are
/// installed at a later version than the machine's lock holds: each
/// package by its name, that nothing was changed, and the two roads out.
pub fn format_ahead(ahead: &[Differs]) -> String {
    ahead_message(ahead, "so nothing was changed")
}

/// [`format_ahead`], for a probe that finds it once the run has begun:
/// what the run did before this probe stays done. It says nothing of
/// whether the run stopped: an apply ends at a failed probe, and a
/// preview goes on past it.
fn format_came_ahead(ahead: &[Differs]) -> String {
    ahead_message(
        ahead,
        "so nothing was done for it, and what the run did before this probe stays done",
    )
}

fn ahead_message(ahead: &[Differs], what_was_done: &str) -> String {
    debug_assert!(!ahead.is_empty(), "a run is refused for a package ahead");
    let named: Vec<String> = ahead.iter().map(Differs::to_string).collect();
    format!(
        "{} package(s) of this machine are ahead of its lock: {}. Lusid never takes a package \
         back to an earlier version, {what_was_done}. There are two roads out. Write the \
         lock again, so that it holds what the machine has. Or put each package back by hand, to \
         the version the lock holds, and run again",
        ahead.len(),
        named.join("; "),
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AptChange {
    Install {
        package: String,
    },

    /// Remove `packages` by name, and no package's configuration.
    /// `takes` is every package apt said that would remove, as the
    /// probe's simulation read it: what an approval of the change
    /// covers.
    Remove {
        packages: Vec<String>,
        takes: Vec<String>,
    },

    /// Bring each of `packages` to the version its lock holds: each
    /// installed at an earlier one, named at the lock's as
    /// [`Held::word`] writes it.
    Upgrade {
        packages: Vec<String>,
    },

    /// On a locked machine, install `package`, named at the version its
    /// lock holds as [`Held::word`] writes it.
    InstallAt {
        package: String,
    },
}

impl AptChange {
    /// Every package the change removes: those it names and those apt
    /// takes with them. None for an install.
    pub fn takes(&self) -> impl Iterator<Item = &str> {
        let (packages, takes): (&[String], &[String]) = match self {
            AptChange::Install { .. } | AptChange::Upgrade { .. } | AptChange::InstallAt { .. } => {
                (&[], &[])
            }
            AptChange::Remove { packages, takes } => (packages, takes),
        };
        let more = takes.iter().filter(|taken| !packages.contains(taken));
        packages.iter().chain(more).map(String::as_str)
    }
}

impl Display for AptChange {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AptChange::Install { package } | AptChange::InstallAt { package } => {
                write!(f, "Apt::Install({package})")
            }
            AptChange::Remove { packages, takes } => {
                write!(f, "Apt::Remove({}", packages.join(", "))?;
                let more: Vec<&str> = takes
                    .iter()
                    .filter(|taken| !packages.contains(taken))
                    .map(String::as_str)
                    .collect();
                if !more.is_empty() {
                    write!(f, "; apt takes with them: {}", more.join(", "))?;
                }
                write!(f, ")")
            }
            AptChange::Upgrade { packages } => {
                write!(f, "Apt::Upgrade({})", packages.join(", "))
            }
        }
    }
}

impl ResourceChangeTrait for AptChange {
    fn kind(&self) -> ChangeKind {
        match self {
            AptChange::Install { .. } | AptChange::InstallAt { .. } => ChangeKind::Added,
            AptChange::Remove { .. } => ChangeKind::Removed,
            AptChange::Upgrade { .. } => ChangeKind::Modified,
        }
    }
}

/// The packages a removal of `package` names: the package, then each of
/// `with` that is among `unneeded`, the packages its package manager
/// says nothing would need once `package` is gone. So a package lusid's
/// install added that something still needs stays, and so does an
/// unused package lusid did not add.
pub(crate) fn named_by_a_removal(
    package: &str,
    with: &[String],
    unneeded: &[String],
) -> Vec<String> {
    let mut named = vec![package.to_owned()];
    for other in with {
        if unneeded.contains(other) && !named.contains(other) {
            named.push(other.clone());
        }
    }
    named
}

/// Whether dpkg holds `package` as installed.
async fn is_installed(package: &str) -> Result<bool, AptStateError> {
    Command::new("dpkg-query")
        .args(["-W", "-f='${Status}'", package])
        .handle(
            |stdout| {
                let stdout = String::from_utf8_lossy(stdout);
                let status_parts: Vec<_> = stdout.trim_matches('\'').split(" ").collect();
                let Some(status) = status_parts.get(2) else {
                    return Err(AptStateError::ParseStatus {
                        status: stdout.to_string(),
                    });
                };
                match *status {
                    "not-installed" => Ok(false),
                    "unpacked" => Ok(false),
                    "half-installed" => Ok(false),
                    "installed" => Ok(true),
                    "config-files" => Ok(false),
                    _ => Err(AptStateError::ParseStatus {
                        status: stdout.to_string(),
                    }),
                }
            },
            |stderr| {
                let stderr = String::from_utf8_lossy(stderr);
                if stderr.contains("no packages found matching") {
                    Ok(Some(false))
                } else {
                    Ok(None)
                }
            },
        )
        .await?
}

/// What `dpkg-query` is told to write of each package: its name, its
/// version, its architecture and the last word of its status, a line
/// for each, with a tab between.
const INSTALLED_FORMAT: &str = "${Package}\t${Version}\t${Architecture}\t${db:Status-Status}\n";

/// Every package dpkg holds as installed. It reads dpkg's own database
/// and nothing of apt's, so it fetches nothing.
pub async fn installed() -> Result<Vec<Installed>, AptStateError> {
    read_installed(&known().await?)
}

/// What `dpkg-query` writes of every package dpkg knows, a line each,
/// as [`INSTALLED_FORMAT`] has it.
async fn known() -> Result<String, AptStateError> {
    let stdout = Command::new("dpkg-query")
        .args(["-W", "-f", INSTALLED_FORMAT])
        .run()
        .await?;
    Ok(String::from_utf8_lossy(&stdout).into_owned())
}

/// Read what [`known`] has `dpkg-query` write: each package whose status
/// `kept` takes, in dpkg's order. A line that is not the four fields is
/// refused, and so is a package that is kept and has no name, no version
/// or no architecture.
fn read_known(listed: &str, kept: impl Fn(&str) -> bool) -> Result<Vec<Installed>, AptStateError> {
    let mut packages = Vec::new();
    for line in listed.lines() {
        let fields: Vec<&str> = line.split('\t').collect();
        let [package, version, arch, status] = fields[..] else {
            return Err(AptStateError::ParseInstalled {
                line: line.to_owned(),
            });
        };
        if kept(status) {
            if package.is_empty() || version.is_empty() || arch.is_empty() {
                return Err(AptStateError::ParseInstalled {
                    line: line.to_owned(),
                });
            }
            packages.push(Installed {
                package: package.to_owned(),
                version: version.to_owned(),
                arch: arch.to_owned(),
            });
        }
    }
    Ok(packages)
}

/// Read what [`installed`] has `dpkg-query` write. A package dpkg knows
/// and does not hold as installed, as one removed whose configuration
/// stays, is left out.
fn read_installed(listed: &str) -> Result<Vec<Installed>, AptStateError> {
    read_known(listed, |status| status == "installed")
}

/// dpkg's version list: every package dpkg holds at a version and has
/// not removed, with that version, each named with its architecture, as `curl:amd64`, since
/// dpkg holds one name once for each architecture. It is the query a
/// locked machine is held by ([`installed`]), read for more states.
pub(crate) async fn versions() -> Result<Versions, VersionsError> {
    let known = known().await.map_err(VersionsError::Apt)?;
    read_versions(&known)
}

/// Read what [`known`] has `dpkg-query` write as a version list. It
/// holds every package dpkg holds at a version and has not removed, at
/// that version: one that is installed, and one an install or an
/// upgrade left part done, as `unpacked` or `half-configured`. So a
/// package that a failed upgrade left so is in the list at the version
/// dpkg holds for it, and is not read as gone. A package whose configuration
/// alone is left is on the machine no longer, and is left out.
fn read_versions(listed: &str) -> Result<Versions, VersionsError> {
    let not_removed = |status: &str| !matches!(status, "config-files" | "not-installed");
    let packages = read_known(listed, not_removed).map_err(VersionsError::Apt)?;
    let packages = packages.into_iter().map(|installed| {
        let Installed {
            package,
            version,
            arch,
        } = installed;
        (format!("{package}:{arch}"), version)
    });
    listed_by(PackageManager::Apt, packages)
}

/// What a locked machine's atom finds of `held`, its packages: an error
/// where one is ahead of the lock, and else those behind it.
fn behind(held: &[Held], installed: &[Installed]) -> Result<Vec<Differs>, AptStateError> {
    let Compared { behind, ahead } = compared(held, installed);
    match ahead.is_empty() {
        true => Ok(behind),
        false => Err(AptStateError::AheadOfLock { ahead }),
    }
}

/// The code `apt-get` exits with for an error it reports itself:
/// "apt-get returns zero on normal operation, decimal 100 on error"
/// (`apt-get(8)` of apt 3.0.4, "Diagnostics"). `apt-cache` exits so
/// too, in the same words (`apt-cache(8)`).
const APT_ERROR: i32 = 100;

/// Held by the one `apt` atom whose probe is at work, of all the
/// worker has out: [`Apt::state`] takes it first.
///
/// The probes of an epoch start together, and each starts a program
/// for its package: a `dpkg-query`, and a simulated `apt-get` where the
/// package would change, with a build of apt's cache behind one apt
/// refused. A simulation builds apt's package cache in its
/// own memory, since it keeps no cache file ([`simulation`]): one over
/// the lists of a Debian 13 took 92 MB and a second. So a machine that
/// lacks n packages would run n of them at once. One probe at a time,
/// they take the memory of one `apt-get`, which is what the install
/// they come before takes.
///
/// Note(cc): the upgrade item's probe starts its one simulation and its
/// `apt-cache` outside this (`apt_upgrade.rs`), so one more of apt's
/// programs may be at work beside these, and never more, a run having
/// one such atom. Trigger: a second probe that simulates for each
/// package, or a machine that runs out of memory with two.
static PROBING: Mutex<()> = Mutex::const_new(());

/// What a simulated `apt-get` with `args` says it would do, as
/// [`read_simulation`] reads it.
async fn simulate(args: &[&str]) -> Result<Simulated, AptStateError> {
    let mut command = simulation();
    command.args(args);
    let outcome = command.outcome().await?;
    read_simulation(&command.to_string(), &outcome)
}

/// Read what `command`, a simulated `apt-get`, says it would do, from
/// how it ended, and from what it printed where it ran to its end well.
/// No message is read.
///
/// One that exited with apt's own code for an error was refused by
/// apt, whatever the error: the status does not say which. Any other
/// ending is no answer of apt's: a signal, which is how the kernel ends
/// a process where the machine runs out of memory, or a code `apt-get`
/// does not give.
fn read_simulation(command: &str, outcome: &CommandOutcome) -> Result<Simulated, AptStateError> {
    let command = command.to_owned();
    let stderr = String::from_utf8_lossy(&outcome.stderr).into_owned();
    match outcome.status.code() {
        Some(0) => Ok(Simulated::read(&String::from_utf8_lossy(&outcome.stdout))),
        Some(APT_ERROR) => Err(AptStateError::SimulationRefused { command, stderr }),
        _ => Err(AptStateError::SimulationGaveNoAnswer {
            command,
            status: outcome.status,
            stderr,
        }),
    }
}

/// The packages an install adds, read from `simulated`, its simulation.
///
/// An `apt-get` that is not on the machine says nothing and gives none,
/// with no failure of the probe: the install then fails on it by name.
/// Any other ending that is no list of packages fails the probe: a
/// simulation that gave no answer is never read as an install that adds
/// nothing. apt's refusal is not read here, since its code does not say
/// what it refused: [`adds_of`] has apt build its cache for that, and
/// [`adds_where_refused`] reads how that ended.
fn adds(simulated: Result<Simulated, AptStateError>) -> Result<Vec<String>, AptStateError> {
    match simulated {
        Ok(simulated) => Ok(simulated.installs),
        Err(AptStateError::Command(error)) if error.program_not_found() => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

/// The packages an install adds where apt refused its simulation, read
/// from how `command` ended, the build of apt's package cache
/// ([`cache_build`]). No message is read.
///
/// apt's one code covers every error it reports itself, so the refusal
/// alone does not say what apt refused. The build says one thing more:
/// whether apt can read its sources, its lists and dpkg's status, and
/// hold them in memory.
///
/// Where apt builds its cache, the refusal is read as one about the
/// install, as of a package its lists do not hold, which the install's
/// own `apt-get update` may bring. It says nothing and gives none, with
/// no failure of the probe.
///
/// Where apt cannot build its cache, it simulates no install on the
/// machine as it stands, and the probe fails by apt's words
/// ([`AptStateError::CacheNotBuilt`]). apt 3.0.4 and 2.8.4 refused both
/// for a sources file, an `apt.conf.d` file, a list and a dpkg status
/// file that do not parse, for a list file their user may not read, and
/// for memory they were refused under a limit on the address space, in
/// words that differed from one limit to the next. A build that gave no
/// answer fails the probe as a simulation that gave none does.
///
/// The build asks less than a simulation that names no package, which
/// is why it is the tell. apt refused `apt-get -s install` where an
/// installed package's dependency is not met. With `--fix-broken` it
/// still refused where that package is on hold or essential, and where
/// `APT::Default-Release` names a release its lists do not hold yet.
/// Each is a machine whose install goes through after its own update,
/// and apt built its cache on each.
///
/// Note(cc): the build does not tell every refusal that is not about
/// the package. Each of these still reads as an install that adds none:
/// - What stops the simulation and not the build. A preferences file
///   or apt's `extended_states` that does not parse: the install then
///   fails by apt's words. A sources file or a lists directory the
///   worker's user may not read: the install, which is root's, goes
///   through.
/// - Memory apt was refused for the simulation alone. In steps of 4 MB
///   each apt refused the build wherever it refused the simulation. In
///   steps of 64 KB, apt 2.8.4 refused the simulation and built its
///   cache at limits from 84.2 to 84.7 MB, over an Ubuntu 24.04's lists.
///   Memory that came free between the two reads the same.
///
/// Trigger: an install's entry that holds none of a package apt knew.
/// A reading made after the install would mend each, which `AGENTS.md`
/// holds as the `Note(cc)` on an entry's `added`.
///
/// Note(cc): a list apt cannot read fails the probe on two machines
/// whose apply could go through:
/// - A package list that does not parse, which the install's own
///   update would replace once the archive's `Release` file has
///   changed.
/// - A list file the worker's user may not read, which the install
///   reads, being root's. apt writes its lists for every user to read,
///   under a umask of 077 too, so such a file was closed by hand.
///
/// Trigger: a report of either machine.
fn adds_where_refused(command: &str, built: &CommandOutcome) -> Result<Vec<String>, AptStateError> {
    let command = command.to_owned();
    let stderr = String::from_utf8_lossy(&built.stderr).into_owned();
    match built.status.code() {
        Some(0) => Ok(Vec::new()),
        Some(APT_ERROR) => Err(AptStateError::CacheNotBuilt { command, stderr }),
        _ => Err(AptStateError::SimulationGaveNoAnswer {
            command,
            status: built.status,
            stderr,
        }),
    }
}

/// The packages apt says an install of `word` would add, `word` a
/// package's name or a name at a version, as [`adds`] reads them. Where
/// apt refused the simulation, it is asked to build its cache, and
/// [`adds_where_refused`] reads the answer from that.
async fn adds_of(word: &str) -> Result<Vec<String>, AptStateError> {
    let simulated = simulate(&["install", word]).await;
    if let Err(error) = &simulated {
        debug!(%word, %error, "[apt] a simulated install said nothing");
    }
    match simulated {
        Err(AptStateError::SimulationRefused { .. }) => {
            let mut command = cache_build();
            let built = command.outcome().await?;
            adds_where_refused(&command.to_string(), &built)
        }
        simulated => adds(simulated),
    }
}

/// What a locked machine's change lowers to, for `packages`, each named
/// at the version its lock holds: a download, a comparison and an
/// install, each after the one before. The download reads apt's lists
/// again first, which may be older than the lock. No file is installed
/// that the comparison did not hold to the lock
/// (`operation/src/operations/apt/locked.rs`).
fn held_to_the_lock(packages: Vec<String>) -> Vec<CausalityTree<Operation>> {
    vec![
        CausalityTree::Leaf {
            node: Operation::Apt(AptOperation::Download {
                packages: packages.clone(),
            }),
            meta: CausalityMeta::id("download".into()),
        },
        CausalityTree::Leaf {
            node: Operation::Apt(AptOperation::Compare),
            meta: CausalityMeta {
                id: Some("compare".into()),
                requires: vec!["download".into()],
                ..CausalityMeta::default()
            },
        },
        CausalityTree::Leaf {
            node: Operation::Apt(AptOperation::InstallCompared { packages }),
            meta: CausalityMeta::requires(vec!["compare".into()]),
        },
    ]
}

#[derive(Debug, Clone)]
pub struct Apt;

#[async_trait]
impl ResourceType for Apt {
    const ID: &'static str = "apt";
    const SYSTEMS: &'static [OsKind] = &[OsKind::Linux];

    type Params = AptParams;
    type Resource = AptResource;

    fn resources(params: Self::Params) -> Vec<CausalityTree<Self::Resource>> {
        let leaf = |resource| CausalityTree::leaf(CausalityMeta::default(), resource);
        let present = |package| leaf(AptResource::Present { package });
        let absent = |package| {
            let with = Vec::new();
            leaf(AptResource::Absent { package, with })
        };
        match params {
            AptParams::Package { package } => vec![present(package)],
            AptParams::Packages { packages } => packages.into_iter().map(present).collect(),
            AptParams::Absent { packages } => packages.into_iter().map(absent).collect(),
        }
    }

    fn offline(_resource: &Self::Resource) -> Offline {
        Offline::AsLive
    }

    /// An install is of the lock's version, from a file held to the
    /// lock's digest: a locked machine's atom holds what the lock says.
    fn fetch(resource: &Self::Resource) -> crate::Fetch {
        match resource {
            AptResource::Present { .. } | AptResource::PresentAt(_) | AptResource::Held { .. } => {
                crate::Fetch::Pinned
            }
            AptResource::Absent { .. } => crate::Fetch::Nothing,
        }
    }

    fn first(resource: &Self::Resource, state: &Self::State) -> First {
        // Nothing there: the package is not installed.
        let nothing_there = matches!(state, AptState::NotInstalled { .. });
        First::thing(Self::change(resource, state).is_none(), nothing_there)
    }

    /// A package lusid installed is removed, by the atom that wants it
    /// gone, with the packages the entry says its install added beside
    /// it. An entry that holds none, as one written before a set held
    /// them, is of the package alone: the entry says lusid installed
    /// that one, whatever else came with it.
    fn undo(made: &Made<'_>) -> Undo<Self::Resource> {
        // The atom that holds packages to a lock installs none, so its
        // entry never says made.
        if !made.first.made() || made.key.aspect().is_some() {
            return Undo::Wait;
        }
        let package = made.key.name().to_owned();
        let with = made.added.iter().filter(|added| **added != package);
        Undo::Remove(AptResource::Absent {
            with: with.cloned().collect(),
            package,
        })
    }

    /// `apt-get remove` deletes each file the package shipped, and runs the
    /// package's own scripts.
    fn undo_reach() -> UndoReach {
        UndoReach::Beyond
    }

    /// The packages an install of the atom's adds, as its probe read
    /// them.
    fn added(resource: &Self::Resource, state: &Self::State) -> Vec<String> {
        match (resource, state) {
            (
                AptResource::Present { .. } | AptResource::PresentAt(_),
                AptState::NotInstalled { adds },
            ) => adds.clone(),
            _ => Vec::new(),
        }
    }

    /// The package, whether the atom wants it there or gone.
    fn key(resource: &Self::Resource, _path: &impl Display) -> AtomKey {
        match resource {
            AptResource::Present { package }
            | AptResource::Absent { package, .. }
            | AptResource::PresentAt(Held { package, .. }) => AtomKey::new(Self::ID, package),
            AptResource::Held { .. } => AtomKey::new(Self::ID, HELD_NAME).with_aspect(HELD_ASPECT),
        }
    }

    type State = AptState;
    type StateError = AptStateError;

    /// The probe starts `dpkg-query`. It then starts `apt-get`, which
    /// reads apt's sources and lists as they stand, and an earlier item
    /// of the plan may mend what apt refused them for.
    ///
    /// [`AptStateError::CacheNotBuilt`] is the one yes that covers what
    /// no item mends too, as memory apt was refused: apt's code does
    /// not tell them apart. `resource/README.md`, "Adding a new
    /// resource", has what that yes costs.
    fn cannot_probe_yet(error: &Self::StateError) -> bool {
        match error {
            AptStateError::Command(error) => error.program_not_found(),
            AptStateError::CacheNotBuilt { .. } => true,
            _ => false,
        }
    }

    /// Whether dpkg holds the package as installed, and then what apt
    /// says of the change the atom may want, by a simulation, which
    /// writes nothing ([`simulation`]).
    ///
    /// For an atom that wants the package installed and finds it is
    /// not: what an install would add. A simulation apt refused for its
    /// package says nothing, and is no failure of the probe: apt knows
    /// no package its lists do not hold, and the install runs `apt-get
    /// update` first. One that gave no answer fails the probe (`adds`).
    /// So does a refusal on a machine where apt then cannot build its
    /// cache, which writes nothing either ([`cache_build`],
    /// `adds_where_refused`).
    ///
    /// One probe is at work at a time, with the programs it starts
    /// (`PROBING`).
    ///
    /// On a locked machine, for an atom the worker told what the lock
    /// holds: every package dpkg holds as installed, read once, and
    /// held against the lock with no index of apt's read and nothing
    /// fetched ([`compared`]). A package that is not installed has its
    /// install simulated at the lock's version.
    ///
    /// For an atom that wants the package gone and finds it installed:
    /// which of `with` nothing would need, read from a simulated
    /// removal that takes every unused package, and then what the
    /// removal lusid would run takes, read from a simulation of that
    /// command. The first is only read: the removal itself names each
    /// package, and never asks apt to take what is unused.
    async fn state(
        _ctx: &mut Context,
        resource: &Self::Resource,
    ) -> Result<Self::State, Self::StateError> {
        let _at_work = PROBING.lock().await;
        let held = match resource {
            AptResource::Present { .. } | AptResource::Absent { .. } => None,
            AptResource::PresentAt(held) => Some(std::slice::from_ref(held)),
            AptResource::Held { packages } => Some(packages.as_slice()),
        };
        // On a locked machine: what dpkg holds as installed, against
        // what the lock holds for the atom's packages.
        if let Some(held) = held {
            let installed = installed().await?;
            if let AptResource::PresentAt(held) = resource {
                let is_it =
                    |found: &Installed| found.package == held.package && found.arch == held.arch;
                if !installed.iter().any(is_it) {
                    let adds = adds_of(&held.word()).await?;
                    return Ok(AptState::NotInstalled { adds });
                }
            }
            let behind = behind(held, &installed)?;
            return Ok(match behind.is_empty() {
                true => AptState::Installed,
                false => AptState::Behind { behind },
            });
        }
        let (AptResource::Present { package } | AptResource::Absent { package, .. }) = resource
        else {
            unreachable!("a locked machine's atom was read above");
        };
        let installed = is_installed(package).await?;
        match resource {
            AptResource::PresentAt(_) | AptResource::Held { .. } => {
                unreachable!("a locked machine's atom was read above")
            }
            AptResource::Present { .. } if installed => Ok(AptState::Installed),
            AptResource::Present { package } => Ok(AptState::NotInstalled {
                adds: adds_of(package).await?,
            }),
            AptResource::Absent { .. } if !installed => {
                Ok(AptState::NotInstalled { adds: Vec::new() })
            }
            AptResource::Absent { package, with } => {
                let packages = if with.is_empty() {
                    vec![package.clone()]
                } else {
                    let unneeded = simulate(&["--auto-remove", "--no-purge", "remove", package])
                        .await?
                        .removes;
                    named_by_a_removal(package, with, &unneeded)
                };
                let mut args: Vec<&str> = REMOVES_NO_MORE.to_vec();
                args.push("remove");
                args.extend(packages.iter().map(String::as_str));
                let takes = simulate(&args).await?.removes;
                Ok(AptState::Removable { packages, takes })
            }
        }
    }

    type Change = AptChange;
    fn change(resource: &Self::Resource, state: &Self::State) -> Option<Self::Change> {
        match (resource, state) {
            (AptResource::Present { .. }, AptState::Installed) => None,
            (AptResource::Present { package }, AptState::NotInstalled { .. }) => {
                Some(AptChange::Install {
                    package: package.clone(),
                })
            }
            (AptResource::Absent { .. }, AptState::NotInstalled { .. }) => None,
            (AptResource::Absent { .. }, AptState::Removable { packages, takes }) => {
                Some(AptChange::Remove {
                    packages: packages.clone(),
                    takes: takes.clone(),
                })
            }
            (AptResource::PresentAt(_) | AptResource::Held { .. }, AptState::Installed) => None,
            (AptResource::PresentAt(held), AptState::NotInstalled { .. }) => {
                Some(AptChange::InstallAt {
                    package: held.word(),
                })
            }
            (AptResource::PresentAt(_) | AptResource::Held { .. }, AptState::Behind { behind }) => {
                Some(AptChange::Upgrade {
                    packages: behind.iter().map(|differs| differs.held.word()).collect(),
                })
            }
            (AptResource::Present { .. }, AptState::Removable { .. } | AptState::Behind { .. })
            | (AptResource::Absent { .. }, AptState::Installed | AptState::Behind { .. })
            | (AptResource::PresentAt(_), AptState::Removable { .. })
            | (
                AptResource::Held { .. },
                AptState::Removable { .. } | AptState::NotInstalled { .. },
            ) => {
                panic!("Unmatched resource and state")
            }
        }
    }

    fn operations(change: Self::Change) -> Vec<CausalityTree<Operation>> {
        match change {
            AptChange::Install { package } => {
                vec![
                    CausalityTree::Leaf {
                        node: Operation::Apt(AptOperation::Update),
                        meta: CausalityMeta::id("update".into()),
                    },
                    CausalityTree::Leaf {
                        node: Operation::Apt(AptOperation::Install {
                            packages: vec![package],
                        }),
                        meta: CausalityMeta::requires(vec!["update".into()]),
                    },
                ]
            }
            AptChange::InstallAt { package } => held_to_the_lock(vec![package]),
            AptChange::Upgrade { packages } => held_to_the_lock(packages),
            // The command names `packages`, and apt takes the rest of
            // `takes` itself. The operation holds what apt does then to
            // `takes`, which is what was approved.
            AptChange::Remove { packages, takes } => {
                vec![CausalityTree::Leaf {
                    node: Operation::Apt(AptOperation::Remove { packages, takes }),
                    meta: CausalityMeta::default(),
                }]
            }
        }
    }
}

#[cfg(test)]
mod key_tests {
    use super::*;
    use crate::ResourceParams;
    use crate::key::{agreement, written_keys};

    #[test]
    fn an_apt_atom_s_key_is_its_package() {
        let package = AptParams::Package {
            package: "curl".into(),
        };
        assert_eq!(written_keys::<Apt>(package), ["apt:curl"]);

        let packages = AptParams::Packages {
            packages: vec!["curl".into(), "git".into()],
        };
        assert_eq!(written_keys::<Apt>(packages), ["apt:curl", "apt:git"]);
    }

    /// An apt atom is its package and nothing more, so two of one key are
    /// always equal.
    #[test]
    fn two_apt_atoms_of_one_package_always_agree() {
        let one = ResourceParams::Apt(AptParams::Package {
            package: "curl".into(),
        });
        let other = ResourceParams::Apt(AptParams::Packages {
            packages: vec!["git".into(), "curl".into()],
        });
        assert_eq!(agreement(one, other), ["apt:curl agrees"]);
    }
}

#[cfg(test)]
mod unknown_tests {
    use super::*;
    use crate::probe::cannot_probe_yet_without_its_program;

    #[tokio::test]
    async fn an_apt_atom_cannot_be_probed_yet_where_dpkg_query_is_not_there() {
        cannot_probe_yet_without_its_program(|error| Apt::cannot_probe_yet(&error.into())).await;
    }

    /// A machine that stops apt whatever the install names is one an
    /// earlier item may mend. A refusal of one simulation is not, and
    /// nor is a simulation that gave no answer.
    #[test]
    fn an_apt_atom_cannot_be_probed_yet_where_apt_cannot_build_its_cache() {
        let command = cache_build().to_string();
        let stderr = "E: The list of sources could not be read.\n".to_owned();
        let not_built = AptStateError::CacheNotBuilt {
            command: command.clone(),
            stderr: stderr.clone(),
        };
        assert!(Apt::cannot_probe_yet(&not_built));
        let refused = AptStateError::SimulationRefused {
            command: command.clone(),
            stderr: stderr.clone(),
        };
        assert!(!Apt::cannot_probe_yet(&refused));
        let no_answer = AptStateError::SimulationGaveNoAnswer {
            command,
            status: lusid_cmd::exited_with(137),
            stderr,
        };
        assert!(!Apt::cannot_probe_yet(&no_answer));
    }

    #[test]
    fn an_apt_atom_applies_offline_as_on_a_live_machine() {
        let params = AptParams::Package {
            package: "curl".into(),
        };
        assert_eq!(
            crate::key::offline_answers::<Apt>(params),
            [Offline::AsLive]
        );
    }

    #[test]
    fn an_apt_atom_s_fetch_is_pinned_and_one_that_wants_its_package_gone_fetches_nothing() {
        let held = Held {
            package: "curl".into(),
            version: "8.14.1-2".into(),
            arch: "amd64".into(),
        };
        for installs in [
            AptResource::Present {
                package: "curl".into(),
            },
            AptResource::PresentAt(held.clone()),
            AptResource::Held {
                packages: vec![held],
            },
        ] {
            assert_eq!(Apt::fetch(&installs), crate::Fetch::Pinned, "{installs}");
        }
        let gone = AptResource::Absent {
            package: "curl".into(),
            with: Vec::new(),
        };
        assert_eq!(Apt::fetch(&gone), crate::Fetch::Nothing);
    }
}

#[cfg(test)]
mod first_tests {
    use super::*;
    use crate::Did;

    #[test]
    fn an_apt_package_that_is_not_installed_reads_as_made_and_one_installed_as_found() {
        let atom = AptResource::Present {
            package: "curl".into(),
        };
        let first = |state| Apt::first(&atom, &state);
        let not_installed = || AptState::NotInstalled { adds: Vec::new() };
        assert_eq!(first(not_installed()), First::Thing(Did::Made));
        assert_eq!(first(AptState::Installed), First::Thing(Did::Found));

        // An atom that wants the package gone made nothing: it finds the
        // package gone, or changes what was there.
        let gone = AptResource::Absent {
            package: "curl".into(),
            with: Vec::new(),
        };
        let removable = AptState::Removable {
            packages: vec!["curl".into()],
            takes: vec!["curl".into()],
        };
        assert_eq!(
            Apt::first(&gone, &not_installed()),
            First::Thing(Did::Found)
        );
        assert_eq!(Apt::first(&gone, &removable), First::Thing(Did::Changed));
    }
}

#[cfg(test)]
mod word_tests {
    use indexmap::IndexMap;
    use rimu::{SourceId, Span};

    use lusid_params::{ParamsContext, ParseParams};

    use super::*;
    use crate::key::written_keys;

    fn s(value: Value) -> Spanned<Value> {
        Spanned::new(value, Span::new(SourceId::empty(), 0, 0))
    }

    fn item(fields: &[(&str, Value)]) -> Spanned<Value> {
        let mut map: IndexMap<String, Spanned<Value>> = IndexMap::new();
        for (key, value) in fields {
            map.insert((*key).to_owned(), s(value.clone()));
        }
        s(Value::Object(map))
    }

    fn parsed(fields: &[(&str, Value)]) -> Result<AptParams, ParseError> {
        AptParams::parse_params(item(fields), &ParamsContext::new("/project", OsKind::Linux))
            .map_err(Spanned::into_inner)
    }

    fn word(word: &str) -> (&'static str, Value) {
        ("state", Value::String(word.into()))
    }

    fn atoms(params: AptParams) -> Vec<AptResource> {
        let leaves = Apt::resources(params).into_iter();
        leaves
            .map(|tree| match tree {
                CausalityTree::Leaf { node, .. } => node,
                CausalityTree::Branch { .. } => panic!("an apt item gives leaves"),
            })
            .collect()
    }

    /// `state: "absent"` is the word that asks for a package's removal,
    /// for `package` and for each of `packages`. Left out, and as
    /// `"present"`, the item installs. Any other value is refused.
    #[test]
    fn an_apt_item_s_state_is_present_where_it_is_left_out_and_absent_asks_for_each_package_to_be_gone()
     {
        let curl = ("package", Value::String("curl".into()));
        let both = (
            "packages",
            Value::List(vec![
                s(Value::String("curl".into())),
                s(Value::String("git".into())),
            ]),
        );
        let present = |package: &str| AptResource::Present {
            package: package.into(),
        };
        let absent = |package: &str| AptResource::Absent {
            package: package.into(),
            with: Vec::new(),
        };

        for left_out_or_present in [vec![curl.clone()], vec![curl.clone(), word("present")]] {
            let params = parsed(&left_out_or_present).expect("the item parses");
            assert_eq!(atoms(params), [present("curl")]);
        }
        let gone = parsed(&[curl.clone(), word("absent")]).expect("the item parses");
        assert_eq!(gone.to_string(), "Apt(packages = [curl], state = absent)");
        assert_eq!(atoms(gone), [absent("curl")]);
        let gone = parsed(&[both, word("absent")]).expect("the item parses");
        assert_eq!(atoms(gone.clone()), [absent("curl"), absent("git")]);
        // The key is the package's, whichever the item wants.
        assert_eq!(written_keys::<Apt>(gone), ["apt:curl", "apt:git"]);

        for refused in [word("purged"), ("state", Value::Boolean(false))] {
            let error = parsed(&[curl.clone(), refused]).expect_err("refused");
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
    /// package apt said it takes, and no change where the package is not
    /// installed. Its one operation removes the packages it names.
    #[test]
    fn an_apt_item_with_the_word_gives_a_removed_change_where_the_package_is_installed_and_none_where_it_is_not()
     {
        let params = parsed(&[("package", Value::String("app".into())), word("absent")])
            .expect("the item parses");
        let [atom] = &atoms(params)[..] else {
            panic!("one package, one atom");
        };

        let not_installed = AptState::NotInstalled { adds: Vec::new() };
        assert!(Apt::change(atom, &not_installed).is_none());

        let installed = AptState::Removable {
            packages: vec!["app".into()],
            takes: vec!["plugin".into(), "app".into()],
        };
        let change = Apt::change(atom, &installed).expect("a change");
        assert_eq!(change.kind(), ChangeKind::Removed);
        assert_eq!(
            change.to_string(),
            "Apt::Remove(app; apt takes with them: plugin)"
        );
        assert_eq!(change.takes().collect::<Vec<_>>(), ["app", "plugin"]);
        let operations = Apt::operations(change);
        let [CausalityTree::Leaf { node, .. }] = &operations[..] else {
            panic!("a removal is one operation");
        };
        assert_eq!(node.to_string(), "Apt::Remove(packages = [app])");
    }

    /// An atom that wants the package installed still installs it, and
    /// an install takes nothing.
    #[test]
    fn an_apt_atom_that_wants_its_package_installed_installs_it_and_takes_nothing() {
        let atom = AptResource::Present {
            package: "app".into(),
        };
        let state = AptState::NotInstalled {
            adds: vec!["lib-a".into(), "app".into()],
        };
        let change = Apt::change(&atom, &state).expect("a change");
        assert_eq!(change.kind(), ChangeKind::Added);
        assert_eq!(change.takes().count(), 0);
        assert!(Apt::change(&atom, &AptState::Installed).is_none());
    }
}

#[cfg(test)]
mod simulation_tests {
    use lusid_cmd::exited_with;

    use super::*;

    /// A removal names the package and those of the entry's that nothing
    /// would need, in the entry's order: never one something still
    /// needs, and never an unused package the entry does not hold.
    #[test]
    fn a_removal_names_the_package_and_those_its_install_added_that_nothing_left_needs() {
        let with = ["lib-a".to_owned(), "lib-shared".to_owned()];
        let unneeded = ["plugin", "app", "lib-a", "lib-old"].map(str::to_owned);
        assert_eq!(
            named_by_a_removal("app", &with, &unneeded),
            ["app", "lib-a"]
        );
        assert_eq!(named_by_a_removal("app", &with, &[]), ["app"]);
    }

    const COMMAND: &str = "apt-get -s install app";

    /// What a simulated install of `app` prints.
    const INSTALL: &str = "Inst lib-a (1.0 localhost [all])\nInst app (1.0 localhost [all])\n";

    fn outcome(status: ExitStatus, stdout: &str, stderr: &str) -> CommandOutcome {
        CommandOutcome {
            status,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    /// What apt 3.0.4 wrote where it was refused memory, under a limit
    /// on its address space.
    const NO_MEMORY: &str =
        "E: Couldn't make mmap of 25165824 bytes - DynamicMMap (12: Cannot allocate memory)\n";

    /// A simulation that exited well is read for what its install adds.
    /// One that exited with apt's code for an error is apt's refusal,
    /// by its command and its words.
    #[test]
    fn a_simulation_that_ran_to_its_end_adds_what_it_printed_and_one_apt_refused_is_its_refusal() {
        let said = read_simulation(COMMAND, &outcome(exited_with(0), INSTALL, ""));
        assert_eq!(adds(said).expect("it answered"), ["lib-a", "app"]);

        let unknown = "E: Unable to locate package app\n";
        let refused = read_simulation(COMMAND, &outcome(exited_with(100), "", unknown));
        assert!(
            matches!(
                &refused,
                Err(AptStateError::SimulationRefused { command, stderr })
                    if command == COMMAND && stderr == unknown
            ),
            "{refused:?}"
        );
    }

    /// apt refused the simulation of an install, and then built its
    /// cache: the refusal was about the install, as of a package its
    /// lists do not hold. The install adds none, and no probe fails.
    #[test]
    fn a_refused_install_adds_none_where_apt_builds_its_cache() {
        let built = outcome(exited_with(0), "Reading package lists...\n", "");
        let adds = adds_where_refused(&cache_build().to_string(), &built);
        assert_eq!(adds.expect("apt's answer"), Vec::<String>::new());
    }

    /// apt refused the simulation of an install, and then the build of
    /// its cache, as where it is refused memory: the machine as it
    /// stands stops apt. The probe fails by the build's command and
    /// apt's words, and is never read as an install that adds nothing.
    #[test]
    fn a_refused_install_fails_its_probe_where_apt_cannot_build_its_cache() {
        let command = cache_build().to_string();
        let built = outcome(exited_with(100), "", NO_MEMORY);
        let error = adds_where_refused(&command, &built).expect_err("apt built no cache");
        assert!(
            matches!(
                &error,
                AptStateError::CacheNotBuilt { command: failed, stderr }
                    if *failed == command && stderr == NO_MEMORY
            ),
            "{error}"
        );
        let message = error.to_string();
        assert!(message.contains(&command), "{message}");
        assert!(message.contains("Cannot allocate memory"), "{message}");
    }

    /// apt refused the simulation of an install, and the build of its
    /// cache gave no answer, as one that exited with a code that is not
    /// apt's: the probe fails as for a simulation that gave none.
    #[test]
    fn a_refused_install_fails_its_probe_where_the_build_of_apt_s_cache_gave_no_answer() {
        let command = cache_build().to_string();
        for code in [1, 127, 137] {
            let built = outcome(exited_with(code), "", "Killed\n");
            let error = adds_where_refused(&command, &built).expect_err("no answer of apt's");
            assert!(
                matches!(error, AptStateError::SimulationGaveNoAnswer { .. }),
                "{code}: {error}"
            );
            let message = error.to_string();
            assert!(message.contains(&command), "{message}");
            assert!(message.contains("Killed"), "{message}");
        }
    }

    /// A simulation that exited with a code `apt-get` does not give, as
    /// a shell's for a program a signal ended, gave no answer. Its
    /// probe fails, whatever it printed first, by the command and what
    /// it wrote on its stderr.
    #[test]
    fn a_simulation_that_exited_with_a_code_that_is_not_apt_s_fails_its_probe() {
        for code in [1, 127, 137] {
            let cut = read_simulation(COMMAND, &outcome(exited_with(code), INSTALL, "Killed\n"));
            let error = adds(cut).expect_err("no answer of apt's");
            assert!(
                matches!(error, AptStateError::SimulationGaveNoAnswer { .. }),
                "{code}: {error}"
            );
            let message = error.to_string();
            assert!(message.contains(COMMAND), "{message}");
            assert!(message.contains("Killed"), "{message}");
        }
    }

    /// An `apt-get` that is not on the machine adds none, and the
    /// install then fails on it by name. One that is there and could
    /// not be started fails the probe.
    #[test]
    fn an_apt_get_that_is_not_there_adds_none_and_one_that_could_not_be_started_fails_its_probe() {
        let spawn = |kind: std::io::ErrorKind| {
            Err(AptStateError::Command(CommandError::Spawn {
                command: COMMAND.to_owned(),
                error: kind.into(),
            }))
        };
        let not_there = adds(spawn(std::io::ErrorKind::NotFound));
        assert_eq!(not_there.expect("no failure"), Vec::<String>::new());
        let error = adds(spawn(std::io::ErrorKind::OutOfMemory)).expect_err("it was not started");
        assert!(matches!(error, AptStateError::Command(_)), "{error}");
    }
}

#[cfg(test)]
mod undo_tests {
    use super::*;
    use crate::Did;

    fn made(key: &AtomKey, did: Did, added: &[String]) -> Undo<AptResource> {
        Apt::undo(&Made {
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
    fn the_undo_of_a_package_lusid_installed_wants_it_gone_with_what_its_install_added() {
        let key = AtomKey::new("apt", "app");
        let added = ["lib-a", "app", "lib-shared"].map(str::to_owned);
        let Undo::Remove(undo) = made(&key, Did::Made, &added) else {
            panic!("an installed package has an undo");
        };
        assert_eq!(
            undo,
            AptResource::Absent {
                package: "app".into(),
                with: vec!["lib-a".into(), "lib-shared".into()],
            }
        );
        assert_eq!(Apt::key(&undo, &""), key);
        assert_eq!(
            undo.to_string(),
            "Apt::Absent(app, with = [lib-a, lib-shared])"
        );

        let Undo::Remove(alone) = made(&key, Did::Made, &[]) else {
            panic!("an entry that holds no package is of its own package");
        };
        assert_eq!(
            alone,
            AptResource::Absent {
                package: "app".into(),
                with: Vec::new(),
            }
        );
        // What an item's word gives: the two are one atom.
        let worded = Apt::resources(AptParams::Absent {
            packages: vec!["app".into()],
        });
        assert!(matches!(&worded[..], [CausalityTree::Leaf { node, .. }] if *node == alone));

        for did in [Did::Found, Did::Changed] {
            assert_eq!(made(&key, did, &added), Undo::Wait);
        }
    }

    /// The change of the undo removes the packages its probe named and
    /// no other, and holds every package apt said that takes.
    #[test]
    fn the_undo_s_change_removes_the_packages_its_probe_named() {
        let undo = AptResource::Absent {
            package: "app".into(),
            with: vec!["lib-a".into(), "lib-shared".into()],
        };
        let state = AptState::Removable {
            packages: vec!["app".into(), "lib-a".into()],
            takes: vec!["app".into(), "lib-a".into()],
        };
        let change = Apt::change(&undo, &state).expect("a change");
        assert_eq!(change.to_string(), "Apt::Remove(app, lib-a)");
        let operations = Apt::operations(change);
        let [CausalityTree::Leaf { node, .. }] = &operations[..] else {
            panic!("a removal is one operation");
        };
        assert_eq!(node.to_string(), "Apt::Remove(packages = [app, lib-a])");
    }
}

#[cfg(test)]
mod lock_tests {
    use super::*;
    use crate::Did;

    fn held(package: &str, version: &str) -> Held {
        Held {
            package: package.into(),
            version: version.into(),
            arch: "amd64".into(),
        }
    }

    fn installed(package: &str, version: &str) -> Installed {
        Installed {
            package: package.into(),
            version: version.into(),
            arch: "amd64".into(),
        }
    }

    /// The order is dpkg's, by `deb-version(7)`: an epoch first, a `~`
    /// before the end, letters before other characters, and each run of
    /// digits as a number.
    #[test]
    fn two_debian_versions_are_ordered_as_dpkg_orders_them() {
        let later = [
            ("1.0-2", "1.0-1"),
            ("1.10", "1.9"),
            ("1:0.1", "9.9"),
            ("1.0", "1.0~rc1"),
            ("1.0~rc2", "1.0~rc1"),
            ("1.0+b1", "1.0"),
            ("1.0+b1", "1.0a"),
            ("2.41-12", "2.41-9+deb13u1"),
            ("1.0-1", "1.0"),
            ("1.0a", "1.0"),
            ("1.0-1.1", "1.0-1"),
            ("8.14.1-2+deb13u2", "8.14.1-2"),
            ("1.2.3-10", "1.2.3-9"),
        ];
        for (one, other) in later {
            assert_eq!(
                compare_versions(one, other),
                Ordering::Greater,
                "{one} > {other}"
            );
            assert_eq!(
                compare_versions(other, one),
                Ordering::Less,
                "{other} < {one}"
            );
        }
        for (one, other) in [
            ("1.0", "1.0"),
            ("1.0", "0:1.0"),
            ("1.0", "1.0-0"),
            ("1.01", "1.1"),
        ] {
            assert_eq!(
                compare_versions(one, other),
                Ordering::Equal,
                "{one} = {other}"
            );
        }
    }

    /// The comparison is a function of the two lists: a package behind
    /// the lock, one ahead of it, and none for one at the lock's
    /// version, one the lock holds that is not installed, one installed
    /// that the lock does not hold, and one of another architecture.
    #[test]
    fn installed_packages_held_against_a_lock_are_behind_it_ahead_of_it_or_neither() {
        let lock = [
            held("behind", "2.0"),
            held("ahead", "1.0"),
            held("level", "1.0"),
            held("absent", "1.0"),
            held("foreign", "2.0"),
        ];
        let machine = [
            installed("behind", "1.0"),
            installed("ahead", "1.1"),
            installed("level", "1.0"),
            installed("unheld", "9"),
            Installed {
                arch: "i386".into(),
                ..installed("foreign", "1.0")
            },
        ];

        let compared = compared(&lock, &machine);

        let named = |differs: &[Differs]| -> Vec<String> {
            differs.iter().map(Differs::to_string).collect()
        };
        assert_eq!(
            named(&compared.behind),
            ["behind (amd64) is installed at 1.0, and the lock holds 2.0"]
        );
        assert_eq!(
            named(&compared.ahead),
            ["ahead (amd64) is installed at 1.1, and the lock holds 1.0"]
        );
    }

    /// What `dpkg-query` writes reads back as the packages it holds as
    /// installed, and a line that is not the four fields is refused.
    #[test]
    fn dpkg_s_list_reads_as_the_packages_it_holds_as_installed() {
        let listed = "curl\t8.14.1-2\tamd64\tinstalled\n\
                      old\t1.0\tall\tconfig-files\n\
                      tzdata\t2025b-4\tall\tinstalled\n";
        let read = read_installed(listed).expect("the list reads");
        assert_eq!(
            read,
            [
                installed("curl", "8.14.1-2"),
                Installed {
                    arch: "all".into(),
                    ..installed("tzdata", "2025b-4")
                },
            ]
        );
        assert!(matches!(
            read_installed("curl 8.14.1-2\n"),
            Err(AptStateError::ParseInstalled { .. })
        ));
    }

    /// What `dpkg-query` wrote on a Debian 13 machine, cut to four of its
    /// lines, with two more written here: `libc6` of a second
    /// architecture, and a package whose configuration alone is left. It
    /// reads as a version list: each package dpkg holds on the machine,
    /// named with its architecture, with its version. The package whose
    /// configuration is left is no part of it, and the package of two
    /// architectures is there once for each.
    #[test]
    fn a_recorded_dpkg_list_reads_as_a_version_list_and_a_line_that_is_no_package_and_version_fails_the_reading_by_name()
     {
        let recorded = "7zip\t25.01+dfsg-1~deb13u2\tamd64\tinstalled\n\
                        adduser\t3.152\tall\tinstalled\n\
                        libc6\t2.41-12+deb13u5\tamd64\tinstalled\n\
                        libc6\t2.41-12+deb13u5\ti386\tinstalled\n\
                        old\t1.0\tall\tconfig-files\n\
                        tzdata\t2026f-0+deb13u1\tall\tinstalled\n";

        let versions = read_versions(recorded).expect("the list reads");

        let held: Vec<(&str, &str)> = versions
            .iter()
            .map(|(package, version)| (package.as_str(), version.as_str()))
            .collect();
        assert_eq!(
            held,
            [
                ("7zip:amd64", "25.01+dfsg-1~deb13u2"),
                ("adduser:all", "3.152"),
                ("libc6:amd64", "2.41-12+deb13u5"),
                ("libc6:i386", "2.41-12+deb13u5"),
                ("tzdata:all", "2026f-0+deb13u1"),
            ]
        );

        // A line that is not the four fields, and a package held as
        // installed at no version: each fails the reading, by dpkg's
        // name and with the line.
        for line in ["curl 8.14.1-2", "curl\t\tamd64\tinstalled"] {
            let error = read_versions(&format!("adduser\t3.152\tall\tinstalled\n{line}\n"))
                .expect_err("the reading fails");
            assert_eq!(
                error.to_string(),
                format!(
                    "dpkg's list of installed packages could not be read: \
                     failed to parse a line of dpkg's packages: {line:?}"
                )
            );
        }
    }

    /// What `dpkg-query` 1.22.22 wrote over a scratch database that holds
    /// a package in each state dpkg has. A package purged, `not-installed`,
    /// is in that database too, and `dpkg-query` wrote no line of it. The
    /// version list holds each package dpkg has not removed, the ones an
    /// install or an upgrade left part done among them, so such
    /// a package is not read as gone. The lock's
    /// reading holds the one that is installed, as before.
    #[test]
    fn a_version_list_holds_a_package_an_upgrade_left_part_done_and_none_whose_configuration_alone_is_left()
     {
        let recorded = "p-config-files\t2.0\tall\tconfig-files\n\
                        p-half-configured\t2.0\tall\thalf-configured\n\
                        p-half-installed\t2.0\tall\thalf-installed\n\
                        p-installed\t2.0\tall\tinstalled\n\
                        p-triggers-awaited\t2.0\tall\ttriggers-awaited\n\
                        p-triggers-pending\t2.0\tall\ttriggers-pending\n\
                        p-unpacked\t2.0\tall\tunpacked\n";

        let versions = read_versions(recorded).expect("the list reads");

        let held: Vec<&str> = versions.keys().map(String::as_str).collect();
        assert_eq!(
            held,
            [
                "p-half-configured:all",
                "p-half-installed:all",
                "p-installed:all",
                "p-triggers-awaited:all",
                "p-triggers-pending:all",
                "p-unpacked:all",
            ]
        );
        // `dpkg-query` writes no line of a purged package. A line of one
        // would hold no version, and would be no line of a version list.
        let purged = "p-not-installed\t\tall\tnot-installed\n";
        assert!(read_versions(purged).expect("it reads").is_empty());

        let locked = read_installed(recorded).expect("the list reads");
        assert_eq!(
            locked,
            [Installed {
                arch: "all".into(),
                ..installed("p-installed", "2.0")
            }]
        );
    }

    /// An atom told what the lock holds keeps its package's key, and the
    /// atom of the packages no item names has a key of its own, which no
    /// package's name can be.
    #[test]
    fn a_locked_machine_s_apt_atoms_have_their_package_s_key_and_the_lock_s_own() {
        let told = AptResource::Present {
            package: "curl".into(),
        }
        .held_to(held("curl", "8.14.1-2"));
        assert_eq!(told, AptResource::PresentAt(held("curl", "8.14.1-2")));
        assert_eq!(Apt::key(&told, &"").to_string(), "apt:curl");
        assert_eq!(told.to_string(), "Apt(curl:amd64=8.14.1-2)");

        let gone = AptResource::Absent {
            package: "curl".into(),
            with: Vec::new(),
        };
        assert_eq!(gone.clone().held_to(held("curl", "8.14.1-2")), gone);

        let lock_s = AptResource::Held {
            packages: vec![held("libc6", "2.41-12")],
        };
        assert_eq!(Apt::key(&lock_s, &"").to_string(), "apt.lock:packages");
    }

    /// A package behind the lock gives a change to the lock's version,
    /// and one at it gives none.
    /// One that is not installed is installed at the lock's version, and
    /// its entry holds what the install adds.
    #[test]
    fn a_package_behind_its_lock_changes_to_the_lock_s_version_and_one_at_it_does_not() {
        let all = Held {
            arch: "all".into(),
            ..held("tzdata", "2025b-4")
        };
        let atom = AptResource::PresentAt(all.clone());
        assert!(Apt::change(&atom, &AptState::Installed).is_none());

        let behind = AptState::Behind {
            behind: vec![Differs {
                held: all.clone(),
                installed: "2025a-1".into(),
            }],
        };
        let change = Apt::change(&atom, &behind).expect("a change");
        assert_eq!(change.kind(), ChangeKind::Modified);
        assert_eq!(change.to_string(), "Apt::Upgrade(tzdata=2025b-4)");
        assert_eq!(change.takes().count(), 0);
        assert_eq!(Apt::first(&atom, &behind), First::Thing(Did::Changed));

        let not_installed = AptState::NotInstalled {
            adds: vec!["tzdata".into(), "tzdata-legacy".into()],
        };
        let install = Apt::change(&atom, &not_installed).expect("a change");
        assert_eq!(install.kind(), ChangeKind::Added);
        assert_eq!(install.to_string(), "Apt::Install(tzdata=2025b-4)");
        assert_eq!(Apt::first(&atom, &not_installed), First::Thing(Did::Made));
        assert_eq!(
            Apt::added(&atom, &not_installed),
            ["tzdata", "tzdata-legacy"]
        );
    }

    /// A locked machine's change, an install and an upgrade alike,
    /// lowers to three operations: a download, then a comparison, then
    /// an install, each requiring the one before. No operation of a
    /// machine that floats is among them, so nothing is installed by
    /// apt's own fetch.
    #[test]
    fn a_locked_change_lowers_to_a_download_a_comparison_and_an_install_in_that_order() {
        let install = AptChange::InstallAt {
            package: "tzdata=2025b-4".into(),
        };
        let upgrade = AptChange::Upgrade {
            packages: vec!["tzdata=2025b-4".into()],
        };
        for change in [install, upgrade] {
            let lowered: Vec<(String, Option<String>, Vec<String>)> = Apt::operations(change)
                .into_iter()
                .map(|tree| match tree {
                    CausalityTree::Leaf { node, meta } => {
                        (node.to_string(), meta.id, meta.requires)
                    }
                    CausalityTree::Branch { .. } => panic!("an apt change gives leaves"),
                })
                .collect();
            let id = |id: &str| Some(id.to_owned());
            assert_eq!(
                lowered,
                [
                    (
                        "Apt::Download(packages = [tzdata=2025b-4])".to_owned(),
                        id("download"),
                        vec![]
                    ),
                    (
                        "Apt::Compare".to_owned(),
                        id("compare"),
                        vec!["download".to_owned()]
                    ),
                    (
                        "Apt::InstallCompared(packages = [tzdata=2025b-4])".to_owned(),
                        None,
                        vec!["compare".to_owned()]
                    ),
                ]
            );
        }

        // A machine that floats installs by apt's own fetch.
        let floats = AptChange::Install {
            package: "tzdata".into(),
        };
        let lowered: Vec<String> = crate::key::leaves(Apt::operations(floats))
            .iter()
            .map(Operation::to_string)
            .collect();
        assert_eq!(
            lowered,
            ["Apt::Update", "Apt::Install(packages = [tzdata])"]
        );
    }

    /// The atom of the packages no item names changes those behind the
    /// lock, each to the lock's version, and nothing where none is. It
    /// never reads as made, so no removal comes of it.
    #[test]
    fn the_lock_s_own_atom_changes_each_package_behind_it_and_is_never_made() {
        let atom = AptResource::Held {
            packages: vec![held("libc6", "2.41-12"), held("zlib1g", "1.3")],
        };
        assert!(Apt::change(&atom, &AptState::Installed).is_none());
        assert_eq!(
            Apt::first(&atom, &AptState::Installed),
            First::Thing(Did::Found)
        );

        let behind = AptState::Behind {
            behind: vec![Differs {
                held: held("libc6", "2.41-12"),
                installed: "2.41-9".into(),
            }],
        };
        let change = Apt::change(&atom, &behind).expect("a change");
        assert_eq!(change.to_string(), "Apt::Upgrade(libc6:amd64=2.41-12)");
        assert_eq!(Apt::first(&atom, &behind), First::Thing(Did::Changed));
        assert!(Apt::added(&atom, &behind).is_empty());

        let key = Apt::key(&atom, &"");
        let undo = Apt::undo(&Made {
            key: &key,
            sudo: false,
            first: First::Thing(Did::Made),
            wrote: None,
            key_file: None,
            added: &[],
        });
        assert_eq!(undo, Undo::Wait);
    }

    /// The refusal names each package ahead of the lock, and both roads
    /// out.
    #[test]
    fn the_refusal_of_a_package_ahead_of_its_lock_names_it_and_both_roads_out() {
        let message = format_ahead(&[Differs {
            held: held("curl", "8.14.1-2"),
            installed: "8.15.0-1".into(),
        }]);
        assert!(
            message.contains("curl (amd64) is installed at 8.15.0-1, and the lock holds 8.14.1-2"),
            "{message}"
        );
        assert!(message.contains("Write the lock again"), "{message}");
        assert!(
            message.contains("put each package back by hand"),
            "{message}"
        );
        assert!(message.contains("so nothing was changed"), "{message}");

        // A probe that finds it later never says that nothing was changed.
        let ahead = vec![Differs {
            held: held("curl", "8.14.1-2"),
            installed: "8.15.0-1".into(),
        }];
        let later = AptStateError::AheadOfLock { ahead }.to_string();
        assert!(!later.contains("nothing was changed"), "{later}");
        assert!(later.contains("before this probe stays done"), "{later}");
        assert!(later.contains("curl (amd64)"), "{later}");
    }
}
