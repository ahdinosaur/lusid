//! What the apply tool keeps between two calls, and what it asks a person.
//!
//! The tool applies a change set the session's own `plan_preview` gave, and
//! no other: [`Previewed`] keeps the newest one for each machine and each
//! of its two targets, the machine itself and its dev VM. A preview's
//! result is text, so no client can hand a change set back, and the one the
//! server shows a person is the one the apply is held to.
//!
//! No run starts unless a person was asked about this call and said yes.
//! The server asks for itself, by the protocol's `input_required`: its
//! first answer to a call holds the ask, [`asking`], and a state that names
//! it, and the client sends the call again with the answer and that state.
//! The state is a word of the server's own making, kept here and good for
//! one answer, so a yes counts only where it answers an ask this server
//! made, for this machine and this change set. Everything else is a
//! [`Refused`], and a refusal starts nothing.

use std::collections::BTreeMap;

use rmcp::model::{ElicitResult, ElicitationAction, InputResponses};
use serde_json::Value;
use thiserror::Error;

use lusid_apply_stdio::{Answer, ChangeSet};

use super::ask::Asks;
use super::bound;
use crate::tui::{counts_in_words, kind_of_change, left_by};

/// The key the ask stands under among a result's input requests, and its
/// answer among a retry's input responses.
pub const ASK: &str = "approve";

/// The one field of the ask's form, which a yes holds as `true`.
pub const APPLY: &str = "apply";

/// Why a call of the apply tool starts no run. Its message is a tool
/// error's text.
#[derive(Error, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The session keeps no change set for the machine: no `plan_preview`
    /// of it has succeeded since the server started. The caller previews
    /// the machine, and hands the tool the digest that preview returns.
    #[error("no change set is kept for {}: call `plan_preview` for it first", target_words(.machine, *.dev))]
    NonePreviewed { machine: String, dev: bool },

    /// The change set the session keeps for the machine is another one: a
    /// later `plan_preview` replaced the one named, or the digest is none
    /// this server gave. Only the newest preview of a machine can be
    /// applied.
    #[error(
        "the change set kept for {} is {kept}, and the call names {named}",
        target_words(.machine, *.dev)
    )]
    AnotherChangeSet {
        machine: String,
        dev: bool,
        kept: String,
        named: String,
    },

    /// The call's state names no ask that is open for the machine: it is
    /// none this server made, it was answered before, or a later ask or a
    /// later preview of the machine took its place. An ask is good for one
    /// answer, and the caller calls the tool again to be asked again.
    #[error("the call answers no ask that is open for {}", target_words(.machine, *.dev))]
    NoSuchAsk { machine: String, dev: bool },

    /// The machine's entry in `lusid.toml` changed between the ask and its
    /// answer, so that the apply would run somewhere other than the ask
    /// said. A yes is to what its ask showed.
    #[error(
        "{} is no longer reached as the ask said: the ask said {asked:?}, and its entry now says {now:?}",
        target_words(.machine, *.dev)
    )]
    ReachedAnotherWay {
        machine: String,
        dev: bool,
        asked: String,
        now: String,
    },

    /// The ask was answered, and not with a yes.
    #[error("the apply was not approved: {0}")]
    NotApproved(#[source] NotYes),
}

/// How an answer to the ask is no yes.
#[derive(Error, Debug, PartialEq, Eq)]
pub enum NotYes {
    /// The retry holds no answer under [`ASK`].
    #[error("the call holds no answer to the ask")]
    NoAnswer,

    /// What stands under [`ASK`] is no answer to a form.
    #[error("the answer to the ask does not read as one: {0}")]
    Unread(String),

    /// The person said no.
    #[error("the ask was declined")]
    Declined,

    /// The form was closed with no choice made.
    #[error("the ask was dismissed with no answer")]
    Canceled,

    /// The form was submitted without its one field, which this names,
    /// set.
    #[error("the form was submitted without `{0}` set to true")]
    NotTicked(&'static str),
}

/// A machine, or its dev VM, in the words of a refusal.
fn target_words(machine: &str, dev: bool) -> String {
    if dev {
        format!("the dev VM of machine {machine:?}")
    } else {
        format!("machine {machine:?}")
    }
}

/// An ask that is open: what it is about, and what a yes to it must come
/// with.
#[derive(Debug)]
struct Ask {
    /// The machine the ask is about, and whether its dev VM.
    machine: String,
    dev: bool,

    /// Where the ask said the apply would run ([`asking`]'s `reached`).
    reached: String,
}

/// The change sets the session's previews gave, the newest for each machine
/// and each of its two targets: `true` is the machine's dev VM. So what is
/// kept is bounded by the machines of `lusid.toml`, and a change set that a
/// later preview replaced can no longer be applied.
///
/// And the asks that are open, each under its state, the word the server
/// gave it and its answer hands back. One is open for a target at a time,
/// about the change set kept for that target, so they are bounded as the
/// change sets are.
#[derive(Debug, Default)]
pub struct Previewed {
    by_target: BTreeMap<(String, bool), ChangeSet>,
    asks: Asks<Ask>,
}

impl Previewed {
    /// Keep `change_set` as what the newest preview of `machine` gave, in
    /// its dev VM where `dev` is set. It takes the place of the one kept
    /// before, and closes the ask that was open for that one. A preview
    /// that failed gave none, and changes nothing here.
    pub fn keep(&mut self, machine: &str, dev: bool, change_set: ChangeSet) {
        self.close_the_ask_of(machine, dev);
        self.by_target.insert((machine.to_owned(), dev), change_set);
    }

    /// Open an ask about applying the change set `digest` names to
    /// `machine`, under `state`, a word no caller could guess, where the
    /// ask says the apply would run as `reached` has it. Returns the
    /// change set to ask about. An ask that was open for the machine is
    /// closed: one is open at a time.
    pub fn open(
        &mut self,
        machine: &str,
        dev: bool,
        digest: &str,
        state: String,
        reached: String,
    ) -> Result<&ChangeSet, Refused> {
        self.named(machine, dev, digest)?;
        self.close_the_ask_of(machine, dev);
        let ask = Ask {
            machine: machine.to_owned(),
            dev,
            reached,
        };
        self.asks.open(state, ask);
        self.named(machine, dev, digest)
    }

    /// Close the ask `state` names, and return what it asked about: the
    /// change set, and where the ask said the apply would run. The call
    /// that answers must name the ask's own machine and `dev`, and the
    /// change set kept for them by its `digest`.
    ///
    /// The ask is found by its state alone and closed there, whatever the
    /// call names and whatever comes of the rest of the caller's work. So
    /// a state is good for one answer, and a caller closes the ask before
    /// it does anything that may fail. A state that names no ask closes
    /// none.
    pub fn close(
        &mut self,
        machine: &str,
        dev: bool,
        digest: &str,
        state: &str,
    ) -> Result<Closed, Refused> {
        let no_such_ask = || Refused::NoSuchAsk {
            machine: machine.to_owned(),
            dev,
        };
        let ask = self.asks.close(state).ok_or_else(no_such_ask)?;
        if (ask.machine.as_str(), ask.dev) != (machine, dev) {
            return Err(no_such_ask());
        }
        let change_set = self.named(machine, dev, digest)?.clone();
        Ok(Closed {
            change_set,
            machine: ask.machine,
            dev,
            reached: ask.reached,
        })
    }

    /// Close the ask that is open for `machine`, where one is.
    fn close_the_ask_of(&mut self, machine: &str, dev: bool) {
        self.asks
            .close_each(|ask| (ask.machine.as_str(), ask.dev) == (machine, dev));
    }

    /// The change set kept for `machine`, where it is the one `digest`
    /// names.
    pub fn named(&self, machine: &str, dev: bool, digest: &str) -> Result<&ChangeSet, Refused> {
        let Some(kept) = self.by_target.get(&(machine.to_owned(), dev)) else {
            return Err(Refused::NonePreviewed {
                machine: machine.to_owned(),
                dev,
            });
        };
        if kept.digest() != digest {
            return Err(Refused::AnotherChangeSet {
                machine: machine.to_owned(),
                dev,
                kept: kept.digest().to_owned(),
                named: digest.to_owned(),
            });
        }
        Ok(kept)
    }
}

/// An ask that was closed by its answer: what it asked about, which is
/// the answer's only where the apply would still run where the ask said.
#[derive(Debug)]
pub struct Closed {
    change_set: ChangeSet,
    machine: String,
    dev: bool,

    /// Where the ask said the apply would run.
    reached: String,
}

impl Closed {
    /// The change set the ask was about, where the apply would still run
    /// where the ask said: `now` is where the machine's entry has it run
    /// as the answer comes.
    pub fn still_reached(self, now: &str) -> Result<ChangeSet, Refused> {
        if self.reached != now {
            return Err(Refused::ReachedAnotherWay {
                machine: self.machine,
                dev: self.dev,
                asked: self.reached,
                now: now.to_owned(),
            });
        }
        Ok(self.change_set)
    }
}

/// What the server asks a person before it applies `change_set` to
/// `machine`: what the yes is to. The machine and where the apply would
/// run, `reached`, a sentence. The digest, how many atoms would change and
/// how many items' handlers would fire, as the plain log counts them, the
/// names of the change set's selection where it covers a part of the plan,
/// then the key of each thing the apply would remove, then the key of
/// each atom that would change, with the kind of its
/// change, then the path of each item whose handlers the apply before
/// left owed and this one would fire, with the run that left them.
///
/// The keys are listed as far as [`bound::MAX_TEXT_BYTES`], each whole, and
/// the line after them says how many of how many were listed where that is
/// not all of them, and so are the items. A digest alone tells a person
/// nothing.
pub fn asking(
    machine: &str,
    dev: bool,
    reached: &str,
    change_set: &ChangeSet,
) -> Result<String, serde_json::Error> {
    let changes: Vec<String> = change_set
        .answers()
        .iter()
        .filter_map(|answer| match &answer.answer {
            Answer::Change { kind, .. } => {
                Some(format!("{} {}", kind_of_change(*kind), answer.atom))
            }
            Answer::NoChange {} | Answer::Unknown { .. } | Answer::Failed { .. } => None,
        })
        .collect();
    let mut lines = vec![
        format!(
            "lusid: apply a change set to {}?",
            target_words(machine, dev)
        ),
        reached.to_owned(),
        format!("Change set {}", change_set.digest()),
        format!("{}.", counts_in_words(change_set)),
    ];
    let selection: Vec<String> = change_set
        .selection()
        .iter()
        .map(ToString::to_string)
        .collect();
    if !selection.is_empty() {
        lines.push(format!(
            "It covers the part of the plan that {} selects, and what that requires.",
            selection.join(", ")
        ));
    }
    if let Some(side) = change_set.side() {
        lines.push(format!(
            "It is of {} alone: the apply leaves each atom of {}.",
            side.words(),
            side.other().words()
        ));
    }
    if change_set.count_unknown() > 0 {
        lines.push(
            "An unknown atom that turns out to change is not in this approval: \
             the run stops there, as one that needs approval."
                .to_owned(),
        );
    }
    // A removal deletes, and is made first: it is listed first.
    let removals: Vec<String> = change_set
        .removals()
        .iter()
        .map(|removed| format!("{} {}", kind_of_change(removed.kind), removed.key))
        .collect();
    lines.extend(listed(
        "The things lusid made that it would remove first, which the plan stopped naming:",
        &removals,
    )?);
    lines.extend(listed("The atoms that would change:", &changes)?);
    // A handler left owed fires whether or not an atom changes, so no
    // key above names it.
    let owed: Vec<String> = change_set
        .handlers()
        .iter()
        .filter_map(|handler| Some(left_by(&handler.item, handler.owed.as_ref()?)))
        .collect();
    lines.extend(listed("The handlers left owed that it would fire:", &owed)?);
    lines.push(
        "A yes starts the apply, held to exactly this change set: \
         it stops before any change that is not in it."
            .to_owned(),
    );
    Ok(lines.join("\n"))
}

/// The lines of the ask that list `items` under `heading`: each whole, as
/// far as [`bound::MAX_TEXT_BYTES`], then a line that says how many of how
/// many were listed where that is not all of them. None for no item.
fn listed(heading: &str, items: &[String]) -> Result<Vec<String>, serde_json::Error> {
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let (fit, cut) = bound::fit(items, bound::MAX_TEXT_BYTES)?;
    let mut lines = vec![heading.to_owned()];
    lines.extend(fit.iter().filter_map(Value::as_str).map(str::to_owned));
    if let Some(cut) = cut {
        lines.push(format!(
            "(The first {} of {}. `plan_preview` lists each.)",
            cut.returned, cut.total
        ));
    }
    Ok(lines)
}

/// Whether a retry's `responses` hold a yes to an ask whose form has the
/// one field `field`, as [`APPLY`]: the form under [`ASK`] was accepted
/// with that field set to true. Anything else is no yes, and says which.
pub fn said_yes(responses: Option<&InputResponses>, field: &'static str) -> Result<(), NotYes> {
    let answer = responses
        .and_then(|responses| responses.get(ASK))
        .ok_or(NotYes::NoAnswer)?;
    let answer: ElicitResult = serde_json::from_value(answer.clone())
        .map_err(|error| NotYes::Unread(error.to_string()))?;
    match answer.action {
        ElicitationAction::Accept => {}
        ElicitationAction::Decline => return Err(NotYes::Declined),
        ElicitationAction::Cancel => return Err(NotYes::Canceled),
        // An action this server does not know is no yes.
        _ => return Err(NotYes::Declined),
    }
    let ticked = answer
        .content
        .as_ref()
        .and_then(|content| content.get(field));
    match ticked {
        Some(Value::Bool(true)) => Ok(()),
        _ => Err(NotYes::NotTicked(field)),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use lusid_apply_stdio::{AtomAnswer, FiredHandler, RunName};
    use lusid_operation::Operation;
    use lusid_operation::operations::file::FilePath;
    use lusid_operation::operations::systemd::SystemdOperation;
    use lusid_plan::Atom;
    use lusid_resource::file::{FileChange, FileResource};
    use lusid_resource::{AtomKey, Resource, ResourceChange};

    use super::*;

    /// Where the asks of these tests say an apply would run.
    const HERE: &str = "It is this machine.";

    /// The atom that holds the file at `path` absent.
    fn absent(path: &str) -> Atom {
        let resource = Resource::File(FileResource::Absent {
            path: FilePath::new(path),
            sudo: false,
        });
        Atom::of(resource, "www".parse().expect("the test's path is one"))
    }

    /// A change set that removes the file at each of `paths`.
    fn removing(paths: &[String]) -> ChangeSet {
        let answers = paths
            .iter()
            .map(|path| {
                let change = ResourceChange::File(FileChange::Remove {
                    path: FilePath::new(path),
                    sudo: false,
                });
                AtomAnswer::new(&absent(path), false, Some(change))
            })
            .collect();
        ChangeSet::new(answers, Vec::new())
    }

    fn responses(answer: Value) -> InputResponses {
        InputResponses::from([(ASK.to_owned(), answer)])
    }

    #[test]
    fn the_ask_holds_the_machine_the_digest_the_counts_and_each_key_that_changes() {
        let reload = Operation::Systemd(SystemdOperation::Reload {
            name: "nginx.service".into(),
            user: false,
        });
        let change_set = ChangeSet::new(
            vec![
                AtomAnswer::new(&absent("/srv/a"), false, None),
                AtomAnswer::new(
                    &absent("/srv/b"),
                    false,
                    Some(ResourceChange::File(FileChange::Remove {
                        path: FilePath::new("/srv/b"),
                        sudo: false,
                    })),
                ),
                AtomAnswer::unknown(&absent("/srv/c"), true, Vec::new()),
            ],
            vec![FiredHandler {
                item: "www".parse().expect("a path"),
                atoms: vec![AtomKey::new("file", "/srv/b")],
                operations: vec![reload],
                left_offline: vec![],
                owed: None,
            }],
        );

        let on_the_machine = asking("web", false, HERE, &change_set).expect("the ask encodes");
        let in_the_vm = asking("web", true, HERE, &change_set).expect("the ask encodes");

        assert_eq!(
            on_the_machine,
            format!(
                "lusid: apply a change set to machine \"web\"?\n\
                 It is this machine.\n\
                 Change set {}\n\
                 1 of 3 atom(s) would change, 1 unknown, 1 handler(s) would fire.\n\
                 An unknown atom that turns out to change is not in this approval: \
                 the run stops there, as one that needs approval.\n\
                 The atoms that would change:\n\
                 removed file:/srv/b\n\
                 A yes starts the apply, held to exactly this change set: \
                 it stops before any change that is not in it.",
                change_set.digest()
            )
        );
        assert!(
            in_the_vm.starts_with("lusid: apply a change set to the dev VM of machine \"web\"?\n"),
            "{in_the_vm}"
        );
    }

    /// A removal deletes, so the ask a yes is given to names each thing
    /// the change set removes, ahead of the atoms that would change, and
    /// its counts count it.
    #[test]
    fn the_ask_names_each_thing_the_change_set_removes_before_the_atoms_that_would_change() {
        let change = ResourceChange::File(FileChange::Remove {
            path: FilePath::new("/srv/old"),
            sudo: false,
        });
        let removed = lusid_apply_stdio::RemovedChange::new(
            AtomKey::new("file", "/srv/old"),
            vec!["www/old".parse().expect("a path")],
            change,
        );
        let change_set = removing(&["/srv/b".to_owned()]).with_removals(vec![removed]);

        let ask = asking("web", false, HERE, &change_set).expect("the ask encodes");

        assert!(
            ask.contains(
                "1 of 1 atom(s) would change, 0 handler(s) would fire, 1 thing(s) lusid made \
                 would be removed.\n\
                 The things lusid made that it would remove first, which the plan stopped \
                 naming:\n\
                 removed file:/srv/old\n\
                 The atoms that would change:\n\
                 removed file:/srv/b\n"
            ),
            "{ask}"
        );
    }

    #[test]
    fn the_ask_of_a_change_set_of_a_part_names_its_selection() {
        let names = vec!["www".parse().expect("a path")];
        let answers = vec![AtomAnswer::new(&absent("/srv/a"), false, None)];
        let change_set = ChangeSet::of_selection(names, answers, Vec::new());

        let ask = asking("web", false, HERE, &change_set).expect("the ask encodes");

        assert!(
            ask.contains(
                "0 of 1 atom(s) would change, 0 handler(s) would fire.\n\
                 It covers the part of the plan that www selects, and what that requires.\n\
                 A yes starts the apply"
            ),
            "{ask}"
        );
    }

    #[test]
    fn the_ask_of_a_change_set_of_a_side_names_the_side_and_what_the_apply_leaves() {
        let answers = vec![AtomAnswer::new(&absent("/srv/a"), false, None)];
        let change_set =
            ChangeSet::new(answers, Vec::new()).of_side(Some(lusid_apply_stdio::Side::Machine));

        let ask = asking("web", false, HERE, &change_set).expect("the ask encodes");

        assert!(
            ask.contains(
                "0 of 1 atom(s) would change, 0 handler(s) would fire.\n\
                 It is of the machine's side alone: the apply leaves each atom of the user's \
                 side.\n\
                 A yes starts the apply"
            ),
            "{ask}"
        );
    }

    #[test]
    fn an_ask_of_many_changes_lists_whole_keys_to_its_bound_and_says_where_it_cut() {
        let paths: Vec<String> = (0..400).map(|at| format!("/srv/{at:0100}")).collect();
        let change_set = removing(&paths);

        let ask = asking("web", false, HERE, &change_set).expect("the ask encodes");

        let listed: Vec<&str> = ask
            .lines()
            .filter(|line| line.starts_with("removed file:"))
            .collect();
        assert!(!listed.is_empty() && listed.len() < 400, "{}", listed.len());
        for (line, path) in listed.iter().zip(&paths) {
            assert_eq!(*line, format!("removed file:{path}"), "each key whole");
        }
        let said = format!(
            "(The first {} of 400. `plan_preview` lists each.)",
            listed.len()
        );
        assert!(ask.contains(&said), "{ask}");
        assert!(
            ask.contains("400 of 400 atom(s) would change"),
            "the counts are of the whole change set: {ask}"
        );
        // The list's bound and a few lines of a fixed length.
        assert!(
            ask.len() < bound::MAX_TEXT_BYTES + 1024,
            "{} bytes",
            ask.len()
        );
    }

    /// A change set with no change and handlers left owed is one to
    /// apply: the ask names each such item, whole, with the run that left
    /// it, to the list's bound, and says where it cut. A handler a change
    /// fires is not named there.
    #[test]
    fn an_ask_names_each_handler_left_owed_with_its_run_to_its_bound_and_says_where_it_cut() {
        let run: RunName = "20261206-023643-123-apply".parse().expect("a run's name");
        let fired = |item: &str, owed: Option<RunName>| FiredHandler {
            item: item.parse().expect("a path"),
            atoms: vec![AtomKey::new("file", "/srv/a")],
            operations: vec![],
            left_offline: vec![],
            owed,
        };
        let items: Vec<String> = (0..400).map(|at| format!("i{at:0100}")).collect();
        let mut handlers: Vec<FiredHandler> = items
            .iter()
            .map(|item| fired(item, Some(run.clone())))
            .collect();
        handlers.push(fired("www", None));
        let change_set = ChangeSet::new(
            vec![AtomAnswer::new(&absent("/srv/a"), false, None)],
            handlers,
        );

        let ask = asking("web", false, HERE, &change_set).expect("the ask encodes");

        assert!(
            ask.contains(
                "0 of 1 atom(s) would change, 401 handler(s) would fire.\n\
                 The handlers left owed that it would fire:\n"
            ),
            "{ask}"
        );
        assert!(!ask.contains("The atoms that would change"), "{ask}");
        let named: Vec<&str> = ask.lines().filter(|line| line.starts_with('i')).collect();
        assert!(!named.is_empty() && named.len() < 400, "{}", named.len());
        for (line, item) in named.iter().zip(&items) {
            assert_eq!(*line, format!("{item} (left owed by the run {run})"));
        }
        let said = format!(
            "(The first {} of 400. `plan_preview` lists each.)",
            named.len()
        );
        assert!(ask.contains(&said), "{ask}");
        assert!(!ask.contains("www (left owed"), "{ask}");
    }

    #[test]
    fn only_an_accepted_form_with_apply_set_to_true_is_a_yes() {
        let yes = responses(json!({ "action": "accept", "content": { "apply": true } }));
        assert_eq!(said_yes(Some(&yes), APPLY), Ok(()));

        let cases = [
            (None, NotYes::NoAnswer),
            (
                Some(InputResponses::from([(
                    "other".to_owned(),
                    json!({ "action": "accept" }),
                )])),
                NotYes::NoAnswer,
            ),
            (
                Some(responses(json!({ "action": "decline" }))),
                NotYes::Declined,
            ),
            (
                Some(responses(json!({ "action": "cancel" }))),
                NotYes::Canceled,
            ),
            // A form a client sent back as it came, with the field's
            // default.
            (
                Some(responses(
                    json!({ "action": "accept", "content": { "apply": false } }),
                )),
                NotYes::NotTicked(APPLY),
            ),
            (
                Some(responses(json!({ "action": "accept" }))),
                NotYes::NotTicked(APPLY),
            ),
            (
                Some(responses(
                    json!({ "action": "accept", "content": { "apply": "true" } }),
                )),
                NotYes::NotTicked(APPLY),
            ),
        ];
        for (responses, expected) in cases {
            assert_eq!(
                said_yes(responses.as_ref(), APPLY),
                Err(expected),
                "{responses:?}"
            );
        }
        let unread = said_yes(Some(&responses(json!("yes"))), APPLY);
        // A yes to another ask's field is none to this one's.
        assert_eq!(
            said_yes(Some(&yes), "cancel"),
            Err(NotYes::NotTicked("cancel"))
        );
        assert!(matches!(unread, Err(NotYes::Unread(_))), "{unread:?}");
    }

    #[test]
    fn an_ask_is_good_for_one_answer_for_its_machine_and_its_change_set() {
        let change_set = removing(&["/srv/a".to_owned()]);
        let digest = change_set.digest().to_owned();
        let other = removing(&["/srv/b".to_owned()]);
        let no_such_ask = |machine: &str, dev| Refused::NoSuchAsk {
            machine: machine.to_owned(),
            dev,
        };
        let mut previewed = Previewed::default();

        // Nothing is kept until a preview gave it.
        assert_eq!(
            previewed
                .open("web", false, &digest, "s0".to_owned(), HERE.to_owned())
                .err(),
            Some(Refused::NonePreviewed {
                machine: "web".to_owned(),
                dev: false
            })
        );
        previewed.keep("web", false, change_set.clone());
        // A digest that names another change set.
        assert_eq!(
            previewed
                .open(
                    "web",
                    false,
                    other.digest(),
                    "s0".to_owned(),
                    HERE.to_owned()
                )
                .err(),
            Some(Refused::AnotherChangeSet {
                machine: "web".to_owned(),
                dev: false,
                kept: digest.clone(),
                named: other.digest().to_owned(),
            })
        );
        // The machine's dev VM is another target, with nothing kept.
        assert!(
            previewed
                .open("web", true, &digest, "s0".to_owned(), HERE.to_owned())
                .is_err()
        );

        // A state no ask was opened under answers nothing, and closes
        // none.
        previewed
            .open("web", false, &digest, "s1".to_owned(), HERE.to_owned())
            .expect("the change set kept is the one named");
        assert_eq!(
            previewed.close("web", false, &digest, "guessed").err(),
            Some(no_such_ask("web", false))
        );
        // An answer whose call names another machine than its ask's is
        // refused, and has closed its ask all the same.
        assert_eq!(
            previewed.close("db", false, &digest, "s1").err(),
            Some(no_such_ask("db", false))
        );
        assert_eq!(
            previewed.close("web", false, &digest, "s1").err(),
            Some(no_such_ask("web", false))
        );
        // A later ask takes the place of the one before it, and the answer
        // to the earlier one leaves the later one open.
        previewed
            .open("web", false, &digest, "s2".to_owned(), HERE.to_owned())
            .expect("asked again");
        previewed
            .open("web", false, &digest, "s3".to_owned(), HERE.to_owned())
            .expect("asked again");
        assert_eq!(
            previewed.close("web", false, &digest, "s2").err(),
            Some(no_such_ask("web", false))
        );

        // The answer names the change set that was asked about, or none.
        assert!(matches!(
            previewed.close("web", false, other.digest(), "s3"),
            Err(Refused::AnotherChangeSet { .. })
        ));
        previewed
            .open("web", false, &digest, "s4".to_owned(), HERE.to_owned())
            .expect("asked again");
        let approved = previewed
            .close("web", false, &digest, "s4")
            .and_then(|closed| closed.still_reached(HERE));
        assert_eq!(
            approved.map(|approved| approved.digest().to_owned()),
            Ok(digest.clone())
        );
        // Once.
        assert_eq!(
            previewed.close("web", false, &digest, "s4").err(),
            Some(no_such_ask("web", false))
        );

        // The apply must still run where the ask said it would, and an
        // answer that finds it elsewhere has closed its ask all the same.
        previewed
            .open("web", false, &digest, "s6".to_owned(), HERE.to_owned())
            .expect("asked again");
        let elsewhere = "It is reached over SSH, at root@other.lan:22.";
        let closed = previewed
            .close("web", false, &digest, "s6")
            .expect("the ask that was open");
        assert_eq!(
            closed.still_reached(elsewhere).err(),
            Some(Refused::ReachedAnotherWay {
                machine: "web".to_owned(),
                dev: false,
                asked: HERE.to_owned(),
                now: elsewhere.to_owned(),
            })
        );
        assert_eq!(
            previewed.close("web", false, &digest, "s6").err(),
            Some(no_such_ask("web", false))
        );

        // A later preview closes the ask that was open for the one before.
        previewed
            .open("web", false, &digest, "s5".to_owned(), HERE.to_owned())
            .expect("asked again");
        previewed.keep("web", false, other);
        assert_eq!(
            previewed.close("web", false, &digest, "s5").err(),
            Some(no_such_ask("web", false))
        );
    }
}
