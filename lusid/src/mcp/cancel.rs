//! Who is asked before a tool cancels a run, and what the server asks.
//!
//! Two tools cancel, and which one a call is of says whether a person is
//! asked, as it does for the two tools that apply. `dev_run_cancel` takes
//! the way of the dev VM alone and asks nobody. `run_cancel` reaches the
//! machine itself, and tells no run to stop unless a person was asked
//! about this call and said yes: the server asks for itself, as the apply
//! tool does, and [`Cancels`] keeps each ask that is open.
//!
//! [`asks`] reads whether a cancel asks off the way in it takes, and the
//! server's one road to a cancel holds every call to it. So no cancel
//! that asks nobody reaches a machine itself, whichever tool it came by.

use rmcp::model::InputResponses;
use thiserror::Error;

use super::apply::{NotYes, said_yes};
use super::ask::Asks;
use crate::reach::WayIn;

/// The one field of the ask's form, which a yes holds as `true`.
pub const CANCEL: &str = "cancel";

/// Whether a cancel that takes `way` asks a person first. One in a dev VM
/// asks nobody: an agent is free to apply there, and so to stop what runs
/// there. One that reaches a machine itself asks, on this machine and
/// over SSH: the run may be one the operator started at their own
/// terminal.
pub fn asks(way: WayIn) -> bool {
    match way {
        WayIn::Dev => false,
        WayIn::Local | WayIn::Remote | WayIn::Strict => true,
    }
}

/// Proof that a person said yes to an ask of the server's own about a
/// cancel: only [`Closed::yes`] makes one.
#[derive(Debug)]
pub struct PersonSaidYes(());

/// Whether a cancel by `way` may go on, where `yes` is the proof that a
/// person said yes to it, if one did: a cancel that asks goes on only
/// with a yes.
pub fn may_go(way: WayIn, yes: Option<&PersonSaidYes>) -> bool {
    !asks(way) || yes.is_some()
}

/// Why a call of `run_cancel` that answers an ask cancels nothing. Its
/// message is a tool error's text.
#[derive(Error, Debug, PartialEq, Eq)]
pub enum Refused {
    /// The call's state names no ask that is open for the run: it is none
    /// this server made, it was answered before, or a later ask about a
    /// run of the machine took its place. An ask is good for one answer,
    /// and the caller calls the tool again to be asked again.
    #[error("the call answers no ask that is open for the run {run} of machine {machine:?}")]
    NoSuchAsk { machine: String, run: String },

    /// The machine's entry in `lusid.toml` changed between the ask and its
    /// answer, so that the cancel would reach somewhere other than the ask
    /// said. A yes is to what its ask showed.
    #[error(
        "machine {machine:?} is no longer reached as the ask said: the ask said {asked:?}, and its entry now says {now:?}"
    )]
    ReachedAnotherWay {
        machine: String,
        asked: String,
        now: String,
    },

    /// The ask was answered, and not with a yes.
    #[error("the cancel was not approved: {0}")]
    NotApproved(#[source] NotYes),
}

/// An ask that is open: the run it is about, and where the ask said that
/// run's machine is reached.
#[derive(Debug)]
struct Ask {
    machine: String,
    run: String,
    reached: String,
}

/// The asks `run_cancel` has open, each under its state. One is open for
/// a machine at a time, so they are bounded by the machines of
/// `lusid.toml`: a caller looks the machine up before it opens one.
#[derive(Debug, Default)]
pub struct Cancels {
    asks: Asks<Ask>,
}

impl Cancels {
    /// Open an ask about canceling the run `run` of `machine`, under
    /// `state`, a word no caller could guess, where the ask says the
    /// machine is reached as `reached` has it. An ask that was open for
    /// the machine is closed.
    pub fn open(&mut self, machine: &str, run: &str, state: String, reached: String) {
        self.asks.close_each(|ask| ask.machine == machine);
        let ask = Ask {
            machine: machine.to_owned(),
            run: run.to_owned(),
            reached,
        };
        self.asks.open(state, ask);
    }

    /// Close the ask `state` names, and return it where the call that
    /// answers names the ask's own machine and run. The ask is found by
    /// its state alone and closed there, whatever the call names, so a
    /// caller closes it before it does anything that may fail.
    pub fn close(&mut self, machine: &str, run: &str, state: &str) -> Result<Closed, Refused> {
        let no_such_ask = || Refused::NoSuchAsk {
            machine: machine.to_owned(),
            run: run.to_owned(),
        };
        let ask = self.asks.close(state).ok_or_else(no_such_ask)?;
        if (ask.machine.as_str(), ask.run.as_str()) != (machine, run) {
            return Err(no_such_ask());
        }
        Ok(Closed {
            machine: ask.machine,
            reached: ask.reached,
        })
    }
}

/// An ask that was closed by its answer, which counts only where the
/// machine is still reached as the ask said.
#[derive(Debug)]
pub struct Closed {
    machine: String,
    reached: String,
}

impl Closed {
    /// The yes this ask's answer holds, where it holds one: the machine
    /// is still reached where the ask said, `now` being where its entry
    /// has it as the answer comes, and `responses` hold the form accepted
    /// with [`CANCEL`] set to true.
    pub fn yes(
        self,
        now: &str,
        responses: Option<&InputResponses>,
    ) -> Result<PersonSaidYes, Refused> {
        if self.reached != now {
            return Err(Refused::ReachedAnotherWay {
                machine: self.machine,
                asked: self.reached,
                now: now.to_owned(),
            });
        }
        said_yes(responses, CANCEL).map_err(Refused::NotApproved)?;
        Ok(PersonSaidYes(()))
    }
}

/// What the server asks a person before it cancels the run `run` of
/// `machine`: the run and its machine, where the machine is reached,
/// `reached`, a sentence, and what a cancel leaves.
pub fn asking(machine: &str, run: &str, reached: &str) -> String {
    [
        &format!("lusid: cancel the run {run} of machine {machine:?}?"),
        reached,
        "A yes tells the run to stop. It cuts nothing in the middle: what the run has out \
         runs to its own end, the run starts nothing more, and it ends as aborted.",
        "What the run has changed stays changed, and a handler that its last change fires \
         may be left owed: the next apply fires it.",
    ]
    .join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use lusid_machine::Machine;
    use lusid_system::Hostname;

    use super::*;
    use crate::mcp::apply::ASK;
    use crate::reach::way_in;

    const RUN: &str = "20261206-023643-123-apply";
    const HERE: &str = "It is this machine.";

    /// An entry of `lusid.toml` for the machine `laptop`, with a `remote`
    /// or with none.
    fn entry(remote: &str) -> Machine {
        let toml = format!(
            "hostname = \"laptop\"\narch = \"x86-64\"\n\
             os = {{ type = \"linux\", linux = \"debian\", debian = 13 }}\n{remote}\n"
        );
        toml::from_str(&toml).expect("the test's entry is one")
    }

    #[test]
    fn a_cancel_in_the_dev_vm_asks_nobody_and_takes_the_dev_way_and_one_on_the_machine_asks() {
        let this: Hostname = "laptop".parse().expect("a hostname");
        // A cancel is written by a worker that reads, in a build for
        // Linux, which holds every way.
        let (linux, starts) = (lusid_system::OsKind::Linux, crate::holds::Starts::ARead);
        let entries = [entry(""), entry(r#"remote = { host = "web-a.lan" }"#)];
        for entry in &entries {
            // The dev tool's way, whatever the entry holds: the dev VM,
            // and nobody is asked.
            let in_the_vm = way_in(linux, "web", entry, true, &this, starts).expect("a way in");
            assert_eq!(in_the_vm, WayIn::Dev);
            assert!(!asks(in_the_vm));
            // The other tool's way is never the dev VM's, and asks.
            let on_the_machine =
                way_in(linux, "web", entry, false, &this, starts).expect("a way in");
            assert_ne!(on_the_machine, WayIn::Dev);
            assert!(asks(on_the_machine), "{on_the_machine:?}");
        }
    }

    #[test]
    fn a_cancel_that_reaches_a_machine_itself_goes_on_only_with_a_person_s_yes() {
        let yes = PersonSaidYes(());
        for way in [WayIn::Local, WayIn::Remote, WayIn::Strict] {
            assert!(!may_go(way, None), "{way:?}");
            assert!(may_go(way, Some(&yes)), "{way:?}");
        }
        assert!(may_go(WayIn::Dev, None));
    }

    #[test]
    fn the_ask_names_the_run_its_machine_and_where_it_is_reached_and_says_what_a_cancel_leaves() {
        assert_eq!(
            asking("web", RUN, HERE),
            format!(
                "lusid: cancel the run {RUN} of machine \"web\"?\n\
                 It is this machine.\n\
                 A yes tells the run to stop. It cuts nothing in the middle: what the run has \
                 out runs to its own end, the run starts nothing more, and it ends as aborted.\n\
                 What the run has changed stays changed, and a handler that its last change \
                 fires may be left owed: the next apply fires it."
            )
        );
        assert!(
            !asking("web", RUN, HERE).contains("--"),
            "the ask names no flag"
        );
    }

    #[test]
    fn an_ask_about_a_cancel_is_good_for_one_answer_for_its_machine_and_its_run() {
        let other = "20261206-023644-000-apply";
        let no_such_ask = |machine: &str, run: &str| Refused::NoSuchAsk {
            machine: machine.to_owned(),
            run: run.to_owned(),
        };
        let mut cancels = Cancels::default();
        let open = |cancels: &mut Cancels, machine: &str, state: &str| {
            cancels.open(machine, RUN, state.to_owned(), HERE.to_owned());
        };

        // A state no ask was opened under answers nothing, and closes
        // none.
        open(&mut cancels, "web", "s1");
        assert_eq!(
            cancels.close("web", RUN, "guessed").err(),
            Some(no_such_ask("web", RUN))
        );
        // An answer whose call names another run than its ask's is
        // refused, and has closed its ask all the same.
        assert_eq!(
            cancels.close("web", other, "s1").err(),
            Some(no_such_ask("web", other))
        );
        assert_eq!(
            cancels.close("web", RUN, "s1").err(),
            Some(no_such_ask("web", RUN))
        );
        // So has one that names another machine.
        open(&mut cancels, "web", "s2");
        assert_eq!(
            cancels.close("db", RUN, "s2").err(),
            Some(no_such_ask("db", RUN))
        );
        assert!(cancels.close("web", RUN, "s2").is_err());

        // A later ask for the machine takes the place of the one before
        // it, and leaves another machine's open.
        open(&mut cancels, "web", "s3");
        open(&mut cancels, "db", "s4");
        open(&mut cancels, "web", "s5");
        assert_eq!(
            cancels.close("web", RUN, "s3").err(),
            Some(no_such_ask("web", RUN))
        );
        assert!(cancels.close("db", RUN, "s4").is_ok());

        // The answer counts once, and only where it is a yes that comes
        // while the machine is reached as the ask said.
        let ticked = |ticked: bool| {
            let form = json!({ "action": "accept", "content": { CANCEL: ticked } });
            InputResponses::from([(ASK.to_owned(), form)])
        };
        let closed = cancels.close("web", RUN, "s5").expect("the ask is open");
        assert!(closed.yes(HERE, Some(&ticked(true))).is_ok());
        assert!(cancels.close("web", RUN, "s5").is_err());
        open(&mut cancels, "web", "s6");
        let elsewhere = "It is reached over SSH, at root@other.lan:22.";
        let closed = cancels.close("web", RUN, "s6").expect("the ask is open");
        assert_eq!(
            closed.yes(elsewhere, Some(&ticked(true))).err(),
            Some(Refused::ReachedAnotherWay {
                machine: "web".to_owned(),
                asked: HERE.to_owned(),
                now: elsewhere.to_owned(),
            })
        );
        open(&mut cancels, "web", "s7");
        let closed = cancels.close("web", RUN, "s7").expect("the ask is open");
        assert_eq!(
            closed.yes(HERE, Some(&ticked(false))).err(),
            Some(Refused::NotApproved(NotYes::NotTicked(CANCEL)))
        );
    }
}
