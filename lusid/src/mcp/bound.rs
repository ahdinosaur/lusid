//! The bound on what a tool returns, and how a result says it was cut.
//!
//! A tool's result is an object with one list and a `cut` beside it. The
//! list is cut at a whole item to fit [`MAX_LIST_BYTES`], and `cut` is
//! `null` for a whole list or says how many of how many items the list
//! holds. Every tool of the server bounds its list through [`fit`].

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
}
