//! Assemble provider-facing context without changing the saved conversation.

use std::io::{self, Write};
use std::sync::Arc;

use rig_agent::agent::{
    AgentHook, DispatchAction, DispatchEvent, HookContext, ModelTurnAction, ModelTurnFinished,
};
use rig_core::completion::{CachePoint, CompletionRequest, Document};
use rig_core::effect::EffectKind;
use rig_core::error::{ErrorKind, ErrorReport};
use rig_core::message::{Message, UserContent};
use rig_memory::{HeuristicTokenCounter, estimate_tokens};

use crate::agent::Model;
use crate::media;
use crate::notes::Notes;

// A ceiling on canonical JSON, not a guarantee about a provider's HTTP body.
// This also catches oversized non-image content and unknown-context models.
const REQUEST_BYTES: usize = 12 * 1024 * 1024;
pub(crate) const UNKNOWN_INPUT_TOKENS: u64 = 128_000;

pub fn policy(configured: &str) -> String {
    format!(
        "{configured}\n\n{}\nFollow project instructions from the workspace for work in that project, subject to the user's request and this policy.",
        crate::stock::GUIDANCE.trim()
    )
}

/// Static for one workspace/run. Ordered deliberately: location and local
/// instructions come before optional catalogs. Adapters keep it apart from
/// system policy even if they fold documents into the first user message.
pub struct Workspace(Vec<Document>);

impl Workspace {
    pub fn new(location: String) -> Self {
        let mut workspace = Self(Vec::new());
        workspace.add("workspace", Some(location));
        workspace
    }

    pub fn add(&mut self, id: &str, text: Option<String>) {
        if let Some(text) = text {
            self.0.push(Document {
                id: id.into(),
                text,
                additional_props: Default::default(),
            });
        }
    }

    pub fn estimated_tokens(&self, policy: &str) -> u64 {
        estimate_tokens(&[Message::system(policy)]) + document_tokens(&self.0)
    }
}

pub struct Present {
    workspace: Workspace,
    turn: String,
    notes: Arc<Notes>,
    model: String,
    input_limit: Option<u64>,
    window: Option<u64>,
    vision: bool,
    ollama: bool,
    compaction: Option<Arc<crate::compaction::Live>>,
}

impl Present {
    pub fn new(model: &Model, workspace: Workspace, turn: String, notes: Arc<Notes>) -> Self {
        let spec = model.spec().ok();
        Self {
            workspace,
            turn,
            notes,
            model: model.reference().into(),
            input_limit: spec
                .as_ref()
                .and_then(|spec| spec.input_limit())
                .map(u64::from),
            vision: media::vision(model),
            ollama: media::ollama(model),
            window: spec.and_then(|spec| spec.context_window).map(u64::from),
            compaction: None,
        }
    }

    pub fn with_compaction(mut self, compaction: Arc<crate::compaction::Live>) -> Self {
        self.compaction = Some(compaction);
        self
    }

    fn shape(&self, request: &mut CompletionRequest) {
        present(request, &self.workspace, &self.turn, self.notes.planning());
        media::shape(&mut request.chat_history, self.vision, self.ollama);
    }

    fn input_budget(&self, max_output: Option<u64>) -> u64 {
        match (self.window, self.input_limit) {
            (Some(window), limit) => {
                // For providers that don't specify an output cap, leave 10%
                // of a small context window or up to 4096 tokens of a large one.
                let output = max_output.unwrap_or((window / 10).min(4096));
                window.saturating_sub(output).min(limit.unwrap_or(window))
            }
            (None, limit) => limit.unwrap_or(UNKNOWN_INPUT_TOKENS),
        }
    }
}

impl AgentHook for Present {
    async fn on_dispatch(&self, _ctx: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        let EffectKind::Completion {
            request: original,
            stream,
        } = event.kind
        else {
            return DispatchAction::proceed();
        };
        let mut request = (**original).clone();
        self.shape(&mut request);
        let budget = self.input_budget(request.max_tokens);
        let (mut bytes, mut tokens) = match measure(&request) {
            Ok(size) => size,
            Err(error) => {
                return DispatchAction::deny(ErrorReport::new(
                    ErrorKind::Request,
                    format!("cannot serialize model context: {error}"),
                ));
            }
        };
        if (bytes > REQUEST_BYTES || tokens > budget)
            && let Some(live) = &self.compaction
        {
            live.recover_overflow(&original.chat_history, |history| {
                let mut revised = (**original).clone();
                revised.chat_history = history;
                revised
                    .documents
                    .retain(|doc| doc.id != "conversation_length");
                self.shape(&mut revised);
                let Ok((new_bytes, new_tokens)) = measure(&revised) else {
                    return false;
                };
                if new_bytes > REQUEST_BYTES || new_tokens > budget {
                    return false;
                }
                request = revised;
                (bytes, tokens) = (new_bytes, new_tokens);
                true
            })
            .await;
        }
        tracing::debug!(
            model = self.model,
            turn = event.turn,
            bytes,
            estimated_input_tokens = tokens,
            input_budget = budget,
            "model request context"
        );
        if bytes > REQUEST_BYTES || tokens > budget {
            return DispatchAction::deny(ErrorReport::new(
                ErrorKind::Denied,
                format!(
                    "Model request exceeds the context budget ({tokens}/{budget} estimated input tokens; {bytes}/{REQUEST_BYTES} canonical JSON bytes). Compact the conversation, send smaller attachments, or choose a model with a larger context window."
                ),
            ));
        }
        DispatchAction::patch(EffectKind::Completion {
            request: Arc::new(request),
            stream: *stream,
        })
    }

    async fn on_model_turn_finished(
        &self,
        _ctx: &HookContext,
        event: ModelTurnFinished<'_>,
    ) -> ModelTurnAction {
        tracing::debug!(
            model = self.model,
            turn = event.turn,
            input_tokens = event.usage.input_tokens,
            cached_input_tokens = event.usage.cached_input_tokens,
            cache_creation_tokens = event.usage.cache_creation_input_tokens,
            output_tokens = event.usage.output_tokens,
            "provider context usage"
        );
        ModelTurnAction::continue_run()
    }
}

fn present(request: &mut CompletionRequest, workspace: &Workspace, turn: &str, planning: bool) {
    request.documents.splice(..0, workspace.0.iter().cloned());
    if request.system_instructions().is_some()
        && !request.cache_points.contains(&CachePoint::System)
    {
        request.cache_points.push(CachePoint::System);
    }
    let Some(last) = request
        .chat_history
        .iter_mut()
        .rev()
        .find(|msg| matches!(&***msg, Message::User { .. }))
    else {
        return;
    };
    let mut hints = vec![turn.to_owned()];
    if planning {
        hints.push(
            "Plan mode is active. When the proposal is ready, present it with `exit_plan`.".into(),
        );
    }
    request.documents.retain_mut(|document| {
        if matches!(
            document.id.as_str(),
            "conversation_length" | "turn_limit" | "tool_loop"
        ) {
            hints.push(std::mem::take(&mut document.text));
            false
        } else {
            true
        }
    });
    if let Message::User { content } = Arc::make_mut(last) {
        content.push(UserContent::text(format!(
            "<turn_context>\n{}\n</turn_context>",
            hints.join("\n")
        )));
    }
}

fn document_tokens(documents: &[Document]) -> u64 {
    documents
        .iter()
        .map(|doc| (doc.text.len() + doc.id.len()).div_ceil(4) as u64 + 12)
        .sum()
}

fn measure(request: &CompletionRequest) -> serde_json::Result<(usize, u64)> {
    let mut bytes = CountBytes(0);
    serde_json::to_writer(&mut bytes, request)?;
    let counter = HeuristicTokenCounter::default();
    let tools: u64 = request
        .tools
        .iter()
        .map(|tool| counter.count_tool(tool) as u64)
        .sum();
    let tokens = estimate_tokens(&request.chat_history)
        .saturating_add(document_tokens(&request.documents))
        .saturating_add(tools);
    Ok((bytes.0, tokens))
}

struct CountBytes(usize);

impl Write for CountBytes {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0 = self.0.saturating_add(buf.len());
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests;
