//! The stream as a caller inside `lusid` reads it: each event of the
//! worker's stdout is kept for the caller, in order, and the worker's stderr
//! is passed on to `lusid`'s stderr. Nothing is drawn and nothing goes to
//! stdout, which under `lusid mcp` carries the protocol.
//!
//! A line is read through the reader the renderers use, [`StreamReader`],
//! so a stream of a version this `lusid` does not know is refused.
//!
//! This reader approves nothing. It is no front end that answers, so the
//! worker it reads is started without `--answers` and reads no answer: a
//! run that asked would end as one that needs approval, before any
//! operation. An epoch that asks is written a no all the same, so that a
//! worker which did read its stdin would be told no and never yes.
//!
//! A worker in its reading mode may write what is no stream, as the listing
//! of its machine's runs. [`keep`] hands a caller all of it, unread.

use std::future::Future;
use std::pin::Pin;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, BufReader};
use tokio::sync::mpsc::UnboundedSender;

use lusid_apply_stdio::{AckAction, AppUpdate, AskAnswer, StreamReader};

use super::pass_through::{pass_lines, to_the_end};
use super::{TuiError, write_answer};

/// Read a worker's streams to their end: each event of `stdout` onto
/// `events` and each line of `stderr` to `err`, as it arrives. Returns once
/// both streams have ended and `wait` has resolved: with the failure `wait`
/// gave, if any, and else with the reader's refusal of a stream that ended
/// with no final event.
///
/// `events` holds what was read however the run ended, so a caller reads a
/// failed run's final event there, beside the failure returned. A line that
/// is refused, or that cannot be read, ends the run at once, without
/// waiting for the worker.
///
/// Each [`AppUpdate::EpochReady`] is written a no on `stdin`, which a
/// worker started without `--answers` never reads.
pub async fn collect<Stdin, Stdout, Stderr, Wait, WaitError, Err>(
    stdin: Stdin,
    stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
    events: &mut impl Extend<AppUpdate>,
    err: Err,
) -> Result<(), TuiError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
    Err: AsyncWrite + Unpin,
{
    let streams = async {
        let (reader, ()) = tokio::try_join!(collect_events(stdout, stdin, events), async {
            pass_lines(stderr, err).await.map_err(TuiError::PassStderr)
        })?;
        Ok(reader)
    };
    to_the_end(streams, wait).await
}

/// Where [`collect`] puts each event for a caller that reads a run as it
/// goes, and may stop listening before the run has ended: the events are
/// handed on while someone listens, and dropped after. The run is read to
/// its end either way.
pub struct PassedOn(pub UnboundedSender<AppUpdate>);

impl Extend<AppUpdate> for PassedOn {
    fn extend<Events: IntoIterator<Item = AppUpdate>>(&mut self, events: Events) {
        for event in events {
            // A listener that has gone has what it came for.
            let _ = self.0.send(event);
        }
    }
}

/// Read to their end the streams of a worker whose stdout is no stream of
/// events, as the listing of a machine's runs is: all of `stdout` onto
/// `kept`, unread, and each line of `stderr` to `err`, as it arrives.
/// Returns once both have ended and `wait` has resolved, with the failure
/// `wait` gave, if any. What `kept` holds of a worker that failed is not
/// the whole of what it was asked for. A stream that cannot be read or
/// passed on ends the read at once, without waiting for the worker.
///
/// `stdin` is held open to the end and never written.
pub async fn keep<Stdin, Stdout, Stderr, Wait, WaitError, Err>(
    _stdin: Stdin,
    mut stdout: Stdout,
    stderr: Stderr,
    wait: Pin<Box<Wait>>,
    kept: &mut Vec<u8>,
    err: Err,
) -> Result<(), TuiError>
where
    Stdin: AsyncWrite + Unpin,
    Stdout: AsyncRead + Unpin,
    Stderr: AsyncRead + Unpin,
    Wait: Future<Output = Result<(), WaitError>>,
    WaitError: Into<TuiError>,
    Err: AsyncWrite + Unpin,
{
    let streams = async {
        tokio::try_join!(
            async {
                let read = stdout.read_to_end(kept).await;
                read.map(drop).map_err(TuiError::ReadApplyStdout)
            },
            async { pass_lines(stderr, err).await.map_err(TuiError::PassStderr) }
        )
    };
    tokio::pin!(streams);
    let mut wait = wait;

    // unbiased: either order gives the same result. A stream that fails
    // ends the read in both arms, and otherwise each arm goes on to await
    // the other future.
    let waited = tokio::select! {
        read = &mut streams => {
            read?;
            wait.await
        }
        waited = &mut wait => {
            streams.await?;
            waited
        }
    };
    waited.map_err(Into::into)
}

/// Read the worker's stream from `from` to its end, each event onto
/// `events`, and answer each epoch that asks with an abort on `stdin`.
/// Returns the reader, which knows whether the stream ended as it should.
async fn collect_events<From, Stdin>(
    from: From,
    mut stdin: Stdin,
    events: &mut impl Extend<AppUpdate>,
) -> Result<StreamReader, TuiError>
where
    From: AsyncRead + Unpin,
    Stdin: AsyncWrite + Unpin,
{
    let mut from = BufReader::new(from);
    let mut reader = StreamReader::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = from.read_until(b'\n', &mut line).await;
        if read.map_err(TuiError::ReadApplyStdout)? == 0 {
            return Ok(reader);
        }
        let Some(sequenced) = reader.read(&line)? else {
            continue;
        };
        let asked = match &sequenced.event {
            AppUpdate::EpochReady { token, .. } => Some(token.clone()),
            _ => None,
        };
        events.extend([sequenced.event]);
        if let Some(token) = asked {
            let no = AskAnswer {
                token,
                action: AckAction::Abort,
            };
            write_answer(&mut stdin, no).await?;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use lusid_apply_stdio::{
        AbortedAt, AbortedBy, AskToken, EpochSummary, RunEnding, STREAM_VERSION, Sequenced,
    };

    use super::*;
    use crate::test_stream::{succeeded_line, version_line};
    use crate::worker::WorkerFailure;

    /// How long a read may take. Each ends at once, so only one that hangs
    /// meets it.
    const BUDGET: Duration = Duration::from_secs(300);

    fn ended(
        result: Result<(), WorkerFailure>,
    ) -> Pin<Box<impl Future<Output = Result<(), WorkerFailure>>>> {
        Box::pin(async move { result })
    }

    /// `event` as the line of a stream that holds it at `seq`.
    fn line(seq: u64, event: AppUpdate) -> String {
        let at = "2026-12-06T02:36:43Z"
            .parse()
            .expect("the test's time is one");
        serde_json::to_string(&Sequenced { seq, at, event }).expect("encode an event")
    }

    #[tokio::test]
    async fn what_a_worker_wrote_is_kept_whole_and_unread_and_a_failed_worker_fails_the_read() {
        // No stream: a line that no reader of events would take.
        let written = "{\"runs\":[]}\n";
        for (end, code) in [
            (Ok(()), None),
            (Err(WorkerFailure::Exited { code: 5 }), Some(5)),
        ] {
            let mut kept = Vec::new();
            let mut err = Vec::new();

            let read = keep(
                tokio::io::sink(),
                written.as_bytes(),
                &b"a log line\n"[..],
                ended(end),
                &mut kept,
                &mut err,
            );
            let result = tokio::time::timeout(BUDGET, read)
                .await
                .expect("the read ended");

            let failed = match result {
                Ok(()) => None,
                Err(TuiError::Worker(WorkerFailure::Exited { code })) => Some(code),
                Err(other) => panic!("the read failed with {other:?}"),
            };
            assert_eq!(failed, code);
            assert_eq!(kept, written.as_bytes());
            assert_eq!(err, b"a log line\n");
        }
    }

    #[tokio::test]
    async fn a_failed_workers_events_are_kept_for_the_caller_and_its_stderr_passed_on() {
        let stream = format!(
            "{}\n{}\n{}\n",
            version_line(STREAM_VERSION),
            line(1, AppUpdate::ResourcesStart {}),
            succeeded_line(2),
        );
        let mut events = Vec::new();
        let mut asked = Vec::new();
        let mut err = Vec::new();

        let read = collect(
            &mut asked,
            stream.as_bytes(),
            &b"a log line\n"[..],
            ended(Err(WorkerFailure::Exited { code: 1 })),
            &mut events,
            &mut err,
        );
        let result = tokio::time::timeout(BUDGET, read)
            .await
            .expect("the read ended");

        assert!(
            matches!(
                result,
                Err(TuiError::Worker(WorkerFailure::Exited { code: 1 }))
            ),
            "{result:?}"
        );
        assert!(
            matches!(
                events.as_slice(),
                [
                    AppUpdate::StreamVersion { .. },
                    AppUpdate::ResourcesStart {},
                    AppUpdate::RunEnded(RunEnding::Succeeded { had_changes: false }),
                ]
            ),
            "{events:?}"
        );
        assert_eq!(err, b"a log line\n");
        assert_eq!(asked, b"", "no epoch asked, so nothing was answered");
    }

    #[tokio::test]
    async fn an_epoch_that_asks_to_be_applied_is_told_no() {
        let ready = AppUpdate::EpochReady {
            resource_epoch: 0,
            token: AskToken::of([0x5e; AskToken::BYTES]),
            summary: EpochSummary {
                ask: lusid_apply_stdio::EpochAsk::Epoch,
                atoms_total: 1,
                atoms_changed: 1,
                handlers: Vec::new(),
                change_labels: Vec::new(),
                truncated_count: 0,
            },
        };
        let aborted = AppUpdate::RunEnded(RunEnding::Aborted {
            resource_epoch: 0,
            at: AbortedAt::Ask,
            by: AbortedBy::No,
        });
        let stream = format!(
            "{}\n{}\n{}\n",
            version_line(STREAM_VERSION),
            line(1, ready),
            line(2, aborted),
        );
        let mut events = Vec::new();
        let mut asked = Vec::new();

        let read = collect(
            &mut asked,
            stream.as_bytes(),
            tokio::io::empty(),
            ended(Err(WorkerFailure::Exited { code: 130 })),
            &mut events,
            tokio::io::sink(),
        );
        let result = tokio::time::timeout(BUDGET, read)
            .await
            .expect("the read ended");

        assert_eq!(
            String::from_utf8_lossy(&asked),
            "{\"token\":\"5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e\",\"action\":\"abort\"}\n",
            "one answer, to the one epoch that asked"
        );
        assert!(
            matches!(
                result,
                Err(TuiError::Worker(WorkerFailure::Exited { code: 130 }))
            ),
            "{result:?}"
        );
        assert!(
            matches!(
                events.last(),
                Some(AppUpdate::RunEnded(RunEnding::Aborted {
                    resource_epoch: 0,
                    ..
                }))
            ),
            "{events:?}"
        );
    }
}
