//! The asks of the server's own that are open, for a tool that asks a
//! person before it writes.
//!
//! The server asks by the protocol's `input_required`: its first answer to
//! a call holds a form and a state, and the client sends the call again
//! with the answer and that state. The state is a word of the server's own
//! making that no caller could guess, kept here with what its ask was
//! about, and good for one answer. So a yes counts only where it answers
//! an ask this server made.

use std::collections::BTreeMap;

/// The asks one tool has open, each under its state, with what it was
/// `About`. The tool bounds how many are open: it closes the ask that a
/// new one takes the place of ([`Asks::close_each`]).
#[derive(Debug)]
pub struct Asks<About> {
    open: BTreeMap<String, About>,
}

impl<About> Default for Asks<About> {
    fn default() -> Self {
        Self {
            open: BTreeMap::new(),
        }
    }
}

impl<About> Asks<About> {
    /// Open an ask under `state`.
    pub fn open(&mut self, state: String, about: About) {
        self.open.insert(state, about);
    }

    /// Close the ask `state` names, and return what it was about. It is
    /// found by its state alone, whatever its answer's call names, so a
    /// state is good for one answer. A state that names no ask closes
    /// none.
    pub fn close(&mut self, state: &str) -> Option<About> {
        self.open.remove(state)
    }

    /// Close each ask that `taken` says another takes the place of.
    pub fn close_each(&mut self, taken: impl Fn(&About) -> bool) {
        self.open.retain(|_, about| !taken(about));
    }
}
