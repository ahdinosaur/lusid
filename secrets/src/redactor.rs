//! Substring-replace secret plaintexts out of arbitrary strings.

use secrecy::ExposeSecret;

use crate::secrets::Secret;

/// Minimum plaintext length eligible for redaction. Shorter secrets are
/// skipped to avoid pathological false positives when substring-matching
/// against arbitrary process output.
pub(crate) const REDACT_MIN_LEN: usize = 8;

/// Placeholder string substituted in place of matched secret plaintext.
pub(crate) const REDACTED: &str = "<redacted>";

/// Substring-replaces secret plaintexts with [`REDACTED`] in arbitrary
/// strings. `lusid-apply` scrubs two things with it before they are on a
/// run's stream: each chunk of an operation's stdout and stderr, and each
/// error's message.
///
/// Limitations (read before trusting this for anything load-bearing):
///
/// - **Substring-only.** A secret that appears base64-encoded, escaped,
///   JSON-serialised, or chunked across multiple read boundaries will not
///   be caught. This is a best-effort scrub, not a guarantee. A caller
///   that cuts a text by length redacts it through
///   [`redact_to_a_cut`](Self::redact_to_a_cut), which holds back what
///   the cut would hide.
/// - **Short secrets are skipped.** See [`REDACT_MIN_LEN`].
/// - **Emits plaintext briefly** via [`ExposeSecret`] during each call;
///   the plaintext is not copied but is borrowed for the length of one
///   `String::replace`.
/// - **Overlapping/adjacent secrets are not reliably caught.** Longest-first
///   ordering handles the nested case (secret B is a substring of secret A)
///   but not the interleaved case: if A = "foobar" and B = "barfoo" both
///   appear in "foobarfoo", only one of them will redact, leaving the
///   other's plaintext visible. In practice this would need two secrets
///   that share a suffix/prefix by coincidence; flagging anyway.
#[derive(Clone)]
pub struct Redactor {
    secrets: Vec<Secret>,
}

impl std::fmt::Debug for Redactor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Redactor")
            .field("len", &self.secrets.len())
            .finish()
    }
}

impl Redactor {
    /// No-op redactor (no secrets).
    pub fn empty() -> Self {
        Self {
            secrets: Vec::new(),
        }
    }

    pub(crate) fn new(secrets: Vec<Secret>) -> Self {
        Self { secrets }
    }

    /// Replace every occurrence of every registered secret plaintext in
    /// `input` with [`REDACTED`]. Returns `input` unchanged when no
    /// secrets match (including the trivial empty-redactor case).
    pub fn redact(&self, input: &str) -> String {
        if self.secrets.is_empty() || input.is_empty() {
            return input.to_string();
        }
        let mut out = input.to_string();
        for secret in &self.secrets {
            let plaintext = secret.expose_secret();
            if out.contains(plaintext.as_str()) {
                out = out.replace(plaintext.as_str(), REDACTED);
            }
        }
        out
    }

    /// Redact a text that was cut by length, where more of it is still
    /// to be read: returns what may be written of it, redacted, and the
    /// end of `text` to hold back and put before what is read next.
    ///
    /// A cut by length falls anywhere, so it may fall inside a secret,
    /// whose two parts [`redact`](Self::redact) would each let through.
    /// The end that is held back is where to cut instead:
    ///
    /// - The longest end of `text` that is the start of a secret, and not
    ///   all of it, is held back: the rest of that secret may be still to
    ///   come.
    /// - A secret that is whole in `text` and lies across that place is
    ///   held back whole, the one that starts first. One secret may hold
    ///   another, as a connection string holds its password, or end as
    ///   another starts. Replacing the first there would leave nothing
    ///   that starts the second, and the rest of the second would follow
    ///   in the clear.
    ///
    /// What is held back is shorter than twice the longest secret, so a
    /// caller's buffer is bounded however long the text. That is why the
    /// second step is taken once, and not again for a secret that lies
    /// across the new place: a secret that overlaps itself lies across
    /// every place in a run of it, and so do three secrets that each end
    /// as the next starts. Such a run is redacted as
    /// [`redact`](Self::redact) redacts overlapping secrets, not
    /// reliably.
    pub fn redact_to_a_cut<'a>(&self, text: &'a str) -> (String, &'a str) {
        let may_begin = text.len() - self.may_begin_a_secret(text);
        let cut = self
            .starts_a_secret_across(text, may_begin)
            .unwrap_or(may_begin);
        let (written, held_back) = text.split_at(cut);
        debug_assert!(
            held_back.len() < 2 * self.longest().max(1),
            "{} bytes held back, with a longest secret of {}",
            held_back.len(),
            self.longest()
        );
        (self.redact(written), held_back)
    }

    /// The length of the longest secret, in bytes. Zero with no secret.
    fn longest(&self) -> usize {
        self.secrets
            .iter()
            .map(|secret| secret.expose_secret().len())
            .max()
            .unwrap_or(0)
    }

    /// How many bytes at the end of `text` may be the start of a secret
    /// whose rest has not been read: the length of the longest end of
    /// `text` that is the start of a secret's plaintext, and not all of
    /// it. Zero where no end of `text` starts a secret.
    ///
    /// The count ends on a character of `text`, since a secret's plaintext
    /// starts on one.
    fn may_begin_a_secret(&self, text: &str) -> usize {
        let text = text.as_bytes();
        self.secrets
            .iter()
            .map(|secret| {
                let plaintext = secret.expose_secret().as_bytes();
                let longest = plaintext.len().saturating_sub(1).min(text.len());
                (1..=longest)
                    .rev()
                    .find(|&start| text.ends_with(&plaintext[..start]))
                    .unwrap_or(0)
            })
            .max()
            .unwrap_or(0)
    }

    /// Where the first secret starts that is whole in `text` and lies
    /// across `cut`: it starts before `cut` and ends after it.
    fn starts_a_secret_across(&self, text: &str, cut: usize) -> Option<usize> {
        let text = text.as_bytes();
        self.secrets
            .iter()
            .filter_map(|secret| {
                let plaintext = secret.expose_secret().as_bytes();
                let first = (cut + 1).saturating_sub(plaintext.len());
                (first..cut).find(|&start| text[start..].starts_with(plaintext))
            })
            .min()
    }

    pub fn is_empty(&self) -> bool {
        self.secrets.is_empty()
    }

    pub fn len(&self) -> usize {
        self.secrets.len()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use secrecy::SecretBox;

    use super::*;
    use crate::secrets::Secrets;

    fn secret_of(s: &str) -> Secret {
        Arc::new(SecretBox::new(Box::new(s.to_string())))
    }

    fn secrets_from(pairs: &[(&str, &str)]) -> Secrets {
        let values = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), secret_of(v)))
            .collect();
        Secrets::from_values(values)
    }

    #[test]
    fn empty_is_noop() {
        let redactor = Redactor::empty();
        assert_eq!(redactor.redact("hello world"), "hello world");
        assert!(redactor.is_empty());
    }

    #[test]
    fn replaces_occurrences() {
        let secrets = secrets_from(&[("api_key", "supersecretvalue")]);
        let redactor = secrets.redactor();
        assert_eq!(
            redactor.redact("auth: supersecretvalue; retrying supersecretvalue"),
            "auth: <redacted>; retrying <redacted>"
        );
    }

    #[test]
    fn skips_short_secrets() {
        // Below REDACT_MIN_LEN (8) - skipped entirely to avoid false
        // positives on common short substrings.
        let secrets = secrets_from(&[("pin", "12345")]);
        let redactor = secrets.redactor();
        assert!(redactor.is_empty());
        assert_eq!(redactor.redact("pin is 12345"), "pin is 12345");
    }

    #[test]
    fn prefers_longer_patterns() {
        // Two secrets where one plaintext is a substring of the other:
        // longer-first ordering ensures the outer pattern is redacted as
        // a whole rather than leaving a fragment after the inner match.
        let secrets = secrets_from(&[("outer", "aaaaaaaabbbbbbbb"), ("inner", "aaaaaaaabb")]);
        let redactor = secrets.redactor();
        assert_eq!(
            redactor.redact("value=aaaaaaaabbbbbbbb done"),
            "value=<redacted> done"
        );
    }

    #[test]
    fn the_end_of_a_text_that_starts_a_secret_may_begin_one() {
        let secrets = secrets_from(&[("k", "supersecretvalue")]);
        let redactor = secrets.redactor();
        assert_eq!(redactor.may_begin_a_secret("0123456789supers"), 6);
        assert_eq!(redactor.may_begin_a_secret("supersecretvalu"), 15);
    }

    /// A secret that is whole at the end of the text is not one whose rest
    /// has not been read, and its last byte starts nothing.
    #[test]
    fn a_text_whose_end_starts_no_secret_holds_nothing_back() {
        let secrets = secrets_from(&[("k", "supersecretvalue")]);
        let redactor = secrets.redactor();
        assert_eq!(redactor.may_begin_a_secret("nothing to see"), 0);
        assert_eq!(redactor.may_begin_a_secret("supersecretvalue"), 0);
        assert_eq!(redactor.may_begin_a_secret(""), 0);
        assert_eq!(Redactor::empty().may_begin_a_secret("supers"), 0);
    }

    #[test]
    fn the_longest_start_of_any_secret_is_what_may_begin_one() {
        let secrets = secrets_from(&[("a", "abcabcabcd"), ("b", "bcabcabcabcx")]);
        let redactor = secrets.redactor();
        // `abcabcabc` starts the first, and `bcabcabc` the second.
        assert_eq!(redactor.may_begin_a_secret("zzabcabcabc"), 9);
    }

    #[test]
    fn a_cut_holds_back_the_end_that_may_begin_a_secret_and_redacts_the_rest() {
        let secrets = secrets_from(&[("k", "supersecretvalue")]);
        let redactor = secrets.redactor();
        assert_eq!(
            redactor.redact_to_a_cut("a supersecretvalue, then supers"),
            ("a <redacted>, then ".to_owned(), "supers")
        );
        assert_eq!(
            redactor.redact_to_a_cut("nothing to see"),
            ("nothing to see".to_owned(), "")
        );
    }

    /// The text ends inside the longer secret, after the shorter one it
    /// holds. Replacing the shorter would leave nothing that starts the
    /// longer.
    #[test]
    fn a_cut_holds_back_a_secret_that_another_secret_holds() {
        let secrets = secrets_from(&[
            ("password", "hunter2hunter2"),
            ("dsn", "db://hunter2hunter2@host"),
        ]);
        let redactor = secrets.redactor();
        assert_eq!(
            redactor.redact_to_a_cut("dsn=db://hunter2hunter2@ho"),
            ("dsn=".to_owned(), "db://hunter2hunter2@ho")
        );
    }

    /// The end of the first secret may begin the second. The first is
    /// whole across the place the second would be held back from, so it
    /// is held back whole.
    #[test]
    fn a_cut_holds_back_a_whole_secret_whose_end_may_begin_another() {
        let secrets = secrets_from(&[("a", "abcdefghij12"), ("b", "j12zzzzz")]);
        let redactor = secrets.redactor();
        assert_eq!(
            redactor.redact_to_a_cut("xxxxabcdefghij12"),
            ("xxxx".to_owned(), "abcdefghij12")
        );
    }

    /// A secret that overlaps itself is whole across every place in a run
    /// of it. Holding back each one that lies across the last would hold
    /// back the whole run, however long.
    #[test]
    fn a_cut_holds_back_less_than_twice_the_longest_secret_of_a_run_that_repeats_one() {
        let secrets = secrets_from(&[("k", "xxxxxxxx")]);
        let redactor = secrets.redactor();
        let run = "x".repeat(80);
        let (written, held_back) = redactor.redact_to_a_cut(&run);
        // The end that may begin the secret is seven bytes, and the one
        // secret that lies across that place starts seven before it.
        assert_eq!(held_back, "x".repeat(14));
        assert_eq!(written, format!("{}xx", "<redacted>".repeat(8)));
    }

    #[test]
    fn handles_empty_input() {
        let secrets = secrets_from(&[("k", "eightchars")]);
        let redactor = secrets.redactor();
        assert_eq!(redactor.redact(""), "");
    }

    #[test]
    fn no_match_returns_input_unchanged() {
        let secrets = secrets_from(&[("k", "eightchars")]);
        let redactor = secrets.redactor();
        assert_eq!(redactor.redact("nothing to see"), "nothing to see");
    }
}
