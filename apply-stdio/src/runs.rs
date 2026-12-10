//! The listing of the runs a machine keeps a record of: what the worker
//! writes when it is asked for them, and what `lusid runs <machine> --json`
//! prints. It is no stream: one JSON document, on one line.

use jiff::Timestamp;
use serde::{Deserialize, Serialize, Serializer};

use crate::{RunEnding, RunName, RunStart, to_the_millisecond_always};

/// The runs a machine keeps a record of, newest first.
///
/// On the wire:
///
/// ```json
/// {"runs":[{"run":"20261206-023643-123-apply","began":"2026-12-06T02:36:43.123Z","started":{"run":"20261206-023643-123-apply","kind":"Apply","plan":"plans/web.lusid","selection":[],"change_set":null},"ended":{"at":"2026-12-06T02:36:44.001Z","ending":{"Succeeded":{"had_changes":true}}},"in_flight":false,"unread":null}]}
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Runs {
    /// One for each record, in the order of the names, newest first.
    pub runs: Vec<ListedRun>,
}

/// What a listing says of one run: what three lines of its record hold, the
/// first, the second and the last whole one, each as the stream wrote it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedRun {
    /// The run's name, as its record's file is named. Its last word is
    /// what the run is, whatever of the record reads.
    pub run: RunName,

    /// When the run began: when its record's first line was written.
    /// `None` for a record that holds no whole line, or is `unread`.
    #[serde(serialize_with = "to_the_millisecond_always_or_none")]
    pub began: Option<Timestamp>,

    /// What the run said of itself as it began, the payload of its
    /// record's second line: its kind, its plan file, its selection and
    /// the digest of the change set an apply was held to. `None` for a
    /// record that holds no such line, or is `unread`.
    pub started: Option<RunStart>,

    /// How the run ended, and when. `None` for a run that has not ended:
    /// its record holds no final event. [`in_flight`](Self::in_flight)
    /// then says which of two it is. `None` for a record that is `unread`
    /// too.
    pub ended: Option<Ended>,

    /// Whether the run is in flight: its record holds no final event, and
    /// its worker still holds the record, which a worker does from before
    /// the record has its name until its process ends.
    ///
    /// So a row with no `ended` that is not in flight is a run that did
    /// not end: its worker was killed, its machine went down while it ran,
    /// or it could not write its record to the end. Nothing more will be
    /// written to that record. For a record that is `unread`, this is
    /// whether its worker still holds it.
    pub in_flight: bool,

    /// Why the record does not read as a stream of this worker's version,
    /// where it does not: another version of lusid wrote it, or a line of
    /// it is no event. `None` for a record that reads.
    pub unread: Option<String>,
}

/// How a listed run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    /// When the final event was written.
    #[serde(serialize_with = "to_the_millisecond_always")]
    pub at: Timestamp,

    /// The final event's payload, as the run's stream held it.
    pub ending: RunEnding,
}

/// Write a time as a line of the stream holds one, and `null` for none.
fn to_the_millisecond_always_or_none<S: Serializer>(
    at: &Option<Timestamp>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match at {
        Some(at) => to_the_millisecond_always(at, serializer),
        None => serializer.serialize_none(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_listing_is_written_with_each_time_as_a_line_of_the_stream_holds_one_and_reads_back() {
        let run: RunName = "20261206-023643-000-apply".parse().unwrap();
        let listing = Runs {
            runs: vec![
                ListedRun {
                    run: run.clone(),
                    began: Some("2026-12-06T02:36:43Z".parse().unwrap()),
                    started: Some(RunStart::new(
                        run.clone(),
                        "plans/web.lusid".to_owned(),
                        Vec::new(),
                    )),
                    ended: Some(Ended {
                        at: "2026-12-06T02:36:44.5Z".parse().unwrap(),
                        ending: RunEnding::Succeeded { had_changes: true },
                    }),
                    in_flight: false,
                    unread: None,
                },
                ListedRun {
                    run,
                    began: None,
                    started: None,
                    ended: None,
                    in_flight: true,
                    unread: Some("another version wrote it".to_owned()),
                },
            ],
        };

        let written = serde_json::to_value(&listing).unwrap();

        assert_eq!(
            written,
            json!({ "runs": [
                {
                    "run": "20261206-023643-000-apply",
                    "began": "2026-12-06T02:36:43.000Z",
                    "started": {
                        "run": "20261206-023643-000-apply",
                        "kind": "Apply",
                        "plan": "plans/web.lusid",
                        "selection": [],
                        "change_set": null,
                    },
                    "ended": {
                        "at": "2026-12-06T02:36:44.500Z",
                        "ending": { "Succeeded": { "had_changes": true } },
                    },
                    "in_flight": false,
                    "unread": null,
                },
                {
                    "run": "20261206-023643-000-apply",
                    "began": null,
                    "started": null,
                    "ended": null,
                    "in_flight": true,
                    "unread": "another version wrote it",
                },
            ] })
        );
        let read: Runs = serde_json::from_value(written).unwrap();
        assert_eq!(read, listing);
    }
}
