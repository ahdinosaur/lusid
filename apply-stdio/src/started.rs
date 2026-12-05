//! What a run says of itself as it begins: its name, what it does with the
//! plan, the plan file and the selection. The payload of
//! [`AppUpdate::RunStarted`](crate::AppUpdate::RunStarted).

use std::{fmt, str::FromStr};

use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use lusid_plan::SelectionName;

/// What a run does with its plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum RunKind {
    /// It probes each epoch and makes the changes that are approved.
    Apply,

    /// It probes every atom and changes nothing.
    Preview,

    /// It reads the plan as far as its tree of atoms in epochs, and probes
    /// nothing.
    Parse,
}

impl RunKind {
    /// Every kind.
    pub const ALL: [RunKind; 3] = [RunKind::Apply, RunKind::Preview, RunKind::Parse];

    /// The kind as the last word of a run's name.
    pub fn word(self) -> &'static str {
        match self {
            RunKind::Apply => "apply",
            RunKind::Preview => "preview",
            RunKind::Parse => "parse",
        }
    }
}

/// The name of a run: when it began, in UTC and to the millisecond, then
/// what it is, as `20261206-023643-123-apply`. The record of the run is kept
/// under it on the machine the run was on.
///
/// A name holds digits, lowercase letters and `-`, and no other character,
/// so it is one word on a command line and a file's name as it stands. Two
/// names are in the order of their times, so the names of a machine's runs
/// sort as the runs began.
///
/// The time is the worker's clock's, and is moved on where two runs would
/// share a name: the events of the run say when each was written.
///
/// On the wire it is its text.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RunName {
    // The time first: the derived order is by it, then by the kind.
    at: Timestamp,
    kind: RunKind,
}

/// The form of a name's time, which [`RunName`] writes and reads in UTC.
const TIME_FORM: &str = "%Y%m%d-%H%M%S-%3f";

/// How many characters the time of a name takes: `20261206-023643-123`.
const TIME_LEN: usize = 19;

/// Why a text is no run's name.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error(
    "{text:?} is no run's name: a name is a time and what the run is, as 20261206-023643-123-apply"
)]
pub struct RunNameError {
    /// The text that was read.
    pub text: String,
}

/// `at`, cut to the millisecond and not rounded: the stream holds no finer
/// time, in a run's name or on a line.
pub(crate) fn to_the_millisecond(at: Timestamp) -> Timestamp {
    Timestamp::from_millisecond(at.as_millisecond())
        .expect("a timestamp's milliseconds are those of a timestamp")
}

impl RunName {
    /// The name of a run of `kind` that began at `at`, which is cut to the
    /// millisecond.
    pub fn new(at: Timestamp, kind: RunKind) -> Self {
        Self {
            at: to_the_millisecond(at),
            kind,
        }
    }

    /// The name of a run of `kind` that begins at `now`, where the newest
    /// record kept is `newest`: the time is `now`, or one millisecond past
    /// the newest record's where `now` is not after it. So a run's name
    /// sorts after that of every record kept as it begins, on a clock that
    /// stands still or was set back too.
    pub fn after(newest: Option<&RunName>, now: Timestamp, kind: RunKind) -> Self {
        let name = Self::new(now, kind);
        match newest {
            Some(newest) if name.at <= newest.at => newest.later(kind),
            _ => name,
        }
    }

    /// The name of a run of `kind` one millisecond after this one.
    pub fn later(&self, kind: RunKind) -> Self {
        let at = self
            .at
            .checked_add(SignedDuration::from_millis(1))
            .expect("no run begins at the last millisecond a timestamp holds");
        Self { at, kind }
    }

    /// What the run is.
    pub fn kind(&self) -> RunKind {
        self.kind
    }

    /// The time in the name.
    pub fn at(&self) -> Timestamp {
        self.at
    }
}

impl fmt::Display for RunName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}-{}", self.at.strftime(TIME_FORM), self.kind.word())
    }
}

impl FromStr for RunName {
    type Err = RunNameError;

    /// Reads a name as [`Display`](fmt::Display) writes it, and no other
    /// text: every name has one spelling.
    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let refused = || RunNameError {
            text: text.to_owned(),
        };
        let (time, kind) = text
            .split_at_checked(TIME_LEN)
            .and_then(|(time, rest)| Some((time, rest.strip_prefix('-')?)))
            .ok_or_else(refused)?;
        let kind = RunKind::ALL
            .into_iter()
            .find(|known| known.word() == kind)
            .ok_or_else(refused)?;
        // The time is read with the offset of UTC after it, which a
        // timestamp's form needs and a name leaves out.
        let at = Timestamp::strptime(format!("{TIME_FORM}%z"), format!("{time}+0000"))
            .map_err(|_| refused())?;
        let name = Self { at, kind };
        // A time the form reads loosely, as one with a sign, is not a
        // name's.
        if name.to_string() != text {
            return Err(refused());
        }
        Ok(name)
    }
}

impl TryFrom<String> for RunName {
    type Error = RunNameError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

impl From<RunName> for String {
    fn from(name: RunName) -> Self {
        name.to_string()
    }
}

/// What a run says of itself as it begins, which no later event holds.
///
/// On the wire:
///
/// ```json
/// {"run":"20261206-023643-123-apply","kind":"Apply","plan":"plans/web.lusid","selection":["web/nginx"]}
/// ```
///
/// Make one through [`RunStart::new`], which takes the kind from the name.
/// One whose kind is not its name's does not deserialize
/// ([`RunStartError`]), so no reader holds one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RunStartLine")]
pub struct RunStart {
    /// The run's name, which its record is kept under.
    pub run: RunName,

    /// What the run does with the plan. The name's last word says the
    /// same, and a program that reads the stream need not take the name
    /// apart for it.
    pub kind: RunKind,

    /// The plan file the run was given, by its name: its place in the
    /// project.
    pub plan: String,

    /// The names of the part of the plan the run covers, and none for the
    /// whole plan. An apply held to a change set covers that change set's
    /// selection, and names it here. Where its change set does not read,
    /// it names none, and the run ends as one whose change set was
    /// refused.
    pub selection: Vec<SelectionName>,
}

impl RunStart {
    /// What the run `run` says as it begins, over the plan file `plan`
    /// and the part of it `selection` names.
    pub fn new(run: RunName, plan: String, selection: Vec<SelectionName>) -> Self {
        Self {
            kind: run.kind(),
            run,
            plan,
            selection,
        }
    }
}

/// A [`RunStart`] as a line holds it, before its kind is held to its
/// name.
#[derive(Deserialize)]
struct RunStartLine {
    run: RunName,
    kind: RunKind,
    plan: String,
    selection: Vec<SelectionName>,
}

/// Why what a line says of its run is refused: the kind it gives is not
/// the one its run's name ends in. The worker never writes one, so the
/// line was written by something else, or changed since.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("the run {run} is named as {}, and its line says it is {}", .run.kind().word(), .kind.word())]
pub struct RunStartError {
    /// The run's name.
    pub run: RunName,

    /// The kind the line gave.
    pub kind: RunKind,
}

impl TryFrom<RunStartLine> for RunStart {
    type Error = RunStartError;

    fn try_from(line: RunStartLine) -> Result<Self, Self::Error> {
        let RunStartLine {
            run,
            kind,
            plan,
            selection,
        } = line;
        if run.kind() != kind {
            return Err(RunStartError { run, kind });
        }
        Ok(Self {
            run,
            kind,
            plan,
            selection,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(text: &str) -> Timestamp {
        text.parse().expect("the test's time is one")
    }

    #[test]
    fn a_name_is_its_time_in_utc_to_the_millisecond_then_what_the_run_is() {
        // The time is cut to the millisecond, not rounded.
        let began = at("2026-12-06T02:36:43.1239Z");

        let cases = [
            (RunKind::Apply, "20261206-023643-123-apply"),
            (RunKind::Preview, "20261206-023643-123-preview"),
            (RunKind::Parse, "20261206-023643-123-parse"),
        ];
        for (kind, text) in cases {
            let name = RunName::new(began, kind);

            assert_eq!(name.to_string(), text);
            assert_eq!(name.kind(), kind);
            assert_eq!(name.at(), at("2026-12-06T02:36:43.123Z"));
            // It reads back as it was written, in a line of the stream
            // too.
            assert_eq!(text.parse::<RunName>().unwrap(), name);
            assert_eq!(serde_json::to_string(&name).unwrap(), format!("{text:?}"));
            assert_eq!(
                serde_json::from_str::<RunName>(&format!("{text:?}")).unwrap(),
                name
            );
        }
    }

    #[test]
    fn a_text_that_is_not_spelled_as_a_name_is_refused() {
        for text in [
            "",
            "apply",
            "20261206-023643-123",
            "20261206-023643-123-",
            "20261206-023643-123-check",
            "20261206-023643-123-Apply",
            "20261206-023643-123-apply ",
            "20261206-023643-123-apply/..",
            "../20261206-023643-123-apply",
            // A time with a part left out, too long, or with no such day.
            "20261206-023643-apply",
            "20261206-023643-1234-apply",
            "20261306-023643-123-apply",
            "20261206-253643-123-apply",
            "+0261206-023643-123-apply",
            "2026120é-023643-123-apply",
        ] {
            let refusal = text.parse::<RunName>().unwrap_err();

            assert_eq!(refusal.text, text);
            assert!(
                serde_json::from_str::<RunName>(&format!("{text:?}")).is_err(),
                "{text:?}"
            );
        }
    }

    #[test]
    fn names_sort_as_their_runs_began_whatever_each_run_is() {
        let first = RunName::new(at("2026-12-06T02:36:43.123Z"), RunKind::Preview);
        let second = RunName::new(at("2026-12-06T02:36:43.124Z"), RunKind::Apply);
        let third = RunName::new(at("2027-01-01T00:00:00Z"), RunKind::Parse);

        assert!(first < second && second < third);
        // The texts sort the same way, so a directory's listing does.
        assert!(first.to_string() < second.to_string());
        assert!(second.to_string() < third.to_string());
    }

    #[test]
    fn a_run_s_name_sorts_after_the_newest_record_kept_on_a_clock_that_was_set_back_too() {
        let newest = RunName::new(at("2026-12-06T02:36:43.123Z"), RunKind::Apply);

        // No record is kept, or the clock is past the newest: the name is
        // the clock's.
        let now = at("2026-12-06T02:36:44Z");
        assert_eq!(
            RunName::after(None, now, RunKind::Parse).to_string(),
            "20261206-023644-000-parse"
        );
        assert_eq!(
            RunName::after(Some(&newest), now, RunKind::Parse).to_string(),
            "20261206-023644-000-parse"
        );

        // Two runs in one millisecond, and a clock that was set back: the
        // name is one millisecond past the newest.
        for now in ["2026-12-06T02:36:43.1235Z", "2020-01-01T00:00:00Z"] {
            let name = RunName::after(Some(&newest), at(now), RunKind::Preview);

            assert_eq!(name.to_string(), "20261206-023643-124-preview");
            assert!(name > newest);
        }
    }

    #[test]
    fn what_a_run_says_as_it_begins_holds_the_kind_its_name_ends_in() {
        let run = RunName::new(at("2026-12-06T02:36:43.123Z"), RunKind::Preview);
        let selection = vec!["web/nginx".parse().expect("a path is a name")];

        let start = RunStart::new(run, "plans/web.lusid".to_owned(), selection);

        assert_eq!(start.kind, RunKind::Preview);
        let line = r#"{"run":"20261206-023643-123-preview","kind":"Preview","plan":"plans/web.lusid","selection":["web/nginx"]}"#;
        assert_eq!(serde_json::to_string(&start).unwrap(), line);
        assert_eq!(serde_json::from_str::<RunStart>(line).unwrap(), start);
    }

    #[test]
    fn a_line_whose_kind_is_not_its_run_s_name_s_is_refused() {
        let line = r#"{"run":"20261206-023643-123-preview","kind":"Apply","plan":"plans/web.lusid","selection":[]}"#;

        let refusal = serde_json::from_str::<RunStart>(line).unwrap_err();

        assert!(
            refusal.to_string().starts_with(
                "the run 20261206-023643-123-preview is named as preview, and its line says it is apply"
            ),
            "{refusal}"
        );
    }
}
