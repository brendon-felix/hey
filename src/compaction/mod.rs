/* -------------------------------------------------------------------------- */
/*                             compaction/mod.rs                              */
/* -------------------------------------------------------------------------- */

//! Compacting a conversation: its older messages are replaced by a summary
//! the model writes of them, keeping the newest as they are, as rig-memory
//! plans it. A run compacts before a model call once the conversation passes
//! the threshold, or when the user or the model asks; a thread that is not
//! answering is compacted on its own run. As a call nears the threshold the
//! model is told, so it can finish up, keep what matters or compact itself.

mod hook;
mod tool;

use std::sync::Arc;

use anyhow::{Context, Result};
use rig_core::catalog::ModelSpec;
use rig_core::message::Message;
use rig_memory::{
    CompactReason, CompactionPolicy, Summarizer, SummaryState, TrackArgument, estimate_tokens,
};

use crate::agent::Model;
use crate::config::{self, Providers};
use crate::hooks::{HookEvent, Scope};
use crate::notes::{self, Notes};
use crate::protocol::Event;

/// Percent of the limit at which the model is told the conversation is long.
const NEARING_PERCENT: u64 = 80;

pub use hook::{Applied, Hook, Live};
pub(crate) use hook::{IMAGE_BYTES, KEEP_IMAGES, evict_images, replace_images};
pub use tool::Compact;

pub const TOOL: &str = "compact";

/// The files a summary keeps track of across compactions; one changed is
/// listed as such rather than as read.
const TRACKED: [TrackArgument; 3] = [
    TrackArgument::new("read", "path", "files-read"),
    TrackArgument::new("write", "path", "files-modified"),
    TrackArgument::new("edit", "path", "files-modified"),
];

/// How rig-memory opens the message that stands for the messages a summary
/// replaced ([`SummaryState::message`]), by which a saved conversation's
/// summary is told from what the user typed.
const SUMMARY_OPEN: &str =
    "The conversation before this point was compacted into this summary:\n\n<summary>\n";
const SUMMARY_CLOSE: &str = "\n</summary>";

/// The summary `text` holds, when it is the message that stands for the
/// messages a compaction replaced.
pub fn summary_in(text: &str) -> Option<&str> {
    text.strip_prefix(SUMMARY_OPEN)?
        .split_once(SUMMARY_CLOSE)
        .map(|(summary, _)| summary)
}

/// Writes summaries of a conversation for its model, and says when it is
/// due for one.
pub struct Compactor {
    summarizer: Model,
    /// What the summarizer reads and writes in one request.
    summarizer_spec: ModelSpec,
    /// The conversation's model, whose window bounds what is kept.
    spec: ModelSpec,
    policy: CompactionPolicy,
    /// Tokens past which a model call compacts first; `None` when only
    /// asking compacts.
    threshold: Option<u64>,
    /// Tokens a call may take in before the model is told the conversation is
    /// long: the threshold whether or not it compacts on its own.
    limit: u64,
    /// Whether the conversation is compacted on its own at the limit.
    auto: bool,
    /// The conversation's notes, whose todo list each summary keeps.
    notes: Option<Arc<Notes>>,
    /// The conversation's hooks, whose `PreCompact` ones may block it.
    hooks: Option<Scope>,
}

/// A summary of a conversation's messages before its `upto`th.
pub struct Summary {
    pub upto: usize,
    /// The summary, with what it keeps track of.
    pub state: SummaryState,
    /// Estimated tokens of the messages it replaces.
    pub before: u64,
}

impl Summary {
    /// The message that stands for the messages it replaces.
    pub fn message(&self) -> Message {
        Message::user(self.state.message().unwrap_or_default())
    }

    /// What clients are told of it.
    pub fn event(&self) -> Event {
        Event::Compacted {
            summary: self.state.summary.clone(),
            before: self.before,
            after: estimate_tokens(&[self.message()]),
        }
    }
}

impl Compactor {
    /// For a conversation with `model`, its summaries written by the model
    /// `config` names, else by `model`.
    pub fn new(config: &config::Compaction, model: &Model, providers: &Providers) -> Result<Self> {
        let spec = model.spec()?;
        let summarizer = match &config.model {
            Some(reference) => {
                Model::connect(reference, providers).context("cannot use `compaction.model`")?
            }
            None => model.clone(),
        };
        let input_limit = spec
            .input_limit()
            .map_or(crate::request_context::UNKNOWN_INPUT_TOKENS, u64::from);
        let threshold = config.threshold.min(input_limit / 10 * 9);
        let defaults = CompactionPolicy::default();
        // What is kept as it is stays well under the threshold, so the
        // conversation is not due again at once.
        let keep_recent = usize::try_from(threshold / 4).unwrap_or(usize::MAX);
        let policy = CompactionPolicy {
            tracked: TRACKED.to_vec(),
            keep_recent: defaults.keep_recent.min(keep_recent),
            ..defaults
        };
        Ok(Self {
            summarizer_spec: summarizer.spec()?,
            summarizer,
            spec,
            policy,
            threshold: config.auto.then_some(threshold),
            limit: threshold,
            auto: config.auto,
            notes: None,
            hooks: None,
        })
    }

    /// Has each summary end with the todo list `notes` holds then, so it
    /// outlasts the messages that wrote it.
    pub fn keeping(mut self, notes: Arc<Notes>) -> Self {
        self.notes = Some(notes);
        self
    }

    /// Runs `scope`'s `PreCompact` hooks before each summary.
    pub fn hooked(self, scope: Scope) -> Self {
        Self {
            hooks: Some(scope),
            ..self
        }
    }

    /// What the model is told when a call of about `tokens` is nearing the
    /// limit, so it can finish what it is on, compact when it suits it, or
    /// tell the user; `None` while there is room.
    pub fn nearing(&self, tokens: u64) -> Option<String> {
        length_note(tokens, self.limit, self.auto)
    }

    pub(crate) fn auto(&self) -> bool {
        self.auto
    }

    /// Whether a model call of about `tokens` should compact first.
    pub fn due(&self, tokens: u64) -> bool {
        self.threshold.is_some_and(|threshold| tokens > threshold)
    }

    /// A summary for `reason` of the older of `messages`, whose first
    /// `from` are summarized in `state` already; `None` when nothing new
    /// would be summarized.
    pub async fn summarize(
        &self,
        messages: &[Arc<Message>],
        from: usize,
        state: &SummaryState,
        reason: &CompactReason,
    ) -> Result<Option<Summary>> {
        let Some(upto) = self.policy.cut(messages, from, reason, Some(&self.spec)) else {
            return Ok(None);
        };
        if let Some(scope) = self
            .hooks
            .as_ref()
            .filter(|scope| scope.has(HookEvent::PreCompact))
        {
            let (trigger, focus) = match reason {
                CompactReason::Asked { focus } => ("manual", focus.as_str()),
                CompactReason::Threshold | CompactReason::Overflow => ("auto", ""),
            };
            let fields = serde_json::json!({ "trigger": trigger, "focus": focus });
            let verdict = scope.fire(HookEvent::PreCompact, None, fields).await;
            for failure in verdict.failures {
                tracing::warn!(failure, "PreCompact hook");
            }
            if let Some(reason) = verdict.block {
                anyhow::bail!("a hook blocked it: {reason}");
            }
        }
        let (mut state, request) = self
            .policy
            .plan(state, messages, from, upto, &self.summarizer_spec, reason)
            .map_err(|error| anyhow::anyhow!("{error}"))?;
        let response = self.summarizer.completion().call(request).await?;
        state.summary = Summarizer::summary_text(&response)?;
        let todos = self
            .notes
            .as_ref()
            .map(|notes| notes.todos())
            .unwrap_or_default();
        state.summary = with_todos(&state.summary, notes::todo_section(&todos));
        crate::skills::track(&mut state, &messages[from..upto]);
        Ok(Some(Summary {
            upto,
            state,
            before: estimate_tokens(messages.get(..upto).unwrap_or_default()),
        }))
    }
}

/// `summary` ending with `section`, in place of the todo list an earlier
/// summary it folds in may have kept.
fn with_todos(summary: &str, section: Option<String>) -> String {
    let summary = match summary.find("## Todo list") {
        Some(at) => summary[..at].trim_end(),
        None => summary.trim_end(),
    };
    match section {
        Some(section) => format!("{summary}\n\n{section}"),
        None => summary.to_owned(),
    }
}

/// Compactions asked of a run, by the user or the model, for its next model
/// call to make; when several are asked, their focuses are joined.
#[derive(Debug)]
pub enum Requests {
    Open(Option<String>),
    /// The run makes no more model calls.
    Closed,
}

impl Default for Requests {
    fn default() -> Self {
        Self::Open(None)
    }
}

impl Requests {
    /// False once the run takes no more.
    pub fn push(&mut self, focus: &str) -> bool {
        let Self::Open(asked) = self else {
            return false;
        };
        let focuses = asked
            .take()
            .into_iter()
            .chain(Some(focus.trim().to_owned()));
        let focuses: Vec<String> = focuses.filter(|focus| !focus.is_empty()).collect();
        *asked = Some(focuses.join("\n"));
        true
    }

    pub fn take(&mut self) -> Option<String> {
        match self {
            Self::Open(asked) => asked.take(),
            Self::Closed => None,
        }
    }

    /// Takes no more, returning what was asked and not yet made.
    pub fn close(&mut self) -> Option<String> {
        let asked = self.take();
        *self = Self::Closed;
        asked
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_saved_summary_is_told_from_what_the_user_typed() {
        let state = SummaryState {
            summary: "## Goal\nShip it".into(),
            tracked: vec![rig_memory::TrackedSet {
                name: "files-read".into(),
                values: ["src/main.rs".to_owned()].into(),
            }],
        };
        let message = state.message().unwrap();
        assert_eq!(summary_in(&message), Some("## Goal\nShip it"));
        assert_eq!(summary_in("## Goal\nShip it"), None);
    }

    #[test]
    fn a_summary_ends_with_the_todo_list_as_it_is_now() {
        let old = "## Goal\nShip it\n\n## Todo list\n- [ ] stale";
        let now = Some("## Todo list\n- [x] done".to_owned());
        assert_eq!(
            with_todos(old, now),
            "## Goal\nShip it\n\n## Todo list\n- [x] done"
        );
        assert_eq!(with_todos(old, None), "## Goal\nShip it");
    }

    #[test]
    fn asked_focuses_join_until_the_run_takes_no_more() {
        let mut requests = Requests::default();
        assert!(requests.push(""));
        assert!(requests.push(" the parser "));
        assert!(requests.push("its tests"));
        assert_eq!(requests.take().as_deref(), Some("the parser\nits tests"));
        assert_eq!(requests.take(), None);
        assert!(requests.push(""));
        assert_eq!(requests.close().as_deref(), Some(""));
        assert!(!requests.push("late"));
    }
}

/// What the model is told of a conversation of about `tokens` against a
/// `limit`, once it is at [`NEARING_PERCENT`] of it.
fn length_note(tokens: u64, limit: u64, auto: bool) -> Option<String> {
    let percent = tokens.saturating_mul(100) / limit.max(1);
    if percent < NEARING_PERCENT {
        return None;
    }
    let ending = match auto {
        true => {
            "It is compacted on its own once it passes the limit, replacing older messages \
             with a summary, so details you still need from them may be lost."
        }
        false => "It is not compacted on its own, so past the limit calls may fail.",
    };
    Some(format!(
        "This conversation is getting long: about {tokens} tokens, {percent}% of the {limit} \
         it may take. {ending} Before then, write down in your reply what you must not forget, \
         avoid reading large files or output you do not need, and, if you have finished a \
         task, call the `compact` tool with a `focus` saying what to keep. If the work is \
         large, tell the user a new conversation would serve better."
    ))
}

#[cfg(test)]
mod nearing_tests {
    use super::*;

    #[test]
    fn the_model_is_told_only_near_the_limit() {
        assert!(length_note(790, 1000, true).is_none());
        let note = length_note(800, 1000, true).unwrap();
        assert!(note.contains("80%") && note.contains("compacted on its own"));
        assert!(
            length_note(950, 1000, false)
                .unwrap()
                .contains("not compacted")
        );
    }
}
