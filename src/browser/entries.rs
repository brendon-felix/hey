/* -------------------------------------------------------------------------- */
/*                             browser/entries.rs                             */
/* -------------------------------------------------------------------------- */

//! A conversation as entries to look through and unfold, as Zed's agent
//! panel shows a thread: what was said in full, and thinking, tool calls
//! and subagents as a line each. Built from
//! what the conversation saved, and kept up as its run goes on.

use std::ops::Range;
use std::sync::Arc;
use std::time::Duration;

use rig_core::message::{AssistantContent, CallId, Message, ToolResult, UserContent};
use serde::Deserialize;
use yansi::Paint;

use crate::compaction;
use crate::mention;
use crate::protocol::{AgentId, Ending, Event};
use crate::render::{self, Style, palette};
use crate::steer;
use crate::subagents;

/// Steps of a subagent an unfolded card shows: its latest.
const AGENT_STEPS: usize = 8;

#[derive(Default)]
pub struct Transcript {
    entries: Vec<Entry>,
    /// The saved message being read, which entries pushed now come from.
    reading: Option<usize>,
}

pub struct Entry {
    kind: Kind,
    expanded: bool,
    /// Its header, as last drawn.
    header: Option<Header>,
    /// The rows below its header, as last drawn.
    body: Option<Body>,
    /// Those of a reply or reasoning instead, kept as its text grows.
    grown: Option<Box<Grown>>,
    /// The number of lines of folded reasoning at the last width.
    thinking_lines: Option<(usize, usize)>,
    /// The saved message it came from, counted from the first given to
    /// [`Transcript::saved`]; none for what a run streams.
    at: Option<usize>,
    /// Whether it is what the user typed to start a turn, as opposed to a
    /// message steered into a tool result, which cannot be cut at.
    turn: bool,
    /// For the first entry of a response, whether the response shows its
    /// parts rather than a summary.
    group: bool,
}

struct Header {
    width: usize,
    expanded: bool,
    row: Option<Arc<str>>,
}

struct Body {
    width: usize,
    expanded: bool,
    rows: Vec<Arc<str>>,
}

struct Grown {
    width: usize,
    rows: render::Grown,
}

#[derive(PartialEq)]
enum Kind {
    User(String),
    Reply {
        text: String,
        open: bool,
    },
    Thinking {
        text: String,
        took: Option<Duration>,
        open: bool,
    },
    Tool(Tool),
    Agent(Agent),
    Compacted {
        summary: String,
        sizes: Option<(u64, u64)>,
    },
    Notice(String),
    Error(String),
}

#[derive(PartialEq)]
struct Tool {
    name: String,
    /// Its arguments' JSON, as far as the model has written them.
    args: String,
    /// The file its arguments name, if any, once they are whole.
    path: Option<String>,
    machine: Option<String>,
    call: Option<CallId>,
    /// What a command printed as it ran.
    output: String,
    state: ToolState,
    /// The semantic outcome of a command or file change, when known.
    outcome: Option<String>,
}

#[derive(PartialEq)]
enum ToolState {
    /// The model is writing it.
    Writing,
    Running,
    Done(String),
    Failed(String),
    /// It ended without a result, as when its answer was stopped.
    Unanswered,
}

/// A subagent's task, from the call that started it.
#[derive(PartialEq)]
struct Agent {
    agent: Option<AgentId>,
    label: String,
    message: String,
    /// The `spawn_agents` call it is part of, and its place among the call's
    /// tasks, which the call's result reports in the same order.
    spawn: Option<(CallId, usize)>,
    steps: Vec<render::AgentStep>,
    state: AgentState,
}

#[derive(PartialEq)]
enum AgentState {
    Waiting,
    Working,
    Done(String),
    Failed(String),
    Stopped,
}

#[derive(Deserialize)]
struct Spawned {
    agents: Vec<Task>,
}

#[derive(Deserialize)]
struct Task {
    label: String,
    message: String,
    #[serde(default)]
    agent: Option<AgentId>,
}

#[derive(Deserialize)]
struct Report {
    agent: AgentId,
    #[serde(default)]
    output: Option<String>,
    #[serde(default)]
    error: Option<String>,
}

impl Transcript {
    /// What `messages` said, everything in them ended.
    pub fn saved(messages: &[Message]) -> Self {
        let mut transcript = Self::default();
        for (at, message) in messages.iter().enumerate() {
            transcript.reading = Some(at);
            transcript.message(message);
        }
        transcript.reading = None;
        transcript.settle();
        transcript
    }

    /// Moves where each saved entry says it came from `by` messages on, as
    /// when they are shown after other messages.
    pub fn offset(&mut self, by: usize) {
        for entry in &mut self.entries {
            if let Some(at) = &mut entry.at {
                *at += by;
            }
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Puts what came before `self` in front of it.
    pub fn prepend(&mut self, earlier: Transcript) {
        self.entries.splice(0..0, earlier.entries);
    }

    /// Forgets the first `count` entries.
    pub fn drop_front(&mut self, count: usize) {
        self.entries.drain(..count.min(self.entries.len()));
    }

    pub fn get(&self, index: usize) -> Option<&Entry> {
        self.entries.get(index)
    }

    pub fn entry(&mut self, index: usize) -> Option<&mut Entry> {
        self.entries.get_mut(index)
    }

    pub fn entries(&mut self) -> impl Iterator<Item = &mut Entry> {
        self.entries.iter_mut()
    }

    /// The first entry from saved message `at` or a later one.
    pub fn first_from(&self, at: usize) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.at.is_some_and(|from| from >= at))
    }

    /// The subagent the entry at `index` stands for, once it has started.
    pub fn agent(&self, index: usize) -> Option<&AgentId> {
        match &self.entries.get(index)?.kind {
            Kind::Agent(agent) => agent.agent.as_ref(),
            _ => None,
        }
    }

    /// Unfolds the entries that unfolded in `before`, a transcript of the
    /// same conversation, where the two still agree, and takes the rows
    /// drawn for what has not changed.
    pub fn unfold_as(&mut self, before: &mut Transcript) {
        for (entry, was) in self.entries.iter_mut().zip(&mut before.entries) {
            if std::mem::discriminant(&entry.kind) != std::mem::discriminant(&was.kind) {
                break;
            }
            entry.expanded = was.expanded;
            entry.group = was.group;
            if entry.kind == was.kind {
                entry.header = was.header.take();
                entry.body = was.body.take();
                entry.thinking_lines = was.thinking_lines;
            }
            if let (
                Kind::Reply { text, .. } | Kind::Thinking { text, .. },
                Kind::Reply { text: old, .. } | Kind::Thinking { text: old, .. },
            ) = (&entry.kind, &was.kind)
                && text.starts_with(old.as_str())
            {
                entry.grown = was.grown.take();
            }
        }
    }

    pub fn user(&mut self, text: &str) {
        self.push(Kind::User(text.to_owned()));
    }

    fn message(&mut self, message: &Message) {
        match message {
            Message::System { .. } => {}
            Message::User { content } => content.iter().for_each(|content| match content {
                UserContent::Text(text) if !mention::is_context(&text.text) => {
                    match compaction::summary_in(&text.text) {
                        Some(summary) => self.push(Kind::Compacted {
                            summary: summary.to_owned(),
                            sizes: None,
                        }),
                        None => {
                            self.user(&text.text);
                            if let Some(entry) = self.entries.last_mut() {
                                entry.turn = true;
                            }
                        }
                    }
                }
                UserContent::ToolResult(result) => {
                    let (result, steered) = steer::split(result.clone());
                    self.result(&result);
                    steered.iter().for_each(|sent| self.user(&sent.prompt));
                }
                _ => {}
            }),
            Message::Assistant(assistant) => {
                for content in &assistant.content {
                    match content {
                        AssistantContent::Text(text) => self.text(&text.text),
                        AssistantContent::Reasoning(reasoning) => self.reasoning(&reasoning.text),
                        AssistantContent::ToolCall(call) => {
                            let args = serde_json::Value::Object(call.function.arguments.clone());
                            self.call(
                                call.function.name.as_str(),
                                &args.to_string(),
                                None,
                                Some(call.id.clone()),
                            );
                        }
                        _ => {}
                    }
                    self.close();
                }
            }
        }
    }

    /// Takes in what a run did next.
    pub fn advance(&mut self, event: &Event) {
        match event {
            Event::Text { text } => self.text(text),
            Event::Reasoning { text } => self.reasoning(text),
            Event::PartEnd => self.close(),
            Event::Thought { duration } => self.thought(*duration),
            Event::ToolCallStart { name } => self.push(Kind::Tool(Tool {
                name: name.clone(),
                args: String::new(),
                path: None,
                machine: None,
                call: None,
                output: String::new(),
                state: ToolState::Writing,
                outcome: None,
            })),
            Event::ToolCallArguments { json } => {
                if let Some(at) = self.last_tool(|tool| matches!(tool.state, ToolState::Writing)) {
                    let entry = &mut self.entries[at];
                    if let Kind::Tool(tool) = &mut entry.kind {
                        tool.args.push_str(json);
                    }
                    entry.touch();
                }
            }
            Event::ToolCall {
                name,
                args,
                machine,
                call,
            } => self.call(name, args, machine.clone(), call.clone()),
            Event::Output { text } => {
                if let Some(at) = self.last_tool(|tool| matches!(tool.state, ToolState::Running)) {
                    let entry = &mut self.entries[at];
                    if let Kind::Tool(tool) = &mut entry.kind {
                        tool.output.push_str(text);
                    }
                    entry.touch();
                }
            }
            Event::ToolResult { result } => self.result(result),
            Event::Notice { text } => self.push(Kind::Notice(text.clone())),
            Event::Attached { name } => self.push(Kind::Notice(format!("@ {name}"))),
            Event::Steered { prompt, .. } => self.user(prompt),
            Event::Plan { on: true } => self.push(Kind::Notice("plan mode".into())),
            Event::Plan { on: false } => self.push(Kind::Notice("left plan mode".into())),
            Event::Client { .. } => {}
            Event::Compacted {
                summary,
                before,
                after,
            } => self.push(Kind::Compacted {
                summary: summary.clone(),
                sizes: Some((*before, *after)),
            }),
            Event::AgentStarted { agent, label } => self.agent_started(agent, label),
            Event::Agent { agent, step } => {
                if let Some(step) = render::AgentStep::from_event(step) {
                    self.with_agent(agent, |card| card.steps.push(step));
                }
            }
            Event::AgentEnded { agent, error } => self.with_agent(agent, |card| {
                card.state = match error {
                    Some(error) => AgentState::Failed(error.clone()),
                    None => AgentState::Done(String::new()),
                };
            }),
            Event::End { ending, .. } => {
                self.settle();
                match ending {
                    Ending::Answered => {}
                    Ending::Interrupted => self.push(Kind::Notice("interrupted".into())),
                    Ending::Failed { error } => self.push(Kind::Error(error.clone())),
                }
            }
            Event::Began { .. }
            | Event::Approval { .. }
            | Event::Decided { .. }
            | Event::ClientCall { .. }
            | Event::Claimed { .. }
            | Event::Context { .. } => {}
        }
    }

    /// Ends what is open: text and thinking, and calls and subagents that
    /// had no result.
    pub fn settle(&mut self) {
        self.close();
        for entry in &mut self.entries {
            match &mut entry.kind {
                Kind::Tool(tool)
                    if matches!(tool.state, ToolState::Writing | ToolState::Running) =>
                {
                    tool.state = ToolState::Unanswered;
                }
                Kind::Agent(agent)
                    if matches!(agent.state, AgentState::Waiting | AgentState::Working) =>
                {
                    agent.state = AgentState::Stopped;
                }
                _ => continue,
            }
            entry.touch();
        }
    }

    fn push(&mut self, kind: Kind) {
        self.close();
        let mut entry = Entry::new(kind);
        entry.at = self.reading;
        self.entries.push(entry);
    }

    /// Ends the text or thinking being written.
    fn close(&mut self) {
        if let Some(entry) = self.entries.last_mut()
            && let Kind::Reply { open, .. } | Kind::Thinking { open, .. } = &mut entry.kind
            && std::mem::take(open)
        {
            entry.touch();
        }
    }

    fn text(&mut self, text: &str) {
        match self.entries.last_mut() {
            Some(
                entry @ Entry {
                    kind: Kind::Reply { open: true, .. },
                    ..
                },
            ) => {
                if let Kind::Reply { text: written, .. } = &mut entry.kind {
                    written.push_str(text);
                }
                entry.touch();
            }
            _ if text.trim().is_empty() => {}
            _ => self.push(Kind::Reply {
                text: text.to_owned(),
                open: true,
            }),
        }
    }

    fn reasoning(&mut self, text: &str) {
        match self.entries.last_mut() {
            Some(
                entry @ Entry {
                    kind: Kind::Thinking { open: true, .. },
                    ..
                },
            ) => {
                if let Kind::Thinking { text: written, .. } = &mut entry.kind {
                    written.push_str(text);
                }
                entry.touch();
            }
            _ => self.push(Kind::Thinking {
                text: text.to_owned(),
                took: None,
                open: true,
            }),
        }
    }

    /// Reasoning ended after `duration`: that of the thinking block open, or
    /// of reasoning whose text the provider withholds.
    fn thought(&mut self, duration: Duration) {
        match self.entries.last_mut() {
            Some(
                entry @ Entry {
                    kind: Kind::Thinking { open: true, .. },
                    ..
                },
            ) => {
                if let Kind::Thinking { took, open, .. } = &mut entry.kind {
                    *took = Some(duration);
                    *open = false;
                }
                entry.touch();
            }
            _ => self.push(Kind::Thinking {
                text: String::new(),
                took: Some(duration),
                open: false,
            }),
        }
    }

    fn call(&mut self, name: &str, args: &str, machine: Option<String>, call: Option<CallId>) {
        let machine = machine.or_else(|| render::call_machine(args));
        let written = self.entries.iter().position(|entry| {
            matches!(&entry.kind, Kind::Tool(tool) if matches!(tool.state, ToolState::Writing) && tool.name == name)
        });
        if name == subagents::TOOL {
            let cards = spawned(args, call.as_ref())
                .into_iter()
                .map(|agent| Entry::new(Kind::Agent(agent)));
            match written {
                Some(at) => _ = self.entries.splice(at..=at, cards),
                None => {
                    self.close();
                    self.entries.extend(cards);
                }
            }
            return;
        }
        let tool = Tool {
            name: name.to_owned(),
            args: args.to_owned(),
            path: path_in(args),
            machine,
            call,
            output: String::new(),
            state: ToolState::Running,
            outcome: None,
        };
        match written {
            Some(at) => self.entries[at] = Entry::new(Kind::Tool(tool)),
            None => self.push(Kind::Tool(tool)),
        }
    }

    fn result(&mut self, result: &ToolResult) {
        let text = render::result_text(result);
        let called = |tool: &Tool| tool.call.as_ref() == Some(&result.call);
        if let Some(at) = self.last_tool(called) {
            let entry = &mut self.entries[at];
            if let Kind::Tool(tool) = &mut entry.kind {
                let mut failed = result.is_error;
                if !failed {
                    let primary = render::primary_text(result);
                    if let Some((summary, command_failed)) =
                        render::command_outcome(&tool.name, primary)
                    {
                        failed = command_failed;
                        tool.outcome = Some(summary);
                    } else {
                        tool.outcome =
                            render::file_outcome(&tool.name, tool.path.as_deref(), primary);
                    }
                }
                tool.state = match failed {
                    true => ToolState::Failed(text),
                    false => ToolState::Done(text),
                };
            }
            entry.touch();
            return;
        }
        let reports: Vec<Report> = serde_json::from_str(&text).unwrap_or_default();
        for entry in &mut self.entries {
            let Kind::Agent(card) = &mut entry.kind else {
                continue;
            };
            let Some((_, task)) = card.spawn.as_ref().filter(|(call, _)| *call == result.call)
            else {
                continue;
            };
            card.state = match reports.get(*task) {
                Some(Report {
                    error: Some(error),
                    agent,
                    ..
                }) => {
                    card.agent = Some(agent.clone());
                    AgentState::Failed(error.clone())
                }
                Some(Report { output, agent, .. }) => {
                    card.agent = Some(agent.clone());
                    AgentState::Done(output.clone().unwrap_or_default())
                }
                None if result.is_error => AgentState::Failed(text.clone()),
                // The call ended, but without a report this card can read.
                None => AgentState::Done(String::new()),
            };
            entry.touch();
        }
    }

    /// The card of a task `agent` began: the one that named it, else the
    /// first waiting under `label`, else a card of its own.
    fn agent_started(&mut self, agent: &AgentId, label: &str) {
        let waiting = |card: &Agent, named: bool| {
            matches!(card.state, AgentState::Waiting)
                && match named {
                    true => card.agent.as_ref() == Some(agent),
                    false => card.agent.is_none() && card.label == label,
                }
        };
        let found = [true, false].into_iter().find_map(|named| {
            self.entries
                .iter()
                .rposition(|entry| matches!(&entry.kind, Kind::Agent(card) if waiting(card, named)))
        });
        match found {
            Some(at) => {
                let entry = &mut self.entries[at];
                if let Kind::Agent(card) = &mut entry.kind {
                    card.agent = Some(agent.clone());
                    card.state = AgentState::Working;
                }
                entry.touch();
            }
            None => self.push(Kind::Agent(Agent {
                agent: Some(agent.clone()),
                label: label.to_owned(),
                message: String::new(),
                spawn: None,
                steps: Vec::new(),
                state: AgentState::Working,
            })),
        }
    }

    fn with_agent(&mut self, agent: &AgentId, change: impl FnOnce(&mut Agent)) {
        let entry = self.entries.iter_mut().rev().find(
            |entry| matches!(&entry.kind, Kind::Agent(card) if card.agent.as_ref() == Some(agent)),
        );
        if let Some(entry) = entry {
            if let Kind::Agent(card) = &mut entry.kind {
                change(card);
            }
            entry.touch();
        }
    }

    fn last_tool(&self, matching: impl Fn(&Tool) -> bool) -> Option<usize> {
        self.entries
            .iter()
            .rposition(|entry| matches!(&entry.kind, Kind::Tool(tool) if matching(tool)))
    }

    /// Where each response begins and ends: the entries between one user
    /// message and the next.
    pub fn responses(&self) -> Vec<Range<usize>> {
        let mut responses = Vec::new();
        let mut start = None;
        for (at, entry) in self.entries.iter().enumerate() {
            match (&entry.kind, start) {
                (Kind::User(_), Some(from)) => {
                    responses.push(from..at);
                    start = None;
                }
                (Kind::User(_), None) => {}
                (_, None) => start = Some(at),
                (_, Some(_)) => {}
            }
        }
        if let Some(from) = start {
            responses.push(from..self.entries.len());
        }
        responses
    }

    /// The start of the latest response and its most useful activity to
    /// inspect. A new prompt with no activity must not select an older turn.
    pub fn latest_activity(&self, running: bool) -> Option<(usize, usize)> {
        let start = self
            .entries
            .iter()
            .rposition(|entry| matches!(entry.kind, Kind::User(_)))
            .map_or(0, |at| at + 1);
        let at = (start..self.entries.len())
            .filter_map(|at| {
                let priority = match &self.entries[at].kind {
                    Kind::Tool(tool) if matches!(tool.state, ToolState::Failed(_)) => 0,
                    Kind::Agent(agent) if matches!(agent.state, AgentState::Failed(_)) => 0,
                    Kind::Tool(_) | Kind::Agent(_) => 1,
                    // A finished reasoning-only turn can also have a group.
                    Kind::Thinking { .. } if !running => 2,
                    _ => return None,
                };
                Some((priority, at))
            })
            .min()?
            .1;
        Some((start, at))
    }

    /// A line telling what the response in `range` did: the files it
    /// changed and read, its commands, other tool calls and subagents.
    pub fn tally(&self, range: Range<usize>) -> String {
        let mut edited = std::collections::BTreeSet::new();
        let mut read = std::collections::BTreeSet::new();
        let (mut ran, mut other, mut agents, mut failed) = (0, 0, 0, 0);
        for entry in &self.entries[range] {
            match &entry.kind {
                Kind::Tool(tool) => {
                    if matches!(tool.state, ToolState::Failed(_)) {
                        failed += 1;
                    }
                    let path = tool.path.clone().unwrap_or_default();
                    match tool.name.as_str() {
                        "edit_many" => {
                            let args = serde_json::from_str::<serde_json::Value>(&tool.args);
                            let args = args.unwrap_or_default();
                            let files = args["files"].as_array().into_iter().flatten();
                            edited.extend(
                                files.filter_map(|file| Some(file["path"].as_str()?.to_owned())),
                            );
                        }
                        "read" => _ = read.insert(path),
                        "write" | "edit" | "move" | "delete" => _ = edited.insert(path),
                        "shell" | "bash" | "spawn_process" => ran += 1,
                        _ => other += 1,
                    }
                }
                Kind::Agent(_) => agents += 1,
                _ => {}
            }
        }
        let count = |count: usize, one: &str, many: &str| match count {
            1 => format!("1 {one}"),
            count => format!("{count} {many}"),
        };
        let mut said = Vec::new();
        if !edited.is_empty() {
            said.push(format!("edited {}", count(edited.len(), "file", "files")));
        }
        if !read.is_empty() {
            said.push(format!("read {}", count(read.len(), "file", "files")));
        }
        if ran > 0 {
            said.push(format!("ran {}", count(ran, "command", "commands")));
        }
        if other > 0 {
            said.push(count(other, "other tool call", "other tool calls"));
        }
        if agents > 0 {
            said.push(count(agents, "subagent", "subagents"));
        }
        if failed > 0 {
            said.push(count(failed, "failure", "failures"));
        }
        said.join(" · ")
    }

    /// The last text reply of `range`, which a closed response previews.
    pub fn last_reply(&self, range: Range<usize>) -> Option<usize> {
        range
            .rev()
            .find(|&at| matches!(self.entries[at].kind, Kind::Reply { .. }))
    }

    /// Whether anything in `range` is still being written or run.
    pub fn busy(&self, range: Range<usize>) -> bool {
        self.entries[range].iter().any(|entry| match &entry.kind {
            Kind::Reply { open, .. } | Kind::Thinking { open, .. } => *open,
            Kind::Tool(tool) => matches!(tool.state, ToolState::Writing | ToolState::Running),
            Kind::Agent(agent) => matches!(agent.state, AgentState::Waiting | AgentState::Working),
            _ => false,
        })
    }
}

/// The cards of a `spawn_agents` call's tasks, waiting to start.
fn spawned(args: &str, call: Option<&CallId>) -> Vec<Agent> {
    let tasks =
        serde_json::from_str::<Spawned>(args).map_or_else(|_| Vec::new(), |spawned| spawned.agents);
    tasks
        .into_iter()
        .enumerate()
        .map(|(at, task)| Agent {
            agent: task.agent,
            label: task.label,
            message: task.message,
            spawn: call.map(|call| (call.clone(), at)),
            steps: Vec::new(),
            state: AgentState::Waiting,
        })
        .collect()
}

impl Entry {
    fn new(kind: Kind) -> Self {
        Self {
            kind,
            expanded: false,
            header: None,
            body: None,
            grown: None,
            thinking_lines: None,
            at: None,
            turn: false,
            group: false,
        }
    }

    #[cfg(test)]
    pub fn undrawn(&self) -> bool {
        self.header.is_none() && self.body.is_none() && self.grown.is_none()
    }

    /// Forgets the rows drawn, as it changed. Text only grows, so what is
    /// kept of it stays right.
    fn touch(&mut self) {
        self.header = None;
        self.body = None;
        self.thinking_lines = None;
    }

    /// Whether the response it starts shows its parts.
    pub fn group_open(&self) -> bool {
        self.group
    }

    pub fn set_group_open(&mut self, open: bool) {
        self.group = open;
    }

    /// The saved message it came from, once saved.
    pub fn at(&self) -> Option<usize> {
        self.at
    }

    /// What the user typed, when it started a turn of the saved
    /// conversation: a message that can be edited.
    pub fn prompt(&self) -> Option<&str> {
        match &self.kind {
            Kind::User(text) if self.turn && self.at.is_some() => Some(text),
            _ => None,
        }
    }

    /// What the user said, including live or steered messages.
    pub fn user_text(&self) -> Option<&str> {
        match &self.kind {
            Kind::User(text) => Some(text),
            _ => None,
        }
    }

    pub fn is_user(&self) -> bool {
        self.user_text().is_some()
    }

    /// Whether it has more to show unfolded than folded.
    pub fn expandable(&self) -> bool {
        match &self.kind {
            Kind::Thinking { text, .. } => !text.trim().is_empty(),
            Kind::Tool(_) | Kind::Agent(_) | Kind::Compacted { .. } => true,
            Kind::User(_) | Kind::Reply { .. } | Kind::Notice(_) | Kind::Error(_) => false,
        }
    }

    pub fn expanded(&self) -> bool {
        self.expanded
    }

    /// Whether it shows as a single line, which others of its kind follow
    /// without a gap.
    pub fn compact(&self) -> bool {
        match &self.kind {
            Kind::Tool(_) | Kind::Agent(_) | Kind::Compacted { .. } | Kind::Thinking { .. } => {
                !self.expanded
            }
            Kind::Notice(_) => true,
            Kind::User(_) | Kind::Reply { .. } | Kind::Error(_) => false,
        }
    }

    pub fn set_expanded(&mut self, expanded: bool) {
        self.expanded = expanded && self.expandable();
    }

    /// Its rows, none wider than `width`; `spinner` is the frame shown for
    /// what is in progress.
    pub fn rows(&mut self, width: usize, style: &Style, spinner: &str) -> Vec<Arc<str>> {
        let fresh = self
            .header
            .as_ref()
            .is_some_and(|header| header.width == width && header.expanded == self.expanded);
        if !fresh {
            self.header = Some(Header {
                width,
                expanded: self.expanded,
                row: self.header(width, spinner).map(Arc::from),
            });
        }
        let header = self.header.as_ref().and_then(|header| header.row.clone());
        header
            .into_iter()
            .chain(self.body(width, style).iter().cloned())
            .collect()
    }

    /// Whether its first row starts with the spinner rather than a fixed glyph.
    pub fn animated_header(&self) -> bool {
        match &self.kind {
            Kind::Thinking { open, .. } => *open,
            Kind::Tool(tool) => matches!(tool.state, ToolState::Writing | ToolState::Running),
            Kind::Agent(agent) => matches!(agent.state, AgentState::Working),
            _ => false,
        }
    }

    fn header(&mut self, width: usize, spinner: &str) -> Option<String> {
        let palette = palette();
        let header = match &self.kind {
            Kind::User(_) | Kind::Reply { .. } | Kind::Notice(_) | Kind::Error(_) => return None,
            Kind::Thinking { open: true, .. } => {
                format!(
                    "{} {}",
                    palette.accent.paint(spinner),
                    palette.muted.paint("Thinking").italic()
                )
            }
            Kind::Thinking { took, text, .. } => {
                let hidden = if self.expanded {
                    0
                } else if let Some((_, lines)) = self.thinking_lines.filter(|&(w, _)| w == width) {
                    lines
                } else {
                    let lines = thinking_rows(text, inner(width)).len();
                    self.thinking_lines = Some((width, lines));
                    lines
                };
                let more = match hidden {
                    0 if text.trim().is_empty() => String::new(),
                    0 => String::new(),
                    1 => " · 1 line".to_owned(),
                    hidden => format!(" · {hidden} lines"),
                };
                let said = render::clip(&render::thought_text(*took), inner(width));
                format!(
                    "{} {}{}",
                    palette.muted.paint("◇"),
                    palette.muted.paint(&said).italic(),
                    palette.muted.paint(&more)
                )
            }
            Kind::Tool(tool) => tool.header(width, spinner),
            Kind::Agent(agent) => agent.header(width, spinner),
            Kind::Compacted { sizes, .. } => {
                let sizes = sizes.map(|(before, after)| {
                    format!(
                        " ~{} → ~{} tokens",
                        render::tokens(before),
                        render::tokens(after)
                    )
                });
                format!(
                    "{} {}{}",
                    palette.name.paint("◇"),
                    "Compacted the conversation".bold(),
                    palette.muted.paint(&sizes.unwrap_or_default())
                )
            }
        };
        Some(header)
    }

    fn body(&mut self, width: usize, style: &Style) -> &[Arc<str>] {
        let growing = match &self.kind {
            Kind::Reply { text, .. } => Some((text.trim_matches('\n'), false)),
            Kind::Thinking { text, .. } if self.expanded => Some((text.trim(), true)),
            _ => None,
        };
        if let Some((text, thinking)) = growing {
            self.grown = self.grown.take().filter(|grown| grown.width == width);
            let grown = self.grown.get_or_insert_with(|| {
                let rows = match thinking {
                    true => render::Grown::new(inner(width), None),
                    false => render::Grown::new(
                        reply_width(width, style),
                        style.highlight.then(render::current_theme),
                    ),
                };
                Box::new(Grown { width, rows })
            });
            let palette = palette();
            return grown.rows.rows(text, |row| match thinking {
                // Without the blank lines between its paragraphs.
                true if row.trim().is_empty() => None,
                true => Some(gutter(&palette.muted.paint(&row).italic().to_string())),
                false => Some(row),
            });
        }
        let fresh = self
            .body
            .as_ref()
            .is_some_and(|body| body.width == width && body.expanded == self.expanded);
        if !fresh {
            let rows = self.draw_body(width, style);
            let rows = rows.into_iter().map(Arc::from).collect();
            self.body = Some(Body {
                width,
                expanded: self.expanded,
                rows,
            });
        }
        self.body.as_ref().map_or(&[], |body| &body.rows)
    }

    fn draw_body(&self, width: usize, style: &Style) -> Vec<String> {
        let palette = palette();
        match &self.kind {
            Kind::User(text) => render::wrapped(text.trim(), inner(width))
                .into_iter()
                .enumerate()
                .map(|(at, row)| {
                    let lead = if at == 0 { "> " } else { "  " };
                    format!(
                        "{}{}",
                        palette.accent.paint(lead),
                        palette.input.paint(&row)
                    )
                })
                .collect(),
            // `body` keeps the rows of text that grows.
            Kind::Reply { .. } => Vec::new(),
            Kind::Tool(tool) if self.expanded => tool.body(inner(width), style),
            Kind::Agent(agent) if self.expanded => agent.body(inner(width), style),
            Kind::Compacted { summary, .. } if self.expanded => {
                markdown(summary, inner(width), style)
                    .iter()
                    .map(|row| gutter(row))
                    .collect()
            }
            Kind::Tool(_) | Kind::Agent(_) | Kind::Compacted { .. } | Kind::Thinking { .. } => {
                Vec::new()
            }
            Kind::Notice(text) => render::wrapped(text, inner(width))
                .iter()
                .map(|row| format!("  {}", palette.muted.paint(row)))
                .collect(),
            Kind::Error(text) => render::wrapped(&format!("Error: {text}"), width)
                .iter()
                .map(|row| row.red().to_string())
                .collect(),
        }
    }
}

impl Tool {
    fn header(&self, width: usize, spinner: &str) -> String {
        let palette = palette();
        let glyph = match &self.state {
            ToolState::Writing | ToolState::Running => palette.accent.paint(spinner).to_string(),
            ToolState::Done(_) => palette.muted.paint("●").to_string(),
            ToolState::Failed(_) => "✗".red().to_string(),
            ToolState::Unanswered => palette.muted.paint("○").to_string(),
        };
        let outcome = self.outcome.clone().unwrap_or_else(|| match &self.state {
            ToolState::Done(text) => render::result_summary(text),
            ToolState::Failed(text) => text.lines().next().unwrap_or("failed").to_owned(),
            ToolState::Unanswered => "no result".to_owned(),
            ToolState::Writing => "writing".to_owned(),
            ToolState::Running => String::new(),
        });
        render::call_row(
            &self.name,
            self.machine.as_deref(),
            &render::call_summary(&self.args),
            &glyph,
            &outcome,
            matches!(self.state, ToolState::Failed(_)),
            width,
        )
    }

    fn body(&self, width: usize, style: &Style) -> Vec<String> {
        let palette = palette();
        let path = render::call_path(&self.args);
        let muted = |text: &str| {
            render::wrapped(text, width)
                .iter()
                .map(|row| gutter(&palette.muted.paint(row).to_string()))
                .collect::<Vec<_>>()
        };
        let plain = |text: &str| {
            render::wrapped(text, width)
                .iter()
                .map(|row| gutter(row))
                .collect::<Vec<_>>()
        };
        let mut rows = Vec::new();
        if let ToolState::Writing = self.state {
            return muted(&self.args);
        }
        if self.name == "table"
            && let Some(table) = crate::table::pretty(&self.args)
        {
            return table.lines().map(gutter).collect();
        }
        match (
            render::diff_rows(&self.name, &self.args, style, width),
            render::todo_rows(&self.name, &self.args),
        ) {
            (Some(changes), _) => {
                rows.extend(muted("Requested changes"));
                rows.extend(changes.iter().map(|row| gutter(row)));
            }
            (None, Some(todos)) => rows.extend(todos.iter().map(|todo| gutter(todo.trim_start()))),
            (None, None) => match self.name.as_str() {
                "shell" | "bash" => {
                    rows.extend(muted(&format!("$ {}", render::call_summary(&self.args))))
                }
                _ => rows.extend(muted(&render::call_input(&self.args))),
            },
        }
        let given = match &self.state {
            ToolState::Done(text) => text.as_str(),
            ToolState::Running | ToolState::Unanswered => self.output.as_str(),
            ToolState::Failed(text) if self.outcome.is_some() => text,
            ToolState::Failed(text) => {
                rows.extend(
                    render::wrapped(text, width)
                        .iter()
                        .map(|row| gutter(&row.red().to_string())),
                );
                return rows;
            }
            ToolState::Writing => "",
        };
        if !given.trim().is_empty() {
            rows.push(gutter(
                &palette.muted.paint(&"─".repeat(width.min(40))).to_string(),
            ));
            let mut code = render::Code::new(path.as_deref(), style.highlight);
            if self.name == "read" && code.is_on() {
                let lines = render::read_lines(given).trim_end();
                for line in lines.lines() {
                    rows.extend(code.wrapped(line, width).iter().map(|row| gutter(row)));
                }
                let notes = given[lines.len()..].trim();
                if !notes.is_empty() {
                    rows.extend(muted(notes));
                }
            } else {
                rows.extend(plain(given.trim_end()));
            }
        }
        rows
    }
}

impl Agent {
    fn header(&self, width: usize, spinner: &str) -> String {
        let palette = palette();
        let (glyph, said) = match &self.state {
            AgentState::Waiting => (palette.muted.paint("◇").to_string(), "waiting".to_owned()),
            AgentState::Working => (
                palette.accent.paint(spinner).to_string(),
                format!("{} steps", self.steps.len()),
            ),
            AgentState::Done(_) => (palette.name.paint("◆").to_string(), "done".to_owned()),
            AgentState::Failed(error) => (
                "✗".red().to_string(),
                error.lines().next().unwrap_or("failed").to_owned(),
            ),
            AgentState::Stopped => (palette.muted.paint("◇").to_string(), "stopped".to_owned()),
        };
        let room = width.saturating_sub(2 + 3);
        let said = render::clip(&said, room / 2);
        let label = render::clip(&self.label, room.saturating_sub(said.chars().count()));
        let said = match self.state {
            AgentState::Failed(_) => format!(" · {said}").red().to_string(),
            _ => palette.muted.paint(&format!(" · {said}")).to_string(),
        };
        format!("{glyph} {}{said}", palette.name.paint(&label).bold())
    }

    fn body(&self, width: usize, style: &Style) -> Vec<String> {
        let palette = palette();
        let mut rows: Vec<String> = render::wrapped(self.message.trim(), width)
            .iter()
            .map(|row| gutter(&palette.input.paint(row).to_string()))
            .collect();
        let skipped = self.steps.len().saturating_sub(AGENT_STEPS);
        if skipped > 0 {
            rows.push(gutter(
                &palette
                    .muted
                    .paint(&format!("… {skipped} earlier steps"))
                    .to_string(),
            ));
        }
        for step in &self.steps[skipped..] {
            match step {
                render::AgentStep::Notice(text) => rows.extend(
                    render::wrapped(&format!("› {text}"), width)
                        .iter()
                        .map(|row| gutter(&palette.muted.paint(row).to_string())),
                ),
                render::AgentStep::Tool { .. } => {
                    let marker = palette.muted.paint("›");
                    rows.push(gutter(&format!(
                        "{marker} {}",
                        step.row(width.saturating_sub(2))
                    )));
                }
            }
        }
        match &self.state {
            AgentState::Done(output) if !output.trim().is_empty() => {
                rows.push(gutter(
                    &palette.muted.paint(&"─".repeat(width.min(40))).to_string(),
                ));
                rows.extend(markdown(output, width, style).iter().map(|row| gutter(row)));
            }
            AgentState::Failed(error) => {
                rows.extend(
                    render::wrapped(error, width)
                        .iter()
                        .map(|row| gutter(&row.red().to_string())),
                );
            }
            _ => {}
        }
        if let Some(agent) = &self.agent {
            rows.push(gutter(
                &palette
                    .muted
                    .paint(&format!("⏎ opens its conversation · {agent}"))
                    .to_string(),
            ));
        }
        rows
    }
}

/// The file a call's arguments name, if any.
fn path_in(args: &str) -> Option<String> {
    let args: serde_json::Value = serde_json::from_str(args).ok()?;
    ["path", "from", "file"]
        .iter()
        .find_map(|key| args.get(key)?.as_str().map(str::to_owned))
}

/// Columns a reply takes of `width`.
fn reply_width(width: usize, style: &Style) -> usize {
    style.wrap.map_or(width, |wrap| wrap.min(width))
}

/// `text` as a reply shows it: Markdown highlighted when that is on,
/// wrapped as replies are.
fn markdown(text: &str, width: usize, style: &Style) -> Vec<String> {
    let width = reply_width(width, style);
    let text = text.trim_matches('\n');
    match style.highlight {
        true => render::reply_rows(text, render::current_theme(), width),
        false => render::wrapped(text, width),
    }
}

/// Reasoning's rows, without the blank lines between its paragraphs.
fn thinking_rows(text: &str, width: usize) -> Vec<String> {
    render::wrapped(text.trim(), width)
        .into_iter()
        .filter(|row| !row.trim().is_empty())
        .collect()
}

/// A row set under the header of what it belongs to.
fn gutter(row: &str) -> String {
    format!("{} {row}", palette().muted.paint("│"))
}

/// Columns a row has under a header, beside the gutter.
fn inner(width: usize) -> usize {
    width.saturating_sub(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kinds(transcript: &Transcript) -> Vec<&'static str> {
        transcript
            .entries
            .iter()
            .map(|entry| match &entry.kind {
                Kind::User(_) => "user",
                Kind::Reply { .. } => "reply",
                Kind::Thinking { .. } => "thinking",
                Kind::Tool(_) => "tool",
                Kind::Agent(_) => "agent",
                Kind::Compacted { .. } => "compacted",
                Kind::Notice(_) => "notice",
                Kind::Error(_) => "error",
            })
            .collect()
    }

    fn shown(rows: &[Arc<str>]) -> Vec<&str> {
        rows.iter().map(|row| &**row).collect()
    }

    #[test]
    fn a_run_becomes_entries_and_subagents_cards_of_their_own() {
        let mut transcript = Transcript::default();
        transcript.user("look into it");
        let spawn = r#"{"agents":[{"label":"find","message":"find it"},{"label":"read","message":"read it"}]}"#;
        let events = [
            Event::Reasoning { text: "hm".into() },
            Event::Thought {
                duration: Duration::from_secs(2),
            },
            Event::Text {
                text: "Let me ".into(),
            },
            Event::Text {
                text: "look.".into(),
            },
            Event::PartEnd,
            Event::ToolCallStart {
                name: subagents::TOOL.into(),
            },
            Event::ToolCallArguments { json: spawn.into() },
            Event::ToolCall {
                name: subagents::TOOL.into(),
                args: spawn.into(),
                machine: None,
                call: Some(CallId::from_wire("c1")),
            },
            Event::AgentStarted {
                agent: AgentId("a1".into()),
                label: "find".into(),
            },
            Event::AgentStarted {
                agent: AgentId("a2".into()),
                label: "read".into(),
            },
            Event::Agent {
                agent: AgentId("a2".into()),
                step: Box::new(Event::Notice {
                    text: "busy".into(),
                }),
            },
        ];
        events.iter().for_each(|event| transcript.advance(event));
        assert_eq!(
            kinds(&transcript),
            ["user", "thinking", "reply", "agent", "agent"]
        );
        assert_eq!(transcript.agent(3), Some(&AgentId("a1".into())));
        let Kind::Agent(read) = &transcript.entries[4].kind else {
            unreachable!()
        };
        assert_eq!(read.steps, [render::AgentStep::Notice("busy".into())]);
        let Kind::Reply { text, .. } = &transcript.entries[2].kind else {
            unreachable!()
        };
        assert_eq!(text, "Let me look.");

        transcript.advance(&Event::End {
            ending: Ending::Interrupted,
            saved: 0,
            last_message_at: None,
            attended: false,
        });
        let Kind::Agent(find) = &transcript.entries[3].kind else {
            unreachable!()
        };
        assert!(matches!(find.state, AgentState::Stopped));
        assert_eq!(kinds(&transcript).last(), Some(&"notice"));
    }

    #[test]
    fn thinking_without_a_summary_does_not_expand() {
        yansi::disable();
        let mut transcript = Transcript::default();
        transcript.advance(&Event::Thought {
            duration: Duration::from_micros(500),
        });
        let entry = transcript.entry(0).unwrap();
        assert!(!entry.expandable());
        assert_eq!(entry.header(80, "*").as_deref(), Some("◇ Thought"));
    }

    #[test]
    fn thinking_and_tool_calls_fold_to_a_line() {
        yansi::disable();
        let style = Style {
            highlight: false,
            wrap: None,
            thinking_output: crate::config::Output::Preview,
            tool_output: crate::config::Output::Preview,
            subagent_output: crate::config::Output::Preview,
            diff_layout: crate::config::DiffLayout::Unified,
            preview_after: Duration::ZERO,
            notify_after: None,
        };
        let mut transcript = Transcript::default();
        transcript.advance(&Event::Reasoning {
            text: "1\n\n2\n3\n4\n5\n6".into(),
        });
        transcript.advance(&Event::Thought {
            duration: Duration::from_secs(3),
        });
        transcript.advance(&Event::ToolCall {
            name: "shell".into(),
            args: r#"{"command":"ls"}"#.into(),
            machine: None,
            call: Some(CallId::from_wire("c")),
        });
        let thinking = transcript.entries[0].rows(40, &style, "*");
        assert_eq!(shown(&thinking), ["◇ Thought for 3s · 6 lines"]);
        assert_eq!(
            shown(&transcript.entries[1].rows(40, &style, "*")),
            ["* shell ls"]
        );

        transcript.entries[1].set_expanded(true);
        assert_eq!(
            shown(&transcript.entries[1].rows(40, &style, "*")),
            ["* shell ls", "│ $ ls"]
        );
        transcript.entries[0].set_expanded(true);
        assert_eq!(
            transcript.entries[0].rows(40, &style, "*").len(),
            7,
            "all six lines"
        );

        let mut long = Transcript::default();
        long.advance(&Event::Reasoning {
            text: "word ".repeat(60),
        });
        long.advance(&Event::Thought {
            duration: Duration::from_secs(1),
        });
        let rows = long.entries[0].rows(40, &style, "*");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].ends_with(" lines"), "{rows:?}");
    }
}
