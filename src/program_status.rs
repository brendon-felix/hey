//! OSC 7501 Program Status Protocol, emitted by the terminal following a turn,
//! not by the host running it. Reports need no capability probe or reply.

use std::io::{self, IsTerminal, Write};

use base64::{Engine, engine::general_purpose::STANDARD};

use crate::{protocol::Ask, turn::Outcome};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    Idle,
    Working,
    Permission,
    Question,
    Done,
    Error,
}

impl State {
    fn sequence(self) -> String {
        let (state, detail) = match self {
            Self::Idle => ("idle", None),
            Self::Working => ("working", None),
            Self::Done => ("done", None),
            Self::Error => ("error", None),
            Self::Permission => ("blocked", Some(("permission", "Waiting for approval"))),
            Self::Question => ("blocked", Some(("question", "Waiting for an answer"))),
        };
        let mut report = format!("\x1b]7501;state={state}:app=hey");
        if let Some((kind, message)) = detail {
            // Terminal apps can show this in desktop notifications. Don't send
            // tool arguments, paths, question text, or other conversation data.
            report.push_str(&format!(":kind={kind}:msg={}", STANDARD.encode(message)));
        }
        report.push_str("\x1b\\");
        report
    }
}

pub struct Reporter {
    enabled: bool,
    last: Option<State>,
}

impl Reporter {
    pub fn terminal() -> Self {
        Self {
            enabled: io::stdin().is_terminal()
                && io::stdout().is_terminal()
                && std::env::var_os("TERM").as_deref() != Some("dumb".as_ref()),
            last: None,
        }
    }

    pub fn idle(&mut self) {
        self.report(State::Idle);
    }

    pub fn working(&mut self) {
        self.report(State::Working);
    }

    pub fn blocked(&mut self, ask: &Ask) {
        self.report(match ask {
            Ask::Question { .. } => State::Question,
            Ask::Tool { .. } | Ask::Directory { .. } | Ask::Plan { .. } => State::Permission,
        });
    }

    pub fn finish(&mut self, outcome: Outcome) {
        self.report(match outcome {
            Outcome::Answered => State::Done,
            Outcome::Interrupted => State::Idle,
            Outcome::Failed => State::Error,
        });
    }

    fn report(&mut self, state: State) {
        self.write(state, &mut io::stdout().lock());
    }

    fn write(&mut self, state: State, out: &mut impl Write) {
        if self.enabled
            && self.last != Some(state)
            && out.write_all(state.sequence().as_bytes()).is_ok()
            && out.flush().is_ok()
        {
            self.last = Some(state);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn root_reports_use_the_spec_wire_format() {
        for (state, value) in [
            (State::Idle, "idle"),
            (State::Working, "working"),
            (State::Done, "done"),
            (State::Error, "error"),
        ] {
            assert_eq!(
                state.sequence(),
                format!("\x1b]7501;state={value}:app=hey\x1b\\")
            );
        }
        assert_eq!(
            State::Permission.sequence(),
            "\x1b]7501;state=blocked:app=hey:kind=permission:msg=V2FpdGluZyBmb3IgYXBwcm92YWw=\x1b\\"
        );
        assert_eq!(
            State::Question.sequence(),
            "\x1b]7501;state=blocked:app=hey:kind=question:msg=V2FpdGluZyBmb3IgYW4gYW5zd2Vy\x1b\\"
        );
    }

    #[test]
    fn reports_only_transitions_and_never_writes_when_disabled() {
        for enabled in [true, false] {
            let mut reporter = Reporter {
                enabled,
                last: None,
            };
            let mut out = Vec::new();
            for state in [
                State::Working,
                State::Working,
                State::Question,
                State::Working,
                State::Done,
            ] {
                reporter.write(state, &mut out);
            }
            let expected = if enabled {
                [State::Working, State::Question, State::Working, State::Done]
                    .map(State::sequence)
                    .concat()
            } else {
                String::new()
            };
            assert_eq!(out, expected.into_bytes());
        }
    }
}
