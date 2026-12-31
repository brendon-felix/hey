/* -------------------------------------------------------------------------- */
/*                              control/threads.rs                            */
/* -------------------------------------------------------------------------- */

//! `threads` (the user's `/threads`, `/resume`, `/fork`, `/new`, `/open`) and
//! `thread_message`, with which a conversation's agent starts other
//! conversations and talks to theirs.

use std::sync::Arc;

use futures::StreamExt;
use fuzzy_matcher::FuzzyMatcher;
use fuzzy_matcher::skim::SkimMatcherV2;
use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Context, THREAD_MESSAGE, THREADS, failed, head, invalid, tail};
use crate::host::{Host, ThreadError};
use crate::protocol::{
    Ask, ClientAction, Decision, Ending, Event, RunRequest, Surface, Task, ThreadInfo,
};
use crate::sessions::{SessionId, ThreadOrigin};
use crate::steer::Steer;
use crate::transcript;

/// How much of a conversation `read` gives unless asked for more.
const READ_CHARS: usize = 6_000;

/// The most `read` gives, so one call cannot fill the context.
const READ_MAX: usize = 40_000;

/// The longest reply `thread_message` brings back.
const REPLY_MAX: usize = 20_000;

/// What `read` shows of each tool result when asked for detail.
const RESULT_CHARS: usize = 1_500;

/// The most conversations suggested for one not found.
const SUGGESTED: usize = 5;

const THREADS_GUIDANCE: &str = "Looks at the user's conversations, which are threads on this \
host, and moves the terminal between them, as the user's `/threads`, `/resume`, `/fork`, \
`/new` and `/open` do.\n\
- `list`: the conversations, newest first, with their id, status and title.\n\
- `read`: what was said in one (`thread` is its id or words of its title; this conversation \
when left out), its last `last_chars` characters. `detail` adds the tool calls and results and, \
for a compacted conversation, the messages the summary replaced. This conversation shows as it \
was when this answer began.\n\
- `resume`: has the terminal show another conversation (the newest other one when `thread` is \
left out) once this answer ends.\n\
- `fork`: copies a conversation (this one when left out) and has the terminal go on in the copy \
once this answer ends.\n\
- `new`: has the terminal start an empty conversation once this answer ends.\n\
- `export`: writes a conversation as a Markdown file on the host and gives its path, which you \
can `read` and `search`. With `detail` it holds every message the conversation ever had, even \
those a compaction replaced: use it to find a detail the summary left out.\n\
To talk to another conversation, use `thread_message`.";

const MESSAGE_GUIDANCE: &str = "Sends a message to another conversation's agent, which answers \
it on its own, as a thread of its own on this host. Leave `thread` out to start a new \
conversation for a separate piece of work; give a conversation's id (see `threads`) to message \
an existing one, which is steered if it is answering now. The message is all that agent knows: \
give it the context it needs, and say what to report. It sees who sent it, and can message \
you back with this tool. With `wait`, you get its final reply once it is done (not from a \
conversation that was answering, or for a message sent by another conversation's agent); \
otherwise it works on its own and you read the outcome later with `threads`. Its tool calls \
that need approval come to the user, through you while you wait, else when they open it. Use it \
for work that deserves its own conversation; use `spawn_agents` for small delegated tasks.";

pub struct Threads {
    pub ctx: Arc<Context>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    List,
    Read,
    Resume,
    Fork,
    New,
    Export,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub action: Action,
    /// A conversation's id, or words of its date and title; this conversation when left out
    /// (for `resume`: the newest other one).
    #[serde(default)]
    pub thread: Option<String>,
    /// `list`: how many conversations to give, newest first; default 30.
    #[serde(default)]
    pub limit: Option<usize>,
    /// `list`: also the archived ones.
    #[serde(default)]
    pub archived: bool,
    /// `read`: how many of the last characters to give; default 6000, at most 40000.
    #[serde(default)]
    pub last_chars: Option<usize>,
    /// `read`, `export`: include tool calls and results, and what compaction replaced.
    #[serde(default)]
    pub detail: bool,
}

/// The conversation `query` names: by id, else the best match of its date
/// and title.
pub fn find<'a>(threads: &'a [ThreadInfo], query: &str) -> Option<&'a ThreadInfo> {
    let query = query.trim();
    threads
        .iter()
        .find(|thread| thread.summary.id.as_str() == query)
        .or_else(|| {
            let matcher = SkimMatcherV2::default();
            threads
                .iter()
                .filter_map(|thread| {
                    Some((
                        matcher.fuzzy_match(&thread.summary.to_string(), query)?,
                        thread,
                    ))
                })
                .max_by_key(|(score, _)| *score)
                .map(|(_, thread)| thread)
        })
}

/// Why `query` names no conversation, with those it may have meant. The
/// caller chooses: a message must not reach a conversation by a guess.
fn unmatched(threads: &[ThreadInfo], query: &str, current: &SessionId, other: &str) -> String {
    let known = threads.iter().map(|thread| {
        let text = format!("{} {}", thread.summary.id.as_str(), thread.summary);
        (describe(thread, current), text)
    });
    let near = crate::closest::closest(query, known, SUGGESTED);
    if near.is_empty() {
        return format!("no conversation matches {query:?}, nor comes close; {other}");
    }
    format!(
        "no conversation matches {query:?}. If you meant one of these, call again with its id as \
         `thread`; otherwise {other}:\n{}",
        near.join("\n")
    )
}

fn describe(thread: &ThreadInfo, current: &SessionId) -> String {
    let here = if thread.summary.id == *current {
        " (this conversation)"
    } else {
        ""
    };
    let archived = if thread.archived { ", archived" } else { "" };
    format!(
        "{}  [{}{archived}, {}]  {}{here}",
        thread.summary.id.as_str(),
        format!("{:?}", thread.status).to_lowercase(),
        thread.origin.label(),
        thread.summary.title
    )
}

impl Threads {
    fn all(&self, host: &Host) -> Result<Vec<ThreadInfo>, ToolExecutionError> {
        host.threads().map_err(|error| failed(format!("{error:#}")))
    }

    /// The conversation `query` names, or `default` when it is left out.
    fn resolve(
        &self,
        host: &Host,
        query: Option<&str>,
        default: Option<SessionId>,
    ) -> Result<SessionId, ToolExecutionError> {
        let Some(query) = query.filter(|query| !query.trim().is_empty()) else {
            return default.ok_or_else(|| failed("there is no other conversation"));
        };
        let threads = self.all(host)?;
        find(&threads, query)
            .map(|thread| thread.summary.id.clone())
            .ok_or_else(|| {
                invalid(unmatched(
                    &threads,
                    query,
                    &self.ctx.thread,
                    "`list` shows them all",
                ))
            })
    }

    fn list(&self, host: &Host, args: &Args) -> Result<String, ToolExecutionError> {
        let threads = self.all(host)?;
        let shown: Vec<String> = threads
            .iter()
            .filter(|thread| args.archived || !thread.archived)
            .take(args.limit.unwrap_or(30))
            .map(|thread| describe(thread, &self.ctx.thread))
            .collect();
        match shown.is_empty() {
            true => Ok("No conversations.".into()),
            false => Ok(shown.join("\n")),
        }
    }

    fn read(&self, host: &Host, args: &Args) -> Result<String, ToolExecutionError> {
        let id = self.resolve(host, args.thread.as_deref(), Some(self.ctx.thread.clone()))?;
        let name = id.as_str();
        let messages = host
            .thread_messages(&id, args.detail)
            .map_err(|error| failed(format!("{error:#}")))?;
        let text = match args.detail {
            true => transcript::detailed(&messages, RESULT_CHARS),
            false => transcript::thread(&messages),
        };
        if text.is_empty() {
            return Ok(format!("Nothing was said in {name} yet."));
        }
        let wanted = args.last_chars.unwrap_or(READ_CHARS).clamp(1, READ_MAX);
        let (shown, left_out) = tail(&text, wanted);
        let note = match left_out {
            0 => String::new(),
            skipped => format!(
                "(the earlier {skipped} characters are left out; `last_chars` gives more, or \
                 `export` writes the whole of it to a file)\n\n"
            ),
        };
        Ok(format!("Conversation {name}:\n\n{note}{shown}"))
    }

    fn show(&self, thread: SessionId, told: &str) -> Result<String, ToolExecutionError> {
        let name = thread.as_str();
        self.ctx.terminal(ClientAction::Open {
            thread: thread.clone(),
        })?;
        Ok(format!(
            "{told} {name}; the terminal switches once this answer ends."
        ))
    }
}

impl Tool for Threads {
    const NAME: &'static str = THREADS;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        THREADS_GUIDANCE.into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        match args.action {
            Action::List => self.list(&host, &args),
            Action::Read => self.read(&host, &args),
            Action::Resume => {
                let default = self
                    .all(&host)?
                    .into_iter()
                    .find(|thread| !thread.archived && thread.summary.id != self.ctx.thread)
                    .map(|thread| thread.summary.id);
                let id = self.resolve(&host, args.thread.as_deref(), default)?;
                self.show(id, "Resuming")
            }
            Action::Fork => {
                let id =
                    self.resolve(&host, args.thread.as_deref(), Some(self.ctx.thread.clone()))?;
                let name = id.as_str();
                let copy = host
                    .fork_as(&id, None, ThreadOrigin::Agent)
                    .map_err(|error| failed(format!("{error:#}")))?;
                let made = copy.as_str();
                match self.show(copy.clone(), &format!("Forked {name} as")) {
                    Ok(told) => Ok(told),
                    Err(_) => Ok(format!(
                        "Forked {name} as {made}; there is no terminal to move to it, so it is only \
                         there to resume."
                    )),
                }
            }
            Action::New => {
                if !self.ctx.surface.accepts_terminal_actions() {
                    return Err(failed(
                        "starting a blank conversation needs hey's interactive terminal",
                    ));
                }
                let id = host
                    .new_agent_thread()
                    .map_err(|error| failed(format!("{error:#}")))?;
                self.show(id, "Starting a new conversation,")
            }
            Action::Export => {
                let id =
                    self.resolve(&host, args.thread.as_deref(), Some(self.ctx.thread.clone()))?;
                let name = id.as_str();
                let path = host
                    .export_markdown(&id, args.detail)
                    .map_err(|error| failed(format!("{error:#}")))?;
                Ok(format!(
                    "Wrote {} on {}, the {} of {name}. It is as the conversation was when this \
                     answer began.",
                    path.display(),
                    host.name(),
                    match args.detail {
                        true => "whole conversation, compacted parts and tool calls included,",
                        false => "conversation as the model reads it now,",
                    }
                ))
            }
        }
    }
}

/// The tool that messages another conversation.
pub struct ThreadMessage {
    pub ctx: Arc<Context>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MessageArgs {
    /// The conversation to message, by id or words of its title; leave it out to start a new one.
    #[serde(default)]
    pub thread: Option<String>,
    /// What to tell its agent, with all the context it needs.
    pub message: String,
    /// Wait for its final reply, and give it back.
    #[serde(default)]
    pub wait: bool,
}

impl ThreadMessage {
    /// What the receiving agent is shown.
    fn prompt(&self, message: &str) -> String {
        format!(
            "Message from the agent of conversation {}:\n\n{message}",
            self.ctx.thread.as_str()
        )
    }

    /// Waits for the run in `target` to end, putting the questions it asks
    /// to the user through this run, and returns its reply.
    async fn wait(
        &self,
        host: &Arc<Host>,
        target: &SessionId,
        mut events: crate::host::Events,
    ) -> Result<String, ToolExecutionError> {
        let name = target.as_str();
        let ending = loop {
            let logged = tokio::select! {
                logged = events.next() => logged,
                () = self.ctx.run.stopped() => {
                    host.stop(target);
                    return Err(failed("The user stopped the run."));
                }
            };
            let Some(logged) = logged else {
                return Err(failed(format!(
                    "the run in {name} ended without saying how"
                )));
            };
            match logged.event {
                Event::Approval { id, ask } => {
                    let ask = match ask {
                        Ask::Tool { name, machine, .. } => Ask::Tool {
                            name,
                            agent: Some(format!("conversation {}", target.as_str())),
                            machine,
                        },
                        other => other,
                    };
                    let decision = match self.ctx.run.ask(ask).await {
                        Decision::Stop => {
                            host.stop(target);
                            return Err(failed("The user stopped the run."));
                        }
                        decision => decision,
                    };
                    host.answer(target, id, decision);
                }
                Event::End { ending, .. } => break ending,
                _ => {}
            }
        };
        match ending {
            Ending::Answered => {
                let reply = host.last_reply(target).unwrap_or_default();
                Ok(format!(
                    "Conversation {name} answered:\n\n{}",
                    head(&reply, REPLY_MAX)
                ))
            }
            Ending::Interrupted => Err(failed(format!("the run in {name} was interrupted"))),
            Ending::Failed { error } => Err(failed(format!("the run in {name} failed: {error}"))),
        }
    }
}

impl Tool for ThreadMessage {
    const NAME: &'static str = THREAD_MESSAGE;
    type Args = MessageArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        MESSAGE_GUIDANCE.into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<MessageArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: MessageArgs,
    ) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let threads = host
            .threads()
            .map_err(|error| failed(format!("{error:#}")))?;
        let (target, existing) = match args
            .thread
            .as_deref()
            .filter(|query| !query.trim().is_empty())
        {
            None => (SessionId::new(), false),
            Some(query) => match find(&threads, query) {
                Some(found) => (found.summary.id.clone(), true),
                None => {
                    return Err(invalid(unmatched(
                        &threads,
                        query,
                        &self.ctx.thread,
                        "leave `thread` out to start one, or list them with `threads`",
                    )));
                }
            },
        };
        if target == self.ctx.thread {
            return Err(invalid(
                "that is this conversation; write to the user instead",
            ));
        }
        let name = target.as_str();
        let wait = args.wait && self.ctx.surface != Surface::Thread;
        let prompt = self.prompt(&args.message);
        let request = RunRequest {
            prompt: prompt.clone(),
            attachments: Vec::new(),
            options: self.ctx.options.clone(),
            client: self
                .ctx
                .client
                .clone()
                .map(|client| crate::protocol::ClientInfo {
                    lent: None,
                    ..client
                }),
            task: Task::Answer,
            goal: None,
            surface: Surface::Thread,
            no_alert: false,
        };
        let origin = if existing {
            ThreadOrigin::Unknown
        } else {
            ThreadOrigin::Agent
        };
        match host.start_as(target.clone(), request, None, origin).await {
            Ok(events) => match wait {
                true => self.wait(&host, &target, events).await,
                false => {
                    drop(events);
                    let note = match (args.wait, wait) {
                        (true, false) => {
                            " (a message sent by another conversation's agent is not waited for)"
                        }
                        _ => "",
                    };
                    Ok(format!(
                        "Started {} conversation {name}{note}. It answers on its own; read how \
                         it went with `threads` (`read`), or wait for it to message you back.",
                        if existing { "a new answer in" } else { "new" }
                    ))
                }
            },
            Err(ThreadError::Busy) => {
                let steer = Steer {
                    prompt,
                    attachments: Vec::new(),
                };
                match host.steer(&target, steer).await {
                    true => Ok(format!(
                        "Conversation {name} is answering; its agent is handed your message as \
                         soon as it can take it."
                    )),
                    false => Err(failed(format!(
                        "conversation {name} is finishing its answer; send again in a moment"
                    ))),
                }
            }
            Err(error) => Err(failed(error.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::ThreadStatus;
    use crate::sessions::Summary;

    fn thread(id: &str, title: &str) -> ThreadInfo {
        ThreadInfo {
            summary: Summary {
                id: id.parse().unwrap(),
                title: title.into(),
            },
            status: ThreadStatus::Idle,
            pinned: false,
            project: None,
            archived: false,
            origin: ThreadOrigin::Unknown,
        }
    }

    #[test]
    fn a_conversation_is_found_by_id_or_by_words_of_its_title() {
        let threads = [
            thread("20260102-000000000", "Fix the parser"),
            thread("20260101-000000000", "Deploy the website"),
        ];
        assert_eq!(
            find(&threads, "20260101-000000000").unwrap().summary.title,
            "Deploy the website"
        );
        assert_eq!(
            find(&threads, "website").unwrap().summary.title,
            "Deploy the website"
        );
        assert_eq!(
            find(&threads, "parser").unwrap().summary.title,
            "Fix the parser"
        );
        assert!(find(&threads, "zzzz").is_none());
    }

    #[test]
    fn a_listed_conversation_can_be_found_by_the_id_it_is_listed_with() {
        // `SessionId` displays as a date, which names no conversation.
        let threads = [thread("20260102-101500000_ab", "Fix the parser")];
        let listed = describe(&threads[0], &threads[0].summary.id);
        let id = listed.split_whitespace().next().unwrap();
        assert_eq!(id, "20260102-101500000_ab");
        assert!(find(&threads, id).is_some());
    }

    #[test]
    fn a_conversation_not_found_is_answered_with_the_closest_ones_and_their_ids() {
        let threads = [
            thread("20260102-101500000_ab", "Fix the parser"),
            thread("20260101-000000000_cd", "Durable attachment uploads"),
        ];
        let query = "Durable Attachment Transfers for Writeback Sync";
        assert!(find(&threads, query).is_none());
        let told = unmatched(&threads, query, &threads[0].summary.id, "list them");
        assert!(told.contains("20260101-000000000_cd") && !told.contains("parser"));
        let told = unmatched(&threads, "20260102-1015 x", &threads[0].summary.id, "list");
        assert!(told.contains("20260102-101500000_ab") && told.contains("this conversation"));
        let told = unmatched(&threads, "zzzz", &threads[0].summary.id, "list them");
        assert!(told.ends_with("nor comes close; list them"), "{told}");
    }
}
