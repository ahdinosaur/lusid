//! Lines of a worker's stream written by hand, for the tests that feed a
//! reader of it.

use lusid_apply_stdio::{ChangeSet, STREAM_VERSION};

/// The line that opens a stream of `version`.
pub fn version_line(version: u32) -> String {
    format!(
        r#"{{"seq":0,"at":"2026-12-06T02:36:43Z","event":{{"StreamVersion":{{"version":{version}}}}}}}"#
    )
}

/// The final event of a run that changed nothing, as the second line of a
/// stream.
pub const SUCCEEDED_LINE: &str = r#"{"seq":1,"at":"2026-12-06T02:36:43Z","event":{"RunEnded":{"Succeeded":{"had_changes":false}}}}"#;

/// The final event of [`SUCCEEDED_LINE`], as the line of a stream that
/// carries the number `seq`.
pub fn succeeded_line(seq: u64) -> String {
    SUCCEEDED_LINE.replace(r#""seq":1"#, &format!(r#""seq":{seq}"#))
}

/// A whole stream of the version `lusid` knows, as a worker writes it for
/// a run that changed nothing: the version, then the final event.
pub fn clean_stream() -> String {
    format!("{}\n{SUCCEEDED_LINE}\n", version_line(STREAM_VERSION))
}

/// A whole stream as a worker writes it for a preview that found
/// `change_set`: the version, the change set, then the final event.
pub fn preview_stream(change_set: &ChangeSet) -> String {
    let change_set = serde_json::to_string(change_set).expect("a change set is JSON");
    format!(
        "{}\n\
         {{\"seq\":1,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"ChangeSet\":{change_set}}}}}\n\
         {{\"seq\":2,\"at\":\"2026-12-06T02:36:43Z\",\"event\":{{\"RunEnded\":{{\"Succeeded\":{{\"had_changes\":false}}}}}}}}\n",
        version_line(STREAM_VERSION)
    )
}
