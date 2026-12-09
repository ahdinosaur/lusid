//! What an apply carries in: the handlers the apply before it left owed.
//!
//! A handler is owed from the start of the change that fires it until it
//! has run to a good end, and a run that stops between the two leaves it
//! owed. The worker keeps nothing between runs but the records, so an
//! apply reads what it carries in from one: the newest apply's record
//! that says what that apply carried in
//! ([`AppUpdate::HandlersCarriedIn`]). Such a record holds everything
//! owed on the machine, by this worker's user, so no older one is read.
//! See the crate README, "What an apply carries in".
//!
//! The read is made as the apply begins, under the lock it begins under
//! ([`Record::begin`](crate::record::Record::begin)): no apply begins
//! beside another, so every apply's record is over by then.
//!
//! A preview makes the same read, to show what an apply of its change set
//! would fire, and carries nothing: it writes no line of it. It begins
//! beside an apply in flight, whose record it reads as far as it is
//! written, so its change set may hold less than that apply leaves.
//!
//! No operation is read out of a record. What is carried in names an
//! item, and the handlers that fire are the ones the plan gives that item
//! now.

use std::io::{self, BufRead, BufReader};

use thiserror::Error;
use tracing::{info, warn};

use lusid_apply_stdio::{
    AppUpdate, Carried, CarriedOn, RecordNotRead, RunName, RunStart, Sequenced, StreamError,
    StreamReader, fold_owed,
};
use lusid_plan::PlanPath;
use lusid_secrets::Redactor;

use crate::message::message_for_stream;
use crate::record::Held;

/// A plan item whose handlers are owed on this machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Owed {
    /// The plan file the item is of, by its name.
    pub(crate) plan: String,

    /// The item, by its path in that plan.
    pub(crate) item: PlanPath,

    /// The run that left it owed.
    pub(crate) run: RunName,
}

/// What an apply found as it began, of what the apply before it left.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Before {
    /// Every handler owed on the machine, of whichever plan file.
    pub(crate) owed: Vec<Owed>,

    /// The record that could not be read for it. Nothing is carried in
    /// then.
    pub(crate) not_read: Option<RecordNotRead>,
}

impl Before {
    /// The event that says what the apply carries in, for a run of the
    /// plan file `plan`, and beside it the items of that plan file, which
    /// the core is handed.
    pub(crate) fn carried_into(self, plan: &str) -> (AppUpdate, Vec<Carried>) {
        let Before { owed, not_read } = self;
        let (own, others): (Vec<Owed>, Vec<Owed>) =
            owed.into_iter().partition(|owed| owed.plan == plan);
        let items: Vec<Carried> = own
            .into_iter()
            .map(|Owed { item, run, .. }| Carried { item, run })
            .collect();
        let of_other_plans = others
            .into_iter()
            .map(|Owed { plan, item, run }| CarriedOn { plan, item, run })
            .collect();
        let event = AppUpdate::HandlersCarriedIn {
            items: items.clone(),
            of_other_plans,
            not_read,
        };
        (event, items)
    }
}

/// Why a record was not read for what its run left owed. Each is said of
/// the record, which the line that holds it names.
#[derive(Debug, Error)]
enum Unread {
    /// The record's file cannot be opened, or a read of it failed.
    #[error("it cannot be opened or read: {0}")]
    Io(#[from] io::Error),

    /// The record was written by a worker of another stream version, as
    /// the one before an upgrade.
    #[error("it is of stream version {read}, and this worker reads version {known}")]
    OtherVersion { read: u32, known: u32 },

    /// The record opens with no version, or holds a line that is no
    /// event of this version or is out of its place.
    #[error("it does not read as a stream of this worker's version: {0}")]
    Stream(#[source] StreamError),

    /// The record says what its run carried in, and holds no line that
    /// says what run it is, which every record's second line does.
    #[error("it says what its run carried in, and never what run it is")]
    NoStart,
}

impl From<StreamError> for Unread {
    fn from(refusal: StreamError) -> Self {
        match refusal {
            StreamError::UnknownVersion { read, known } => Unread::OtherVersion { read, known },
            other => Unread::Stream(other),
        }
    }
}

/// What the apply before left owed: read from the newest record among
/// `applies`, each an apply's in `dir`, oldest first, that says what its
/// run carried in. For an apply none of them is in flight. For a preview
/// one may be, and is read as far as it is written.
///
/// - A record that ends before that line is a run that changed nothing, or
///   one told its machine is not booted, and the read goes on to the
///   record before it.
/// - A record that cannot be read, as one of another stream version, ends
///   the read: it is named, and nothing is carried in. Nothing says what
///   it held, and no older record is the newest word.
/// - A record taken away since the listing is no record.
pub(crate) fn left_by_the_apply_before(dir: &Held, applies: &[&RunName]) -> Before {
    for apply in applies.iter().rev() {
        let read = match dir.open_record(apply) {
            Err(source) if source.kind() == io::ErrorKind::NotFound => continue,
            Err(source) => Err(Unread::Io(source)),
            Ok(record) => left_owed(BufReader::new(record)),
        };
        match read {
            Ok(None) => {}
            Ok(Some(owed)) => {
                info!(run = %apply, owed = owed.len(), "read what the apply before left owed");
                return Before {
                    owed,
                    not_read: None,
                };
            }
            Err(why) => {
                warn!(run = %apply, %why, "the record of the apply before cannot be read for what it left owed: this run reads nothing as owed from it");
                return Before {
                    owed: Vec::new(),
                    not_read: Some(RecordNotRead {
                        run: (*apply).clone(),
                        // The run's redactor holds nothing yet: no secret
                        // is read before the run has begun.
                        why: message_for_stream(&why, &Redactor::empty()),
                    }),
                };
            }
        }
    }
    Before::default()
}

/// What the run of `record` leaves owed, and `None` where the record does
/// not say what its run carried in. The record is read a line at a time,
/// so what this holds of it is one line.
///
/// A record's last bytes with no newline after them are a line its worker
/// was killed while writing, and no line.
fn left_owed(mut record: impl BufRead) -> Result<Option<Vec<Owed>>, Unread> {
    let mut reader = StreamReader::new();
    let mut started: Option<RunStart> = None;
    let mut carried: Option<(Vec<Carried>, Vec<CarriedOn>)> = None;
    let mut own: Vec<PlanPath> = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        record.read_until(b'\n', &mut line)?;
        if !line.ends_with(b"\n") {
            break;
        }
        let Some(Sequenced { event, .. }) = reader.read(&line)? else {
            continue;
        };
        fold_owed(&mut own, &event);
        match event {
            AppUpdate::RunStarted(start) => started = Some(start),
            AppUpdate::HandlersCarriedIn {
                items,
                of_other_plans,
                not_read: _,
            } => carried = Some((items, of_other_plans)),
            _ => {}
        }
    }
    let Some((items, of_other_plans)) = carried else {
        return Ok(None);
    };
    let RunStart { run, plan, .. } = started.ok_or(Unread::NoStart)?;
    // An item the run carried in was left by the run it names. Any other
    // came to be owed in this run.
    let left_by = |item: &PlanPath| {
        let carried = items.iter().find(|carried| carried.item == *item);
        carried.map_or_else(|| run.clone(), |carried| carried.run.clone())
    };
    let own = own.into_iter().map(|item| Owed {
        plan: plan.clone(),
        run: left_by(&item),
        item,
    });
    let others = of_other_plans
        .into_iter()
        .map(|CarriedOn { plan, item, run }| Owed { plan, item, run });
    Ok(Some(own.chain(others).collect()))
}

#[cfg(test)]
mod tests {
    use lusid_apply_stdio::{RunEnding, STREAM_VERSION};

    use super::*;

    const BEFORE: &str = "20261206-023643-123-apply";
    const RUN: &str = "20261207-023643-123-apply";

    fn name(text: &str) -> RunName {
        text.parse().expect("a run's name")
    }

    fn path(text: &str) -> PlanPath {
        text.parse().expect("a path")
    }

    fn owed(plan: &str, item: &str, run: &str) -> Owed {
        Owed {
            plan: plan.to_owned(),
            item: path(item),
            run: name(run),
        }
    }

    /// A record of these events, after the version, as a worker writes it.
    fn record_of(version: u32, events: Vec<AppUpdate>) -> Vec<u8> {
        let opening = AppUpdate::StreamVersion { version };
        let mut record = Vec::new();
        for (seq, event) in std::iter::once(opening).chain(events).enumerate() {
            let at = "2026-12-07T02:36:43Z".parse().expect("a time");
            let line = Sequenced::at(seq as u64, at, event);
            record.extend(serde_json::to_vec(&line).expect("a line"));
            record.push(b'\n');
        }
        record
    }

    fn started(plan: &str) -> AppUpdate {
        AppUpdate::RunStarted(RunStart::new(name(RUN), plan.to_owned(), Vec::new()))
    }

    fn carried_in() -> AppUpdate {
        AppUpdate::HandlersCarriedIn {
            items: vec![Carried {
                item: path("web/conf"),
                run: name(BEFORE),
            }],
            of_other_plans: vec![CarriedOn {
                plan: "db.lusid".to_owned(),
                item: path("db"),
                run: name(BEFORE),
            }],
            not_read: None,
        }
    }

    /// What a record leaves owed is what its run carried in and what came
    /// to be owed in it, less what it settled, each with the run that left
    /// it: the run it was carried in from, or this one. What it carried on
    /// for another plan file is left as it was read.
    #[test]
    fn a_record_leaves_owed_what_it_carried_in_and_what_came_to_be_owed_less_what_was_settled() {
        let record = record_of(
            STREAM_VERSION,
            vec![
                started("web.lusid"),
                carried_in(),
                AppUpdate::HandlersOwed {
                    items: vec![path("cache"), path("gone")],
                },
                AppUpdate::HandlersSettled {
                    items: vec![path("gone")],
                },
            ],
        );

        let left = left_owed(&record[..]).expect("the record reads");

        assert_eq!(
            left,
            Some(vec![
                owed("web.lusid", "web/conf", BEFORE),
                owed("web.lusid", "cache", RUN),
                owed("db.lusid", "db", BEFORE),
            ])
        );
    }

    /// A record with no line of what its run carried in says nothing of
    /// what is owed on the machine, whatever it says came to be owed: a run
    /// that ended before the line, or one told its machine is not booted.
    #[test]
    fn a_record_that_does_not_say_what_its_run_carried_in_is_passed_over() {
        let before_the_line = record_of(STREAM_VERSION, vec![started("web.lusid")]);
        let offline = record_of(
            STREAM_VERSION,
            vec![
                started("web.lusid"),
                AppUpdate::HandlersOwed {
                    items: vec![path("cache")],
                },
                AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: true }),
            ],
        );

        for record in [before_the_line, offline, Vec::new()] {
            assert_eq!(left_owed(&record[..]).expect("the record reads"), None);
        }
    }

    /// A killed worker may leave a part of a line as its record's last
    /// bytes. They are no line, and the lines before them are read.
    #[test]
    fn a_line_torn_at_the_end_of_a_record_is_no_line_and_the_rest_is_read() {
        let mut record = record_of(STREAM_VERSION, vec![started("web.lusid"), carried_in()]);
        record.extend(br#"{"seq":3,"at":"2026-12-07T02:36"#);

        let left = left_owed(&record[..]).expect("the record reads");

        assert_eq!(left.map(|left| left.len()), Some(2));
    }

    #[test]
    fn a_record_of_another_stream_version_or_with_a_line_that_is_no_event_is_not_read() {
        let other = record_of(STREAM_VERSION + 1, vec![started("web.lusid"), carried_in()]);
        let refused = left_owed(&other[..]).expect_err("another version is refused");
        assert_eq!(
            refused.to_string(),
            format!(
                "it is of stream version {}, and this worker reads version {STREAM_VERSION}",
                STREAM_VERSION + 1
            )
        );

        let mut damaged = record_of(STREAM_VERSION, vec![started("web.lusid")]);
        damaged.extend(b"not a line\n");
        assert!(matches!(
            left_owed(&damaged[..]),
            Err(Unread::Stream(StreamError::NotAnEvent(_)))
        ));

        let no_start = record_of(STREAM_VERSION, vec![carried_in()]);
        assert!(matches!(left_owed(&no_start[..]), Err(Unread::NoStart)));
    }

    /// The event names the items of the run's own plan file apart from
    /// those of every other, and the core is handed the first alone.
    #[test]
    fn what_is_carried_in_is_split_by_the_plan_file_s_name() {
        let before = Before {
            owed: vec![
                owed("web.lusid", "web/conf", BEFORE),
                owed("db.lusid", "db", BEFORE),
            ],
            not_read: None,
        };

        let (event, handed) = before.carried_into("web.lusid");

        let own = vec![Carried {
            item: path("web/conf"),
            run: name(BEFORE),
        }];
        assert_eq!(handed, own);
        let AppUpdate::HandlersCarriedIn {
            items,
            of_other_plans,
            not_read,
        } = event
        else {
            panic!("the event that says what is carried in");
        };
        assert_eq!(items, own);
        assert_eq!(
            of_other_plans,
            [CarriedOn {
                plan: "db.lusid".to_owned(),
                item: path("db"),
                run: name(BEFORE),
            }]
        );
        assert_eq!(not_read, None);
    }
}
