//! Stop spending model turns on identical failed calls or unchanged reads.

use std::collections::{HashMap, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::sync::{Mutex, MutexGuard, PoisonError};

use rig_agent::agent::{
    AgentHook, CompletionCallAction, CompletionCallEvent, DispatchAction, DispatchEvent,
    HookContext, OutcomeAction, OutcomeEvent,
};
use rig_agent::run::RequestPatch;
use rig_core::completion::Document;
use rig_core::message::{DocumentSourceKind, ToolChoice, ToolResultContent};
use rig_core::tool::{ToolErrorKind, ToolOutput};
use serde_json::Value;

const REPEATS: u8 = 3;
const BLOCKED: u8 = 5;

#[derive(Default)]
pub struct ProgressGuard(Mutex<State>);

#[derive(Default)]
struct State {
    calls: HashMap<u64, (u64, u8)>,
    blocked: u8,
}

impl State {
    fn blocked(&mut self, call: u64) -> bool {
        if self
            .calls
            .get(&call)
            .is_some_and(|&(_, count)| count >= REPEATS)
        {
            self.blocked = self.blocked.saturating_add(1);
            true
        } else {
            false
        }
    }

    fn observe(&mut self, call: u64, result: u64) {
        match self.calls.insert(call, (result, 1)) {
            Some((prior, count)) if prior == result => {
                self.calls.insert(call, (result, count.saturating_add(1)));
            }
            _ => self.blocked = 0,
        }
    }
}

impl ProgressGuard {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl AgentHook for ProgressGuard {
    async fn on_dispatch(&self, _ctx: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        let (Some(name), Some(args)) = (event.tool_name(), event.tool_args()) else {
            return DispatchAction::proceed();
        };
        if self.state().blocked(key(name, args)) {
            tracing::info!(tool = name, "skipped repeated tool call without progress");
            DispatchAction::skip(format!(
                "`{name}` did not run: these same arguments have repeatedly produced the same result. Use the existing result, change the input or approach, or report what is blocking you."
            ))
        } else {
            DispatchAction::proceed()
        }
    }

    async fn on_outcome(&self, _ctx: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        let (Some(name), Some(args), Some(result)) =
            (event.tool_name(), event.tool_args(), event.tool_result())
        else {
            return OutcomeAction::proceed();
        };
        // A skip's explanatory text is not an observed read result. Using
        // it as the new fingerprint would let the next repeat run again.
        if result.is_skipped() {
            return OutcomeAction::proceed();
        }
        let mut state = self.state();
        match result.error().or_else(|| result.refusal()) {
            Some(error)
                if matches!(
                    error.kind(),
                    ToolErrorKind::InvalidArgs
                        | ToolErrorKind::NotFound
                        | ToolErrorKind::PermissionDenied
                ) =>
            {
                state.observe(key(name, args), hash((error.kind(), error.message())));
            }
            None if matches!(
                name,
                "read" | "read_many" | "list" | "search" | "skill" | crate::results::CONTINUE
            ) =>
            {
                if let Some(result) = fingerprint(result.output()) {
                    state.observe(key(name, args), result);
                }
            }
            None => {
                // A write or any unclassified operation may have changed what
                // a read or a previously failing call would find next time.
                *state = State::default();
            }
            _ => {}
        }
        OutcomeAction::proceed()
    }

    async fn on_completion_call(
        &self,
        _ctx: &HookContext,
        _event: CompletionCallEvent<'_>,
    ) -> CompletionCallAction {
        if self.state().blocked < BLOCKED {
            return CompletionCallAction::continue_run();
        }
        CompletionCallAction::patch(
            RequestPatch::new()
                .tool_choice(ToolChoice::None)
                .extra_context([Document {
                    id: "tool_loop".into(),
                    text: "The harness stopped repeated tool calls that were not advancing the task. Tell the user what was completed and what remains; do not claim blocked work succeeded.".into(),
                    additional_props: Default::default(),
                }]),
        )
    }
}

fn key(name: &str, args: &str) -> u64 {
    let canonical = serde_json::from_str::<Value>(args).ok().map(|mut value| {
        value.sort_all_objects();
        value.to_string()
    });
    hash((name, canonical.as_deref().unwrap_or(args)))
}

fn hash(value: impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

fn fingerprint(output: &ToolOutput) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    for block in output.as_content() {
        std::mem::discriminant(block).hash(&mut hasher);
        match block {
            ToolResultContent::Text(text) => text.text.hash(&mut hasher),
            ToolResultContent::Json { value } => value.to_string().hash(&mut hasher),
            ToolResultContent::Image(image) => match &image.data {
                DocumentSourceKind::Base64(data) => data.hash(&mut hasher),
                DocumentSourceKind::Raw(data) => data.hash(&mut hasher),
                _ => return None,
            },
        }
    }
    Some(hasher.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_agent_does_not_dispatch_a_fourth_unchanged_read() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use rig_agent::agent::AgentBuilder;
        use rig_core::message::ToolName;
        use rig_core::test_utils::{MockCompletionModel, MockTurn};
        use rig_core::tool::DynamicTool;
        use serde_json::json;

        let model = MockCompletionModel::from_turns(
            (1..=4)
                .map(|id| MockTurn::tool_call(id.to_string(), "read", json!({"path":"x"})))
                .chain([MockTurn::text("Done")]),
        );
        let count = Arc::new(AtomicUsize::new(0));
        let reads = count.clone();
        let tool = DynamicTool::new(
            ToolName::new("read").unwrap(),
            "Read a path",
            json!({"type":"object"}),
            move |_| {
                reads.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(ToolOutput::text("unchanged")) })
            },
        );
        AgentBuilder::new(model)
            .dynamic_tools(vec![tool])
            .add_hook(ProgressGuard::default())
            .default_max_turns(6)
            .build()
            .prompt("read")
            .run()
            .await
            .unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn repeated_calls_are_keyed_by_logical_arguments_and_unchanged_results() {
        let call = key("read", r#"{"path":"x","offset":2}"#);
        let same_call = key("read", r#"{ "offset": 2, "path": "x" }"#);
        let other_call = key("read", r#"{"path":"y"}"#);
        assert_eq!(call, same_call);
        let mut state = State::default();
        state.observe(call, 1);
        state.observe(call, 1);
        assert!(!state.blocked(call));
        state.observe(call, 2);
        state.observe(call, 2);
        assert!(!state.blocked(call));
        state.observe(call, 2);
        assert!(state.blocked(same_call));
        assert!(!state.blocked(other_call));
        state.observe(other_call, 3);
        assert_eq!(state.blocked, 0);
    }
}
