//! A change set: what a whole plan would change on a machine, as a preview
//! found it.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use thiserror::Error;

use lusid_operation::Operation;
use lusid_plan::{Atom, PlanPath};
use lusid_resource::{AtomKey, ChangeKind, ResourceChange, ResourceChangeTrait};

/// What a whole plan would change on a machine: for every atom whether it
/// would change, or that the preview could not know, and every `on_change`
/// handler that would fire. A preview ends by sending one, as
/// [`AppUpdate::ChangeSet`](crate::AppUpdate).
///
/// A change set is a value with a digest. The digest is a pure function of
/// what the change set holds: two previews that found the same give one
/// digest, and it differs where the answer of any atom differs, or a
/// handler. So a digest names one change set, and an approval can name the
/// digest.
///
/// The digest is the SHA-256 of the change set's `answers` and `handlers`,
/// written as one JSON object with no space in it, the answers in the
/// order of their keys and the handlers in the order of their items'
/// paths. It is written `sha256:` and 64 hex digits.
///
/// A change set that is read has its digest checked: one whose digest is
/// not that of what it holds does not read
/// ([`ChangeSetError::DigestMismatch`]). So the digest of a `ChangeSet` is
/// always its content's.
///
/// On the wire:
///
/// ```json
/// {"digest":"sha256:9f2c...","answers":[...],"handlers":[...]}
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(try_from = "Stated")]
pub struct ChangeSet {
    digest: String,
    answers: Vec<AtomAnswer>,
    handlers: Vec<FiredHandler>,
}

/// What a preview found for one atom.
///
/// On the wire:
///
/// ```json
/// {"atom":"file:/etc/motd","paths":["web/motd"],"resource_type":"file","follows_a_change":false,"answer":{"Change":{"kind":"Added","change":{...}}}}
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AtomAnswer {
    /// The atom's key.
    pub atom: AtomKey,

    /// The path of each plan item that declares the atom, as the tree of
    /// atoms holds them.
    pub paths: Vec<PlanPath>,

    /// The atom's resource type, as a plan names it after `@resource/`. It
    /// is the type of the key, given apart so that a reader need not take
    /// a key to pieces.
    pub resource_type: String,

    /// Whether an apply would probe this atom after it has made a change:
    /// the atom is in a later resource epoch than an atom that would
    /// change. A preview probed it before that change, so the answer is a
    /// prediction that the earlier change may alter, in either direction.
    /// It is true of every atom of such an epoch, whether or not the atom
    /// requires what would change. Where this is `false` the answer is what
    /// an apply would find, on a machine nothing else has moved.
    pub follows_a_change: bool,

    /// Whether the atom would change, and how, or that the preview could
    /// not know.
    pub answer: Answer,
}

/// Whether an atom would change, or that a preview could not know.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[expect(
    clippy::large_enum_variant,
    reason = "a change set holds one answer for each atom of a plan, made once and read, so a box around each change would save little"
)]
pub enum Answer {
    /// The atom is as the plan wants it.
    NoChange {},

    /// The atom would change. `kind` is the change's headline, and
    /// `change` the change itself, the value a diff is drawn from. A
    /// secret's content is redacted in it, as it is in every change.
    Change {
        kind: ChangeKind,
        change: ResourceChange,
    },

    /// The atom cannot be probed until something it requires is there,
    /// such as a program its probe starts, and what it requires is still
    /// to be applied: an atom it requires would change or is unknown
    /// itself, or requires one that is. So nothing says whether the atom
    /// would change. It has no kind and no change, and an apply probes
    /// the atom in its epoch, once what it requires has been applied.
    ///
    /// An atom whose probe can answer is never unknown: its change is
    /// predicted, and marked `follows_a_change` where it rests on an
    /// earlier one. An atom that cannot be probed, with nothing it
    /// requires still to be applied, is a failed probe, and the preview
    /// sends no change set.
    Unknown {},
}

/// A plan item's `on_change` handlers that would fire: an atom the item
/// declares would change.
///
/// On the wire:
///
/// ```json
/// {"item":"web/conf","atoms":["file:/etc/nginx/nginx.conf"],"operations":[{"Systemd":{...}}]}
/// ```
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FiredHandler {
    /// The path of the plan item whose `on_change` this is.
    pub item: PlanPath,

    /// The keys of the atoms whose change would fire it, in the order of
    /// the keys.
    pub atoms: Vec<AtomKey>,

    /// The item's `on_change` operations, as the plan declares them. An
    /// apply may run fewer: equal operations of handlers that fire in one
    /// epoch run once.
    pub operations: Vec<Operation>,
}

/// Why a change set does not read.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ChangeSetError {
    /// The digest the change set states is not that of what it holds: it
    /// was changed after it was made, or cut short. Take the change set
    /// again from a preview.
    #[error("the change set states the digest {stated}, and what it holds has the digest {found}")]
    DigestMismatch { stated: String, found: String },

    /// The change set answers twice for one atom. A key names one atom, so
    /// no preview makes such a change set. Take it again from a preview.
    #[error("the change set answers twice for the atom {atom}")]
    RepeatedAtom { atom: AtomKey },

    /// The change set holds two entries for one item's handlers. A path
    /// names one item, so no preview makes such a change set. Take it
    /// again from a preview.
    #[error("the change set holds the handlers of the item {item} twice")]
    RepeatedItem { item: PlanPath },
}

/// A change set as it is written, before its digest is checked.
#[derive(Deserialize)]
struct Stated {
    digest: String,
    answers: Vec<AtomAnswer>,
    handlers: Vec<FiredHandler>,
}

impl TryFrom<Stated> for ChangeSet {
    type Error = ChangeSetError;

    fn try_from(stated: Stated) -> Result<Self, Self::Error> {
        let (answers, handlers) = in_order(stated.answers, stated.handlers);
        if let Some(error) = repeated(&answers, &handlers) {
            return Err(error);
        }
        let digest = digest_of(&answers, &handlers);
        if digest == stated.digest {
            Ok(Self {
                digest,
                answers,
                handlers,
            })
        } else {
            Err(ChangeSetError::DigestMismatch {
                stated: stated.digest,
                found: digest,
            })
        }
    }
}

impl ChangeSet {
    /// The change set of these answers and handlers, in whatever order
    /// they are given.
    pub fn new(answers: Vec<AtomAnswer>, handlers: Vec<FiredHandler>) -> Self {
        let (answers, handlers) = in_order(answers, handlers);
        debug_assert_eq!(
            repeated(&answers, &handlers),
            None,
            "a key names one atom and a path one item, so a preview holds each once",
        );
        Self {
            digest: digest_of(&answers, &handlers),
            answers,
            handlers,
        }
    }

    /// The digest of what the change set holds, as `sha256:` and 64 hex
    /// digits.
    pub fn digest(&self) -> &str {
        &self.digest
    }

    /// The answer for every atom of the plan, in the order of the keys.
    pub fn answers(&self) -> &[AtomAnswer] {
        &self.answers
    }

    /// The handlers that would fire, in the order of their items' paths.
    pub fn handlers(&self) -> &[FiredHandler] {
        &self.handlers
    }
}

impl AtomAnswer {
    /// The answer for `atom`: `change` is what its probe and its diff
    /// found, `None` for an atom that is as the plan wants it.
    pub fn new(atom: &Atom, follows_a_change: bool, change: Option<ResourceChange>) -> Self {
        Self {
            atom: atom.key.clone(),
            paths: atom.paths.clone(),
            resource_type: atom.key.resource_type().to_string(),
            follows_a_change,
            answer: match change {
                None => Answer::NoChange {},
                Some(change) => Answer::Change {
                    kind: change.kind(),
                    change,
                },
            },
        }
    }

    /// The answer for `atom` where it cannot be probed yet: unknown.
    pub fn unknown(atom: &Atom, follows_a_change: bool) -> Self {
        Self {
            answer: Answer::Unknown {},
            ..Self::new(atom, follows_a_change, None)
        }
    }

    /// Whether the atom would change.
    pub fn is_change(&self) -> bool {
        matches!(self.answer, Answer::Change { .. })
    }

    /// Whether the preview could not know if the atom would change.
    pub fn is_unknown(&self) -> bool {
        matches!(self.answer, Answer::Unknown { .. })
    }
}

/// The digest of a change set that holds `answers` and `handlers`, each in
/// its order.
/// The answers in the order of their keys, and the handlers in the order
/// of their items' paths.
fn in_order(
    mut answers: Vec<AtomAnswer>,
    mut handlers: Vec<FiredHandler>,
) -> (Vec<AtomAnswer>, Vec<FiredHandler>) {
    answers.sort_by(|a, b| a.atom.cmp(&b.atom));
    handlers.sort_by(|a, b| a.item.cmp(&b.item));
    (answers, handlers)
}

/// The first atom with two answers, or the first item with two entries,
/// in lists that are in order.
fn repeated(answers: &[AtomAnswer], handlers: &[FiredHandler]) -> Option<ChangeSetError> {
    if let Some(pair) = answers.windows(2).find(|pair| pair[0].atom == pair[1].atom) {
        return Some(ChangeSetError::RepeatedAtom {
            atom: pair[0].atom.clone(),
        });
    }
    let pair = handlers
        .windows(2)
        .find(|pair| pair[0].item == pair[1].item)?;
    Some(ChangeSetError::RepeatedItem {
        item: pair[0].item.clone(),
    })
}

fn digest_of(answers: &[AtomAnswer], handlers: &[FiredHandler]) -> String {
    #[derive(Serialize)]
    struct Content<'a> {
        answers: &'a [AtomAnswer],
        handlers: &'a [FiredHandler],
    }

    // Every type in a change set goes on the wire in an event of its own
    // too, so each is one that JSON can hold.
    let content = serde_json::to_vec(&Content { answers, handlers })
        .expect("what a change set holds is written as JSON");
    let hex: String = Sha256::digest(&content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use lusid_operation::operations::command::{CommandExecutor, CommandOperation};
    use lusid_operation::operations::file::{FilePath, FileSource};
    use lusid_resource::Resource;
    use lusid_resource::file::{Content, FileChange, FileResource};

    use super::*;

    fn atom(path: &str, item: &str) -> Atom {
        let resource = Resource::File(FileResource::Present {
            path: FilePath::new(path),
            sudo: false,
        });
        Atom::of(resource, item.parse().expect("the test's path is one"))
    }

    /// A write of `after` to the file at `path`, which is not there yet.
    fn write(path: &str, after: Content) -> ResourceChange {
        ResourceChange::File(FileChange::Write {
            path: FilePath::new(path),
            source: FileSource::Contents(Vec::new()),
            before: None,
            after,
            sudo: false,
        })
    }

    fn stands(path: &str, item: &str) -> AtomAnswer {
        AtomAnswer::new(&atom(path, item), false, None)
    }

    fn changes(path: &str, item: &str, content: &[u8]) -> AtomAnswer {
        let change = write(path, Content::Bytes(content.to_vec()));
        AtomAnswer::new(&atom(path, item), true, Some(change))
    }

    fn reload(item: &str, atoms: &[&str]) -> FiredHandler {
        FiredHandler {
            item: item.parse().expect("the test's path is one"),
            atoms: atoms
                .iter()
                .map(|key| key.parse().expect("the test's key is one"))
                .collect(),
            operations: vec![Operation::Command(CommandOperation {
                command: "reload".into(),
                executor: CommandExecutor::Shell,
                sudo: false,
            })],
        }
    }

    #[test]
    fn a_change_set_goes_on_the_wire_as_its_digest_its_answers_and_its_handlers() {
        let change_set = ChangeSet::new(
            vec![changes("/etc/b", "web/b", b"new"), stands("/etc/a", "a")],
            vec![reload("web/b", &["file:/etc/b"])],
        );

        let wire = serde_json::to_value(&change_set).expect("a change set encodes");

        let digest = wire["digest"].as_str().expect("the digest is a string");
        let hex = digest.strip_prefix("sha256:").expect("the digest's form");
        assert_eq!(hex.len(), 64, "{digest}");
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()), "{digest}");
        // The answers stand in the order of their keys, whatever order
        // they were found in.
        assert_eq!(
            wire["answers"][0],
            json!({
                "atom": "file:/etc/a",
                "paths": ["a"],
                "resource_type": "file",
                "follows_a_change": false,
                "answer": { "NoChange": {} },
            })
        );
        let changed = &wire["answers"][1];
        assert_eq!(changed["atom"], "file:/etc/b");
        assert_eq!(changed["paths"], json!(["web/b"]));
        assert_eq!(changed["follows_a_change"], true);
        assert_eq!(changed["answer"]["Change"]["kind"], "Added");
        assert!(changed["answer"]["Change"]["change"]["File"]["Write"].is_object());
        assert_eq!(
            wire["handlers"],
            json!([{
                "item": "web/b",
                "atoms": ["file:/etc/b"],
                "operations": [{ "Command": { "command": "reload", "executor": "shell" } }],
            }])
        );

        let read: ChangeSet = serde_json::from_value(wire).expect("a change set decodes");
        assert_eq!(read.digest(), change_set.digest());
    }

    /// Each digest here was computed apart, by `sha256sum` over the text
    /// beside it.
    #[test]
    fn the_digest_is_the_sha_256_of_the_answers_and_the_handlers_as_json() {
        // {"answers":[],"handlers":[]}
        assert_eq!(
            ChangeSet::new(vec![], vec![]).digest(),
            "sha256:0d0b7f35dc22ca64f22e84a14565eb0825173398d4fa9e86fb5e5c10a23cf4f4"
        );
        // {"answers":[{"atom":"file:/etc/a","paths":["a"],"resource_type":"file","follows_a_change":false,"answer":{"NoChange":{}}}],"handlers":[]}
        assert_eq!(
            ChangeSet::new(vec![stands("/etc/a", "a")], vec![]).digest(),
            "sha256:4e1a2c78bd631710a0835f1ce15a0a1aca4605e6f2c3c4dcb9028fa3b02e348d"
        );
    }

    /// The third answer holds the atom's key, its paths and its resource
    /// type, as every answer does, and no kind.
    #[test]
    fn an_unknown_answer_goes_on_the_wire_with_its_atom_s_names_and_no_kind() {
        let unknown = AtomAnswer::unknown(&atom("/etc/b", "web/b"), true);
        assert!(unknown.is_unknown() && !unknown.is_change());
        let change_set = ChangeSet::new(vec![unknown], vec![]);

        let wire = serde_json::to_value(&change_set).expect("a change set encodes");

        assert_eq!(
            wire["answers"],
            json!([{
                "atom": "file:/etc/b",
                "paths": ["web/b"],
                "resource_type": "file",
                "follows_a_change": true,
                "answer": { "Unknown": {} },
            }])
        );
        let read: ChangeSet = serde_json::from_value(wire).expect("a change set decodes");
        assert_eq!(read.digest(), change_set.digest());
        assert!(read.answers()[0].is_unknown());
    }

    #[test]
    fn the_digest_is_one_for_what_was_found_and_another_where_an_answer_differs() {
        let found = || {
            ChangeSet::new(
                vec![stands("/etc/a", "a"), changes("/etc/b", "b", b"new")],
                vec![reload("b", &["file:/etc/b"])],
            )
        };
        let digest = found().digest().to_string();

        // The same answers, found in another order.
        let reordered = ChangeSet::new(
            vec![changes("/etc/b", "b", b"new"), stands("/etc/a", "a")],
            vec![reload("b", &["file:/etc/b"])],
        );
        assert_eq!(reordered.digest(), digest);

        let differing = [
            (
                "an atom that would change stands",
                ChangeSet::new(
                    vec![stands("/etc/a", "a"), stands("/etc/b", "b")],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
            (
                "an atom that would change is unknown",
                ChangeSet::new(
                    vec![
                        stands("/etc/a", "a"),
                        AtomAnswer::unknown(&atom("/etc/b", "b"), true),
                    ],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
            (
                "a change is another change",
                ChangeSet::new(
                    vec![stands("/etc/a", "a"), changes("/etc/b", "b", b"newer")],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
            (
                "an atom more",
                ChangeSet::new(
                    vec![
                        stands("/etc/a", "a"),
                        changes("/etc/b", "b", b"new"),
                        stands("/etc/c", "c"),
                    ],
                    vec![reload("b", &["file:/etc/b"])],
                ),
            ),
            (
                "no handler fires",
                ChangeSet::new(
                    vec![stands("/etc/a", "a"), changes("/etc/b", "b", b"new")],
                    vec![],
                ),
            ),
        ];
        for (what, change_set) in differing {
            assert_ne!(change_set.digest(), digest, "{what}");
        }
    }

    #[test]
    fn a_change_set_whose_digest_is_not_its_content_s_does_not_read() {
        let change_set = ChangeSet::new(vec![changes("/etc/b", "b", b"new")], vec![]);
        let mut wire = serde_json::to_value(&change_set).expect("a change set encodes");

        // The change is edited, and the digest left as it was.
        wire["answers"][0]["answer"] = json!({ "NoChange": {} });
        let error = serde_json::from_value::<ChangeSet>(wire).expect_err("the digest is stale");

        let message = error.to_string();
        assert!(message.contains(change_set.digest()), "{message}");
        assert!(
            message.contains("what it holds has the digest"),
            "{message}"
        );
    }

    /// What is read is not ours, so a list no preview makes is refused by
    /// name, in every build.
    #[test]
    fn a_change_set_that_holds_an_atom_or_an_item_twice_does_not_read() {
        let change_set = ChangeSet::new(
            vec![changes("/etc/b", "b", b"new")],
            vec![reload("b", &["file:/etc/b"])],
        );
        let wire = serde_json::to_value(&change_set).expect("a change set encodes");

        let mut twice = wire.clone();
        let answer = twice["answers"][0].clone();
        twice["answers"]
            .as_array_mut()
            .expect("a list of answers")
            .push(answer);
        let error = serde_json::from_value::<ChangeSet>(twice).expect_err("two answers");
        assert_eq!(
            error.to_string(),
            "the change set answers twice for the atom file:/etc/b"
        );

        let mut twice = wire;
        let handler = twice["handlers"][0].clone();
        twice["handlers"]
            .as_array_mut()
            .expect("a list of handlers")
            .push(handler);
        let error = serde_json::from_value::<ChangeSet>(twice).expect_err("two entries");
        assert_eq!(
            error.to_string(),
            "the change set holds the handlers of the item b twice"
        );
    }

    /// A secret's content is a hash and a length in a change, and the
    /// change set holds the change as it is.
    #[test]
    fn a_secret_s_content_stays_redacted_in_a_change_set() {
        let change = write("/etc/key", Content::redacted(b"hunter2 is the plaintext"));
        let answer = AtomAnswer::new(&atom("/etc/key", "key"), false, Some(change));
        let change_set = ChangeSet::new(vec![answer], vec![]);

        let wire = serde_json::to_string(&change_set).expect("a change set encodes");

        assert!(!wire.contains("hunter2"), "{wire}");
        let wire: Value = serde_json::from_str(&wire).expect("the wire is JSON");
        let after = &wire["answers"][0]["answer"]["Change"]["change"]["File"]["Write"]["after"];
        assert_eq!(after["Redacted"]["len"], 24, "{after}");
    }
}
