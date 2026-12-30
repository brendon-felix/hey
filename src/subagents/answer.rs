/* -------------------------------------------------------------------------- */
/*                             subagents/answer.rs                            */
/* -------------------------------------------------------------------------- */

//! A subagent's reply, streamed and tried again as the main agent's is.
//! Copilot cuts off replies that are not streamed after some minutes, and
//! splits Claude's text and tool calls into choices of which rig reads the
//! first, so a subagent that called a tool seemed to be done.

use futures::StreamExt;
use rig_agent::agent::{Agent, MultiTurnStreamItem};
use rig_agent::completion::PromptError;
use rig_core::completion::GenerationOptions;
use rig_core::message::Message;
use rig_memory::MemoryStore;

use crate::config::Thinking;
use crate::gate;
use crate::host::Record;
use crate::permissions::Reporter;
use crate::protocol::{AgentId, Event};
use crate::retry::{self, Attempts};

/// What a subagent is asked once what it did before its connection failed is
/// saved. Only its last reply is reported, so that must not be the rest of
/// one cut short.
pub const CONTINUE: &str = "The connection to you failed before you finished. Continue where you \
left off, without repeating tool calls that already ran. If you were writing your report, write \
all of it again: only your last reply is seen.";

/// A subagent ready to answer; `record` is one of its hooks.
pub struct Answer<'a, R> {
    pub agent: &'a Agent,
    pub id: &'a AgentId,
    pub store: &'a MemoryStore,
    pub record: &'a Record,
    pub thinking: Option<Thinking>,
    pub reporter: &'a R,
}

impl<R: Reporter> Answer<'_, R> {
    /// The final reply to `message`, going on from where it got to while the
    /// model fails for a reason that may pass and `attempts` are left.
    /// `resumed` is called each time what was done so far has been saved.
    /// What a failed answer did is saved too, for a follow-up to go on from.
    pub async fn to(
        &self,
        mut message: Message,
        mut attempts: Attempts,
        resumed: impl Fn(),
    ) -> Result<String, String> {
        loop {
            let error = match self.attempt(message.clone(), &mut attempts).await {
                Ok(output) => return Ok(output),
                Err(error) => error,
            };
            let told = crate::log::chain(&error);
            let retry =
                retry::transient(&error).and_then(|transient| attempts.next(transient.asked));
            let saved = match self.save(&told) {
                Ok(saved) => saved,
                Err(failure) => {
                    tracing::warn!(
                        agent = self.id.as_str(),
                        failure,
                        "cannot save a failed answer to go on from"
                    );
                    return Err(told);
                }
            };
            let Some(retry) = retry else {
                return Err(told);
            };
            if saved {
                message = Message::user(CONTINUE);
                resumed();
            }
            tracing::warn!(agent = self.id.as_str(), error = told, %retry, "subagent model call failed");
            self.reporter
                .emit(Event::Notice {
                    text: format!("{told}; {retry}"),
                })
                .await;
            tokio::time::sleep(retry.delay).await;
            self.reporter.unpaused().await;
        }
    }

    /// One try at answering `message`. The retries start counting again once
    /// a tool call's result shows the answer got somewhere.
    async fn attempt(
        &self,
        message: Message,
        attempts: &mut Attempts,
    ) -> Result<String, Box<PromptError>> {
        let runner = self
            .agent
            .prompt(message)
            .conversation(self.id.as_str())
            .tool_concurrency(gate::CONCURRENCY);
        let mut stream = match self.thinking {
            Some(thinking) => runner.options(GenerationOptions::default().reasoning(thinking)),
            None => runner,
        }
        .stream();
        let mut output = String::new();
        while let Some(item) = stream.next().await {
            match item.map_err(Box::new)? {
                MultiTurnStreamItem::ToolResult { .. } => attempts.reset(),
                MultiTurnStreamItem::FinalResponse(response) => output = response.output(),
                _ => (),
            }
        }
        Ok(output)
    }

    /// Saves what the failed answer did, if it did anything: whether it had.
    fn save(&self, reason: &str) -> Result<bool, String> {
        let said = self.record.said(reason);
        if said.len() <= 1 {
            return Ok(false);
        }
        let mut conversation =
            rig_memory::load(self.store, self.id.as_str()).map_err(|error| error.to_string())?;
        if conversation.messages().len() != self.record.held() {
            return Err("the conversation changed meanwhile".into());
        }
        conversation.extend(said);
        rig_memory::save(self.store, self.id.as_str(), &mut conversation)
            .map_err(|error| error.to_string())?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rig_agent::agent::AgentBuilder;
    use rig_core::completion::Usage;
    use rig_core::message::ToolName;
    use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
    use rig_core::tool::{DynamicTool, ToolOutput};
    use serde_json::json;

    use super::*;
    use crate::protocol::{Ask, Decision};
    use crate::retry::Backoff;

    struct Quiet;

    impl Reporter for Quiet {
        async fn emit(&self, _event: Event) {}

        async fn ask(&self, ask: Ask) -> Decision {
            panic!("unexpected question: {ask:?}");
        }

        async fn stop(&self) {}
    }

    /// What came of answering "go" with the scripted `turns`.
    struct Outcome {
        result: Result<String, String>,
        model: MockCompletionModel,
        /// How often the tool ran.
        ran: usize,
        /// How often the answer went on from what was saved.
        resumed: usize,
        saved: Vec<Message>,
    }

    async fn answer(turns: Vec<Vec<MockStreamEvent>>) -> Outcome {
        let model = MockCompletionModel::from_stream_turns(turns);
        let ran = Arc::new(AtomicUsize::new(0));
        let counted = ran.clone();
        let note = DynamicTool::new(
            ToolName::new("note").unwrap(),
            "",
            json!({ "type": "object" }),
            move |_| {
                counted.fetch_add(1, Ordering::Relaxed);
                Box::pin(async { Ok(ToolOutput::text("noted")) })
            },
        );
        let (store, record, id) = (MemoryStore::default(), Record::default(), AgentId::new());
        let agent = AgentBuilder::new(model.clone())
            .dynamic_tools(vec![note])
            .default_max_turns(9)
            .memory(store.clone())
            .add_hook(record.clone())
            .build();
        let resumed = AtomicUsize::new(0);
        let result = Answer {
            agent: &agent,
            id: &id,
            store: &store,
            record: &record,
            thinking: None,
            reporter: &Quiet,
        }
        .to(
            Message::user("go"),
            Attempts::new(Backoff::IMMEDIATE),
            || {
                resumed.fetch_add(1, Ordering::Relaxed);
            },
        )
        .await;
        let saved = rig_memory::load(&store, id.as_str()).unwrap();
        Outcome {
            result,
            model,
            ran: ran.load(Ordering::Relaxed),
            resumed: resumed.into_inner(),
            saved: saved
                .messages()
                .iter()
                .map(|message| Message::clone(message))
                .collect(),
        }
    }

    fn end() -> MockStreamEvent {
        MockStreamEvent::final_response(Usage::default())
    }

    fn call() -> Vec<MockStreamEvent> {
        vec![
            MockStreamEvent::text("I'll note it."),
            MockStreamEvent::tool_call("1", "note", json!({})),
            end(),
        ]
    }

    #[tokio::test]
    async fn text_before_a_tool_call_is_not_the_report() {
        let outcome = answer(vec![call(), vec![MockStreamEvent::text("Done."), end()]]).await;
        assert_eq!(outcome.result.as_deref(), Ok("Done."));
        assert_eq!((outcome.ran, outcome.resumed), (1, 0));
    }

    #[tokio::test]
    async fn a_reply_cut_short_goes_on_without_running_its_tools_again() {
        // A stream without its end is what a dropped connection leaves.
        let outcome = answer(vec![
            call(),
            vec![MockStreamEvent::text("The rep")],
            vec![MockStreamEvent::text("The report."), end()],
        ])
        .await;
        assert_eq!(outcome.result.as_deref(), Ok("The report."));
        assert_eq!((outcome.ran, outcome.resumed), (1, 1));
        let sent = format!("{:?}", outcome.model.requests().last().unwrap());
        assert!(sent.contains("noted") && sent.contains("The connection to you failed"));
        assert_eq!(
            outcome.saved.len(),
            6,
            "the prompt, call, result, cut reply, request to go on and report"
        );
    }

    #[tokio::test]
    async fn a_first_reply_that_never_came_is_asked_for_again_as_it_was() {
        let outcome = answer(vec![vec![], vec![MockStreamEvent::text("Done."), end()]]).await;
        assert_eq!(outcome.result.as_deref(), Ok("Done."));
        assert_eq!((outcome.resumed, outcome.saved.len()), (0, 2));
    }

    #[tokio::test]
    async fn retries_run_out_and_leave_what_was_done_for_a_follow_up() {
        let mut turns = vec![call()];
        turns.extend(std::iter::repeat_n(vec![], 9));
        let outcome = answer(turns).await;
        assert!(outcome.result.unwrap_err().contains("ended before"));
        assert_eq!(outcome.ran, 1);
        assert_eq!(outcome.model.requests().len(), 6, "two calls, four retries");
        assert!(outcome.saved.len() >= 3);
    }

    #[tokio::test]
    async fn an_error_that_will_not_pass_is_not_retried() {
        let outcome = answer(vec![vec![MockStreamEvent::error("bad request")]]).await;
        assert!(outcome.result.unwrap_err().contains("bad request"));
        assert_eq!(outcome.model.requests().len(), 1);
    }
}
