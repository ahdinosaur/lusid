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
}
