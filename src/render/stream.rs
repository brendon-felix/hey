/* -------------------------------------------------------------------------- */
/*                              render/stream.rs                              */
/* -------------------------------------------------------------------------- */

use std::collections::VecDeque;
use std::fmt;
use std::io::IsTerminal;
use std::time::{Duration, Instant};

use rig_core::message::{CallId, ToolResult};
use rig_tools::split_status;
use yansi::Paint;

use super::group::{Group, Kind};
use super::preview::{Call, Preview, Source};
use super::reply::{Part, Reply};
use super::tool::{self, Mark, line};
use super::{
    CallStatus, Style, animations, call_line, call_path, clip, compacted, diff, link, live_clock,
    machine_arg, palette, screen, summarize_args, terminal_height, terminal_width, theme, thought,
    thought_text,
};
use crate::config::Output;
use crate::protocol::{AgentId, Event};

/// How often a [`Stream`] wants [`Stream::tick`] called.
pub const FRAME: Duration = Duration::from_millis(16);
/// Frames an animated reply takes to show what has arrived: it eases in, yet
/// never trails the model by more than this.
const CATCH_UP: usize = 6;
/// Quiet before the spinner shows, so it does not flicker between lines.
const SPINNER_DELAY: Duration = Duration::from_millis(250);
const SPINNER_FRAME: Duration = Duration::from_millis(80);
const SPINNER: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Output is not a terminal: whole lines, nothing redrawn.
    Lines,
    /// Text shows as soon as it arrives.
    Live,
    /// Text eases in.
    Animated,
}

enum Chunk {
    Text(Part, String),
    End,
    /// Hidden reasoning ended, having taken this long when that is known.
    Thought(Option<Duration>),
}

/// What ends a preview, which its box shows.
enum Ending<'a> {
    /// Something else shows below it.
    Interrupted,
    /// The reasoning it shows took this long.
    Thought(Duration),
    /// The result of the call it belongs to, which came to this where the
    /// box does not show it.
    Answered(&'a str),
}

/// Todo updates awaiting a result, and the latest one that succeeded.
#[derive(Default)]
struct Todos {
    pending: Vec<(Option<CallId>, Vec<String>)>,
    latest: Option<Vec<String>>,
}

impl Todos {
    /// Whether this result has already been handled by the deferred checklist.
    fn complete(&mut self, result: &ToolResult) -> bool {
        let at = self
            .pending
            .iter()
            .position(|(id, _)| id.as_ref() == Some(&result.call))
            // Older events may not name the call on the way out.
            .or_else(|| self.pending.iter().position(|(id, _)| id.is_none()));
        if let Some(at) = at {
            let (_, rows) = self.pending.remove(at);
            if !result.is_error {
                self.latest = Some(rows);
                return true;
            }
        }
        false
    }
}

/// The calls of the current batch: kept in the live region while any of
/// them still runs, and printed in order as those at the front finish.
#[derive(Default)]
struct Calls {
    entries: VecDeque<CallEntry>,
    /// An approval, notice or reply can flush the live region before these
    /// consequential calls finish. Keep their labels for their result lines.
    settled: Vec<CallEntry>,
}

/// A call in the batch, from when it starts until its line is printed.
struct CallEntry {
    id: Option<CallId>,
    tool: String,
    machine: Option<String>,
    argument: String,
    /// The file it names, if any.
    path: Option<String>,
    /// What it counts as in the summary of hidden activity, when hidden.
    kind: Option<Kind>,
    keep_outcome: bool,
    started: Instant,
    streamed: bool,
    state: CallState,
}

enum CallState {
    /// Its line was already printed above its body or before a question.
    Printed,
    /// Waiting in the live region for its result.
    Running,
    /// Answered while an earlier call in the batch still ran; its line and
    /// any rows below it wait for that earlier call to finish.
    Finished { line: String, body: Vec<String> },
}

impl CallEntry {
    fn line(&self, status: CallStatus<'_>, width: usize) -> String {
        call_line(
            &self.tool,
            self.machine.as_deref(),
            &self.argument,
            status,
            width,
        )
    }
}

impl CallEntry {
    /// Shows the entry as it ends: in the summary when it is hidden, else
    /// as its line over its `body`.
    fn emit(&self, line: String, body: Vec<String>, group: &mut Group) {
        match self.kind {
            Some(kind) => group.add(kind),
            None => {
                group.close();
                screen::line(format_args!("\n{line}"));
                body.into_iter().for_each(screen::line);
            }
        }
    }
}

impl Calls {
    fn push(&mut self, entry: CallEntry) {
        self.entries.push_back(entry);
    }

    fn position(&self, id: &CallId) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.id.as_ref() == Some(id))
    }

    fn get_mut(&mut self, index: usize) -> Option<&mut CallEntry> {
        self.entries.get_mut(index)
    }

    fn take_settled(&mut self, id: &CallId) -> Option<CallEntry> {
        let at = self
            .settled
            .iter()
            .position(|entry| entry.id.as_ref() == Some(id))?;
        Some(self.settled.swap_remove(at))
    }

    /// Prints every finished or already-printed call at the front of the
    /// batch, stopping at the first call still running.
    fn drain_ready(&mut self, group: &mut Group) {
        while let Some(front) = self.entries.front() {
            if matches!(front.state, CallState::Running) {
                break;
            }
            let Some(mut entry) = self.entries.pop_front() else {
                break;
            };
            if let CallState::Finished { line, body } =
                std::mem::replace(&mut entry.state, CallState::Printed)
            {
                entry.emit(line, body, group);
            }
        }
    }

    /// Prints every remaining call in the batch so other output can follow.
    fn flush_all(&mut self, width: usize, group: &mut Group) {
        while let Some(mut entry) = self.entries.pop_front() {
            match std::mem::replace(&mut entry.state, CallState::Printed) {
                CallState::Printed => {}
                CallState::Running if entry.keep_outcome && entry.id.is_some() => {
                    self.settled.push(entry);
                }
                CallState::Running => {
                    let line = entry.line(CallStatus::Running, width);
                    entry.emit(line, Vec::new(), group);
                }
                CallState::Finished { line, body } => entry.emit(line, body, group),
            }
        }
    }

    /// Prints the latest call's line if it is still waiting in the live
    /// region, so its live output or preview can show right under it.
    fn print_latest(&mut self, width: usize, group: &mut Group) {
        if matches!(
            self.entries.back(),
            Some(CallEntry {
                state: CallState::Running,
                ..
            })
        ) {
            for entry in &mut self.entries {
                match std::mem::replace(&mut entry.state, CallState::Printed) {
                    CallState::Printed => {}
                    CallState::Running => {
                        let line = entry.line(CallStatus::Running, width);
                        entry.emit(line, Vec::new(), group);
                    }
                    CallState::Finished { line, body } => entry.emit(line, body, group),
                }
            }
        }
    }

    /// A compact batch shows at most two rows, never a staircase of fast
    /// reads. The outline still lists each call while the batch is running.
    fn compact_rows(&self, width: usize, height: usize, after: Duration) -> Vec<String> {
        let limit = height.min(2);
        if limit == 0 {
            return Vec::new();
        }
        let mut visible = self.entries.iter().filter(|entry| match entry.state {
            CallState::Running => entry.started.elapsed() >= after,
            CallState::Finished { .. } => entry.kind.is_none(),
            CallState::Printed => false,
        });
        let mut rows: Vec<_> = visible
            .by_ref()
            .take(limit)
            .map(|entry| {
                let elapsed = live_clock(entry.started.elapsed());
                let row = match &entry.state {
                    CallState::Finished { line, .. } => line.clone(),
                    _ => entry.line(CallStatus::RunningFor(&elapsed), width),
                };
                link::linkify(&row)
            })
            .collect();
        if limit == 2 && rows.len() == limit {
            let remaining = visible.count();
            if remaining > 0 {
                let text = format!("{} more calls in this batch", remaining + 1);
                rows[1] = palette().muted.paint(&clip(&text, width)).to_string();
            }
        }
        rows
    }

    /// The rows of the batch still in the live region, in at most `height`
    /// rows.
    fn live_rows(&self, width: usize, height: usize) -> Vec<String> {
        let mut rows = Vec::new();
        for entry in &self.entries {
            match &entry.state {
                CallState::Printed => {}
                CallState::Running => {
                    rows.push(String::new());
                    rows.push(link::linkify(&entry.line(CallStatus::Running, width)));
                }
                CallState::Finished { .. } if entry.kind.is_some() => {}
                CallState::Finished { line, body } => {
                    rows.push(String::new());
                    rows.push(link::linkify(line));
                    rows.extend(body.iter().map(|row| link::linkify(row)));
                }
            }
        }
        let skip = rows.len().saturating_sub(height);
        rows.into_iter().skip(skip).collect()
    }
}

/// What the spinner says the agent is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Activity {
    /// The model has yet to say more: it is reading the conversation, a
    /// tool's result in it, or is still loading.
    Waiting,
    /// Reasoning that is not shown.
    Thinking,
    /// The model is writing this call.
    /// The model is writing a call to this tool.
    Preparing(String),
    Running(String),
}

impl fmt::Display for Activity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Activity::Waiting => f.write_str("Waiting for model"),
            Activity::Thinking => f.write_str("Thinking"),
            Activity::Preparing(tool) => write!(f, "Preparing {tool}"),
            Activity::Running(tool) => write!(f, "Running {tool}"),
        }
    }
}

/// One working subagent, with its own latest steps.
struct AgentPreview {
    id: AgentId,
    label: String,
    preview: Preview,
    started: Instant,
}

impl AgentPreview {
    fn new(id: AgentId, label: String) -> Self {
        let mut preview = Preview::new(Source::Agent);
        preview.label(label.clone());
        Self {
            id,
            label,
            preview,
            started: Instant::now(),
        }
    }
}

/// A run's reply on the terminal, advanced a frame at a time, with a status
/// while the agent works without saying anything.
pub struct Stream {
    mode: Mode,
    reply: Reply,
    style: Style,
    /// Whether streamed previews disappear at the end of their activity.
    compact: bool,
    activity: Activity,
    /// The latest of what the agent does besides answering, while it goes
    /// on. Output that is not a terminal gets it once it ends.
    preview: Option<Preview>,
    preview_since: Instant,
    /// The call whose output or changes the live-only preview holds.
    preview_call: Option<CallId>,
    /// Subagent previews stay live independently of the parent's output.
    agents: Vec<AgentPreview>,
    calls: Calls,
    todos: Todos,
    /// Hidden activity so far, which one summary line stands for.
    group: Group,
    /// The calls the model has written, or is writing, that have yet to
    /// run, in order.
    writing: Vec<Call>,
    /// Whether the latest call's output showed as it ran.
    ran_live: bool,
    /// Received but not yet shown.
    backlog: VecDeque<Chunk>,
    started: Instant,
    /// When the current activity began, which the status times.
    activity_since: Instant,
    quiet_since: Instant,
}

impl Stream {
    pub fn new(style: &Style, repl: bool) -> Self {
        let mode = match (std::io::stdout().is_terminal(), animations()) {
            (false, _) => Mode::Lines,
            (true, false) => Mode::Live,
            (true, true) => Mode::Animated,
        };
        let mut stream = Self::with_mode(style, mode);
        stream.compact = repl && mode != Mode::Lines;
        if stream.compact {
            stream.group = Group::with_outline_hint();
        }
        stream
    }

    /// Saved messages do not contain the events or boundaries of a live run.
    pub fn replaying(style: &Style) -> Self {
        Self::with_mode(style, Mode::Lines)
    }

    fn preview_output(&self, source: Source) -> Output {
        let output = match source {
            Source::Reasoning => self.style.thinking_output,
            Source::Agent => self.style.subagent_output,
            _ => self.style.tool_output,
        };
        if self.compact && output == Output::Preview && source != Source::Returned {
            Output::Hidden
        } else {
            output
        }
    }

    fn preview_due(&self, started: Instant) -> bool {
        !self.compact || started.elapsed() >= self.style.preview_after
    }

    fn defers_todos(&self, name: &str) -> bool {
        self.compact && self.style.tool_output != Output::Full && name == crate::tools::TODO
    }

    fn groups_subagents(&self) -> bool {
        self.compact
            && self.style.tool_output != Output::Full
            && self.style.subagent_output != Output::Full
    }

    fn with_mode(style: &Style, mode: Mode) -> Self {
        let now = Instant::now();
        Self {
            mode,
            reply: Reply::new(style),
            style: style.clone(),
            compact: false,
            activity: Activity::Waiting,
            preview: None,
            preview_since: now,
            preview_call: None,
            agents: Vec::new(),
            calls: Calls::default(),
            todos: Todos::default(),
            group: Group::default(),
            writing: Vec::new(),
            ran_live: false,
            backlog: VecDeque::new(),
            started: now,
            activity_since: now,
            quiet_since: now,
        }
    }

    /// Times the spinner from when the run began, not from when this
    /// client started following it.
    pub fn began(&mut self, elapsed: Duration) {
        self.started = Instant::now().checked_sub(elapsed).unwrap_or(self.started);
    }

    fn set_activity(&mut self, activity: Activity) {
        if self.activity != activity {
            self.activity = activity;
            self.activity_since = Instant::now();
        }
    }

    pub fn text(&mut self, text: String) {
        self.set_activity(Activity::Waiting);
        self.receive(Part::Text, text);
    }

    pub fn reasoning(&mut self, text: String) {
        match self.style.thinking_output {
            Output::Full => self.receive(Part::Reasoning, text),
            // Hidden reasoning still previews while it goes on; it
            // collapses to its summary line once it ends.
            Output::Preview | Output::Hidden if !text.is_empty() => {
                self.think();
                self.preview(Source::Reasoning, &text, self.activity_since, None);
            }
            Output::Preview | Output::Hidden => self.think(),
        }
    }

    /// A part ended. A call stays in preparation until it runs, however
    /// its part and those around it end.
    pub fn end_part(&mut self) {
        if !matches!(self.activity, Activity::Preparing(_)) {
            self.set_activity(Activity::Waiting);
        }
        self.backlog.push_back(Chunk::End);
    }

    /// A part of reasoning ended after `duration`, when that is known,
    /// which shows where its reasoning does not, or only in preview.
    pub fn thought(&mut self, duration: Option<Duration>) {
        self.end_part();
        let output = self.preview_output(Source::Reasoning);
        if output == Output::Hidden
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| preview.source() == Source::Reasoning)
        {
            // Counted once, as it ends.
            self.end_preview(Ending::Interrupted);
            return;
        }
        match (output, &self.preview, duration) {
            (Output::Full, _, _) => {}
            (_, Some(preview), Some(duration)) if preview.source() == Source::Reasoning => {
                self.end_preview(Ending::Thought(duration));
            }
            (_, Some(preview), None) if preview.source() == Source::Reasoning => {
                self.end_preview(Ending::Interrupted);
            }
            // Reasoning whose text the provider withholds still took time.
            (Output::Preview | Output::Hidden, _, _) => {
                self.backlog.push_back(Chunk::Thought(duration));
            }
        }
    }

    /// The model began writing a call to `tool`, which ends the text before
    /// it.
    pub fn preparing(&mut self, tool: String) {
        let defer = self.defers_todos(&tool);
        self.writing.push(Call::new(tool.clone()));
        self.set_activity(Activity::Preparing(tool));
        if !defer {
            self.end_reply();
        }
    }

    /// More of the arguments of the call the model is writing, as raw JSON.
    pub fn arguments(&mut self, json: &str) {
        if let Some(call) = self.writing.last_mut() {
            call.push(json);
        }
    }

    /// A call runs: its line, updated in place with its result once it
    /// finishes, and what it changes when it writes to a file. `machine` is
    /// the remote client it runs on, if not the host.
    pub fn call(&mut self, name: &str, args: &str, machine: Option<&str>, id: Option<CallId>) {
        let written = self.writing.iter().position(|call| call.is(name, args));
        // Calls run in the order the model wrote them, should its arguments
        // have changed on the way.
        let written = written.or_else(|| self.writing.iter().position(|call| call.name() == name));
        if let Some(at) = written {
            self.writing.remove(at);
        }
        // A todo update is thread state, not reply text. Do not settle the
        // open reply or redraw its output just to show a new checklist.
        if self.defers_todos(name)
            && let Some(rows) = tool::todos(name, args)
        {
            self.set_activity(Activity::Running(name.to_owned()));
            self.todos.pending.push((id, rows));
            return;
        }
        if !self.compact || self.preview_call.is_none() {
            self.end_preview(Ending::Interrupted);
        }
        self.flush();
        self.set_activity(Activity::Running(name.to_owned()));
        let summary = summarize_args(args);
        let machine = machine.map(str::to_owned).or_else(|| machine_arg(args));
        let path = call_path(args);
        self.ran_live = false;
        let width = terminal_width();
        let subagent_batch = name == crate::subagents::TOOL && self.groups_subagents();
        let entry = CallEntry {
            id,
            tool: name.to_owned(),
            machine,
            argument: summary,
            path: path.clone(),
            kind: if subagent_batch {
                Some(Kind::SubagentBatch)
            } else {
                Kind::of_tool(name).filter(|_| {
                    self.compact && self.style.tool_output != Output::Full
                        || self.style.tool_output == Output::Hidden
                })
            },
            keep_outcome: subagent_batch
                || (self.compact
                    && self.style.tool_output != Output::Full
                    && tool::keeps_outcome(name)),
            started: Instant::now(),
            streamed: false,
            state: CallState::Running,
        };
        // The table is for the user, so it shows whatever tool output does.
        if name == "table"
            && let Some(table) = crate::table::pretty(args)
        {
            self.calls.flush_all(width, &mut self.group);
            self.group.close();
            screen::line(format_args!("\n{}", entry.line(CallStatus::Running, width)));
            table.lines().for_each(screen::line);
            self.calls.push(CallEntry {
                state: CallState::Printed,
                ..entry
            });
            return;
        }
        if let Some(todos) = tool::todos(name, args) {
            self.calls.flush_all(width, &mut self.group);
            self.group.close();
            screen::line(format_args!("\n{}", entry.line(CallStatus::Running, width)));
            todos.iter().for_each(screen::line);
            self.calls.push(CallEntry {
                state: CallState::Printed,
                ..entry
            });
            return;
        }
        let Some(changes) = tool::changes(name, args)
            .filter(|_| entry.kind.is_none() || self.style.tool_output == Output::Preview)
        else {
            self.calls.push(entry);
            return;
        };
        if self.compact && self.style.tool_output == Output::Preview {
            self.end_preview(Ending::Interrupted);
            let mut preview = Preview::new(Source::Changes);
            preview.code_of(self.style.highlight.then_some(path).flatten());
            for (mark, text) in changes.iter().flatten() {
                preview.push(&format!("{}{text}\n", mark.sign()));
            }
            self.preview_since = entry.started;
            self.preview_call = entry.id.clone();
            self.preview = Some(preview);
            self.calls.push(entry);
            return;
        }
        self.calls.flush_all(width, &mut self.group);
        self.group.close();
        screen::line(format_args!("\n{}", entry.line(CallStatus::Running, width)));
        self.calls.push(CallEntry {
            state: CallState::Printed,
            ..entry
        });
        match self.style.tool_output {
            // Piped output keeps its lines whole.
            Output::Full if !std::io::stdout().is_terminal() => changes
                .iter()
                .flatten()
                .for_each(|(mark, text)| screen::line(line(*mark, text))),
            Output::Full => {
                let width = self.style.width().saturating_sub(2);
                diff::rows(&changes, path.as_deref(), &self.style, width)
                    .iter()
                    .for_each(|row| screen::line(format_args!("  {row}")));
            }
            Output::Preview => {
                let mut preview = Preview::new(Source::Changes);
                preview.code_of(self.style.highlight.then_some(path).flatten());
                preview.push(
                    &changes
                        .iter()
                        .flatten()
                        .map(|(mark, text)| format!("{}{text}\n", mark.sign()))
                        .collect::<String>(),
                );
                self.preview = Some(preview);
            }
            Output::Hidden => {}
        }
    }

    /// A call's result: updates the call's line in place with its status,
    /// or shows its output or error below a call whose line was already
    /// printed.
    pub fn result(&mut self, result: &ToolResult) {
        self.set_activity(Activity::Waiting);
        if self.defers_todos(result.name.as_str()) && self.todos.complete(result) {
            return;
        }
        let text = tool::text(result);
        let summary = match result.is_error {
            true => text.lines().next().unwrap_or("failed").to_owned(),
            false => tool::summary(&text),
        };
        let index = self.calls.position(&result.call);
        let is_latest = index.is_some_and(|at| at + 1 == self.calls.entries.len());
        let own_box = match &self.preview {
            Some(preview)
                if !result.is_error
                    && is_latest
                    && self.preview_output(preview.source()) != Output::Hidden =>
            {
                Some(preview.source())
                    .filter(|source| matches!(source, Source::Command | Source::Changes))
            }
            _ => None,
        };
        if let Some(source) = own_box {
            // A command's box shows what its result holds; what a file's
            // changes came to shows nowhere else.
            let outcome = match source {
                Source::Changes => summary.as_str(),
                _ => "",
            };
            self.end_preview(Ending::Answered(outcome));
            if let Some(at) = index
                && let Some(entry) = self.calls.get_mut(at)
            {
                entry.state = CallState::Printed;
            }
            self.calls.drain_ready(&mut self.group);
            return self.flush();
        }
        if !self.compact
            || self.preview_call.as_ref() == Some(&result.call)
            || (self.preview_call.is_none() && is_latest)
        {
            self.end_preview(Ending::Interrupted);
        }
        self.flush();
        let width = terminal_width();
        let name = result.name.as_str();
        // Flushing text or a prompt may have moved these calls out of the
        // live region. Look them up again before marking them as finished.
        let index = self.calls.position(&result.call);
        let settled = self.calls.take_settled(&result.call);
        let entry = index
            .and_then(|at| self.calls.entries.get(at))
            .or(settled.as_ref());
        let keep_outcome =
            self.compact && self.style.tool_output != Output::Full && tool::keeps_outcome(name);
        let (summary, failed) = if keep_outcome && !result.is_error {
            let primary = tool::primary_text(result);
            tool::command_outcome(name, primary).unwrap_or_else(|| {
                let summary = tool::file_outcome(
                    name,
                    entry.and_then(|entry| entry.path.as_deref()),
                    primary,
                )
                .unwrap_or_else(|| "no exit status".into());
                (summary, false)
            })
        } else {
            (summary, result.is_error)
        };
        let (source, given) = match name {
            "shell" | "bash" => (Source::Command, split_status(&text).0),
            "read" if self.style.highlight => (Source::Returned, super::read_lines(&text)),
            _ => (Source::Returned, text.as_str()),
        };
        let streamed = self.ran_live && (!self.compact || self.style.tool_output == Output::Full)
            || entry.is_some_and(|entry| entry.streamed);
        let shown = streamed || tool::shows_changes(name) || given.trim().is_empty();
        let preview_due =
            !self.compact || entry.is_some_and(|entry| self.preview_due(entry.started));
        let path = entry.and_then(|entry| entry.path.clone());
        let body = if result.is_error || keep_outcome {
            Vec::new()
        } else {
            match self.style.tool_output {
                Output::Preview if preview_due && !shown && given.lines().count() > 1 => {
                    let mut preview = Preview::new(source);
                    if name == "read" && self.style.highlight {
                        preview.code_of(path);
                    }
                    preview.push(given);
                    preview.framed(self.preview_width(), "")
                }
                Output::Full if !shown => given
                    .lines()
                    .map(|text| line(Mark::Printed, text))
                    .collect(),
                Output::Full | Output::Preview | Output::Hidden => Vec::new(),
            }
        };
        let status = match failed {
            true => CallStatus::Failed(&summary),
            false => CallStatus::Done(&summary),
        };
        if let Some(mut entry) = settled {
            if failed || !body.is_empty() {
                entry.kind = None;
            }
            entry.emit(entry.line(status, width), body, &mut self.group);
            return;
        }
        if let Some(at) = index
            && let Some(entry) = self.calls.get_mut(at)
        {
            match entry.state {
                CallState::Running => {
                    if self.compact && (keep_outcome || failed || !body.is_empty()) {
                        entry.kind = None;
                    }
                    entry.state = CallState::Finished {
                        line: entry.line(status, width),
                        body,
                    };
                    self.calls.drain_ready(&mut self.group);
                    return;
                }
                CallState::Printed | CallState::Finished { .. } => {
                    entry.state = CallState::Printed;
                    self.calls.drain_ready(&mut self.group);
                }
            }
        }
        // A write or edit already showed what it changed in a box, which
        // ended however it ended: its outcome would only repeat the box.
        if !result.is_error
            && tool::shows_changes(name)
            && self.preview_output(Source::Changes) == Output::Preview
        {
            return;
        }
        if keep_outcome && !failed && index.is_none() {
            // Older or partially replayed streams may lack the matching call.
            self.group.close();
            let line = call_line(name, None, "", status, width);
            screen::line(format_args!("\n{line}"));
            return;
        }
        let room = width.saturating_sub(5);
        if failed {
            let summary = if self.compact && index.is_none() {
                format!("{name}: {summary}")
            } else {
                summary
            };
            screen::line(format_args!(
                "  {} {}",
                "✗".red(),
                clip(&summary, room).red()
            ));
            return;
        }
        // If a notice, a prompt, or a reply flushed the batch first, the
        // call already counted toward its summary. It has no displayed line
        // for a successful result's footer to belong to.
        if self.compact && self.style.tool_output != Output::Full && index.is_none() {
            return;
        }
        body.into_iter().for_each(screen::line);
        let muted = palette().muted;
        screen::line(format_args!(
            "  {} {}",
            muted.paint("╰─"),
            muted.paint(&clip(&summary, room))
        ));
    }

    /// More of a running command's output: whole lines, but for its end.
    pub fn output(&mut self, text: String) {
        self.ran_live = true;
        // A live-only preview doesn't need the call's line committed yet.
        if self.preview_output(Source::Command) != Output::Hidden {
            self.calls.print_latest(terminal_width(), &mut self.group);
        }
        match self.style.tool_output {
            Output::Full => {
                self.settle();
                text.split_inclusive('\n')
                    .for_each(|text| screen::line(line(Mark::Printed, text)));
            }
            Output::Preview | Output::Hidden => {
                // Output events are not tagged with a call ID. Attach them to
                // the newest running shell when it is known, not to a read or
                // another result-only tool that happens to run alongside it.
                let call = self.calls.entries.iter_mut().rev().find(|entry| {
                    matches!(entry.state, CallState::Running)
                        && matches!(entry.tool.as_str(), "shell" | "bash")
                });
                let (started, id) = match call {
                    Some(entry) => {
                        entry.streamed = true;
                        (entry.started, entry.id.clone())
                    }
                    None => (self.activity_since, None),
                };
                self.preview(Source::Command, &text, started, id);
            }
        }
    }

    pub fn agent_started(&mut self, id: AgentId, label: String) {
        if !self.groups_subagents() {
            self.settle();
            super::agent_started(&label);
        }
        self.agents.push(AgentPreview::new(id, label));
    }

    pub fn agent_step(&mut self, id: AgentId, event: &Event) {
        let Some(step) = super::AgentStep::from_event(event) else {
            return;
        };
        let at = self.agents.iter().position(|agent| agent.id == id);
        // A subagent notice might be actionable; don't lose it with its
        // live activity box. Explicit Hidden and Full behave as before.
        let keep_notice = self.compact && matches!(event, Event::Notice { .. });
        match (self.style.subagent_output, keep_notice) {
            (Output::Full, _) | (Output::Preview, true) => {
                self.settle();
                let label = at.map_or(id.as_str(), |at| self.agents[at].label.as_str());
                let width = terminal_width().saturating_sub(2);
                let label = clip(&super::one_row(label), width / 2);
                let prefix = format!("{label} › ");
                let row = step.row(width.saturating_sub(textwrap::core::display_width(&prefix)));
                screen::line(format_args!("  {}{row}", palette().muted.paint(&prefix)));
            }
            (Output::Preview | Output::Hidden, _) => {
                let at = at.unwrap_or_else(|| {
                    let label = id.as_str().to_owned();
                    self.agents.push(AgentPreview::new(id, label));
                    self.agents.len() - 1
                });
                self.agents[at].preview.step(step);
            }
        }
    }

    pub fn agent_ended(&mut self, id: &AgentId, error: Option<&str>) {
        // In the compact REPL the batch result stands for routine starts
        // and completions. Don't flush the pending batch at each one.
        let show = !self.groups_subagents() || error.is_some();
        if show {
            self.settle();
        }
        let agent = self
            .agents
            .iter()
            .position(|agent| agent.id == *id)
            .map(|at| self.agents.remove(at));
        if show {
            if let Some(agent) = &agent {
                self.keep_agent_preview(agent);
            }
            let label = agent.as_ref().map_or(id.as_str(), |agent| &agent.label);
            super::agent_ended(label, error);
        }
    }

    fn keep_agent_preview(&self, agent: &AgentPreview) {
        if self.preview_output(Source::Agent) == Output::Preview {
            let rows = agent.preview.framed(self.preview_width(), "");
            if rows.len() > 2 {
                rows.into_iter().for_each(screen::line);
            }
        }
    }

    pub fn tick(&mut self) {
        if !self.backlog.is_empty() {
            self.reveal(self.budget());
            self.quiet_since = Instant::now();
        }
        if self.mode == Mode::Lines {
            return;
        }
        let tail = self.reply.tail();
        let rows = tail
            .iter()
            .cloned()
            .chain(self.status(tail.iter().len()))
            .collect();
        screen::set_live(rows);
    }

    /// Shows what remains of a run that has stopped or ended.
    pub fn finish(&mut self) {
        self.settle();
        for agent in std::mem::take(&mut self.agents) {
            self.keep_agent_preview(&agent);
        }
        if let Some(rows) = self.todos.latest.take()
            && !rows.is_empty()
        {
            screen::line(format!(
                "\n{}\n{}",
                palette().muted.paint("Todo"),
                rows.join("\n")
            ));
        }
    }

    /// Shows everything received and ends the open part and preview, so
    /// other output can follow.
    pub fn settle(&mut self) {
        self.calls.flush_all(terminal_width(), &mut self.group);
        self.end_preview(Ending::Interrupted);
        self.flush();
        self.group.close();
    }

    /// The conversation was compacted to `summary`, from and to about
    /// `sizes` tokens when known.
    pub fn compacted(&mut self, summary: &str, sizes: Option<(u64, u64)>) {
        self.settle();
        compacted(summary, sizes, &self.style);
    }

    /// [`Self::settle`], but a preview carries on: only text revealed
    /// below it ends it.
    fn flush(&mut self) {
        self.hide_status();
        self.reveal(usize::MAX);
        self.reply.finish();
        self.quiet_since = Instant::now();
    }

    /// Adds `text` to the preview of `source`, which begins below what has
    /// arrived before it.
    fn preview(&mut self, source: Source, text: &str, started: Instant, call: Option<CallId>) {
        if !self.backlog.is_empty() {
            self.flush();
        }
        if self
            .preview
            .as_ref()
            .is_some_and(|preview| preview.source() != source || self.preview_call != call)
        {
            self.end_preview(Ending::Interrupted);
        }
        if self.preview.is_none() {
            self.preview_since = started;
            self.preview_call = call;
        }
        self.preview
            .get_or_insert_with(|| Preview::new(source))
            .push(text);
    }

    /// Leaves the preview shown for good, with what ended it.
    fn end_preview(&mut self, ending: Ending) {
        let Some(mut preview) = self.preview.take() else {
            return;
        };
        self.preview_call = None;
        self.hide_status();
        // Hidden output shows only while it goes on.
        if self.preview_output(preview.source()) == Output::Hidden {
            if preview.source() == Source::Reasoning {
                self.group.add(Kind::Thought);
            }
            return;
        }
        if preview.source() == Source::Reasoning {
            let took = match ending {
                Ending::Thought(duration) => Some(duration),
                Ending::Interrupted | Ending::Answered(_) => None,
            };
            preview.label(thought_text(took));
        }
        let bottom = match ending {
            Ending::Answered(marker) => marker,
            Ending::Interrupted | Ending::Thought(_) => "",
        };
        let rows = preview.framed(self.preview_width(), bottom);
        rows.into_iter().for_each(screen::line);
    }

    fn preview_width(&self) -> usize {
        self.style.width().min(terminal_width().saturating_sub(1))
    }

    fn receive(&mut self, part: Part, text: String) {
        match self.backlog.back_mut() {
            Some(Chunk::Text(last, queued)) if *last == part => queued.push_str(&text),
            _ => self.backlog.push_back(Chunk::Text(part, text)),
        }
    }

    /// Hidden reasoning ends the text before it, as shown reasoning would,
    /// so the status has a line of its own.
    fn think(&mut self) {
        if self.activity == Activity::Thinking {
            return;
        }
        self.set_activity(Activity::Thinking);
        self.end_reply();
    }

    fn end_reply(&mut self) {
        // With nothing queued, ending the reply directly keeps a status
        // already showing from blinking off.
        if self.backlog.is_empty() {
            self.reply.finish();
        } else {
            self.backlog.push_back(Chunk::End);
        }
    }

    /// How many characters this frame shows.
    fn budget(&self) -> usize {
        match self.mode {
            Mode::Lines | Mode::Live => usize::MAX,
            Mode::Animated => self
                .backlog
                .iter()
                .map(|chunk| match chunk {
                    Chunk::Text(_, text) => text.chars().count(),
                    Chunk::End | Chunk::Thought(_) => 0,
                })
                .sum::<usize>()
                .div_ceil(CATCH_UP),
        }
    }

    /// Hands the reply up to `budget` characters of the backlog, in order.
    fn reveal(&mut self, mut budget: usize) {
        if !self.backlog.is_empty() {
            // A part's end alone shows nothing, so calls still waiting for
            // their results (a replay ends each message's part before the
            // results that answer its calls) stay to be updated in place.
            if self
                .backlog
                .iter()
                .any(|chunk| !matches!(chunk, Chunk::End))
            {
                self.calls.flush_all(terminal_width(), &mut self.group);
                self.end_preview(Ending::Interrupted);
            }
        }
        while let Some(chunk) = self.backlog.pop_front() {
            match chunk {
                Chunk::End => self.reply.finish(),
                Chunk::Thought(duration)
                    if self.preview_output(Source::Reasoning) == Output::Hidden =>
                {
                    self.group.add(Kind::Thought);
                    _ = duration;
                }
                Chunk::Thought(duration) => thought(duration),
                Chunk::Text(part, mut text) => {
                    let end = text
                        .char_indices()
                        .nth(budget)
                        .map_or(text.len(), |(at, _)| at);
                    let rest = text.split_off(end);
                    if !text.is_empty() {
                        self.group.close();
                        self.reply.push(part, &text);
                    }
                    budget -= text.chars().count();
                    if !rest.is_empty() {
                        self.backlog.push_front(Chunk::Text(part, rest));
                        return;
                    }
                }
            }
        }
    }

    /// The status below `above` rows: the parent's calls and preview, the
    /// subagents' previews, and the spinner once the agent has been quiet.
    /// Each row is narrower than the terminal, so none wraps.
    fn status(&self, above: usize) -> Vec<String> {
        let room = terminal_height().saturating_sub(above + 2);
        let mut rows = match self.group.is_empty() {
            true => Vec::new(),
            false => std::iter::once(String::new())
                .chain(self.group.rows())
                .collect(),
        };
        let spinning = room > 0 && self.quiet_since.elapsed() >= SPINNER_DELAY;
        let room = room.saturating_sub(usize::from(spinning));
        rows.truncate(room);
        let width = terminal_width();
        let left = room.saturating_sub(rows.len());
        rows.extend(if self.compact && self.style.tool_output != Output::Full {
            self.calls.compact_rows(width, left, SPINNER_DELAY)
        } else {
            self.calls.live_rows(width, left)
        });
        if let Some(preview) = &self.preview
            && self.preview_due(self.preview_since)
        {
            let framed = preview.framed(self.preview_width(), "");
            if framed.len() <= room.saturating_sub(rows.len()) {
                rows.extend(framed);
            }
        }
        rows.extend(self.written(room.saturating_sub(rows.len())));
        let spare = room.saturating_sub(rows.len());
        rows.extend(self.agent_rows(self.preview_width(), spare));
        if spinning {
            rows.push(self.spinner());
        }
        rows
    }

    /// Fits whole boxes in start order; when space is tight, share it and
    /// trim older steps before dropping any box that can still fit.
    fn agent_rows(&self, width: usize, height: usize) -> Vec<String> {
        if self.style.subagent_output == Output::Full {
            return Vec::new();
        }
        let mut boxes: Vec<_> = self
            .agents
            .iter()
            .filter(|agent| self.preview_due(agent.started))
            .take(height / 2)
            .map(|agent| agent.preview.framed(width, ""))
            .collect();
        let total: usize = boxes.iter().map(Vec::len).sum();
        for _ in height..total {
            // The borders fit already, so the tallest box has a step to drop.
            if let Some(tallest) = boxes.iter_mut().max_by_key(|rows| rows.len()) {
                tallest.remove(1);
            }
        }
        boxes.into_iter().flatten().collect()
    }

    /// The calls the model has written that have yet to run, in at most
    /// `height` rows: the latest first given room, as the one most likely
    /// still being written.
    fn written(&self, mut height: usize) -> Vec<String> {
        let compact = self.compact && self.style.tool_output != Output::Full;
        let mut calls: Vec<Vec<String>> = Vec::new();
        for call in self.writing.iter().rev() {
            if self.defers_todos(call.name()) || (compact && call.started.elapsed() < SPINNER_DELAY)
            {
                continue;
            }
            let rows = call.rows(
                self.preview_width(),
                height,
                self.preview_due(call.started),
                self.style.highlight,
            );
            if compact {
                return rows;
            }
            height -= rows.len();
            calls.push(rows);
        }
        calls.into_iter().rev().flatten().collect()
    }

    fn spinner(&self) -> String {
        let elapsed = self.started.elapsed();
        let frame = (elapsed.as_millis() / SPINNER_FRAME.as_millis()) as usize;
        let palette = theme::palette();
        format!(
            "{} {}",
            palette.accent.paint(SPINNER[frame % SPINNER.len()]),
            palette.muted.paint(&clip(
                &format!(
                    "{} {}",
                    self.activity,
                    live_clock(self.activity_since.elapsed())
                ),
                terminal_width().saturating_sub(3)
            )),
        )
    }

    fn hide_status(&mut self) {
        if self.mode != Mode::Lines {
            screen::set_live(Vec::new());
        }
    }
}

#[cfg(test)]
mod tests {
    use rig_core::message::{CallId, ToolName, ToolResult, ToolResultContent};

    use super::*;

    fn test_style(tool_output: Output) -> Style {
        Style {
            highlight: false,
            wrap: None,
            thinking_output: Output::Hidden,
            tool_output,
            subagent_output: Output::Hidden,
            diff_layout: crate::config::DiffLayout::Unified,
            preview_after: Duration::ZERO,
            notify_after: None,
        }
    }

    fn tool_result(id: &str, name: &str, text: &str, is_error: bool) -> ToolResult {
        ToolResult {
            call: CallId::from_wire(id),
            name: ToolName::new(name).unwrap(),
            content: vec![ToolResultContent::text(text)],
            is_error,
        }
    }

    #[test]
    fn interleaved_subagents_keep_separate_previews_until_they_end() {
        yansi::disable();
        let style = Style {
            subagent_output: Output::Preview,
            ..test_style(Output::Hidden)
        };
        let mut stream = Stream::replaying(&style);
        let first = AgentId("first".into());
        let second = AgentId("second".into());
        stream.agent_started(first.clone(), "Find the source".into());
        let read = |path: &str| Event::ToolCall {
            name: "read".into(),
            args: serde_json::json!({"path": path}).to_string(),
            machine: None,
            call: None,
        };
        stream.agent_step(first.clone(), &read("/a.rs"));
        stream.agent_started(second.clone(), "Find the tests".into());
        stream.agent_step(second, &read("/b.rs"));
        stream.agent_step(first.clone(), &read("/c.rs"));
        stream.settle();

        let rows = stream.agent_rows(80, 24);
        assert_eq!(rows.len(), 7);
        assert!(rows[0].contains("Find the source"));
        assert!(rows[1].contains("│ read /a.rs"));
        assert!(rows[2].contains("│ read /c.rs"));
        assert!(rows[4].contains("Find the tests"));
        assert!(rows[5].contains("│ read /b.rs"));

        stream.agent_ended(&first, None);
        let rows = stream.agent_rows(80, 24);
        assert_eq!(rows.len(), 3);
        assert!(rows[0].contains("Find the tests"));
        assert!(rows[1].contains("│ read /b.rs"));
        stream.finish();
        assert!(stream.agent_rows(80, 24).is_empty());
    }

    #[test]
    fn short_terminals_trim_older_steps_without_merging_same_named_agents() {
        let mut stream = Stream::replaying(&test_style(Output::Hidden));
        for id in ["a", "b"] {
            let agent = AgentId(id.into());
            stream.agent_started(agent.clone(), "Review".into());
            for step in ["old", "new"] {
                stream.agent_step(
                    agent.clone(),
                    &Event::Notice {
                        text: format!("{id} {step}"),
                    },
                );
            }
        }
        let rows = stream.agent_rows(80, 6);
        assert_eq!(rows.len(), 6);
        assert!(rows[0].contains("Review"));
        assert!(rows[1].contains("a new"));
        assert!(rows[3].contains("Review"));
        assert!(rows[4].contains("b new"));
        assert!(stream.agent_rows(80, 1).is_empty());
    }

    #[test]
    fn batched_calls_update_in_place_and_drain_in_order() {
        yansi::disable();
        let mut stream = Stream::with_mode(&test_style(Output::Hidden), Mode::Live);
        stream.call(
            "read",
            r#"{"path":"/a.rs","machine":"turing"}"#,
            Some("turing"),
            Some(CallId::from_wire("1")),
        );
        stream.call(
            "read",
            r#"{"path":"/b.rs","machine":"fermi"}"#,
            Some("fermi"),
            Some(CallId::from_wire("2")),
        );
        assert_eq!(
            stream.calls.live_rows(80, 24),
            ["", "● read on turing /a.rs", "", "● read on fermi /b.rs",]
        );

        // Second call finishes first: its live row updates in place while the
        // first call is still running.
        stream.result(&tool_result("2", "read", "one\ntwo\nthree\n", false));
        assert_eq!(
            stream.calls.live_rows(80, 24),
            ["", "● read on turing /a.rs"]
        );

        // First call finishes: both drain from the live region in order.
        stream.result(&tool_result("1", "read", "alpha\nbeta\n", false));
        assert!(stream.calls.live_rows(80, 24).is_empty());
        assert!(stream.calls.entries.is_empty());
        assert_eq!(stream.group.text(), "Read 2 files");
    }

    #[test]
    fn failed_call_updates_its_line_with_error_mark() {
        yansi::disable();
        let mut stream = Stream::with_mode(&test_style(Output::Hidden), Mode::Live);
        stream.call(
            "read",
            r#"{"path":"/first.rs"}"#,
            None,
            Some(CallId::from_wire("1")),
        );
        stream.call(
            "read",
            r#"{"path":"/missing.rs"}"#,
            None,
            Some(CallId::from_wire("2")),
        );
        stream.result(&tool_result("2", "read", "No such file or directory", true));
        assert_eq!(stream.calls.live_rows(80, 24), ["", "● read /first.rs"]);
    }

    #[test]
    fn repl_todos_wait_until_the_reply_ends_and_keep_only_the_latest_success() {
        let mut stream = Stream::with_mode(&test_style(Output::Preview), Mode::Live);
        stream.compact = true;
        let name = crate::tools::TODO;
        stream.text("The answer is still arriving. ".to_owned());
        for (id, task, failed) in [
            ("1", "first", false),
            ("2", "latest", false),
            ("3", "rejected", true),
        ] {
            let args = serde_json::json!({"todos": [{"text": task, "status": "pending"}]});
            stream.preparing(name.to_owned());
            stream.arguments(&args.to_string());
            stream.call(name, &args.to_string(), None, Some(CallId::from_wire(id)));
            if !failed {
                stream.result(&tool_result(id, name, "", false));
            }
        }
        assert!(matches!(
            stream.backlog.back(),
            Some(Chunk::Text(Part::Text, _))
        ));
        assert!(stream.calls.entries.is_empty());
        assert!(stream.status(0).iter().all(|row| !row.contains("latest")));
        stream.result(&tool_result("3", name, "todo update rejected", true));
        assert!(stream.todos.pending.is_empty());
        stream.settle(); // Before an approval, for example: not the end of the run.
        let rows = stream.todos.latest.as_ref().unwrap();
        assert_eq!(rows.len(), 1);
        assert!(rows[0].ends_with("latest"));
        stream.text("The final answer.".to_owned());
        stream.finish();
        assert!(stream.backlog.is_empty());
        assert!(stream.todos.latest.is_none());
    }

    #[test]
    fn replay_and_full_output_dont_defer_checklists() {
        for mut stream in [
            Stream::replaying(&test_style(Output::Preview)),
            Stream::with_mode(&test_style(Output::Full), Mode::Live),
        ] {
            stream.compact = stream.mode == Mode::Live;
            stream.call(
                crate::tools::TODO,
                r#"{"todos":[{"text":"already saved","status":"pending"}]}"#,
                None,
                Some(CallId::from_wire("1")),
            );
            assert!(stream.todos.pending.is_empty());
            assert!(matches!(stream.calls.entries[0].state, CallState::Printed));
        }
    }

    #[test]
    fn compact_repl_buffers_reasoning_and_slow_command_output_until_due() {
        let mut style = test_style(Output::Hidden);
        style.preview_after = Duration::from_secs(5);
        let mut stream = Stream::with_mode(&style, Mode::Live);
        stream.compact = true;
        let shows = |stream: &Stream, text: &str| stream.status(0).iter().any(|r| r.contains(text));

        stream.reasoning("buffered thought".to_owned());
        assert!(!shows(&stream, "buffered thought"));
        stream.preview_since = Instant::now() - style.preview_after;
        assert!(shows(&stream, "buffered thought"));
        stream.thought(Some(style.preview_after));
        assert!(!shows(&stream, "buffered thought"));

        stream.call(
            "shell",
            r#"{"command":"ls"}"#,
            None,
            Some(CallId::from_wire("1")),
        );
        stream.output("buffered output\n".to_owned());
        assert!(!shows(&stream, "buffered output"));
        stream.calls.entries[0].started = Instant::now() - style.preview_after;
        assert!(shows(&stream, "shell ls"));
        stream.preview_since = Instant::now() - style.preview_after;
        assert!(shows(&stream, "buffered output"));
        stream.result(&tool_result(
            "1",
            "shell",
            "buffered output\n[exit code 0]",
            false,
        ));
        assert!(!shows(&stream, "buffered output"));
        assert!(stream.group.is_empty());
    }

    #[test]
    fn compact_repl_delays_previews_per_call_not_from_the_first_output() {
        let mut style = test_style(Output::Preview);
        style.preview_after = Duration::from_secs(5);
        let mut stream = Stream::with_mode(&style, Mode::Live);
        stream.compact = true;
        stream.call("shell", "{}", None, Some(CallId::from_wire("1")));
        stream.calls.entries[0].started = Instant::now() - style.preview_after;
        stream.call("read", "{}", None, Some(CallId::from_wire("2")));
        stream.output("late output\n".to_owned());
        stream.result(&tool_result(
            "2",
            "read",
            "fast first\nfast second\n",
            false,
        ));
        assert!(matches!(
            &stream.calls.entries[1].state,
            CallState::Finished { body, .. } if body.is_empty()
        ));
        assert!(
            stream
                .status(0)
                .iter()
                .any(|row| row.contains("late output"))
        );
        stream.result(&tool_result(
            "1",
            "shell",
            "late output\n[exit code 0]",
            false,
        ));
        assert_eq!(stream.group.text(), "Read a file");
    }

    #[test]
    fn compact_repl_does_not_print_a_success_footer_for_a_flushed_call() {
        let mut stream = Stream::with_mode(&test_style(Output::Hidden), Mode::Live);
        stream.compact = true;
        let lines = screen::capture_lines(|| {
            stream.call("list", "{}", None, Some(CallId::from_wire("1")));
            stream.call("shell", "{}", None, Some(CallId::from_wire("2")));
            stream.settle(); // An approval or a notice can interrupt the batch.
            stream.result(&tool_result("1", "list", &"entry\n".repeat(22), false));
            stream.result(&tool_result("2", "shell", "permission denied", true));
        });
        let drawn = lines.join("\n");
        assert!(drawn.contains("Listed a directory"), "{drawn}");
        assert!(!drawn.contains("ran a command"), "{drawn}");
        assert!(!drawn.contains("╰─"), "{drawn}");
        assert!(
            drawn.contains("shell") && drawn.contains("permission denied"),
            "{drawn}"
        );
    }

    #[test]
    fn compact_repl_keeps_file_outcomes_and_failed_commands_through_a_retry() {
        for output in [Output::Hidden, Output::Preview] {
            let mut stream = Stream::with_mode(&test_style(output), Mode::Live);
            stream.compact = true;
            let lines = screen::capture_lines(|| {
                let command = r#"{"command":"cargo test"}"#;
                stream.call(
                    "shell",
                    command,
                    Some("turing"),
                    Some(CallId::from_wire("1")),
                );
                stream.settle(); // A prompt or notice interrupted the live batch.
                let mut failed = tool_result(
                    "1",
                    "shell",
                    "log noise\ntest render FAILED\nnot the diagnostic\n[exit code 101]",
                    false,
                );
                failed.content.push(ToolResultContent::text("hook context"));
                stream.result(&failed);
                stream.call(
                    "edit",
                    r#"{"path":"src/lib.rs","edits":[{"old_text":"old","new_text":"new\nextra"}]}"#,
                    None,
                    Some(CallId::from_wire("2")),
                );
                stream.result(&tool_result(
                    "2",
                    "edit",
                    "Edited src/lib.rs: line 8 (+1 line).\n[lines 5-12]\nfile contents",
                    false,
                ));
                stream.call(
                    "shell",
                    command,
                    Some("turing"),
                    Some(CallId::from_wire("3")),
                );
                stream.result(&tool_result("3", "shell", "test log\n[exit code 0]", false));
                stream.finish();
            });
            let lines: Vec<_> = lines
                .iter()
                .filter(|line| !line.trim().is_empty())
                .collect();
            assert_eq!(lines.len(), 3, "{lines:?}");
            assert!(lines[0].contains('✗') && lines[0].contains("exit 101 — test render FAILED"));
            assert!(lines[0].contains("on turing") && lines[0].contains("cargo test"));
            assert!(lines[1].contains("src/lib.rs") && lines[1].contains("line 8 (+1 line)"));
            assert!(lines[2].contains("cargo test") && lines[2].contains("exit 0"));
        }
    }

    #[test]
    fn compact_repl_keeps_the_live_batch_to_two_rows() {
        let mut stream = Stream::with_mode(&test_style(Output::Hidden), Mode::Live);
        stream.compact = true;
        for id in 0..8 {
            stream.preparing("read".into());
            stream.arguments(&format!(r#"{{"path":"waiting-{id}.rs"}}"#));
            stream.writing.last_mut().unwrap().started -= Duration::from_secs(30);
        }
        let written = stream.written(24);
        assert_eq!(written.len(), 2); // spacer and one call, not the whole queue
        assert!(written[1].contains("waiting-7.rs"));
        Vec::clear(&mut stream.writing);

        for id in 0..8 {
            let args = format!(r#"{{"path":"test-{id}.rs"}}"#);
            stream.call("read", &args, None, Some(CallId::from_wire(id.to_string())));
        }
        let after = Duration::from_secs(30);
        assert!(stream.calls.compact_rows(80, 24, after).is_empty());
        for entry in &mut stream.calls.entries {
            entry.started -= after;
        }
        let rows = stream.calls.compact_rows(80, 24, after);
        assert_eq!(rows.len(), 2);
        assert!(rows[0].contains("test-0.rs"));
        assert!(rows[1].contains("7 more calls"));
        assert_eq!(stream.calls.compact_rows(80, 1, after).len(), 1);
    }

    #[test]
    fn compact_repl_keeps_result_only_previews_alongside_streamed_output() {
        let mut stream = Stream::with_mode(&test_style(Output::Preview), Mode::Live);
        stream.compact = true;
        stream.call("shell", "{}", None, Some(CallId::from_wire("1")));
        stream.call("read", "{}", None, Some(CallId::from_wire("2")));
        stream.output("live command output\n".to_owned());
        assert!(
            stream
                .status(0)
                .iter()
                .any(|row| row.contains("live command output"))
        );
        assert_eq!(stream.preview_output(Source::Command), Output::Hidden);
        stream.result(&tool_result("2", "read", "first\nsecond\n", false));
        assert!(matches!(
            &stream.calls.entries[1].state,
            CallState::Finished { body, .. } if body.iter().any(|row| row.contains("second"))
        ));
        stream.result(&tool_result("1", "shell", "live command output\n", false));
        assert!(stream.calls.entries.is_empty());
        assert!(stream.preview.is_none());
    }

    #[test]
    fn compact_repl_groups_subagent_batches_with_other_activity() {
        let mut style = test_style(Output::Preview);
        style.subagent_output = Output::Preview;
        let mut stream = Stream::with_mode(&style, Mode::Live);
        stream.compact = true;
        let lines = screen::capture_lines(|| {
            for call in ["1", "2"] {
                stream.call(
                    "spawn_agents",
                    r#"{"agents":[{"label":"Review"}]}"#,
                    None,
                    Some(CallId::from_wire(call)),
                );
                let worker = AgentId("worker".into());
                stream.agent_started(worker.clone(), "Review".into());
                assert!(stream.agent_rows(80, 24)[0].contains("Review"));
                stream.agent_ended(&worker, None);
                assert!(stream.agent_rows(80, 24).is_empty());
                stream.result(&tool_result(
                    call,
                    "spawn_agents",
                    r#"[{"agent":"worker","label":"Review","output":"Looks good"}]"#,
                    false,
                ));
            }
            stream.call("read", "{}", None, Some(CallId::from_wire("3")));
            stream.result(&tool_result("3", "read", "source", false));
            stream.finish();
        });
        let lines: Vec<_> = lines
            .iter()
            .filter(|line| !line.trim().is_empty())
            .collect();
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert!(lines[0].contains("Ran 2 subagent batches, read a file"));
    }

    #[test]
    fn compact_repl_keeps_subagent_errors_visible_after_a_notice() {
        let mut style = test_style(Output::Preview);
        style.subagent_output = Output::Preview;
        let mut stream = Stream::with_mode(&style, Mode::Live);
        stream.compact = true;
        let lines = screen::capture_lines(|| {
            stream.call("spawn_agents", "{}", None, Some(CallId::from_wire("1")));
            let worker = AgentId("worker".into());
            stream.agent_started(worker.clone(), "Review".into());
            stream.agent_step(
                worker.clone(),
                &Event::Notice {
                    text: "retrying".into(),
                },
            );
            stream.agent_ended(&worker, Some("timed out"));
            stream.result(&tool_result("1", "spawn_agents", "request failed", true));
            stream.finish();
        });
        let drawn = lines.join("\n");
        assert!(drawn.contains("Review › retrying"), "{drawn}");
        assert!(
            drawn.contains("Review") && drawn.contains("timed out"),
            "{drawn}"
        );
        assert!(
            drawn.contains("spawn_agents") && drawn.contains("request failed"),
            "{drawn}"
        );
        assert!(!drawn.contains("Ran a subagent batch"), "{drawn}");
    }

    #[test]
    fn compact_repl_keeps_subagent_notices_out_of_the_live_only_box() {
        let mut style = test_style(Output::Preview);
        style.subagent_output = Output::Preview;
        let mut stream = Stream::with_mode(&style, Mode::Live);
        stream.compact = true;
        let worker = AgentId("worker".into());
        let reviewer = AgentId("reviewer".into());
        for (id, path) in [(&worker, "/source.rs"), (&reviewer, "/tests.rs")] {
            stream.agent_started(id.clone(), id.as_str().into());
            stream.agent_step(
                id.clone(),
                &Event::ToolCall {
                    name: "read".into(),
                    args: serde_json::json!({ "path": path }).to_string(),
                    machine: None,
                    call: None,
                },
            );
        }
        let rows = stream.agent_rows(80, 24);
        assert!(rows[0].contains("worker"));
        assert!(rows[1].contains("read /source.rs"));
        assert!(rows[3].contains("reviewer"));
        assert!(rows[4].contains("read /tests.rs"));
        stream.agent_step(
            worker.clone(),
            &Event::Notice {
                text: "missing credentials".into(),
            },
        );
        assert_eq!(stream.agent_rows(80, 24), rows);
        stream.agent_ended(&worker, None);
        assert_eq!(stream.agent_rows(80, 24), rows[3..]);
    }

    #[test]
    fn compact_repl_preserves_tool_error_diagnostics() {
        for output in [Output::Preview, Output::Full] {
            let mut stream = Stream::with_mode(&test_style(output), Mode::Live);
            stream.compact = true;
            stream.call("read", "{}", None, Some(CallId::from_wire("1")));
            stream.call("shell", "{}", None, Some(CallId::from_wire("2")));
            stream.result(&tool_result("2", "shell", "permission denied", true));
            assert!(matches!(
                &stream.calls.entries[1].state,
                CallState::Finished { line, .. } if line.contains("permission denied")
            ));
        }
    }

    #[test]
    fn a_replayed_call_waits_for_its_result_past_the_end_of_its_message() {
        yansi::disable();
        let mut stream = Stream::replaying(&test_style(Output::Preview));
        stream.call(
            "shell",
            r#"{"command":"ls"}"#,
            None,
            Some(CallId::from_wire("1")),
        );
        // A saved message ends its parts before the results answer its calls.
        stream.end_part();
        stream.flush();
        assert!(matches!(
            stream.calls.entries.front().map(|entry| &entry.state),
            Some(CallState::Running)
        ));
        stream.result(&tool_result("1", "shell", "a\nb\n", false));
        assert!(stream.calls.entries.is_empty());
    }
}
