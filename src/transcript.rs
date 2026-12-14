/* -------------------------------------------------------------------------- */
/*                                transcript.rs                               */
/* -------------------------------------------------------------------------- */

//! What was said in a conversation, as the Markdown it was written in: what
//! the user typed and what the model answered, without reasoning, tool calls,
//! their results, or what mentions attached.

use rig_core::message::{AssistantContent, Message, UserContent};

use crate::compaction::summary_in;
use crate::mention::is_context;
use crate::steer;

/// Messages a long conversation shows when opened; what came before is
/// there to scroll back to in the viewer.
pub const HORIZON: usize = 80;

/// Whether `message` starts a turn: what the user typed, or a summary.
fn starts_turn(message: &Message) -> bool {
    match message {
        Message::User { content } => content
            .iter()
            .any(|content| matches!(content, UserContent::Text(text) if !is_context(&text.text))),
        _ => false,
    }
}

/// The latest ordinary user prompt, not a summary, wake, or message
/// embedded in a tool result (cutting there would orphan the tool call).
pub fn latest_prompt(messages: &[Message]) -> Option<(usize, String)> {
    messages.iter().enumerate().rev().find_map(|(at, message)| {
        if !starts_turn(message) {
            return None;
        }
        let (speaker, text) = said(message)?;
        let text = text.join("\n");
        (speaker == Speaker::User && !crate::wake::is_prompt(&text)).then_some((at, text))
    })
}

/// Where to start showing `messages` so about `keep` of the latest show,
/// without cutting a turn in the middle: the turn start at or before
/// `messages.len() - keep`, or the first after it when that turn is far
/// longer than `keep`. 0 when it all fits.
pub fn horizon(messages: &[Message], keep: usize) -> usize {
    earlier(messages, messages.len().saturating_sub(keep), keep)
}

/// The turn start at or before `at`, as [`horizon`] picks it.
pub fn earlier(messages: &[Message], at: usize, keep: usize) -> usize {
    if at == 0 {
        return 0;
    }
    let at = at.min(messages.len());
    let before = (0..=at.min(messages.len().saturating_sub(1)))
        .rev()
        .find(|&at| starts_turn(&messages[at]))
        .unwrap_or(0);
    if at - before <= keep * 4 {
        return before;
    }
    let after = (at..messages.len()).find(|&at| starts_turn(&messages[at]));
    after.unwrap_or(before)
}

/// How many of `messages` a copy forked from message `at` keeps: through
/// `at` and the results of any tools it called, so no call is left without
/// its answer.
pub fn fork_point(messages: &[Message], at: usize) -> usize {
    let mut keep = (at + 1).min(messages.len());
    while let Some(Message::User { content }) = messages.get(keep) {
        let results = content
            .iter()
            .any(|content| matches!(content, UserContent::ToolResult(_)));
        if !results || starts_turn(&messages[keep]) {
            break;
        }
        keep += 1;
    }
    keep
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Speaker {
    User,
    Assistant,
    /// The summary a compaction put in place of what was said before it.
    Summary,
}

impl Speaker {
    fn heading(self) -> &'static str {
        match self {
            Speaker::User => "## User",
            Speaker::Assistant => "## Assistant",
            Speaker::Summary => "## Summary of the earlier conversation",
        }
    }
}

/// The whole conversation, a heading over each message, as Zed copies a
/// thread.
pub fn thread(messages: &[Message]) -> String {
    messages
        .iter()
        .filter_map(said)
        .map(|(speaker, texts)| format!("{}\n\n{}", speaker.heading(), texts.join("\n\n")))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The conversation as a file of its own: YAML front matter, which Obsidian
/// shows as properties and other tools skip over, then [`thread`]. None when
/// nothing was said yet.
pub fn document(id: &str, started: Option<&str>, messages: &[Message]) -> Option<String> {
    framed(id, started, messages, thread(messages))
}

/// [`document`] with the tool calls and their results too, each result cut
/// to `result_chars`: for finding a detail in a conversation that was
/// compacted, `messages` being all it ever held.
pub fn detailed_document(
    id: &str,
    started: Option<&str>,
    messages: &[Message],
    result_chars: usize,
) -> Option<String> {
    framed(id, started, messages, detailed(messages, result_chars))
}

fn framed(id: &str, started: Option<&str>, messages: &[Message], body: String) -> Option<String> {
    if body.is_empty() {
        return None;
    }
    let title = messages
        .iter()
        .filter_map(said)
        .find(|(speaker, _)| *speaker == Speaker::User)
        .map(|(_, texts)| rig_memory::title_of(texts[0]))
        .unwrap_or_else(|| id.to_owned());
    let title = title.replace(['\n', '\r'], " ");
    let mut front = format!(
        "---\ntitle: {}\nthread: {id}\n",
        serde_json::to_string(&title).ok()?
    );
    if let Some(started) = started {
        front.push_str(&format!("started: {started}\n"));
    }
    front.push_str("tags: [hey]\n---\n\n");
    Some(format!("{front}# {title}\n\n{body}\n"))
}

/// [`thread`] with what the model called and what came back: calls as
/// fenced JSON under their reply, results under the user, each cut to
/// `result_chars`.
pub fn detailed(messages: &[Message], result_chars: usize) -> String {
    let cut = |text: &str| match text.char_indices().nth(result_chars) {
        Some((at, _)) => format!(
            "{}\n… ({} more characters)",
            &text[..at],
            text[at..].chars().count()
        ),
        None => text.to_owned(),
    };
    let fence = |label: &str, body: &str| {
        let ticks = "`".repeat(longest_run(body).max(2) + 1);
        format!("{label}\n{ticks}\n{body}\n{ticks}")
    };
    messages
        .iter()
        .filter_map(|message| {
            let mut parts: Vec<String> = Vec::new();
            let heading = match said(message) {
                Some((speaker, texts)) => {
                    parts.extend(texts.iter().map(|text| (*text).to_owned()));
                    speaker.heading()
                }
                None => match message {
                    Message::Assistant(_) => Speaker::Assistant.heading(),
                    _ => Speaker::User.heading(),
                },
            };
            match message {
                Message::Assistant(reply) => {
                    for content in &reply.content {
                        if let AssistantContent::ToolCall(call) = content {
                            let args = serde_json::Value::Object(call.function.arguments.clone());
                            parts.push(fence(
                                &format!("**Tool call** `{}`", call.function.name),
                                &cut(&serde_json::to_string_pretty(&args).unwrap_or_default()),
                            ));
                        }
                    }
                }
                Message::User { content } => {
                    for content in content {
                        if let UserContent::ToolResult(result) = content {
                            let text: Vec<&str> = result
                                .content
                                .iter()
                                .filter_map(rig_core::message::ToolResultContent::as_text)
                                .filter(|text| steer::prompts_in(text).is_none())
                                .collect();
                            if text.is_empty() {
                                continue;
                            }
                            let label = match result.is_error {
                                true => format!("**Tool error** `{}`", result.name),
                                false => format!("**Tool result** `{}`", result.name),
                            };
                            parts.push(fence(&label, &cut(&text.join("\n"))));
                        }
                    }
                }
                Message::System { .. } => return None,
            }
            (!parts.is_empty()).then(|| format!("{heading}\n\n{}", parts.join("\n\n")))
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The length of the longest run of backticks in `text`.
fn longest_run(text: &str) -> usize {
    let (mut longest, mut run) = (0, 0);
    for character in text.chars() {
        run = if character == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    longest
}

/// The latest reply: all the model wrote after the prompt it answered, as
/// Zed copies an agent response.
pub fn last_reply(messages: &[Message]) -> Option<String> {
    let said: Vec<_> = messages.iter().filter_map(said).collect();
    let end = said
        .iter()
        .rposition(|(speaker, _)| *speaker == Speaker::Assistant)?
        + 1;
    let start = said[..end]
        .iter()
        .rposition(|(speaker, _)| *speaker != Speaker::Assistant)
        .map_or(0, |prompt| prompt + 1);
    let texts: Vec<&str> = said[start..end]
        .iter()
        .flat_map(|(_, texts)| texts)
        .copied()
        .collect();
    Some(texts.join("\n\n"))
}

/// A message someone sent, not generated context, a summary or tool traffic.
pub fn is_exchange(message: &Message) -> bool {
    let has_media = match message {
        Message::User { content } => content.iter().any(|part| {
            matches!(
                part,
                UserContent::Image(_)
                    | UserContent::Audio(_)
                    | UserContent::Video(_)
                    | UserContent::Document(_)
            )
        }),
        Message::Assistant(reply) => reply
            .content
            .iter()
            .any(|part| matches!(part, AssistantContent::Image(_))),
        Message::System { .. } => false,
    };
    has_media || said(message).is_some_and(|(speaker, _)| speaker != Speaker::Summary)
}

/// Who spoke in `message` and what they said, unless it says nothing, as one
/// carrying only tool results does; those results may carry what the user
/// sent while the model worked.
fn said(message: &Message) -> Option<(Speaker, Vec<&str>)> {
    let (speaker, texts): (_, Vec<&str>) = match message {
        Message::System { .. } => return None,
        Message::User { content } => {
            let summary = content.iter().find_map(|content| match content {
                UserContent::Text(text) => summary_in(&text.text),
                _ => None,
            });
            match summary {
                Some(summary) => (Speaker::Summary, vec![summary]),
                None => (
                    Speaker::User,
                    content
                        .iter()
                        .flat_map(|content| match content {
                            UserContent::Text(text) if !is_context(&text.text) => {
                                vec![text.text.as_str()]
                            }
                            UserContent::ToolResult(result) => steer::prompts(result).collect(),
                            _ => Vec::new(),
                        })
                        .collect(),
                ),
            }
        }
        Message::Assistant(reply) => (
            Speaker::Assistant,
            reply
                .content
                .iter()
                .filter_map(|content| match content {
                    AssistantContent::Text(text) => Some(text.text.as_str()),
                    _ => None,
                })
                .collect(),
        ),
    };
    let texts: Vec<&str> = texts
        .into_iter()
        .map(|text| text.trim_matches(['\n', '\r']))
        .filter(|text| !text.trim().is_empty())
        .collect();
    (!texts.is_empty()).then_some((speaker, texts))
}

#[cfg(test)]
mod tests {
    use rig_core::message::{AssistantMessage, CallId, ToolName};

    use super::*;

    fn assistant(content: Vec<AssistantContent>) -> Message {
        Message::Assistant(AssistantMessage::new(content))
    }

    #[test]
    fn the_horizon_falls_on_the_start_of_a_turn() {
        let mut messages = Vec::new();
        for turn in 0..50 {
            messages.push(Message::user(format!("q{turn}")));
            messages.push(assistant(vec![AssistantContent::text("a")]));
        }
        assert_eq!(horizon(&messages[..10], 80), 0);
        let at = horizon(&messages, 20);
        assert_eq!(at, 80);
        assert!(starts_turn(&messages[at]));
        assert_eq!(earlier(&messages, at - 20, 20), 60);
    }

    #[test]
    fn a_fork_keeps_the_results_of_the_calls_it_keeps() {
        let read = ToolName::new("read").unwrap();
        let messages = [
            Message::user("first"),
            assistant(vec![AssistantContent::tool_call(
                "1",
                read.clone(),
                serde_json::json!({}),
            )]),
            Message::tool_result(CallId::from_wire("1"), read, "contents"),
            Message::assistant("done"),
            Message::user("second"),
        ];
        assert_eq!(fork_point(&messages, 1), 3, "the call's result comes along");
        assert_eq!(fork_point(&messages, 3), 4);
        assert_eq!(fork_point(&messages, 0), 1);
        assert_eq!(fork_point(&messages, 4), 5);
    }

    #[test]
    fn latest_prompt_skips_the_response_and_tool_results() {
        let messages = [
            Message::user("earlier prompt"),
            Message::assistant("earlier answer"),
            Message::user("correct this\non two lines"),
            Message::tool_result(
                CallId::from_wire("1"),
                ToolName::new("read").unwrap(),
                "file contents",
            ),
            Message::assistant("latest answer"),
        ];
        assert_eq!(
            latest_prompt(&messages),
            Some((2, "correct this\non two lines".into()))
        );
        assert_eq!(latest_prompt(&messages[3..]), None);
    }

    #[test]
    fn last_reply_spans_the_turn_and_skips_what_was_not_said() {
        let read = ToolName::new("read").unwrap();
        let messages = [
            Message::user("first"),
            Message::assistant("old answer"),
            Message::user("second"),
            assistant(vec![
                AssistantContent::reasoning("hmm"),
                AssistantContent::text("\nLet me look.\n\n"),
                AssistantContent::tool_call("1", read.clone(), serde_json::json!({})),
            ]),
            Message::tool_result(CallId::from_wire("1"), read, "file contents"),
            assistant(vec![AssistantContent::text(
                "A long line that the terminal wraps.\n\n```rs\nfn main() {}\n```",
            )]),
            Message::user("stopped before any answer"),
        ];
        assert_eq!(
            last_reply(&messages).as_deref(),
            Some(
                "Let me look.\n\nA long line that the terminal wraps.\n\n```rs\nfn main() {}\n```"
            )
        );
        assert_eq!(last_reply(&messages[..1]), None);
    }
}
