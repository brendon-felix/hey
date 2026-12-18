/* -------------------------------------------------------------------------- */
/*                             compaction/hook.rs                             */
/* -------------------------------------------------------------------------- */

use std::collections::{HashSet, hash_map::DefaultHasher};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use rig_agent::agent::{
    AgentHook, CompletionCallAction, CompletionCallEvent, HookContext, ModelTurnAction,
    ModelTurnFinished,
};
use rig_agent::run::RequestPatch;
use rig_core::completion::Document;
use rig_core::message::{DocumentSourceKind, Image, Message, Text, ToolResultContent, UserContent};
use rig_memory::{CompactReason, SummaryState, estimate_tokens};

use super::Compactor;
use crate::host::Run;
use crate::protocol::Event;

/// A run's compaction. The agent loads the saved conversation as each of
/// its streams starts and saves all it said as each ends, so a summary
/// made in between stands in for the older messages only in what model
/// calls are sent; the host saves it in their place once the run ends.
/// Positions are in the conversation as the run has it, uncompacted.
pub struct Live {
    compactor: Compactor,
    run: Arc<Run>,
    state: Mutex<State>,
}

struct State {
    /// How many of the saved conversation's first messages are a summary
    /// already, and that summary.
    saved: (usize, SummaryState),
    applied: Option<Applied>,
    /// What the last model call was reported to take in and give back.
    anchor: Option<Anchor>,
    /// The unpatched conversation for the current model call, including its prompt.
    conversation: Vec<Arc<Message>>,
    /// A compaction the threshold called for failed: the run goes on
    /// without, rather than fail at every call.
    stalled: bool,
}

struct Anchor {
    tokens: u64,
    /// How many messages of the conversation it counts.
    through: usize,
}

/// A summary in place of the conversation's messages before its `at`th.
#[derive(Clone)]
pub struct Applied {
    pub at: usize,
    /// The message at `at`, by which it is found where the conversation
    /// is saved.
    pub kept: Arc<Message>,
    pub state: SummaryState,
    message: Arc<Message>,
}

impl Live {
    /// For a run on a saved conversation of `history` messages, whose first
    /// `from` are summarized in `state`, and whose last model call took in
    /// and gave back `context` tokens, when that is known.
    pub fn new(
        compactor: Compactor,
        run: Arc<Run>,
        history: usize,
        from: usize,
        state: SummaryState,
        context: Option<u64>,
    ) -> Self {
        Self {
            compactor,
            run,
            state: Mutex::new(State {
                saved: (from, state),
                applied: None,
                anchor: context.map(|tokens| Anchor {
                    tokens,
                    through: history,
                }),
                conversation: Vec::new(),
                stalled: false,
            }),
        }
    }

    pub fn compactor(&self) -> &Compactor {
        &self.compactor
    }

    /// The summary made, for the host to save.
    pub fn applied(&self) -> Option<Applied> {
        self.lock().applied.clone()
    }

    /// What the last model call was reported to take in and give back.
    pub fn context(&self) -> Option<u64> {
        self.lock().anchor.as_ref().map(|anchor| anchor.tokens)
    }

    /// The history a model call on `conversation`, its prompt last, is sent
    /// instead, compacting first when asked or due; `None` to send it as
    /// it is.
    async fn prepare(
        &self,
        conversation: Vec<Arc<Message>>,
        overhead: u64,
    ) -> (Option<Vec<Arc<Message>>>, Option<String>) {
        let (view, from, summarized, reason) = {
            let mut state = self.lock();
            state.conversation = conversation;
            let view = state.view(&state.conversation);
            let asked = self
                .run
                .take_compaction()
                .map(|focus| CompactReason::Asked { focus });
            let tokens = state.estimate(&state.conversation, &view, overhead);
            let due = !state.stalled && self.compactor.due(tokens);
            match asked.or(due.then_some(CompactReason::Threshold)) {
                None => return (state.history(view), self.compactor.nearing(tokens)),
                Some(reason) => {
                    let (from, summarized) = state.summarized();
                    (view, from, summarized.clone(), reason)
                }
            }
        };
        let made = self.summarize(&view, from, &summarized, &reason).await;
        let mut state = self.lock();
        match made {
            Ok(Some(summary)) => {
                let message = Arc::new(summary.message());
                self.apply(&mut state, summary, message);
                let view = state.view(&state.conversation);
                (state.history(view), None)
            }
            Ok(None) => {
                if let CompactReason::Asked { .. } = reason {
                    self.run.emit(Event::Notice {
                        text: "nothing to compact yet".into(),
                    });
                }
                let note =
                    self.compactor
                        .nearing(state.estimate(&state.conversation, &view, overhead));
                (state.history(view), note)
            }
            Err(_) => {
                state.stalled |= reason == CompactReason::Threshold;
                let note =
                    self.compactor
                        .nearing(state.estimate(&state.conversation, &view, overhead));
                (state.history(view), note)
            }
        }
    }

    /// Compact once when the assembled request (including its tools and
    /// workspace) does not fit. Only keep the summary if the revised request fits.
    pub(crate) async fn recover_overflow(
        &self,
        history: &[Arc<Message>],
        mut fits: impl FnMut(Vec<Arc<Message>>) -> bool,
    ) {
        if !self.compactor.auto() {
            return;
        }
        let (view, from, summarized) = {
            let state = self.lock();
            let view = state.view(&state.conversation);
            let (from, summarized) = state.summarized();
            (view, from, summarized.clone())
        };
        // Rig prepends the system instructions and appends the current prompt.
        // Don't replace history if another request patch changed that suffix.
        if view.is_empty() || !history.ends_with(&view) {
            return;
        }
        let reason = CompactReason::Overflow;
        let Some(summary) = self
            .summarize(&view, from, &summarized, &reason)
            .await
            .ok()
            .flatten()
        else {
            return;
        };
        let message = Arc::new(summary.message());
        let revised = history[..history.len() - view.len()]
            .iter()
            .cloned()
            .chain(std::iter::once(message.clone()))
            .chain(view[summary.upto..].iter().cloned())
            .collect();
        if fits(revised) {
            self.apply(&mut self.lock(), summary, message);
        }
    }

    async fn summarize(
        &self,
        view: &[Arc<Message>],
        from: usize,
        summarized: &SummaryState,
        reason: &CompactReason,
    ) -> anyhow::Result<Option<super::Summary>> {
        self.run.emit(Event::Notice {
            text: "compacting the conversation…".into(),
        });
        let made = self
            .compactor
            .summarize(view, from, summarized, reason)
            .await;
        if let Err(error) = &made {
            tracing::warn!(run = ?self.run.id(), error = format!("{error:#}"), "cannot compact");
            self.run.emit(Event::Notice {
                text: format!("not compacted: {error:#}"),
            });
        }
        made
    }

    fn apply(&self, state: &mut State, summary: super::Summary, message: Arc<Message>) {
        // An existing summary is one message in the view but stands for an
        // entire prefix of the original conversation.
        let at = state
            .applied
            .as_ref()
            .map_or(summary.upto, |applied| applied.at + summary.upto - 1);
        tracing::info!(run = ?self.run.id(), at, tokens = summary.before, "compacted");
        self.run.emit(summary.event());
        state.applied = state.conversation.get(at).map(|kept| Applied {
            at,
            kept: kept.clone(),
            message,
            state: summary.state,
        });
        state.anchor = None;
    }

    fn reported(&self, tokens: Option<u64>) {
        let mut state = self.lock();
        // The call's reply follows what it was sent.
        let through = state.conversation.len() + 1;
        state.anchor = tokens.map(|tokens| Anchor { tokens, through });
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    /// What a model call on `conversation` reads of it: its newest messages
    /// after the summary standing in for the rest, if one was made.
    fn view(&self, conversation: &[Arc<Message>]) -> Vec<Arc<Message>> {
        match &self.applied {
            Some(applied) => std::iter::once(applied.message.clone())
                .chain(
                    conversation
                        .get(applied.at..)
                        .unwrap_or_default()
                        .iter()
                        .cloned(),
                )
                .collect(),
            None => conversation.to_vec(),
        }
    }

    /// How many first messages of the view are a summary, and its state.
    fn summarized(&self) -> (usize, &SummaryState) {
        match &self.applied {
            Some(applied) => (1, &applied.state),
            None => (self.saved.0, &self.saved.1),
        }
    }

    /// About how many tokens a call on `view` of `conversation` takes in:
    /// what the last was reported to, and the messages since, else the
    /// whole view.
    fn estimate(&self, conversation: &[Arc<Message>], view: &[Arc<Message>], overhead: u64) -> u64 {
        let anchored = self.anchor.as_ref().and_then(|anchor| {
            let since = conversation.get(anchor.through..)?;
            Some(anchor.tokens.saturating_add(estimate_tokens(since)))
        });
        anchored.unwrap_or_else(|| estimate_tokens(view).saturating_add(overhead))
    }

    /// `view` without its prompt, as a call is sent it in place of its
    /// history, when a summary stands in for some of it.
    fn history(&self, mut view: Vec<Arc<Message>>) -> Option<Vec<Arc<Message>>> {
        self.applied.as_ref()?;
        view.pop();
        Some(view)
    }
}

/// How many distinct inline images a call is sent. Leave room for a typical
/// comparison batch; the separate byte limit still protects large requests.
pub(crate) const KEEP_IMAGES: usize = 12;

/// The most base64 bytes of images a call is sent, the newest first.
pub(crate) const IMAGE_BYTES: usize = 3 * 1024 * 1024;

fn image_size(image: &Image) -> usize {
    match &image.data {
        DocumentSourceKind::Base64(data) => data.len(),
        DocumentSourceKind::Raw(bytes) => bytes.len().div_ceil(3).saturating_mul(4),
        _ => 0,
    }
}

fn image_id(image: &Image) -> Option<u64> {
    let mut hasher = DefaultHasher::new();
    match &image.data {
        DocumentSourceKind::Base64(data) => data.hash(&mut hasher),
        DocumentSourceKind::Raw(bytes) => bytes.hash(&mut hasher),
        _ => return None,
    }
    Some(hasher.finish())
}

/// `messages` with all but the newest `keep` inline images, and any past
/// `bytes` of base64 counting from the newest, replaced by a note; `None`
/// when none is.
pub(crate) fn evict_images(
    messages: &[Arc<Message>],
    keep: usize,
    bytes: usize,
) -> Option<Vec<Arc<Message>>> {
    let mut kept = HashSet::new();
    let mut total = 0usize;
    let mut count = 0usize;
    replace_images(messages, |image| {
        let id = image_id(image);
        if id.is_some_and(|id| kept.contains(&id)) {
            return Some(Text::from(
                "[duplicate image; the same image is retained later in this context]",
            ));
        }
        let size = image_size(image);
        if count >= keep || total.saturating_add(size) > bytes {
            return Some(Text::from("[image omitted to fit the request budget]"));
        }
        if let Some(id) = id {
            kept.insert(id);
        }
        count += 1;
        total += size;
        None
    })
}

/// Patch images in user inputs and tool results, preserving their envelopes.
pub(crate) fn replace_images(
    messages: &[Arc<Message>],
    mut hidden: impl FnMut(&Image) -> Option<Text>,
) -> Option<Vec<Arc<Message>>> {
    let mut changed = false;
    let mut out = messages.to_vec();
    for message in out.iter_mut().rev() {
        let Message::User { content } = &**message else {
            continue;
        };
        // Clone the message only when a part actually needs replacing.
        let mut edited = None;
        for (index, part) in content.iter().enumerate().rev() {
            match part {
                UserContent::Image(image) if let Some(note) = hidden(image) => {
                    edited.get_or_insert_with(|| content.clone())[index] = UserContent::Text(note);
                }
                UserContent::ToolResult(result) => {
                    for (block_index, block) in result.content.iter().enumerate().rev() {
                        if let ToolResultContent::Image(image) = block
                            && let Some(note) = hidden(image)
                            && let UserContent::ToolResult(edited) =
                                &mut edited.get_or_insert_with(|| content.clone())[index]
                        {
                            edited.content[block_index] = ToolResultContent::Text(note);
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(content) = edited {
            changed = true;
            *message = Arc::new(Message::User { content });
        }
    }
    changed.then_some(out)
}

pub struct Hook(pub Arc<Live>, pub u64);

impl AgentHook for Hook {
    async fn on_completion_call(
        &self,
        _ctx: &HookContext,
        event: CompletionCallEvent<'_>,
    ) -> CompletionCallAction {
        let conversation: Vec<Arc<Message>> = event
            .history
            .iter()
            .cloned()
            .chain([Arc::new(event.prompt.clone())])
            .collect();
        let (history, nearing) = self.0.prepare(conversation, self.1).await;
        if history.is_none() && nearing.is_none() {
            return CompletionCallAction::continue_run();
        }
        CompletionCallAction::patch(RequestPatch {
            history,
            extra_context: nearing
                .map(|text| Document {
                    id: "conversation_length".into(),
                    text,
                    additional_props: Default::default(),
                })
                .into_iter()
                .collect(),
            ..RequestPatch::default()
        })
    }

    async fn on_model_turn_finished(
        &self,
        _ctx: &HookContext,
        event: ModelTurnFinished<'_>,
    ) -> ModelTurnAction {
        self.0.reported(event.usage.context_tokens());
        ModelTurnAction::continue_run()
    }
}

#[cfg(test)]
mod tests {
    use rig_agent::agent::AgentBuilder;
    use rig_core::completion::{CompletionRequest, Usage};
    use rig_core::message::UserContent;
    use rig_core::test_utils::{MockCompletionModel, MockTurn};

    use super::*;
    use crate::agent::Model;
    use crate::compaction::summary_in;
    use crate::config::{self, Providers};
    use crate::skills::Load;

    fn texts(request: &CompletionRequest) -> Vec<String> {
        let texts = request
            .chat_history
            .iter()
            .flat_map(|message| match &**message {
                Message::User { content } => content
                    .iter()
                    .filter_map(|content| match content {
                        UserContent::Text(text) => Some(text.text.clone()),
                        _ => None,
                    })
                    .collect(),
                _ => Vec::new(),
            });
        texts.collect()
    }

    fn shot(tag: &str) -> Arc<Message> {
        Arc::new(Message::User {
            content: vec![UserContent::Image(Image {
                data: DocumentSourceKind::Base64(tag.repeat(1000)),
                media_type: None,
                detail: None,
                native: None,
            })],
        })
    }

    fn images(messages: &[Arc<Message>]) -> usize {
        messages
            .iter()
            .flat_map(|message| match &**message {
                Message::User { content } => content.clone(),
                _ => Vec::new(),
            })
            .filter(|content| matches!(content, UserContent::Image(_)))
            .count()
    }

    #[test]
    fn only_the_newest_images_are_kept() {
        let all: Vec<_> = ["a", "b", "c", "d", "e"].into_iter().map(shot).collect();
        let out = evict_images(&all, 2, usize::MAX).unwrap();
        assert_eq!(images(&out), 2);
        assert_eq!(out[4], all[4]);
        assert_ne!(out[0], all[0]);
        assert!(evict_images(&all, 5, usize::MAX).is_none());
        assert_eq!(images(&evict_images(&all, 5, 2500).unwrap()), 2);
    }

    #[test]
    fn duplicate_images_do_not_displace_distinct_images() {
        let all: Vec<_> = ["a", "b", "c", "c", "c"].into_iter().map(shot).collect();
        let out = evict_images(&all, 3, 3000).unwrap();
        assert_eq!(images(&out), 3);
        for index in [0, 1, 4] {
            assert_eq!(out[index], all[index]);
        }
    }

    #[tokio::test]
    async fn dispatch_overflow_compacts_and_continues_after_a_tool_call() {
        let mut usage = Usage::default();
        usage.total_tokens = Some(1_000);
        let answering = MockCompletionModel::from_turns([
            MockTurn::tool_call("1", "fixture", serde_json::json!({})).with_usage(usage),
            MockTurn::text("done"),
        ]);
        let summarizing = MockCompletionModel::text("Earlier work summarized.");
        let model = Model::scripted("openai/mock", summarizing.clone());
        let config = config::Compaction {
            auto: true,
            threshold: 400_000,
            model: None,
        };
        let compactor = Compactor::new(&config, &model, &Providers::default()).unwrap();
        let run = Arc::new(Run::new("continue".into(), "openai/mock".into(), 4, || {}));
        let live = Arc::new(Live::new(
            compactor,
            run,
            2,
            0,
            SummaryState::default(),
            None,
        ));
        let workspace = crate::request_context::Workspace::new("Workspace: /fixture".into());
        let present = crate::request_context::Present::new(
            &model,
            workspace,
            "fixture turn metadata".into(),
            Arc::new(crate::notes::Notes::load(None, Arc::default())),
        )
        .with_compaction(live.clone());
        let tool = rig_core::tool::DynamicTool::new(
            rig_core::message::ToolName::new("fixture").unwrap(),
            "Return fixture text",
            serde_json::json!({"type":"object"}),
            |_| Box::pin(async { Ok(rig_core::tool::ToolOutput::text("data ".repeat(18_000))) }),
        );
        let reply = AgentBuilder::new(answering.clone())
            .preamble("fixture policy")
            .dynamic_tools(vec![tool])
            .add_hook(Hook(live.clone(), 0))
            .add_hook(present)
            .default_max_turns(3)
            .build()
            .prompt("continue")
            .history([
                Message::user("earlier"),
                Message::assistant("old ".repeat(110_000)),
            ])
            .run()
            .await
            .unwrap();
        assert_eq!(reply.output(), "done");
        let requests = answering.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(summarizing.request_count(), 1);
        assert!(
            !texts(&requests[0])
                .iter()
                .any(|text| summary_in(text).is_some())
        );
        let request = &requests[1];
        let after = texts(request);
        assert_eq!(summary_in(&after[0]), Some("Earlier work summarized."));
        assert!(request.system_instructions().is_some());
        assert_eq!(
            rig_core::test_utils::sent_documents(request),
            [("workspace".into(), "Workspace: /fixture".into())]
        );
        assert!(after.last().unwrap().contains("fixture turn metadata"));
        assert!(matches!(
            &*request.chat_history[request.chat_history.len() - 2],
            Message::Assistant(_)
        ));
        assert!(
            matches!(request.chat_history.last().unwrap().as_ref(), Message::User { content }
            if content.iter().any(|part| matches!(part, UserContent::ToolResult(_))))
        );
        assert_eq!(live.applied().map(|applied| applied.at), Some(3));
    }

    #[tokio::test]
    async fn a_call_past_the_threshold_is_sent_a_summary_in_place_of_older_messages() {
        let mut usage = Usage::default();
        usage.total_tokens = Some(50_000);
        let answering = MockCompletionModel::from_turns([
            MockTurn::tool_call("1", "skill", serde_json::json!({ "name": "none" }))
                .with_usage(usage),
            MockTurn::text("done"),
        ]);
        let summarizing = MockCompletionModel::text("Asked about the parser.");
        let config = config::Compaction {
            auto: true,
            threshold: 10_000,
            model: None,
        };
        let summarizer = Model::scripted("openai/mock", summarizing.clone());
        let compactor = Compactor::new(&config, &summarizer, &Providers::default()).unwrap();
        let run = Arc::new(Run::new("q3".into(), "openai/mock".into(), 4, || {}));
        let live = Arc::new(Live::new(
            compactor,
            run,
            4,
            0,
            SummaryState::default(),
            None,
        ));
        let history = [
            Message::user("q1"),
            Message::assistant("a1"),
            Message::user("q2"),
            Message::assistant("a2 ".repeat(4_000)),
        ];

        AgentBuilder::new(answering.clone())
            .tool(Load::default())
            .add_hook(Hook(live.clone(), 0))
            .default_max_turns(3)
            .build()
            .prompt("q3")
            .history(history)
            .run()
            .await
            .unwrap();

        let sent = answering.requests();
        assert_eq!(sent.len(), 2);
        assert_eq!(
            texts(&sent[0]).first().map(String::as_str),
            Some("q1"),
            "not due before the first call"
        );
        let after = texts(&sent[1]);
        assert_eq!(summary_in(&after[0]), Some("Asked about the parser."));
        assert!(
            !after.iter().any(|text| text == "q1" || text == "q2"),
            "{after:?}"
        );
        assert_eq!(summarizing.request_count(), 1);
        assert_eq!(
            live.applied().map(|applied| applied.at),
            Some(3),
            "kept from the long answer"
        );
    }
}
