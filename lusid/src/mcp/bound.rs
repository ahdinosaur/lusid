//! The bound on what a tool returns, and how a result says it was cut.
//!
//! A tool's result is an object with one list and a `cut` beside it. The
//! list is cut at a whole item to fit [`MAX_LIST_BYTES`], and `cut` is
//! `null` for a whole list or says how many of how many items the list
//! holds. Every tool of the server bounds its list through [`fit`].
//!
//! A tool whose item holds a text of any length cuts the text first,
//! through [`shorten`], so that no item is over the list's bound by itself.
//!
//! A tool whose list is read from a cursor holds each item under the
//! list's bound, so that no item keeps the cursor from moving on: an event
//! to [`MAX_ITEM_BYTES`], since how its run ended stands beside the list,
//! and a row of a machine's runs by cutting each of its texts.
//!
//! A tool error is one text and no list. It is cut to [`MAX_ERROR_BYTES`]
//! through [`shorten_error`], which keeps its first and its last.

use serde::Serialize;
use serde_json::Value;

/// The most bytes of JSON a tool returns as its list.
///
/// A result holds the list twice, as text and as structured content
/// (`rmcp` 3.12.1, `src/model.rs`, `CallToolResult::structured`), and the
/// narrowest limit we know a client to put on a tool's output is Claude
/// Code's default of 25,000 tokens (<https://code.claude.com/docs/en/mcp>,
/// as it read on 2026-12-04). Two copies of 24 KiB come under that at two
/// bytes to a token, which is an assumption and no measurement.
///
/// Each tool's description states the number, and so does
/// `docs/reference/cli.md`, "A bounded result".
pub const MAX_LIST_BYTES: usize = 24 * 1024;

/// The most bytes of JSON one text of an item takes, where the text can be
/// of any length, as a file's diff can. An item of one such text is then
/// about a sixth of [`MAX_LIST_BYTES`], so a list of them is never cut to
/// nothing.
///
/// The preview tool's description states the number, and so does
/// `docs/reference/cli.md`, "A bounded result".
pub const MAX_TEXT_BYTES: usize = 4 * 1024;

/// The most bytes of JSON one item takes of a list that is read from a
/// cursor, and the most a list takes that stands beside such a list, as the
/// differences of a run that stopped stand beside its events.
///
/// A third of [`MAX_LIST_BYTES`]. What stands beside the events of a run
/// is then its differences and what it leaves owed, at most this
/// together, a message of
/// [`MAX_TEXT_BYTES`], and a few hundred bytes of words of a fixed
/// length: under 13 KiB. So the list always has room for one item, and a
/// cursor always moves on.
///
/// The events tool's description states the number, and so does
/// `docs/reference/cli.md`, "A bounded result".
pub const MAX_ITEM_BYTES: usize = MAX_LIST_BYTES / 3;

/// The most bytes of JSON the output tool returns of one chunk of an
/// operation's output, which is a line, or 8 KiB of one with no line end.
///
/// Half of [`MAX_LIST_BYTES`], so a list always has room for one chunk,
/// and a cursor always moves on. A chunk of plain text is under it. One
/// that is cut is mostly bytes JSON escapes, which take up to six bytes
/// each there, bytes that are no UTF-8, which are three bytes each as
/// U+FFFD, or a short secret the stream replaced, whose placeholder is
/// longer than it.
///
/// The output tool's description states the number, and so does
/// `docs/reference/cli.md`, "A bounded result".
pub const MAX_CHUNK_BYTES: usize = MAX_LIST_BYTES / 2;

/// The most bytes of a run's record that one call of the events tool, or
/// of the output tool, has the worker write as the window it makes entries
/// of: the bound of a part (`lusid_apply::Read::Show`, `within`). A part
/// holds one line more where
/// the window's first line is longer, the version, each line that says how
/// the run ended and the record's last line.
///
/// Four times [`MAX_LIST_BYTES`], 96 KiB. A line is longer than its
/// entry, which holds no tree and cuts each long text: the lines of an
/// apply of 1,000 directories were 1.8 times their entries, as measured
/// on 2026-12-09, and a tree's line is many times its entry. So a window
/// of the list's own length returns lists that are part empty, and a
/// longer one moves lines that no entry of the result stands for: read to
/// its end at this length, that record was moved 2.5 times. An operation's
/// output is many lines and one entry, so a long one is read over several
/// results, each of this many bytes of it.
///
/// Note(cc): one window for a call, whatever its lines hold. Trigger: an
/// agent that reads a long output over more results than it has use for,
/// which is the case for a call that reads a second window where its list
/// is not full.
///
/// `docs/reference/cli.md`, "A bounded result", states the number.
pub const MAX_READ_BYTES: u64 = 4 * MAX_LIST_BYTES as u64;

/// The most bytes of JSON a tool error's text takes, the words that say it
/// was cut among them. What a change's text takes, [`MAX_TEXT_BYTES`]: an
/// error is read by an agent that acts on it next, and the 24 KiB of a
/// list is for a result it asked for.
///
/// Every tool's description states the number, and so does
/// `docs/reference/cli.md`, "A bounded result".
pub const MAX_ERROR_BYTES: usize = MAX_TEXT_BYTES;

/// The most bytes of JSON an error that was cut keeps of its end. An error
/// ends with what its reader acts on: how the worker exited, the last of a
/// command's stderr, or a tool's own closing sentence, as "No run was
/// started.".
const ERROR_LAST_BYTES: usize = 1024;

/// The room kept for the words between the two parts of an error that was
/// cut. They are under a hundred bytes of JSON with both numbers at their
/// longest, which a test here holds.
const ERROR_NOTE_BYTES: usize = 128;

/// What a result says of a list that was cut to fit the bound.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Cut {
    /// How many items the list holds, counted from the first.
    pub returned: usize,

    /// How many items there are.
    pub total: usize,
}

/// The items from the first, as many as make a JSON array of at most
/// `max_bytes`, and the cut where that is not all of them.
///
/// The cut falls at a whole item, so an item that is over the bound by
/// itself is left out with every item after it. The array left may then be
/// empty, which is two bytes whatever the bound.
pub fn fit<T: Serialize>(
    items: &[T],
    max_bytes: usize,
) -> Result<(Vec<Value>, Option<Cut>), serde_json::Error> {
    let mut fitted = Vec::new();
    // The two brackets of the array.
    let mut bytes = 2;
    for item in items {
        let value = serde_json::to_value(item)?;
        let comma = usize::from(!fitted.is_empty());
        bytes += comma + value.to_string().len();
        if bytes > max_bytes {
            let cut = Cut {
                returned: fitted.len(),
                total: items.len(),
            };
            return Ok((fitted, Some(cut)));
        }
        fitted.push(value);
    }
    Ok((fitted, None))
}

/// `text` from its first character, as much as makes a JSON string of at
/// most `max_bytes` between its quotes, and the whole text's length in
/// bytes where that is not all of it.
///
/// The bound is on the JSON and not on the text, since a character JSON
/// escapes, a newline or a quote, takes more bytes there than in the text.
/// The cut falls between two characters.
pub fn shorten(text: &str, max_bytes: usize) -> (String, Option<usize>) {
    let mut bytes = 0;
    for (at, character) in text.char_indices() {
        bytes += json_bytes(character);
        if bytes > max_bytes {
            return (text[..at].to_owned(), Some(text.len()));
        }
    }
    (text.to_owned(), None)
}

/// `text` to its last character, as much as makes a JSON string of at most
/// `max_bytes` between its quotes. The cut falls between two characters.
fn last_of(text: &str, max_bytes: usize) -> &str {
    let mut bytes = 0;
    for (at, character) in text.char_indices().rev() {
        bytes += json_bytes(character);
        if bytes > max_bytes {
            return &text[at + character.len_utf8()..];
        }
    }
    text
}

/// An error's `text` as a tool returns it: whole where it makes a JSON
/// string of at most [`MAX_ERROR_BYTES`] between its quotes, and else its
/// first and its last, with a line between them that says how many of how
/// many bytes of the text were left out there. What is returned is within
/// the bound too.
///
/// The cut is in the middle, since both ends of an error are read: it
/// opens with what failed, and [`ERROR_LAST_BYTES`] says what it ends with.
pub fn shorten_error(text: &str) -> String {
    let (_, Some(whole)) = shorten(text, MAX_ERROR_BYTES) else {
        return text.to_owned();
    };
    let first_bytes = MAX_ERROR_BYTES - ERROR_NOTE_BYTES - ERROR_LAST_BYTES;
    let (first, _) = shorten(text, first_bytes);
    // The two parts share no character: together they are under the bound,
    // and the whole text is over it.
    let last = last_of(text, ERROR_LAST_BYTES);
    let left_out = whole - first.len() - last.len();
    format!(
        "{first}\n[cut: {left_out} of the {whole} bytes of this error were left out here]\n{last}"
    )
}

/// How many bytes `character` takes inside a JSON string, as `serde_json`
/// writes it.
fn json_bytes(character: char) -> usize {
    let quoted = Value::String(character.to_string()).to_string();
    // The two quotes around it.
    quoted.len() - 2
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    /// The length of `items` as a JSON array.
    fn array_bytes(items: &[&str]) -> usize {
        serde_json::to_string(items).expect("encode").len()
    }

    #[test]
    fn a_list_within_the_bound_is_whole_and_has_no_cut() {
        let items = ["one", "two", "three"];

        let (fitted, cut) = fit(&items, array_bytes(&items)).expect("fit");

        assert_eq!(fitted, [json!("one"), json!("two"), json!("three")]);
        assert_eq!(cut, None);
    }

    #[test]
    fn a_list_one_byte_over_the_bound_is_cut_at_a_whole_item_and_says_how_many() {
        let items = ["one", "two", "three"];

        let (fitted, cut) = fit(&items, array_bytes(&items) - 1).expect("fit");

        assert_eq!(fitted, [json!("one"), json!("two")]);
        assert_eq!(
            cut,
            Some(Cut {
                returned: 2,
                total: 3
            })
        );
    }

    #[test]
    fn what_is_returned_is_within_the_bound_whatever_the_bound() {
        let items = ["one", "two", "three"];

        for max_bytes in 0..=array_bytes(&items) {
            let (fitted, cut) = fit(&items, max_bytes).expect("fit");

            let bytes = serde_json::to_string(&fitted).expect("encode").len();
            assert!(
                bytes <= max_bytes.max(2),
                "{bytes} bytes for a bound of {max_bytes}"
            );
            assert_eq!(cut.is_none(), fitted.len() == items.len());
        }
    }

    #[test]
    fn an_item_over_the_bound_by_itself_is_left_out_with_those_after_it() {
        let items = ["a long first item", "b"];

        let (fitted, cut) = fit(&items, 8).expect("fit");

        assert_eq!(fitted, Vec::<Value>::new());
        assert_eq!(
            cut,
            Some(Cut {
                returned: 0,
                total: 2
            })
        );
    }

    /// The length of `text` as JSON, between its quotes.
    fn string_bytes(text: &str) -> usize {
        serde_json::to_string(text).expect("encode").len() - 2
    }

    #[test]
    fn a_text_within_the_bound_is_whole_and_says_nothing_of_a_cut() {
        assert_eq!(shorten("héllo", 6), ("héllo".to_owned(), None));
        assert_eq!(shorten("", 0), (String::new(), None));
    }

    #[test]
    fn a_text_over_the_bound_is_cut_between_characters_and_says_its_whole_length() {
        // `é` is two bytes, so a bound of two falls inside it, and the cut
        // falls before it.
        assert_eq!(shorten("héllo", 5), ("héll".to_owned(), Some(6)));
        assert_eq!(shorten("héllo", 2), ("h".to_owned(), Some(6)));
        assert_eq!(shorten("héllo", 0), (String::new(), Some(6)));
    }

    #[test]
    fn the_bound_is_on_the_text_as_json_which_escapes_take_more_of() {
        // A newline is two bytes of JSON, a quote two, and a control
        // character with no short escape six.
        let text = "a\n\"\u{1}b";
        assert_eq!(string_bytes(text), 12);

        for max_bytes in 0..=string_bytes(text) {
            let (cut, whole) = shorten(text, max_bytes);

            assert!(
                string_bytes(&cut) <= max_bytes,
                "{cut:?} for a bound of {max_bytes}"
            );
            assert!(text.starts_with(&cut), "{cut:?} is the first of the text");
            assert_eq!(whole.is_none(), cut == text);
        }
        assert_eq!(shorten(text, 4).0, "a\n", "a quote more would be over it");
    }

    #[test]
    fn an_error_within_the_bound_is_whole_and_says_nothing_of_a_cut() {
        for text in [
            String::new(),
            "short".to_owned(),
            "x".repeat(MAX_ERROR_BYTES),
        ] {
            assert_eq!(shorten_error(&text), text);
        }
        // A newline is two bytes of JSON, so half as many fill the bound.
        let lines = "\n".repeat(MAX_ERROR_BYTES / 2);
        assert_eq!(shorten_error(&lines), lines);
    }

    #[test]
    fn an_error_one_byte_over_the_bound_holds_its_first_and_its_last_and_says_what_was_left_out() {
        let text = format!("the first. {} the last.", "x".repeat(MAX_ERROR_BYTES - 20));
        assert_eq!(string_bytes(&text), MAX_ERROR_BYTES + 1);

        let cut = shorten_error(&text);

        assert!(string_bytes(&cut) <= MAX_ERROR_BYTES, "{cut:?}");
        let (first, rest) = cut.split_once("\n[cut: ").expect("the note");
        let (note, last) = rest.split_once("]\n").expect("the note's end");
        assert!(first.starts_with("the first. "), "{first:?}");
        assert!(text.starts_with(first), "{first:?}");
        assert_eq!(last.len(), ERROR_LAST_BYTES);
        assert!(text.ends_with(last), "{last:?}");
        let left_out = text.len() - first.len() - last.len();
        assert_eq!(
            note,
            format!(
                "{left_out} of the {} bytes of this error were left out here",
                text.len()
            )
        );
    }

    #[test]
    fn an_error_that_was_cut_is_within_the_bound_whatever_its_characters() {
        // A newline and a quote are two bytes of JSON each, a control
        // character with no short escape six, and `é` two bytes of text.
        for unit in ["\n", "\"", "\u{1}", "é", "a\u{1}é\n"] {
            let text = unit.repeat(MAX_ERROR_BYTES);

            let cut = shorten_error(&text);

            assert!(
                string_bytes(&cut) <= MAX_ERROR_BYTES,
                "{} bytes of {unit:?}",
                string_bytes(&cut)
            );
            let (first, rest) = cut.split_once("\n[cut: ").expect("the note");
            let (_, last) = rest.split_once("]\n").expect("the note's end");
            assert!(text.starts_with(first) && text.ends_with(last), "{unit:?}");
            assert!(!first.is_empty() && !last.is_empty(), "{unit:?}");
        }
    }

    #[test]
    fn the_words_of_a_cut_fit_the_room_kept_for_them_with_both_numbers_at_their_longest() {
        let note = format!(
            "\n[cut: {} of the {} bytes of this error were left out here]\n",
            usize::MAX,
            usize::MAX
        );
        assert!(string_bytes(&note) <= ERROR_NOTE_BYTES, "{note:?}");
    }
}
