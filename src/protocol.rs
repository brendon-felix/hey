/* -------------------------------------------------------------------------- */
/*                                protocol.rs                                 */
/* -------------------------------------------------------------------------- */

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::time::Duration;

use rig_core::completion::ToolDefinition;
use rig_core::message::{Message, ToolResult, ToolResultContent};
use serde::{Deserialize, Serialize};

use crate::config::Thinking;
use crate::permissions::Permission;
use crate::sessions::{SessionId, Summary, ThreadOrigin};

/// What happens during a run, in order. Every client following a thread
/// draws the same events, whichever of them started the run.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum Event {
    /// The first event of every run, and of every client's view of it.
    Began {
        run: RunId,
        /// How long the run had gone when the host sent this, so a client
        /// that joins late keeps the same clock as one that was there.
        #[serde(default)]
        elapsed: Duration,
        /// This view, when its client runs tool calls for the host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        follower: Option<FollowerId>,
    },
    Text {
        text: String,
    },
    Reasoning {
        text: String,
    },
    /// The model finished a part of its reply.
    PartEnd,
    /// The model finished a part of reasoning, which took `duration`.
    Thought {
        duration: Duration,
    },
    /// The model began writing a call to `name`; [`Event::ToolCall`]
    /// follows once the call is complete and runs.
    ToolCallStart {
        name: String,
    },
    /// More of the arguments of the call the model is writing: a piece of
    /// raw JSON.
    ToolCallArguments {
        json: String,
    },
    ToolCall {
        name: String,
        args: String,
        /// The remote client it runs on; `None` is the host.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
        /// What its [`Event::ToolResult`] answers, so a result shown apart
        /// from its call can name it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<rig_core::message::CallId>,
    },
    /// A piece of a running command's output.
    Output {
        text: String,
    },
    ToolResult {
        result: ToolResult,
    },
    Notice {
        text: String,
    },
    /// A mention the host resolved attached this to the prompt.
    Attached {
        name: String,
    },
    /// The model was handed a message the user sent while it answered.
    Steered {
        prompt: String,
        /// The outbox item it was, so a client stops showing it as queued.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queued: Option<String>,
    },
    /// The run waits until a client decides `ask`.
    Approval {
        id: ApprovalId,
        ask: Ask,
    },
    Decided {
        id: ApprovalId,
    },
    /// A subagent began a task, `label` saying what.
    AgentStarted {
        agent: AgentId,
        label: String,
    },
    /// Something a subagent did, shown as part of its parent's run.
    Agent {
        agent: AgentId,
        step: Box<Event>,
    },
    AgentEnded {
        agent: AgentId,
        error: Option<String>,
    },
    /// A tool call for a client on `call.machine` to run, which fails at
    /// once when none follows the run.
    ClientCall {
        id: CallId,
        call: Call,
    },
    /// A client took up the tool call.
    Claimed {
        id: CallId,
    },
    /// Tokens the last model call took in and gave back: how full the
    /// context is.
    Context {
        tokens: u64,
    },
    /// The thread entered or left plan mode.
    Plan {
        on: bool,
    },
    /// The conversation's older messages were replaced by `summary`;
    /// `before` and `after` estimate the tokens of each.
    Compacted {
        summary: String,
        before: u64,
        after: u64,
    },
    /// The agent asks the terminal showing the conversation to do something
    /// only it can; it does so as it draws this.
    Client {
        action: ClientAction,
    },
    End {
        ending: Ending,
        /// How many messages the thread holds now, its answer saved.
        saved: usize,
        /// The last saved message's timestamp, in Unix milliseconds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_message_at: Option<u64>,
        /// Whether a client was focused then, so nobody needs an alert.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        attended: bool,
    },
}

/// What the agent can have the terminal showing the conversation do, as the
/// user's slash commands do: whatever is about the terminal rather than the
/// host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum ClientAction {
    /// Show another conversation from here on (`/resume`).
    Open { thread: SessionId },
    /// Start an empty conversation (`/new`).
    New,
    /// Go on in a copy of this conversation, made once the answer has ended
    /// so it holds all of it (`/fork`).
    Fork,
    /// Copy the latest reply, or all of this conversation, to the user's
    /// clipboard (`/copy`, `/copy-all`).
    Copy { all: bool },
    /// Copy `text` to the user's clipboard.
    CopyText { text: String },
    /// Use another model for the next messages (`/model`), saved to the
    /// config when `save` says so.
    SetModel {
        model: String,
        #[serde(default)]
        save: bool,
    },
    /// Think so much for the next messages (`/think`); none is the model's
    /// default.
    SetThinking {
        thinking: Option<Thinking>,
        #[serde(default)]
        save: bool,
    },
    /// Highlight with another theme (`/theme`).
    SetTheme {
        theme: String,
        #[serde(default)]
        save: bool,
    },
    /// The conversation's goal changed (`/goal`); none cleared it. The host
    /// keeps it, and every client following the run shows it at once.
    SetGoal { goal: Option<String> },
    /// Clear the screen (`/clear`).
    Clear,
    /// Open the conversation's Markdown file in the user's editor (`/open`).
    OpenMarkdown,
    /// Exit hey (`/exit`).
    Exit,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "snake_case")]
pub enum Ending {
    Answered,
    Interrupted,
    Failed { error: String },
}

/// An event as the host streams it: `at` counts the run's events through
/// it, so a client whose stream broke follows the run again from there.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Logged {
    /// `None` from a host older than this field, which cannot be followed
    /// again from where a stream broke.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<usize>,
    #[serde(flatten)]
    pub event: Event,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ApprovalId(pub u64);

/// What a client is asked to decide before the run goes on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Ask {
    /// Whether a tool call may run; `agent` is the label of the subagent
    /// making it, `machine` the remote client it runs on.
    Tool {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        machine: Option<String>,
    },
    /// Whether the host's agents may use `path` on the client `machine`.
    Directory { machine: String, path: String },
    /// A question from the agent, with answers to pick from; the user may
    /// type another. Answered with [`Decision::Answer`].
    Question {
        question: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        choices: Vec<String>,
    },
    /// Whether the user approves the agent's `plan`, which ends plan mode;
    /// [`Decision::Answer`] gives feedback to keep planning with.
    Plan { plan: String },
}

/// A subagent, for its parent to follow up with.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AgentId(pub String);

impl AgentId {
    pub fn new() -> Self {
        Self(format!(
            "{:06x}",
            getrandom::u32().unwrap_or_default() & 0xff_ffff
        ))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// The header a client names its machine by, so the host knows which runs
/// it follows can call its tools.
pub const MACHINE_HEADER: &str = "x-hey-machine";

/// The header both sides carry their protocol version in. The version is a
/// whole number that changes only when the requests, answers or events of
/// one side stop being understood by the other: a host refuses a client
/// whose version differs, and a client refuses a host's. A peer that sends
/// none predates versioning (0.4 and before) and is tolerated.
pub const PROTOCOL_HEADER: &str = "x-hey-protocol";

/// The protocol this build speaks; see [`PROTOCOL_HEADER`].
pub const PROTOCOL_VERSION: u32 = 2;

/// Whether a peer announcing `header` speaks this build's protocol. A
/// missing header is accepted; an unreadable or different one is not.
pub fn speaks_protocol(header: Option<&str>) -> bool {
    header.is_none_or(|value| value.trim().parse() == Ok(PROTOCOL_VERSION))
}

#[cfg(test)]
mod protocol_tests {
    use super::*;

    #[test]
    fn versions_must_match_unless_unannounced() {
        assert!(speaks_protocol(None));
        assert!(speaks_protocol(Some("2")));
        assert!(speaks_protocol(Some(" 2 ")));
        assert!(!speaks_protocol(Some("1")));
        assert!(!speaks_protocol(Some("one")));
        assert!(!speaks_protocol(Some("")));
    }
}

/// A tool call a remote client runs on its own machine for the host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct CallId(pub u64);

impl fmt::Display for CallId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// One client's view of a run: the events stream it follows, which the
/// tool calls it takes up are tied to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct FollowerId(pub u64);

/// A tool call for a client on `machine` to run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Call {
    pub machine: String,
    pub tool: String,
    /// The call's arguments, as JSON.
    pub args: String,
    /// The label of the subagent making it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

/// What a client's tool call gave, or why it gave nothing.
pub type CallResult = Result<Vec<ToolResultContent>, String>;

/// The tools a remote client offers the host's agents, on its machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Lent {
    /// The machine's name, as the model and `[machines]` rules know it.
    pub machine: String,
    pub tools: Vec<ToolDefinition>,
    /// What its agents are told of the machine's deferred MCP servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deferred: Option<String>,
    /// What its `shell` runs a command with, such as `nu -c`; older clients
    /// do not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
}

/// One run, distinct from every other on the host, even across restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct RunId(pub u64);

/// The exact response or saved revision the user agreed to discard.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EditTarget {
    Running {
        run: RunId,
    },
    Saved {
        count: usize,
        last_message_at: Option<u64>,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EditLatest {
    pub target: Option<EditTarget>,
    pub confirmed: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum LatestEdit {
    Confirm { target: EditTarget, reason: String },
    Draft { text: String },
    Unavailable { reason: String },
}

/// What a thread is doing, as the activity stream tells it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Activity {
    /// Its latest run since the host started; a client that sees this
    /// change knows a run happened, however briefly.
    pub run: Option<RunId>,
    pub status: ThreadStatus,
    #[serde(default)]
    pub archived: bool,
    /// Its goal, for clients to see a change while nothing runs. Left out
    /// for a thread the host has not loaded; its snapshot is what counts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Whether a client was focused as its run last ended or began to ask,
    /// so nobody needs an alert of that.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub attended: bool,
}

/// Whether a client has the user's focus, as it tells the host whenever that
/// changes and, while it has it, every 10 seconds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Presence {
    /// Any ID that tells this window or app from the others.
    pub client: String,
    pub focused: bool,
    /// The thread it shows.
    #[serde(default)]
    pub thread: Option<SessionId>,
}

/// The threads that ran since the host started or have something new.
pub type Activities = BTreeMap<SessionId, Activity>;

impl fmt::Display for ApprovalId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Once,
    /// Allow the tool for the rest of the thread.
    Always,
    Decline,
    Stop,
    /// What the user typed or picked in answer to a question.
    Answer(String),
}

/// What a run uses, chosen by the client; the host fills in the rest from
/// its own config.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunOptions {
    pub model: String,
    /// `None` leaves reasoning to the model's default.
    pub thinking: Option<Thinking>,
    /// `None` keeps the host's system prompt.
    pub system_prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRequest {
    /// What to answer; for [`Task::Compact`], what the summary should keep
    /// above all, if anything.
    pub prompt: String,
    /// What the prompt's mentions attach from the user's working directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    #[serde(flatten)]
    pub options: RunOptions,
    /// The remote client asking; `None` when the host is in the asker's
    /// process, or the client is older than this field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client: Option<ClientInfo>,
    #[serde(default)]
    pub task: Task,
    /// Replaces the conversation's goal, as clients that kept it themselves
    /// did. Without one, or with a null, the goal the host keeps stands.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// How this turn was submitted; absent on clients that do not report it.
    #[serde(default, skip_serializing_if = "Surface::is_unknown")]
    pub surface: Surface,
    /// Whether the phone is not alerted when the answer ends, as the asker
    /// sends its own alert. A question still alerts.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub no_alert: bool,
}

/// How the user is talking to hey.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Surface {
    /// The client did not report how it submitted this turn.
    #[default]
    Unknown,
    /// The interactive REPL in a terminal.
    Repl,
    /// One message given as arguments, answered in the terminal.
    Once,
    /// `--print`: plain output for scripts, with no one to answer questions.
    Print,
    /// `--json`: a stream of JSON events for a program.
    Json,
    /// `--acp`: an editor drives hey through the Agent Client Protocol.
    Acp,
    /// The native Android client submitted this turn.
    Android,
    /// A script or user submitted work without following the run.
    Background,
    /// Another conversation's agent sent the message, which no one reads as
    /// it goes.
    Thread,
}

static SURFACE: std::sync::OnceLock<Surface> = std::sync::OnceLock::new();

impl Surface {
    /// The surface of this process, set once at startup.
    pub fn current() -> Self {
        SURFACE.get().copied().unwrap_or(Self::Repl)
    }

    pub fn is_unknown(&self) -> bool {
        *self == Self::Unknown
    }

    /// Older REPL clients omitted `surface` but still handle terminal actions.
    /// This fallback does not identify a turn as coming from a REPL.
    pub fn accepts_terminal_actions(self) -> bool {
        matches!(self, Self::Unknown | Self::Repl)
    }

    pub fn set(surface: Surface) {
        let _ = SURFACE.set(surface);
    }
}

/// What a run does with its prompt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Task {
    #[default]
    Answer,
    /// Compact the conversation, with no answer.
    Compact,
}

/// A machine hey runs on, as the model is told of it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Machine {
    pub hostname: Option<String>,
    pub os: String,
    pub arch: String,
    pub cwd: Option<String>,
    /// The config file hey reads there, whether or not it exists.
    pub config: Option<String>,
}

impl Machine {
    pub fn here(config: Option<&Path>) -> Self {
        Self {
            hostname: gethostname::gethostname().into_string().ok(),
            os: std::env::consts::OS.to_owned(),
            arch: std::env::consts::ARCH.to_owned(),
            cwd: std::env::current_dir()
                .ok()
                .map(|dir| dir.display().to_string()),
            config: config.map(|path| path.display().to_string()),
        }
    }
}

/// A remote client's machine, and the host as the client names it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClientInfo {
    pub machine: Machine,
    pub remote: String,
    pub url: String,
    /// The tools the client runs for the host's agents, when it lends any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lent: Option<Lent>,
    /// The skills found on the client's machine, as of this run.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skills: Vec<crate::skills::Skill>,
    /// The project the client's working directory is in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<crate::projects::ProjectInfo>,
    /// The highlighting theme its terminal uses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theme: Option<String>,
}

/// A file or directory a mention attaches, as read where it was found, by
/// its absolute path there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Attachment {
    File {
        path: String,
        text: String,
    },
    /// An image, in base64, which the model sees as an image.
    Image {
        path: String,
        media_type: Option<rig_core::message::ImageMediaType>,
        data: String,
    },
    /// An uploaded PDF, in base64, for inspection by artifact handle.
    Pdf {
        path: String,
        data: String,
    },
    Directory {
        path: String,
        /// Paths under it that git would not ignore, each directory's
        /// ending in `/`.
        entries: Vec<String>,
        /// Whether there were more than `entries`.
        truncated: bool,
    },
    /// A skill of the client's machine the user invoked, as
    /// [`Skill::content`](crate::skills::Skill::content) wraps it; the host
    /// cannot read it there.
    Skill {
        name: String,
        content: String,
    },
}

impl Attachment {
    /// How clients show it: its path, a directory's ending in `/`.
    pub fn name(&self) -> String {
        match self {
            Attachment::File { path, .. }
            | Attachment::Image { path, .. }
            | Attachment::Pdf { path, .. } => path.clone(),
            Attachment::Directory { path, .. } if path.ends_with('/') => path.clone(),
            Attachment::Directory { path, .. } => format!("{path}/"),
            Attachment::Skill { name, .. } => format!("skill:{name}"),
        }
    }
}

/// The host's configured model and thinking level.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Defaults {
    pub model: String,
    pub thinking: Option<Thinking>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelInfo {
    pub reference: String,
    pub context_window: Option<u32>,
}

/// The models the host can use, and why a vendor's could not be listed.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Models {
    pub models: Vec<ModelChoice>,
    pub problems: Vec<String>,
}

/// A model to pick, with what sets it apart.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelChoice {
    pub reference: String,
    /// The vendor's name for it, when that says more than its id.
    pub name: Option<String>,
    pub context_window: Option<u32>,
    pub thinking: bool,
    /// USD per million tokens, when the vendor bills by token.
    pub price: Option<Price>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Price {
    pub input: f64,
    pub output: f64,
}

/// A thread as saved, and the run in progress on it, if any.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Snapshot {
    /// Messages up to the run in progress, which saves its own once it ends.
    pub messages: Vec<Message>,
    pub running: Option<Running>,
    /// Whether the thread is in plan mode.
    #[serde(default)]
    pub plan: bool,
    /// The condition `/goal` set, which each answer works toward.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    #[serde(default)]
    pub origin: ThreadOrigin,
    /// When the last saved message was made, in Unix milliseconds. While a
    /// run is active, this is the last message from before that run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_message_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Running {
    pub prompt: String,
    /// The outbox item `prompt` was, if it was queued.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued: Option<String>,
}

/// A subagent a thread's runs started, as the host kept it since it started.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    pub agent: AgentId,
    pub label: String,
    pub working: bool,
}

/// A subagent's conversation as saved, and the task it works on, if any.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentSnapshot {
    pub label: String,
    pub messages: Vec<Message>,
    pub working: Option<Working>,
}

/// A subagent's task in progress: its conversation saves it once it ends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Working {
    pub message: String,
    pub elapsed: Duration,
    /// What the subagent did of it so far, as its parent's run told it.
    pub steps: Vec<Event>,
}

/// A conversation as a listing shows it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadInfo {
    #[serde(flatten)]
    pub summary: Summary,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    pub status: ThreadStatus,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub origin: ThreadOrigin,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadStatus {
    /// Nothing new since a client last showed it.
    Idle,
    /// An answer ended that no client has shown yet.
    Unseen,
    Running,
    /// The run waits for a client to approve something.
    Asking,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Tools {
    pub permissions: BTreeMap<String, Permission>,
    pub servers: Vec<ServerReport>,
}

/// A memory reworded by its user.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Revision {
    pub old: String,
    pub new: String,
}

/// How an MCP server's connection went.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerReport {
    pub name: String,
    pub tools: Result<usize, String>,
    /// Whether its tools are found with `tool_search` rather than described.
    #[serde(default)]
    pub deferred: bool,
    /// Whether it is still connecting, its tools not yet known.
    #[serde(default)]
    pub pending: bool,
}

/// What `/undo` put back: the files the latest answer that changed any
/// changed, as they were before it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Undone {
    /// Files written back as they were.
    pub restored: Vec<String>,
    /// Files the answer created, removed.
    pub removed: Vec<String>,
    /// Files that could not be put back, and why.
    pub failed: Vec<String>,
    /// How many earlier answers can still be undone.
    pub left: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_action_travels_as_an_event() {
        let event = Event::Client {
            action: ClientAction::SetThinking {
                thinking: Some(Thinking::High),
                save: false,
            },
        };
        let line = serde_json::to_string(&event).unwrap();
        assert_eq!(
            line,
            r#"{"event":"client","action":{"action":"set_thinking","thinking":"high","save":false}}"#
        );
        match serde_json::from_str::<Event>(&line).unwrap() {
            Event::Client { action } => assert_eq!(
                action,
                ClientAction::SetThinking {
                    thinking: Some(Thinking::High),
                    save: false
                }
            ),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn android_handoff_fixture_matches_the_host_wire() {
        let history = || {
            vec![
                Message::user("Earlier prompt"),
                Message::assistant("Earlier answer"),
            ]
        };
        let snapshot = |messages, running| Snapshot {
            messages,
            running,
            plan: false,
            goal: None,
            origin: ThreadOrigin::User,
            last_message_at: None,
        };
        let initial = snapshot(
            history(),
            Some(Running {
                prompt: "Terminal prompt".into(),
                queued: None,
            }),
        );
        let events = [
            Event::Began {
                run: RunId(u64::MAX),
                elapsed: Duration::ZERO,
                follower: None,
            },
            Event::Text {
                text: "Working".into(),
            },
            Event::Approval {
                id: ApprovalId(0),
                ask: Ask::Question {
                    question: "Continue?".into(),
                    choices: vec!["Yes".into(), "No".into()],
                },
            },
            Event::Decided { id: ApprovalId(0) },
            Event::Text {
                text: "…done.".into(),
            },
            Event::End {
                ending: Ending::Answered,
                saved: 4,
                last_message_at: None,
                attended: false,
            },
        ];
        let mut saved = history();
        saved.extend([
            Message::user("Terminal prompt"),
            Message::assistant("Working…done."),
        ]);
        let mut wire = vec![serde_json::to_value(initial).unwrap()];
        wire.extend(events.into_iter().enumerate().map(|(at, event)| {
            serde_json::to_value(Logged {
                at: Some(at),
                event,
            })
            .unwrap()
        }));
        wire.push(serde_json::to_value(snapshot(saved, None)).unwrap());
        let fixture: Vec<serde_json::Value> =
            include_str!("../android/app/src/test/resources/handoff.ndjson")
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect();
        assert_eq!(fixture, wire);
    }

    #[test]
    fn a_logged_event_reads_as_the_event_and_an_older_hosts_event_as_logged() {
        let logged = Logged {
            at: Some(7),
            event: Event::Agent {
                agent: AgentId("a1".into()),
                step: Box::new(Event::Text { text: "hi".into() }),
            },
        };
        let line = serde_json::to_string(&logged).unwrap();
        let older: Event = serde_json::from_str(&line).unwrap();
        assert!(matches!(older, Event::Agent { step, .. } if matches!(*step, Event::Text { .. })));

        let read: Logged = serde_json::from_str(&line).unwrap();
        assert_eq!(read.at, Some(7));
        let older = serde_json::to_string(&Event::PartEnd).unwrap();
        let read: Logged = serde_json::from_str(&older).unwrap();
        assert!(read.at.is_none() && matches!(read.event, Event::PartEnd));
    }
}
