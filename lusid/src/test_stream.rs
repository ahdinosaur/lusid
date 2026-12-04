//! Lines of a worker's stream written by hand, for the tests that feed a
//! reader of it.

use lusid_apply_stdio::STREAM_VERSION;

/// The line that opens a stream of `version`.
pub fn version_line(version: u32) -> String {
    format!(r#"{{"seq":0,"event":{{"StreamVersion":{{"version":{version}}}}}}}"#)
}

/// The final event of a run that changed nothing, as the second line of a
/// stream.
pub const SUCCEEDED_LINE: &str =
    r#"{"seq":1,"event":{"RunEnded":{"Succeeded":{"had_changes":false}}}}"#;

/// A whole stream of the version `lusid` knows, as a worker writes it for
/// a run that changed nothing: the version, then the final event.
pub fn clean_stream() -> String {
    format!("{}\n{SUCCEEDED_LINE}\n", version_line(STREAM_VERSION))
}
