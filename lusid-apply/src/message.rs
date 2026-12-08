//! An error's message as the stream holds it.
//!
//! An error's text can hold what a command lusid itself ran wrote on its
//! stderr: a captured command that fails keeps the whole of it
//! (`CommandError::Failure` in `lusid-cmd`), and a probe's error holds
//! that one. So a message is redacted as an operation's output is, before
//! it is on the stream, and [`message_for_stream`] is the one way a
//! message is made: the final event's, an operation's end and an atom's
//! failure all go through it, and so does a new event that holds an
//! error's text.

use std::fmt::Display;

use lusid_secrets::Redactor;

/// The message of `error` as the stream holds it: the error's own text,
/// with each secret `redactor` holds replaced as in an operation's output.
///
/// The text is redacted whole, and held to what an operation's output
/// is: a secret is replaced however short, and without the line ends it
/// starts and ends with. What the redaction misses there it misses here
/// too ([`Redactor`]).
pub(crate) fn message_for_stream(error: &impl Display, redactor: &Redactor) -> String {
    redactor.redact(&error.to_string())
}

/// A redactor of `secrets`, each a plaintext, for a test.
#[cfg(test)]
pub(crate) fn redactor_of(secrets: &[&str]) -> Redactor {
    use std::{collections::HashMap, sync::Arc};

    use secrecy::SecretBox;

    use lusid_secrets::Secrets;

    let values: HashMap<_, _> = secrets
        .iter()
        .enumerate()
        .map(|(n, secret)| {
            let secret = Arc::new(SecretBox::new(Box::new((*secret).to_owned())));
            (format!("secret-{n}"), secret)
        })
        .collect();
    Secrets::from_values(values).redactor()
}

#[cfg(test)]
mod tests {
    use lusid_cmd::CommandError;

    use super::*;

    /// A captured command that failed, with `stderr` as what it wrote
    /// there.
    fn failed_command(stderr: &str) -> CommandError {
        CommandError::Failure {
            command: "git --no-optional-locks status".to_owned(),
            stderr: stderr.to_owned(),
        }
    }

    #[test]
    fn the_message_of_a_failed_command_holds_redacted_in_the_place_of_a_staged_secret_in_its_stderr()
     {
        let redactor = redactor_of(&["hunter2hunter2"]);
        let error = failed_command("fatal: could not read from https://ci:hunter2hunter2@host/\n");

        assert_eq!(
            message_for_stream(&error, &redactor),
            "command failed: git --no-optional-locks status\n\
             fatal: could not read from https://ci:<redacted>@host/\n",
        );
    }

    /// A message is redacted whole, so a line end cuts no secret in it.
    #[test]
    fn a_secret_of_two_lines_is_redacted_in_a_message() {
        let redactor = redactor_of(&["first-half\nsecond-half"]);
        let error = failed_command("bad key:\nfirst-half\nsecond-half\n");

        assert_eq!(
            message_for_stream(&error, &redactor),
            "command failed: git --no-optional-locks status\nbad key:\n<redacted>\n",
        );
    }

    /// A message is held to what an operation's output is: a secret is
    /// replaced however short, and without the line ends it ends with.
    #[test]
    fn a_secret_under_eight_bytes_and_one_sealed_with_a_last_newline_are_redacted_in_a_message() {
        let redactor = redactor_of(&["hunter2", "tokentokentoken\n"]);
        let error = failed_command("fatal: bad login ci:hunter2 with tokentokentoken, twice\n");

        assert_eq!(
            message_for_stream(&error, &redactor),
            "command failed: git --no-optional-locks status\n\
             fatal: bad login ci:<redacted> with <redacted>, twice\n",
        );
    }

    #[test]
    fn a_message_that_holds_no_secret_goes_on_the_stream_as_it_was() {
        let redactor = redactor_of(&["hunter2hunter2"]);
        let error = failed_command("fatal: not a git repository\n");

        assert_eq!(message_for_stream(&error, &redactor), error.to_string());
    }
}
