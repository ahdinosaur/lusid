//! The change set an apply is handed: read from the file `--change-set`
//! names, which holds what a `preview --json` wrote on stdout.
//!
//! The file is a worker's stream, so it is read as every stream is, through
//! [`StreamReader`]: one of another version is refused, and so is one that
//! was cut before its final event. The change set is that stream's
//! one `ChangeSet` event, which reads only where its digest is its
//! content's. So a file is refused here, before any machine is reached, or
//! its change set is the one a preview gave, whole.

use std::path::Path;

use thiserror::Error;

use lusid_apply_stdio::{AppUpdate, ChangeSet, StreamError, StreamReader};

/// Why a file holds no change set an apply can take.
#[derive(Debug, Error)]
pub enum ChangeSetFileError {
    /// The file could not be read: it is not there, or not this user's to
    /// read. Name the file a preview wrote.
    #[error("it cannot be read: {0}")]
    Read(#[source] std::io::Error),

    /// The file is no stream this `lusid` reads to its end: it is no
    /// stream at all, is of another version, holds a line that is no
    /// event, such as a change set that was edited, or was cut before its
    /// final event. A fresh `preview --json` writes one that reads.
    #[error(
        "it is no whole stream of a preview: {0}; preview again with --json and hand the \
         apply what that wrote"
    )]
    Stream(#[source] StreamError),

    /// The stream is whole and holds no change set: it is no preview's, or
    /// its preview failed before its last probe. A `preview --json` that
    /// succeeds writes one an apply takes.
    #[error(
        "it holds no change set, which a preview that succeeded writes; preview again \
         with --json and hand the apply what that wrote"
    )]
    NoChangeSet,

    /// The file holds more than one change set, as two previews' streams
    /// written into one file do. Nothing says which was approved. Write
    /// one preview's stream to a file of its own.
    #[error(
        "it holds more than one change set; write one preview's stream to a file of its own \
         and hand the apply that"
    )]
    TwoChangeSets,
}

/// Read the change set out of the file at `path`.
pub async fn read(path: &Path) -> Result<ChangeSet, ChangeSetFileError> {
    let stream = tokio::fs::read(path)
        .await
        .map_err(ChangeSetFileError::Read)?;
    change_set_of(&stream)
}

/// The change set a preview's `stream` holds, where the stream is whole.
fn change_set_of(stream: &[u8]) -> Result<ChangeSet, ChangeSetFileError> {
    let mut reader = StreamReader::new();
    let mut change_set = None;
    for line in stream.split(|byte| *byte == b'\n') {
        // A line after a final event opens another stream, as the second
        // of two previews written into one file. It is read as one, from
        // its version, so that a file of two change sets is refused as
        // that.
        if reader.ending().is_some() && !line.iter().all(u8::is_ascii_whitespace) {
            reader = StreamReader::new();
        }
        let event = reader.read(line).map_err(ChangeSetFileError::Stream)?;
        if let Some(AppUpdate::ChangeSet(read)) = event.map(|sequenced| sequenced.event)
            && change_set.replace(read).is_some()
        {
            return Err(ChangeSetFileError::TwoChangeSets);
        }
    }
    reader.end().map_err(ChangeSetFileError::Stream)?;
    change_set.ok_or(ChangeSetFileError::NoChangeSet)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_stream::{clean_stream, preview_stream};

    #[test]
    fn a_preview_s_stream_gives_the_change_set_it_holds() {
        let written = ChangeSet::new(Vec::new(), Vec::new());

        let read = change_set_of(preview_stream(&written).as_bytes()).unwrap();

        assert_eq!(read.digest(), written.digest());
    }

    #[test]
    fn a_whole_stream_with_no_change_set_is_refused() {
        let refusal = change_set_of(clean_stream().as_bytes()).unwrap_err();

        assert!(
            matches!(refusal, ChangeSetFileError::NoChangeSet),
            "{refusal:?}"
        );
    }

    #[test]
    fn a_preview_s_stream_cut_before_its_final_event_is_refused_though_it_holds_a_change_set() {
        let stream = preview_stream(&ChangeSet::new(Vec::new(), Vec::new()));
        let (cut, _final_event) = stream
            .trim_end()
            .rsplit_once('\n')
            .expect("a stream of three lines");

        let refusal = change_set_of(cut.as_bytes()).unwrap_err();

        assert!(
            matches!(
                refusal,
                ChangeSetFileError::Stream(StreamError::NoFinalEvent)
            ),
            "{refusal:?}"
        );
    }

    #[test]
    fn a_file_of_two_previews_streams_is_refused_since_nothing_says_which_was_approved() {
        let stream = preview_stream(&ChangeSet::new(Vec::new(), Vec::new()));

        let refusal = change_set_of(format!("{stream}{stream}").as_bytes()).unwrap_err();

        assert!(
            matches!(refusal, ChangeSetFileError::TwoChangeSets),
            "{refusal:?}"
        );
    }

    #[test]
    fn a_change_set_edited_after_its_preview_is_refused() {
        let written = ChangeSet::new(Vec::new(), Vec::new());
        // The digest of another content than the one beside it.
        let edited = preview_stream(&written).replacen(
            written.digest(),
            &format!("sha256:{}", "0".repeat(64)),
            1,
        );

        let refusal = change_set_of(edited.as_bytes()).unwrap_err();

        assert!(
            matches!(
                refusal,
                ChangeSetFileError::Stream(StreamError::NotAnEvent(_))
            ),
            "{refusal:?}"
        );
    }
}
