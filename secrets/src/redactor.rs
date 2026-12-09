//! Replace secret plaintexts in arbitrary strings.

use secrecy::ExposeSecret;

use crate::secrets::Secret;

/// Placeholder string substituted in place of matched secret plaintext.
pub(crate) const REDACTED: &str = "<redacted>";

/// What of `secret` is looked for: its plaintext less the line ends it
/// starts and ends with. An editor ends a file with a newline, so a
/// secret sealed with one is printed without it wherever it does not end
/// a line, as in `password=<secret>;`. A secret that is nothing but line
/// ends has an empty pattern, and is looked for nowhere.
pub(crate) fn pattern(secret: &Secret) -> &str {
    secret.expose_secret().trim_matches(['\n', '\r'])
}

/// Replaces secret plaintexts with [`REDACTED`] in arbitrary strings.
/// `lusid-apply` scrubs two things with it before they are on a run's
/// stream: an operation's stdout and stderr, and each error's message.
///
/// Every secret is a pattern, however short ([`pattern`]): a secret of
/// one byte blanks that byte wherever it stands, which is its owner's
/// cost and never a secret in the clear.
///
/// Limitations (read before trusting this for anything load-bearing):
///
/// - **The plaintext alone.** A secret that appears base64-encoded,
///   escaped, JSON-serialised, indented line by line or with other line
///   ends than its own is not caught.
/// - **A text in parts.** [`redact`](Self::redact) sees one text. A
///   caller that reads a text in parts redacts each part through
///   [`redact_to_a_cut`](Self::redact_to_a_cut), which holds back what
///   the part's end would hide.
/// - **Emits plaintext briefly** via [`ExposeSecret`] during each call;
///   the plaintext is borrowed and never copied.
/// - **One text at a time.** A secret printed half to one text and half
///   to another, as to a command's stdout and its stderr, is not caught.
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

    /// Look for `secret` too, from here on: a plaintext that came to be
    /// known after the redactor was made, as a password a run was given.
    /// A clone made before this does not hold it. A secret whose
    /// [`pattern`] is empty is left out: there is nothing of it to find.
    pub fn hold(&mut self, secret: Secret) {
        if !pattern(&secret).is_empty() {
            self.secrets.push(secret);
        }
    }

    /// The patterns looked for, none of them empty.
    fn patterns(&self) -> impl Iterator<Item = &str> {
        self.secrets.iter().map(pattern)
    }

    /// Replace every byte of `input` that is within a secret with
    /// [`REDACTED`], one for each run of such bytes: secrets that
    /// overlap, hold one another or stand side by side are one run.
    /// Returns `input` unchanged where it holds no secret.
    pub fn redact(&self, input: &str) -> String {
        self.redact_the_rest(input, 0)
    }

    /// Redact a text that was cut, where more of it is still to be read:
    /// returns what may be written of it, redacted, the end of `text` to
    /// hold back and put before what is read next, and how many bytes of
    /// that end are within a secret already.
    ///
    /// A cut may fall inside a secret, whose two parts
    /// [`redact`](Self::redact) would each let through: a cut by length
    /// falls anywhere, and a cut at a line end falls inside a secret of
    /// two lines. So the longest end of `text` that is the start of a
    /// secret, and not all of it, is held back: the rest of that secret
    /// may be still to come. It is shorter than the longest secret, so a
    /// caller's buffer is bounded however long the text.
    ///
    /// A secret that is whole in `text` may lie across that place: one
    /// secret may end as another starts. It is redacted up to there, and
    /// the count says how much of what is held back it covers. `within`
    /// is that count from the cut before, of the bytes `text` opens with,
    /// and is zero for a text's first part. The last part goes to
    /// [`redact_the_rest`](Self::redact_the_rest).
    //
    // Note(cc): what is held back and its count go together, as two
    // values a caller keeps. A second caller that reads a text in parts
    // is the trigger for a type that holds both.
    pub fn redact_to_a_cut<'a>(&self, text: &'a str, within: usize) -> (String, &'a str, usize) {
        let held_back = self.may_begin_a_secret(text);
        debug_assert!(
            held_back < self.patterns().map(str::len).max().unwrap_or(1),
            "{held_back} bytes held back, as long as the longest secret"
        );
        let cut = text.len() - held_back;
        let (written, within) = self.redact_before(text, cut, within);
        (written, &text[cut..], within)
    }

    /// Redact the last part of a text that was cut: `text` opens with
    /// what the cut before held back, of which `within` bytes are within
    /// a secret already ([`redact_to_a_cut`](Self::redact_to_a_cut)).
    pub fn redact_the_rest(&self, text: &str, within: usize) -> String {
        self.redact_before(text, text.len(), within).0
    }

    /// Redact `text` up to `cut`, by every secret that is whole in `text`
    /// and starts before `cut`. Returns with it how many bytes from `cut`
    /// on are within such a secret. The first `within` bytes of `text`
    /// are within a secret that started in the part before, whose
    /// placeholder that part holds.
    fn redact_before(&self, text: &str, cut: usize, within: usize) -> (String, usize) {
        if self.secrets.is_empty() {
            return (text[..cut].to_owned(), 0);
        }
        debug_assert!(
            text.is_char_boundary(within),
            "{within} bytes within a secret, of a text of {}",
            text.len()
        );
        let bytes = text.as_bytes();
        let mut out = String::with_capacity(cut);
        // Where the text not yet written starts, the run of secrets being
        // read, from where to where, and whether its placeholder is
        // written already.
        let mut clear_from = 0;
        let mut run = (within > 0).then_some((0, within));
        let mut placed = within > 0;
        let mut close = |out: &mut String, (from, to): (usize, usize), placed: &mut bool| {
            out.push_str(&text[clear_from..from]);
            if !std::mem::take(placed) {
                out.push_str(REDACTED);
            }
            clear_from = to.min(cut);
        };
        for start in 0..cut {
            if let Some(ended) = run.take_if(|(_, to)| start > *to) {
                close(&mut out, ended, &mut placed);
            }
            let end = self
                .patterns()
                .filter(|pattern| bytes[start..].starts_with(pattern.as_bytes()))
                .map(|pattern| start + pattern.len())
                .max();
            if let Some(end) = end {
                run = Some(match run {
                    Some((from, to)) => (from, to.max(end)),
                    None => (start, end),
                });
            }
        }
        let mut still_within = 0;
        if let Some(last) = run {
            close(&mut out, last, &mut placed);
            still_within = last.1.saturating_sub(cut);
        }
        out.push_str(&text[clear_from..cut]);
        (out, still_within)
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
        self.patterns()
            .map(|pattern| {
                let plaintext = pattern.as_bytes();
                let longest = plaintext.len().saturating_sub(1).min(text.len());
                (1..=longest)
                    .rev()
                    .find(|&start| text.ends_with(&plaintext[..start]))
                    .unwrap_or(0)
            })
            .max()
            .unwrap_or(0)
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
    fn a_secret_held_after_the_redactor_was_made_is_replaced_and_an_empty_one_is_looked_for_nowhere()
     {
        let mut redactor = secrets_from(&[("api_key", "supersecretvalue")]).redactor();
        let before = redactor.clone();
        redactor.hold(secret_of("rehearsal\n"));
        redactor.hold(secret_of(""));

        assert_eq!(
            redactor.redact("got rehearsal and supersecretvalue"),
            "got <redacted> and <redacted>"
        );
        assert_eq!(redactor.redact("nothing here"), "nothing here");
        assert_eq!(
            before.redact("got rehearsal and supersecretvalue"),
            "got rehearsal and <redacted>"
        );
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

    /// A short secret blanks ordinary text too, which is its owner's cost.
    #[test]
    fn a_secret_under_eight_bytes_is_replaced_wherever_it_stands() {
        let redactor = secrets_from(&[("pin", "12345"), ("one", "z")]).redactor();
        assert_eq!(redactor.len(), 2);
        assert_eq!(
            redactor.redact("pin is 12345, size 9z"),
            "pin is <redacted>, si<redacted>e 9<redacted>"
        );
    }

    #[test]
    fn a_secret_is_replaced_without_the_line_ends_it_starts_and_ends_with() {
        let redactor = secrets_from(&[("token", "\nhunter2hunter2\r\n\n")]).redactor();
        assert_eq!(
            redactor.redact("password=hunter2hunter2; Bearer hunter2hunter2\r"),
            "password=<redacted>; Bearer <redacted>\r"
        );
    }

    #[test]
    fn a_secret_that_is_nothing_but_line_ends_is_no_pattern() {
        let redactor = secrets_from(&[("empty", ""), ("blank", "\n\r\n")]).redactor();
        assert!(redactor.is_empty());
        assert_eq!(redactor.redact("a\n\r\nb"), "a\n\r\nb");
    }

    /// `e` and `red` are in the placeholder itself, which is written
    /// once and never read again.
    #[test]
    fn a_short_secret_leaves_the_placeholder_of_another_whole() {
        let redactor =
            secrets_from(&[("k", "supersecretvalue"), ("e", "e"), ("r", "red")]).redactor();
        assert_eq!(redactor.redact("a supersecretvalue b"), "a <redacted> b");
    }

    /// Each of two secrets that overlap is replaced whole, whichever
    /// starts first and whichever is longer.
    #[test]
    fn secrets_that_overlap_are_replaced_as_one_run() {
        let redactor = secrets_from(&[("a", "foobar"), ("b", "barfoo")]).redactor();
        assert_eq!(redactor.redact("x foobarfoo y"), "x <redacted> y");
        let redactor = secrets_from(&[("a", "foo"), ("b", "bar")]).redactor();
        assert_eq!(
            redactor.redact("foobar foo bar"),
            "<redacted> <redacted> <redacted>"
        );
        let redactor = secrets_from(&[("a", "bcdefgh"), ("b", "abc")]).redactor();
        assert_eq!(redactor.redact("abcdefgh!"), "<redacted>!");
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
            redactor.redact_to_a_cut("a supersecretvalue, then supers", 0),
            ("a <redacted>, then ".to_owned(), "supers", 0)
        );
        assert_eq!(
            redactor.redact_to_a_cut("nothing to see", 0),
            ("nothing to see".to_owned(), "", 0)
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
            redactor.redact_to_a_cut("dsn=db://hunter2hunter2@ho", 0),
            ("dsn=".to_owned(), "db://hunter2hunter2@ho", 0)
        );
    }

    /// The end of the first secret may begin the second, so it is held
    /// back. The first is redacted up to there, and the count says that
    /// what is held back is its end: it is in the clear in neither part,
    /// whatever comes after.
    #[test]
    fn a_secret_whose_end_may_begin_another_is_redacted_through_the_cut() {
        let redactor = secrets_from(&[("a", "abcdefghij12"), ("b", "j12zzzzz")]).redactor();
        assert_eq!(
            redactor.redact_to_a_cut("xxxxabcdefghij12", 0),
            ("xxxx<redacted>".to_owned(), "j12", 3)
        );
        assert_eq!(redactor.redact_the_rest("j12 and more", 3), " and more");
        assert_eq!(redactor.redact_the_rest("j12zzzzz!", 3), "!");
        assert_eq!(
            redactor.redact_to_a_cut("j12zzzzzj1", 3),
            (String::new(), "j1", 0)
        );
    }

    /// A secret that overlaps itself lies across every place in a run of
    /// it. Each part of the run is redacted through its cut, and what is
    /// held back stays shorter than the secret, however long the run.
    #[test]
    fn a_run_that_repeats_a_secret_is_redacted_in_every_part_and_holds_back_less_than_the_secret() {
        let redactor = secrets_from(&[("k", "xxxxxxxx")]).redactor();
        let run = "x".repeat(80);
        assert_eq!(
            redactor.redact_to_a_cut(&run, 0),
            ("<redacted>".to_owned(), "xxxxxxx", 7)
        );
        assert_eq!(
            redactor.redact_to_a_cut(&run, 7),
            (String::new(), "xxxxxxx", 7)
        );
        assert_eq!(redactor.redact_the_rest("xxxxxxx.", 7), ".");
    }

    /// The same of a secret of three lines that overlaps itself, where
    /// each cut is at a line end.
    #[test]
    fn a_secret_of_lines_that_overlaps_itself_is_redacted_at_every_line_end() {
        let redactor = secrets_from(&[("k", "a\na\na")]).redactor();
        let mut text = String::new();
        let mut within = 0;
        let mut all = String::new();
        for _ in 0..6 {
            text.push_str("a\n");
            let (written, held_back, still) = redactor.redact_to_a_cut(&text, within);
            all.push_str(&written);
            (text, within) = (held_back.to_owned(), still);
        }
        all.push_str(&redactor.redact_the_rest(&text, within));
        assert_eq!(all, "<redacted>\n");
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
