use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use rig_agent::agent::AgentBuilder;
use rig_core::message::{ImageMediaType, ToolChoice, ToolName};
use rig_core::operation::Completion;
use rig_core::providers::anthropic::AnthropicConfig;
use rig_core::providers::copilot::DIALECT;
use rig_core::providers::openai::{OpenAIConfig, Route, wire::OpenAiWire};
use rig_core::test_utils::{MockCompletionModel, MockTurn};
use rig_core::tool::{DynamicTool, ToolOutput};
use rig_core::wire::{Body, Encoded, Mode, Operation, Wire};
use serde_json::{Value, json};

use super::*;
use crate::compaction::IMAGE_BYTES;

fn fixture_workspace() -> Workspace {
    let mut workspace = Workspace::new("Workspace: /fixture".into());
    workspace.add("project_instructions", Some("Run the parser tests.".into()));
    workspace
}

fn application(model: &Model) -> Present {
    Present::new(
        model,
        fixture_workspace(),
        "fixture turn metadata".into(),
        Arc::new(Notes::load(None, Arc::default())),
    )
}

fn body(encoded: Encoded) -> (Value, usize) {
    let Body::Bytes(bytes) = encoded.request.body() else {
        panic!("expected a JSON request");
    };
    (serde_json::from_slice(bytes).unwrap(), bytes.len())
}

fn encoded(
    wire: &impl Wire<Op = Completion, Payload = Encoded>,
    request: CompletionRequest,
) -> Encoded {
    let prepared = Completion::prepare(request, &wire.describe()).unwrap();
    wire.encode(prepared, Mode::Streaming).unwrap()
}

fn anthropic() -> impl Wire<Op = Completion, Payload = Encoded> {
    AnthropicConfig::new("fixture").completion("claude-haiku-4-5")
}

fn responses() -> OpenAiWire {
    OpenAiWire::new(
        OpenAIConfig::with_key(&DIALECT, "fixture").with_route(Route::Responses),
        "gpt-5.5",
    )
}

#[test]
fn adapter_cache_prefix_does_not_depend_on_turn_context() {
    let workspace = fixture_workspace();
    let request = |turn, plan, with_hint| {
        let history = [
            Message::user("previous question"),
            Message::assistant("previous reply"),
        ];
        let mut request = CompletionRequest::new("run the tests")
            .preamble(policy("fixture policy"))
            .messages(history)
            .max_tokens(1024);
        if with_hint {
            request.documents.push(Document {
                id: "turn_limit".into(),
                text: "finish this turn".into(),
                additional_props: Default::default(),
            });
        }
        present(&mut request, &workspace, turn, plan);
        assert_eq!(request.documents.len(), 2);
        assert_eq!(request.cache_points, [CachePoint::System]);
        request
    };
    let first = request("first surface", false, false);
    let second = request("second surface", true, true);

    let anthropic = anthropic();
    let a = body(encoded(&anthropic, first.clone())).0;
    let b = body(encoded(&anthropic, second.clone())).0;
    assert_eq!(a["system"], b["system"]);
    assert_eq!(a["system"][0]["cache_control"]["type"], "ephemeral");
    assert_eq!(a["messages"][0], b["messages"][0]);
    assert!(a["messages"][0].to_string().contains("/fixture"));
    assert!(!b["messages"][0].to_string().contains("finish this turn"));
    assert!(b["messages"].to_string().contains("finish this turn"));

    let copilot = responses();
    let a = body(encoded(&copilot, first)).0;
    let b = body(encoded(&copilot, second)).0;
    assert_eq!(a["instructions"], b["instructions"]);
    assert!(a.to_string().contains("fixture policy"));
    let (a, b) = (
        a["input"].as_array().unwrap(),
        b["input"].as_array().unwrap(),
    );
    assert_eq!(&a[..a.len() - 1], &b[..b.len() - 1]);
    assert!(b.last().unwrap().to_string().contains("finish this turn"));
    assert!(
        !b[..b.len() - 1]
            .iter()
            .any(|entry| entry.to_string().contains("second surface"))
    );
}

#[tokio::test]
async fn oversized_media_in_the_current_prompt_is_omitted_at_dispatch() {
    let answering = MockCompletionModel::text("done");
    let model = Model::scripted("openai/mock", answering.clone());
    let prompt = Message::User {
        content: vec![
            UserContent::text("inspect these"),
            UserContent::image_base64("x".repeat(IMAGE_BYTES + 1), Some(ImageMediaType::PNG), None),
            UserContent::image_base64("YQ==", Some(ImageMediaType::PNG), None),
        ],
    };
    AgentBuilder::new(answering.clone())
        .preamble(policy("fixture policy"))
        .add_hook(application(&model))
        .build()
        .prompt(prompt)
        .run()
        .await
        .unwrap();
    let requests = answering.requests();
    let Message::User { content } = requests[0].chat_history.last().unwrap().as_ref() else {
        panic!("expected a user prompt");
    };
    assert_eq!(
        content
            .iter()
            .filter(|part| matches!(part, UserContent::Image(_)))
            .count(),
        1
    );
    assert!(content.iter().any(
        |part| matches!(part, UserContent::Text(text) if text.text.contains("image omitted"))
    ));
    assert!(measure(&requests[0]).unwrap().0 < 16 * 1024);
}

#[tokio::test]
async fn over_budget_text_is_rejected_without_a_provider_call() {
    let answering = MockCompletionModel::text("not sent");
    let model = Model::scripted("openai/mock", answering.clone());
    let mut hook = application(&model);
    hook.input_limit = Some(256);
    let error = AgentBuilder::new(answering.clone())
        .add_hook(hook)
        .build()
        .prompt("unbounded input ".repeat(400))
        .run()
        .await
        .unwrap_err();
    assert!(
        error.to_string().contains("exceeds the context budget"),
        "{error}"
    );
    assert_eq!(answering.request_count(), 0);
}

// Replay the audit's repeated-unchanged-read failure shape, without exposing
// private transcripts and without relying on model sampling or wall-clock SLA.
#[tokio::test]
async fn repeat_read_workflow_replays_across_adapter_encoders() {
    let answering = MockCompletionModel::from_turns(
        (1..=8)
            .map(|id| MockTurn::tool_call(id.to_string(), "read", json!({"path":"fixture.rs"})))
            .chain([MockTurn::text("The read repeated; no work changed.")]),
    );
    let model = Model::scripted("openai/mock", answering.clone());
    let reads = Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    let read = DynamicTool::new(
        ToolName::new("read").unwrap(),
        "Read a path",
        json!({"type":"object","properties":{"path":{"type":"string"}}}),
        move |_| {
            count.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Ok(ToolOutput::text("unchanged")) })
        },
    );
    let final_reply = AgentBuilder::new(answering.clone())
        .dynamic_tools(vec![read])
        .preamble(policy("fixture policy"))
        .max_tokens(1024)
        .default_max_turns(12)
        .add_hook(crate::progress_guard::ProgressGuard::default())
        .add_hook(application(&model))
        .build()
        .prompt("inspect fixture.rs")
        .run()
        .await
        .unwrap();
    assert_eq!(final_reply.output(), "The read repeated; no work changed.");
    let requests = answering.requests();
    assert_eq!(requests.len(), 9);
    assert_eq!(reads.load(Ordering::SeqCst), 3); // five no-progress calls suppressed
    assert_eq!(requests.last().unwrap().tool_choice, Some(ToolChoice::None));
    let expected = "repeat-read: model_calls=9 completed=1 blocked=5 executed=3";
    replay("anthropic", anthropic(), &requests, expected);
    replay("copilot-responses", responses(), &requests, expected);
}

#[tokio::test]
async fn leaving_plan_mode_does_not_replay_stale_turn_context() {
    let answering = MockCompletionModel::from_turns([
        MockTurn::tool_call("1", "exit_plan", json!({})),
        MockTurn::text("Plan approved."),
    ]);
    let model = Model::scripted("openai/mock", answering.clone());
    let hook = application(&model);
    let notes = hook.notes.clone();
    notes.set_planning(true);
    let exit = DynamicTool::new(
        ToolName::new("exit_plan").unwrap(),
        "Present a proposal",
        json!({"type":"object"}),
        move |_| {
            notes.set_planning(false);
            Box::pin(async { Ok(ToolOutput::text("The proposal was approved.")) })
        },
    );
    let reply = AgentBuilder::new(answering.clone())
        .preamble(policy("fixture policy"))
        .max_tokens(1024)
        .default_max_turns(4)
        .dynamic_tools(vec![exit])
        .add_hook(hook)
        .build()
        .prompt("prepare a plan")
        .run()
        .await
        .unwrap();
    assert_eq!(reply.output(), "Plan approved.");
    let requests = answering.requests();
    assert_eq!(requests.len(), 2);
    let context = |index: usize| serde_json::to_string(&requests[index].chat_history).unwrap();
    assert!(context(0).contains("Plan mode is active"));
    assert!(!context(1).contains("Plan mode is active"));
    assert_eq!(context(1).matches("fixture turn metadata").count(), 1);
    let expected = "approve-plan: model_calls=2 completed=1 blocked=0 executed=1";
    replay("anthropic", anthropic(), &requests, expected);
    replay("copilot-responses", responses(), &requests, expected);
}

fn replay(
    adapter: &str,
    wire: impl Wire<Op = Completion, Payload = Encoded>,
    requests: &[CompletionRequest],
    workflow: &str,
) {
    let started = Instant::now();
    let bytes: usize = requests
        .iter()
        .map(|request| body(encoded(&wire, request.clone())).1)
        .sum();
    assert!(bytes < 128 * 1024, "{adapter}: {bytes} bytes");
    eprintln!(
        "{adapter}/{workflow} bytes={bytes} local_encode_and_check_us={}",
        started.elapsed().as_micros()
    );
}
