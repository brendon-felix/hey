/* -------------------------------------------------------------------------- */
/*                                host/mod.rs                                 */
/* -------------------------------------------------------------------------- */

mod attach;
mod conf;
pub(crate) mod outbox;
mod presence;
mod record;
mod run;

pub(crate) use record::Record;

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{Context, Result};
use futures::stream::BoxStream;
use futures::{FutureExt, Stream, StreamExt, stream};
use rig_agent::agent::{Agent, MultiTurnStreamItem, StreamingResult};
use rig_agent::completion::PromptError;
use rig_core::completion::GenerationOptions;
use rig_core::message::{Message, UserContent};
use rig_memory::CompactReason;
use rig_tools::{Live, Seen};
use tokio::sync::watch;
use tokio_util::task::TaskTracker;

use crate::agent::{self, Model};
use crate::checkpoint::Turn;
use crate::compaction::{self, Applied, Compactor};
use crate::config::{self, Config, Thinking};
use crate::control;
use crate::gate;
use crate::goal;
use crate::hooks::{HookEvent, MAX_STOP_BLOCKS, Scope, ToolHooks};
use crate::instructions::Instructions;
use crate::memory::{self, Memory};
use crate::models;
use crate::naming;
use crate::notes::Notes;
use crate::permissions::Permissions;
use crate::preamble::{Hosting, Setting, Submission};
use crate::protocol::{
    Activities, Activity, AgentId, AgentInfo, AgentSnapshot, ApprovalId, Ask, CallId, CallResult,
    ClientAction, ClientInfo, Decision, Defaults, EditLatest, EditTarget, Ending, Event,
    FollowerId, LatestEdit, Logged, Machine, ModelInfo, Models, Presence, Revision, RunId,
    RunRequest, Snapshot, Task, ThreadInfo, ThreadStatus, Tools, Undone,
};
use crate::render;
use crate::results::ResultLimit;
use crate::retry::{self, Attempts, Backoff};
use crate::route::Kit;
use crate::sessions::{Mark, SessionId, Sessions, Summary, ThreadOrigin};
use crate::skills::{self, Found};
use crate::steer::{self, Delivery, Steer};
use crate::subagents::Kinds;
use crate::subagents::{self, Crew, Spawn};
use crate::toolbox::machine_name;
use crate::tools;
use crate::transcript;
use crate::wake::{self, Wake, Wakes};

use conf::Conf;
use run::Discard;
pub use run::Run;

pub type Events = BoxStream<'static, Logged>;

/// How often a stream to a client says something when nothing happens, so a
/// client can tell a quiet host from a lost connection, and proxies between
/// them keep it open.
pub const HEARTBEAT: Duration = Duration::from_secs(30);

/// How long a client that lost a run's stream can still follow the run
/// again to its end, once it ended.
const RESUMABLE: Duration = Duration::from_secs(300);

/// How long a call for a machine waits, in a run started as it came back,
/// for its client to open the run.
const WAKE_PATIENCE: Duration = Duration::from_secs(90);

/// What the model is asked once what it said before its connection failed
/// is saved.
const CONTINUE: &str =
    "The connection to you failed before you finished. Continue where you left off.";

/// Runs the agent and keeps its threads: in-process for a local `hey`, or
/// behind `hey --serve` for clients on other machines. Runs belong to the
/// host, so they carry on whether or not a client is following them.
pub struct Host {
    hosting: Hosting,
    /// This machine, as the model is told of it.
    machine: Machine,
    /// This machine's name, as calls name it.
    name: String,
    /// What the config file gave, read again once it changes, so a new
    /// answer, in a new conversation or an old one, goes by the latest.
    conf: RwLock<Arc<Conf>>,
    mcp_logins: crate::mcp::oauth::Logins,
    /// The config file, and when it was last read.
    config_file: Option<PathBuf>,
    config_read: Mutex<Option<SystemTime>>,
    sessions: Sessions,
    memory_history: Arc<memory::Index>,
    /// What clients synced, for agents to go on with while they are away.
    sync: crate::sync::Store,
    projects: Arc<crate::projects::Projects>,
    /// The last time memory or the config failed, until a client is told.
    memory_failure: Mutex<Option<String>>,
    /// Runs subagents, when the config offers them.
    crew: Arc<Crew>,
    /// Where each conversation's full Markdown, compacted parts included, is
    /// written for the agent to search.
    exports: PathBuf,
    threads: Mutex<HashMap<SessionId, Thread>>,
    /// What the threads are doing, published at every change.
    activity: watch::Sender<Activities>,
    /// The clients the user is looking at.
    attention: presence::Attention,
    /// Runs and what they leave to do once answered, such as learning.
    tasks: TaskTracker,
    outbox: Arc<Mutex<outbox::Outbox>>,
    draining: AtomicBool,
    /// Set once the host is going down, so the runs it stops say why.
    closing: AtomicBool,
    /// Conversations to go on with once a machine's client is back, and
    /// which machines have one.
    wakes: Arc<Wakes>,
}

/// What a thread keeps on the host between runs.
struct Thread {
    seen: Seen,
    permissions: Arc<Permissions>,
    /// Plan mode, the goal and the todo list.
    notes: Arc<Notes>,
    /// Read as the thread's first answer here started and kept, for the
    /// same reason.
    instructions: Option<Instructions>,
    /// Tokens its last model call took in and gave back, to tell when it is
    /// due to compact; unknown once it was compacted after.
    context: Option<u64>,
    run: Option<Arc<Run>>,
    /// The last saved message before the active run began.
    before_run_message_at: Option<u64>,
    /// The run that last ended, for a client that lost its stream to see
    /// the end of, for [`RESUMABLE`].
    ended: Option<Ended>,
    /// The latest run, going or not.
    last: Option<RunId>,
    /// Whether a client was focused as it last ended or began to ask.
    attended: bool,
    /// Whether the phone is not told that the latest run ended.
    no_alert: bool,
}

struct Ended {
    run: Arc<Run>,
    at: Instant,
}

/// A blank goal is none.
fn tidy_goal(goal: Option<String>) -> Option<String> {
    goal.map(|goal| goal.trim().to_owned())
        .filter(|goal| !goal.is_empty())
}

/// What a thread is doing: its run's state while it has one, else what
/// its mark says.
fn status(run: Option<&Run>, mark: &Mark) -> ThreadStatus {
    match run {
        Some(run) if run.asking() => ThreadStatus::Asking,
        Some(_) => ThreadStatus::Running,
        None if mark.unseen => ThreadStatus::Unseen,
        None => ThreadStatus::Idle,
    }
}

struct CurrentProject {
    name: String,
    machine: String,
    memory: Option<memory::ProjectScope>,
}

/// What a run answering a request works with, besides its agent.
struct Answering {
    model: Model,
    request: RunRequest,
    submission: Submission,
    skills: Found,
    live: Arc<compaction::Live>,
    user_started: bool,
    memory_scope: Option<memory::Scope>,
}

/// What `work` came to, unless `run` was stopped first.
async fn until_stopped<T>(run: &Run, work: impl Future<Output = T>) -> Option<T> {
    tokio::select! {
        biased;
        () = run.stopped() => None,
        done = work => Some(done),
    }
}

/// A thread as saved, and the events of its run in progress.
pub struct Opened {
    pub snapshot: Snapshot,
    pub events: Option<Events>,
}

#[derive(Debug)]
pub enum ThreadError {
    Busy,
    Other(anyhow::Error),
}

impl fmt::Display for ThreadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ThreadError::Busy => f.write_str("this conversation is answering"),
            ThreadError::Other(error) => write!(f, "{error:#}"),
        }
    }
}

impl std::error::Error for ThreadError {}

/// How long a model may take to name a thread.
const NAMING_TIMEOUT: Duration = Duration::from_secs(60);

fn checkpoints_off() -> ThreadError {
    ThreadError::Other(anyhow::anyhow!(
        "checkpoints are off in the host's config (`checkpoints.enabled`)"
    ))
}

impl Host {
    /// Opens the sessions store and connects every MCP server.
    pub async fn new(config: &Config, hosting: Hosting) -> Result<Self> {
        let sessions_dir = config.sessions.dir()?;
        let sessions = Sessions::open(sessions_dir.clone(), config.sessions.markdown_dir()?)?;
        let outbox = outbox::Outbox::open(sessions_dir.join("outbox.json"), &sessions)?;
        let conf = Conf::build(config, None)?;
        let crew = Arc::new(Crew::new(config, sessions_dir.join("subagent-tasks")));
        Ok(Self {
            hosting,
            machine: Machine::here(config.file.as_deref()),
            name: machine_name(),
            conf: RwLock::new(Arc::new(conf)),
            mcp_logins: Default::default(),
            config_read: Mutex::new(config_stamp(config.file.as_deref())),
            config_file: config.file.clone(),
            memory_history: Arc::new(memory::Index::new(sessions.clone())),
            sessions,
            sync: crate::sync::Store::new(config.sync.dir()?),
            projects: {
                let data = config::data_dir()?;
                crate::projects::install_skill();
                Arc::new(crate::projects::Projects::open(
                    data.join("projects.toml"),
                    data.join("projects"),
                )?)
            },
            memory_failure: Mutex::default(),
            crew,
            exports: config::data_dir()?.join("exports"),
            threads: Mutex::default(),
            activity: watch::Sender::default(),
            attention: Default::default(),
            tasks: TaskTracker::new(),
            outbox: Arc::new(Mutex::new(outbox)),
            draining: AtomicBool::new(false),
            closing: AtomicBool::new(false),
            wakes: Arc::new(Wakes::open(Some(sessions_dir.join("wakes")))),
        })
    }

    /// Starts the dispatch loop and, if enabled, hourly retention on the store owner.
    pub fn start_maintenance(self: &Arc<Self>, enabled: bool) {
        self.start_outbox();
        if !enabled {
            return;
        }
        let host = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut hourly = tokio::time::interval(Duration::from_secs(3600));
            hourly.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                hourly.tick().await;
                let Some(host) = host.upgrade() else { break };
                let sweep = tokio::task::spawn_blocking(move || host.sweep_retention()).await;
                match sweep {
                    Ok(Ok(())) => (),
                    Ok(Err(error)) => tracing::warn!(%error, "conversation retention failed"),
                    Err(error) => tracing::warn!(%error, "conversation retention task failed"),
                }
            }
        });
    }

    fn sweep_retention(&self) -> Result<()> {
        let mut threads = self.lock();
        if self.closing.load(Ordering::Acquire) {
            return Ok(());
        }
        let counts = self.sessions.retain_recent(SystemTime::now(), |id| {
            threads.get(id).is_some_and(|thread| thread.run.is_some())
                || self.wakes.pending(id)
                || self.has_outbox_items(id)
        })?;
        if counts.archived != 0 || !counts.trashed.is_empty() {
            if !counts.trashed.is_empty()
                && let Err(error) = self.memory_history.forget(&counts.trashed)
            {
                tracing::warn!(%error, "cannot prune trashed conversations from memory history");
            }
            for id in &counts.trashed {
                threads.remove(id);
                if let Err(error) = self.crew.forget(id) {
                    tracing::warn!(thread = id.as_str(), %error, "cannot remove subagent task receipts");
                }
            }
            tracing::info!(
                archived = counts.archived,
                trashed = counts.trashed.len(),
                "conversation retention applied"
            );
            self.publish(&threads);
        }
        Ok(())
    }

    /// What the config gave, as of the last time it was read.
    fn conf(&self) -> Arc<Conf> {
        self.conf
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Reads the config file again if it changed since it was last read,
    /// keeping what was read before if it no longer loads.
    fn reload(&self) {
        let Some(file) = &self.config_file else {
            return;
        };
        let stamp = config_stamp(Some(file));
        {
            let mut read = self
                .config_read
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if *read == stamp {
                return;
            }
            *read = stamp;
        }
        let previous = self.conf();
        let loaded = Config::load(Some(file)).and_then(|config| {
            let conf = Conf::build(&config, Some(&previous))?;
            self.crew.configure(&config);
            Ok(conf)
        });
        match loaded {
            Ok(conf) => {
                tracing::info!(file = %file.display(), "config reloaded");
                *self.conf.write().unwrap_or_else(PoisonError::into_inner) = Arc::new(conf);
            }
            Err(error) => {
                tracing::warn!(error = format!("{error:#}"), "config not reloaded");
                *self.lock_memory_failure() = Some(format!(
                    "config not reloaded, using the last good one: {error:#}"
                ));
            }
        }
    }

    pub async fn begin_mcp_login(&self, request: crate::mcp::oauth::Begin) -> Result<url::Url> {
        self.reload();
        let conf = self.conf();
        let server = conf
            .mcp_servers
            .get(&request.name)
            .context("no MCP server by that name on the active hey host")?;
        self.mcp_logins.start(server, request).await
    }

    pub async fn complete_mcp_login(
        &self,
        request: crate::mcp::oauth::Complete,
    ) -> Result<Option<String>> {
        self.reload();
        let conf = self.conf();
        let name = request.name.clone();
        let server = conf
            .mcp_servers
            .get(&name)
            .context("no MCP server by that name on the active hey host")?;
        self.mcp_logins.complete(server, request).await?;
        // The credentials are already saved; a connection failure is separate
        // from the sign-in result.
        Ok(conf
            .toolbox
            .reconnect_mcp(&name, server)
            .await
            .err()
            .map(|error| error.to_string()))
    }

    /// The Firebase sender, when the config sets one up.
    pub fn fcm(&self) -> Option<crate::push::Fcm> {
        self.conf().toolbox.fcm()
    }

    pub fn defaults(&self) -> Defaults {
        self.reload();
        self.conf().defaults.clone()
    }

    pub fn model(&self, reference: &str) -> Result<ModelInfo> {
        Model::connect(reference, &self.conf().providers).map(|model| model.info())
    }

    pub async fn models(&self) -> Models {
        models::list(&self.conf().providers).await
    }

    /// Every conversation, most recently active first: those saved, and
    /// those whose first answer is still running.
    pub fn threads(&self) -> Result<Vec<ThreadInfo>> {
        let mut summaries = self.sessions.list()?;
        let threads = self.lock();
        let marks = self.sessions.marks()?;
        let unsaved: Vec<Summary> = threads
            .iter()
            .filter_map(|(id, thread)| Some((id, thread.run.as_ref()?)))
            .filter(|(id, _)| !summaries.iter().any(|summary| &summary.id == *id))
            .map(|(id, run)| Summary {
                id: id.clone(),
                title: rig_memory::title_of(run.prompt()),
            })
            .collect();
        summaries.extend(unsaved);
        summaries.sort_by_cached_key(|summary| {
            let started = threads
                .get(&summary.id)
                .and_then(|thread| thread.run.as_ref())
                .map(|run| run.started_at());
            let modified = self.sessions.modified_at(&summary.id);
            std::cmp::Reverse((started.max(modified), summary.id.clone()))
        });
        Ok(summaries
            .into_iter()
            .map(|mut summary| {
                let default = Mark::default();
                let mark = marks.get(&summary.id).unwrap_or(&default);
                if let Some(title) = &mark.title {
                    summary.title.clone_from(title);
                }
                let run = threads
                    .get(&summary.id)
                    .and_then(|thread| thread.run.as_deref());
                ThreadInfo {
                    summary,
                    status: status(run, mark),
                    pinned: mark.pinned,
                    project: mark.project.clone(),
                    archived: mark.archived,
                    origin: mark.origin,
                }
            })
            .collect())
    }

    /// What the threads are doing now, then again each time that changes.
    pub fn activity(&self) -> impl Stream<Item = Activities> + Send + 'static {
        self.publish(&self.lock());
        let activity = self.activity.subscribe();
        stream::unfold((activity, true), |(mut activity, first)| async move {
            if !first {
                tokio::select! {
                    changed = activity.changed() => changed.ok()?,
                    () = tokio::time::sleep(HEARTBEAT) => {}
                }
            }
            let now = activity.borrow_and_update().clone();
            Some((now, (activity, false)))
        })
    }

    /// What the threads are doing, as [`Self::activity`] gives it, for a
    /// client on `machine`: while the stream is held the machine counts as
    /// connected, and conversations waiting for it go on at once.
    pub fn attend(
        self: &Arc<Self>,
        machine: Option<String>,
    ) -> impl Stream<Item = Activities> + Send + 'static {
        let presence = machine.map(|machine| {
            let presence = self.wakes.arrive(machine.clone());
            let host = self.clone();
            // After the stream below subscribes, so the runs show in it.
            tokio::spawn(async move { host.wake(&machine).await });
            presence
        });
        self.activity().map(move |activities| {
            let _ = &presence;
            activities
        })
    }

    /// Starts again the runs a restart of the host cut off.
    pub async fn resume_interrupted(self: &Arc<Self>) {
        self.wake("").await;
    }

    /// Starts the runs conversations left for when `machine` was back.
    pub async fn wake(self: &Arc<Self>, machine: &str) {
        for id in self.wakes.waiting_for(machine) {
            let Some(wake) = self.wakes.peek(&id).filter(|wake| wake.machine == machine) else {
                continue;
            };
            let Wake {
                options,
                client,
                surface,
                ..
            } = (*wake).clone();
            let request = RunRequest {
                prompt: wake.prompt(),
                attachments: Vec::new(),
                options,
                client: Some(client),
                task: Task::Answer,
                goal: None,
                surface,
                no_alert: false,
            };
            match self
                .start_with_claim(
                    id.clone(),
                    request,
                    None,
                    ThreadOrigin::Unknown,
                    None,
                    Some(&wake),
                )
                .await
            {
                Ok(events) => {
                    tracing::info!(
                        thread = id.as_str(),
                        machine,
                        "continuing as the machine is back"
                    );
                    if let Some(run) = self.run(&id) {
                        run.be_patient(WAKE_PATIENCE);
                    }
                    // The run goes on without anyone following it here.
                    drop(events);
                }
                Err(error) => {
                    tracing::warn!(thread = id.as_str(), %error, "cannot continue as the machine is back");
                    // A request that never reached admission leaves the wake
                    // pending for the next reconnect or restart.
                }
            }
        }
    }

    /// A client showed the thread up to its latest answer.
    pub fn viewed(&self, id: &SessionId) -> Result<()> {
        self.sessions.mark(id, |mark| mark.unseen = false)?;
        self.publish(&self.lock());
        Ok(())
    }

    /// A client gained, kept or lost the user's focus. What a focused one
    /// shows has been read.
    pub fn present(&self, presence: Presence) -> Result<()> {
        let shown = presence.thread.clone().filter(|_| presence.focused);
        self.attention.update(presence, Instant::now());
        if let Some(id) = shown
            && self
                .sessions
                .marks()?
                .get(&id)
                .is_some_and(|mark| mark.unseen)
        {
            self.viewed(&id)?;
        }
        Ok(())
    }

    pub fn update_thread_mark(
        &self,
        id: &SessionId,
        update: impl FnOnce(&mut Mark),
    ) -> Result<bool> {
        let threads = self.lock();
        if !threads.get(id).is_some_and(|thread| thread.run.is_some())
            && self.sessions.find(id.as_str()).is_none()
        {
            return Ok(false);
        }
        self.sessions.mark(id, update)?;
        Ok(true)
    }

    pub fn archive(&self, id: &SessionId, archived: bool) -> Result<()> {
        self.sessions.mark(id, |mark| mark.set_archived(archived))?;
        self.publish(&self.lock());
        Ok(())
    }

    /// Starts a new thread as a copy of what `id` saved, all of it or only
    /// its first `keep` messages, returning its id.
    pub fn fork(&self, id: &SessionId, keep: Option<usize>) -> Result<SessionId> {
        self.fork_as(id, keep, ThreadOrigin::User)
    }

    pub fn fork_as(
        &self,
        id: &SessionId,
        keep: Option<usize>,
        origin: ThreadOrigin,
    ) -> Result<SessionId> {
        let _threads = self.lock();
        let copy = self.sessions.fork(id, keep, origin)?;
        _ = std::fs::copy(self.notes_file(id), self.notes_file(&copy));
        Ok(copy)
    }

    /// Reserves a thread the agent opens for the user to type in.
    pub fn new_agent_thread(&self) -> Result<SessionId> {
        let id = SessionId::new();
        self.sessions.record_origin(&id, ThreadOrigin::Agent)?;
        Ok(id)
    }

    /// Takes thread `id` back to its first `keep` messages, unless it is
    /// answering. Files the dropped turns changed stay as they are.
    pub fn rewind(&self, id: &SessionId, keep: usize) -> Result<(), ThreadError> {
        let threads = self.lock();
        if threads.get(id).is_some_and(|thread| thread.run.is_some()) {
            return Err(ThreadError::Busy);
        }
        let held = self
            .sessions
            .messages(id)
            .map_err(ThreadError::Other)?
            .len();
        if keep < held {
            self.memory_history
                .forget(std::slice::from_ref(id))
                .map_err(ThreadError::Other)?;
        }
        self.sessions.rewind(id, keep).map_err(ThreadError::Other)?;
        if keep < held
            && let Some(team) = self.crew.find(id)
        {
            team.artifacts.clear();
        }
        self.publish(&threads);
        Ok(())
    }

    /// Reopens the latest prompt. The host checks age and tool admission
    /// under the run's lock, and discards under the thread lock before a
    /// different answer can start. Confirmation is for one specific target.
    pub async fn edit_latest(&self, id: &SessionId, request: EditLatest) -> Result<LatestEdit> {
        let same_target = |target| match request.target {
            Some(expected) => expected == target,
            None => !request.confirmed,
        };
        let changed = || LatestEdit::Unavailable {
            reason: "The latest response changed; press Ctrl+G again to edit it.".into(),
        };
        let (done, text) = {
            let mut threads = self.lock();
            if let Some(run) = threads.get(id).and_then(|thread| thread.run.as_ref()) {
                let target = EditTarget::Running { run: run.id() };
                if !same_target(target) {
                    return Ok(changed());
                }
                if !run.editable() {
                    return Ok(LatestEdit::Unavailable {
                        reason: "This run cannot be edited; wait for it to end.".into(),
                    });
                }
                match run.discard(request.confirmed) {
                    Discard::Accepted(done) => (done, run.prompt().to_owned()),
                    Discard::Unavailable => return Ok(changed()),
                    Discard::Confirm(reason) => {
                        return Ok(LatestEdit::Confirm {
                            target,
                            reason: reason.into(),
                        });
                    }
                }
            } else {
                let (messages, last_message_at) = self.sessions.timed_messages(id)?;
                let target = EditTarget::Saved {
                    count: messages.len(),
                    last_message_at,
                };
                if !same_target(target) {
                    return Ok(changed());
                }
                let Some((at, text)) = transcript::latest_prompt(&messages) else {
                    return Ok(LatestEdit::Unavailable {
                        reason: "No message to edit yet.".into(),
                    });
                };
                if !request.confirmed && at + 1 < messages.len() {
                    return Ok(LatestEdit::Confirm {
                        target,
                        reason: "The latest message already has a saved response.".into(),
                    });
                }
                self.memory_history.forget(std::slice::from_ref(id))?;
                self.sessions.rewind(id, at)?;
                if let Some(team) = self.crew.find(id) {
                    team.artifacts.clear();
                }
                if let Some(thread) = threads.get_mut(id) {
                    thread.context = None;
                    thread.ended = None;
                }
                self.wakes.forget(id);
                // No saved answer is new after reopening its prompt.
                let _ = self.sessions.mark(id, |mark| mark.unseen = false);
                self.publish(&threads);
                return Ok(LatestEdit::Draft { text });
            }
        };
        done.await.context("answer ended without discarding it")??;
        Ok(LatestEdit::Draft { text })
    }

    /// Puts thread `id` in plan mode or takes it out, telling the run
    /// answering in it, if any.
    pub fn set_plan(&self, id: &SessionId, on: bool) {
        let mut threads = self.lock();
        let thread = self.thread(&mut threads, id);
        thread.notes.set_planning(on);
        if let Some(run) = &thread.run {
            run.emit(Event::Plan { on });
        }
    }

    /// Returns the canonical task list without joining a run or loading its transcript.
    pub(crate) fn tasks(&self, id: &SessionId) -> Result<Option<Vec<crate::notes::Todo>>> {
        let threads = self.lock();
        if self.sessions.is_trashed(id)? {
            return Ok(None);
        }
        if let Some(thread) = threads.get(id)
            && thread.run.is_some()
        {
            return Ok(Some(thread.notes.todos()));
        }
        if self.sessions.modified_at(id).is_none() {
            return Ok(None);
        }
        if let Some(thread) = threads.get(id) {
            return Ok(Some(thread.notes.todos()));
        }
        Ok(Some(Notes::saved_todos(&self.notes_file(id))?))
    }

    /// Where the notes of thread `id` are saved.
    fn notes_file(&self, id: &SessionId) -> PathBuf {
        self.sessions
            .dir()
            .join("notes")
            .join(format!("{}.json", id.as_str()))
    }

    /// Thread `id` as kept here, kept from now on if it was not.
    fn thread<'a>(
        &self,
        threads: &'a mut HashMap<SessionId, Thread>,
        id: &SessionId,
    ) -> &'a mut Thread {
        threads.entry(id.clone()).or_insert_with(|| {
            let permissions = Arc::new(self.conf().permissions.fork());
            Thread {
                seen: Seen::default(),
                notes: Arc::new(Notes::load(Some(self.notes_file(id)), permissions.clone())),
                permissions,
                instructions: None,
                context: None,
                run: None,
                before_run_message_at: None,
                ended: None,
                last: None,
                attended: false,
                no_alert: false,
            }
        })
    }

    /// Where the thread's Markdown is kept up to date, once it has any.
    pub fn markdown(&self, id: &SessionId) -> Option<std::path::PathBuf> {
        self.sessions.markdown(id)
    }

    /// Removes the thread, unless it is answering.
    pub fn delete(&self, id: &SessionId) -> Result<(), ThreadError> {
        let mut threads = self.lock();
        if self.sessions.is_trashed(id).map_err(ThreadError::Other)? {
            return Err(ThreadError::Other(anyhow::anyhow!(
                "this conversation is in trash"
            )));
        }
        if threads.get(id).is_some_and(|thread| thread.run.is_some()) || self.has_outbox_items(id) {
            return Err(ThreadError::Busy);
        }
        self.memory_history
            .forget(std::slice::from_ref(id))
            .map_err(ThreadError::Other)?;
        threads.remove(id);
        if let Some(checkpoints) = &self.conf().checkpoints {
            checkpoints.forget(id);
        }
        _ = std::fs::remove_file(self.notes_file(id));
        self.wakes.forget(id);
        self.crew
            .forget(id)
            .map_err(|error| ThreadError::Other(error.into()))?;
        self.sessions.delete(id).map_err(ThreadError::Other)?;
        self.publish(&threads);
        Ok(())
    }

    /// The thread as saved and its run's events; a client on `machine`
    /// that runs tool calls follows the run while it holds them.
    pub fn open(&self, id: &SessionId, machine: Option<String>) -> Result<Opened> {
        self.open_thread(id, Some(machine))
    }

    /// Reads saved history without joining the active run.
    pub fn open_history(&self, id: &SessionId) -> Result<Opened> {
        self.open_thread(id, None)
    }

    fn open_thread(&self, id: &SessionId, follow: Option<Option<String>>) -> Result<Opened> {
        let mut threads = self.lock();
        anyhow::ensure!(
            !self.sessions.is_trashed(id)?,
            "this conversation is in trash"
        );
        let thread = self.thread(&mut threads, id);
        let run = thread.run.clone();
        let plan = thread.notes.planning();
        let goal = thread.notes.goal();
        let (mut messages, last_message_at) = match &run {
            Some(_) => (self.sessions.messages(id)?, thread.before_run_message_at),
            None => self.sessions.timed_messages(id)?,
        };
        if let Some(run) = &run {
            // The run may have saved already, but its events tell of it until it ends.
            messages.truncate(run.history());
        }
        Ok(Opened {
            snapshot: Snapshot {
                messages,
                running: run.as_ref().map(|run| run.running()),
                plan,
                goal,
                origin: self
                    .sessions
                    .marks()
                    .unwrap_or_default()
                    .get(id)
                    .map_or(ThreadOrigin::Unknown, |mark| mark.origin),
                last_message_at,
            },
            events: run
                .zip(follow)
                .map(|(run, machine)| run.events(machine, 0).boxed()),
        })
    }

    /// The events of run `run` of thread `id` after its first `after`, for
    /// a client that lost its stream of them; `None` once the run is gone.
    pub fn follow(
        &self,
        id: &SessionId,
        run: RunId,
        after: usize,
        machine: Option<String>,
    ) -> Option<Events> {
        let threads = self.lock();
        let thread = threads.get(id)?;
        let ended = thread.ended.as_ref().map(|ended| &ended.run);
        let found = thread
            .run
            .iter()
            .chain(ended)
            .find(|found| found.id() == run)?;
        Some(found.events(machine, after).boxed())
    }

    /// Starts `request` in thread `id`, returning the run's events, which a
    /// client on `machine` that runs tool calls follows the run by. A
    /// thread's first answer here first recalls what it should know.
    pub async fn start(
        self: &Arc<Self>,
        id: SessionId,
        request: RunRequest,
        machine: Option<String>,
    ) -> Result<Events, ThreadError> {
        self.start_as(id, request, machine, ThreadOrigin::User)
            .await
    }

    /// `origin` is only used for a new thread, not for follow-up messages.
    pub async fn start_as(
        self: &Arc<Self>,
        id: SessionId,
        request: RunRequest,
        machine: Option<String>,
        origin: ThreadOrigin,
    ) -> Result<Events, ThreadError> {
        self.start_with_claim(id, request, machine, origin, None, None)
            .await
    }

    async fn start_with_claim(
        self: &Arc<Self>,
        id: SessionId,
        request: RunRequest,
        machine: Option<String>,
        origin: ThreadOrigin,
        claimed: Option<&str>,
        expected_wake: Option<&Arc<Wake>>,
    ) -> Result<Events, ThreadError> {
        let directory = if matches!(self.hosting, Hosting::Background) {
            request
                .client
                .as_ref()
                .and_then(|client| client.machine.cwd.as_deref())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        } else {
            None
        };
        agent::in_directory(
            directory,
            self.start_scoped(id, request, machine, origin, claimed, expected_wake),
        )
        .await
    }

    async fn start_scoped(
        self: &Arc<Self>,
        id: SessionId,
        mut request: RunRequest,
        machine: Option<String>,
        origin: ThreadOrigin,
        claimed: Option<&str>,
        expected_wake: Option<&Arc<Wake>>,
    ) -> Result<Events, ThreadError> {
        let submission = Submission::from_request(
            &request,
            machine.as_deref(),
            matches!(self.hosting, Hosting::Local).then_some(self.name.as_str()),
            expected_wake.is_some(),
        );
        // A client on this machine lends tools the host has already.
        if let Some(client) = &mut request.client
            && client
                .lent
                .as_ref()
                .is_some_and(|lent| lent.machine == self.name)
        {
            client.lent = None;
        }
        // The MCP servers have had the time the user took to type; those
        // still connecting miss this answer, rather than hold it up long.
        self.reload();
        let conf = self.conf();
        conf.toolbox.settled(crate::toolbox::PATIENCE).await;
        let model =
            Model::connect(&request.options.model, &conf.providers).map_err(ThreadError::Other)?;
        let compactor = Compactor::new(&conf.compaction, &model, &conf.providers)
            .map_err(ThreadError::Other)?;
        let mut threads = self.lock();
        if self.sessions.is_trashed(&id).map_err(ThreadError::Other)? {
            return Err(ThreadError::Other(anyhow::anyhow!(
                "this conversation is in trash"
            )));
        }
        let thread = self.thread(&mut threads, &id);
        let compactor = compactor.keeping(thread.notes.clone());
        if thread.run.is_some() {
            return Err(ThreadError::Busy);
        }
        if self.closing.load(Ordering::Acquire) || self.draining.load(Ordering::Acquire) {
            return Err(ThreadError::Other(anyhow::anyhow!("hey is draining")));
        }
        if !self.outbox_allows_start(&id, claimed) {
            return Err(ThreadError::Busy);
        }
        // A resumed thread can now be running in another workspace, and
        // instructions can have changed even in the same one.
        thread.instructions = conf
            .instructions
            .enabled
            .then(|| Instructions::find(&agent::working_directory(), conf.instructions.max_bytes));
        let basis = self.sessions.basis(&id).map_err(ThreadError::Other)?;
        let last_message_at = basis.last_message_at;
        // A saved thread without a starter predates this metadata. Even if
        // it was rewound to zero messages, a later sender is not its starter.
        if request.task == Task::Answer
            && origin != ThreadOrigin::Unknown
            && basis.messages.is_empty()
            && self.sessions.find(id.as_str()).is_none()
        {
            self.sessions
                .record_origin(&id, origin)
                .map_err(ThreadError::Other)?;
        }
        // A stale reconnect request must not run after a newer wake or a
        // manually started reply. Admission is the first point that consumes it.
        if !self.wakes.admit(&id, expected_wake) {
            return Err(ThreadError::Other(anyhow::anyhow!(
                "this continuation was superseded"
            )));
        }
        // Only clients that keep the goal themselves send one.
        if let Some(goal) = tidy_goal(request.goal.take()) {
            thread.notes.set_goal(Some(goal));
        }
        // Whether a tool call waits shows in the activity, as it changes.
        let host = Arc::downgrade(self);
        let asked = id.clone();
        let asking = move || {
            if let Some(host) = host.upgrade() {
                let mut threads = host.lock();
                if let Some(thread) = threads.get_mut(&asked) {
                    thread.attended = host.attention.any(Instant::now());
                }
                host.publish(&threads);
            }
        };
        let no_alert = request.no_alert;
        let shown = match request.task {
            Task::Answer => request.prompt.clone(),
            Task::Compact => format!("/compact {}", request.prompt).trim_end().to_owned(),
        };
        let run = Arc::new(
            Run::new(
                shown,
                request.options.model.clone(),
                basis.messages.len(),
                asking,
            )
            .with_task(request.task)
            .with_goal(thread.notes.goal())
            .with_outbox_claim(claimed.and_then(|key| self.outbox_claim(&id, key)))
            .with_outbox(outbox::RunSteers {
                store: self.outbox.clone(),
                thread: id.clone(),
            }),
        );
        if let Some(failure) = self.take_memory_failure() {
            run.emit(Event::Notice { text: failure });
        }
        let events = run.events(machine, 0).boxed();
        tracing::info!(thread = id.as_str(), run = ?run.id(), model = %request.options.model, task = ?request.task, "run started");
        let work = match request.task {
            Task::Answer => {
                let history = basis.messages.len();
                let live = compaction::Live::new(
                    compactor.hooked(self.scope(&id)),
                    run.clone(),
                    history,
                    basis.from,
                    basis.state,
                    thread.context,
                );
                let current = self.current_project(&request);
                let memory_scope = conf.memory.as_ref().map(|_| memory::Scope {
                    task: id.clone(),
                    project: current.as_ref().and_then(|project| project.memory.clone()),
                });
                let answering = Answering {
                    model,
                    request,
                    submission,
                    skills: self.skills(),
                    live: Arc::new(live),
                    user_started: origin == ThreadOrigin::User,
                    memory_scope,
                };
                let agent = self.agent(
                    &id,
                    thread,
                    &run,
                    &answering,
                    Arc::downgrade(self),
                    current.as_ref(),
                );
                self.clone()
                    .drive(id, run.clone(), agent, answering)
                    .boxed()
            }
            Task::Compact => {
                run.close_compactions();
                let compactor = compactor.hooked(self.scope(&id));
                self.clone()
                    .drive_compaction(id, run.clone(), compactor, request.prompt)
                    .boxed()
            }
        };
        thread.run = Some(run.clone());
        thread.before_run_message_at = last_message_at;
        thread.last = Some(run.id());
        thread.no_alert = no_alert;
        self.publish(&threads);
        self.tasks
            .spawn(agent::in_directory(agent::run_directory(), work));
        drop(threads);
        Ok(events)
    }

    /// Has the run answering in thread `id` compact before its next model
    /// call, or once it answered; false when the thread is not answering,
    /// or its answer is ending.
    pub fn compact_running(&self, id: &SessionId, focus: &str) -> bool {
        self.run(id).is_some_and(|run| run.compact(focus))
    }

    /// This machine's name, as calls name it.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// This machine and the working directory for the current run.
    pub fn machine(&self) -> Machine {
        let mut machine = self.machine.clone();
        if let Some(dir) = agent::run_directory() {
            machine.cwd = Some(dir.display().to_string());
        }
        machine
    }

    /// How the host is run, in words.
    pub fn hosting_description(&self) -> String {
        match self.hosting {
            Hosting::Local => "in the user's own terminal process".into(),
            Hosting::Background => "in a background worker on the user's machine".into(),
            Hosting::Served { listen } => format!("`hey --serve`, listening on {listen}"),
        }
    }

    /// The remotes the host's config names.
    pub fn remotes(&self) -> Vec<String> {
        self.conf().remotes.clone()
    }

    /// Where conversations are saved.
    pub fn sessions_dir(&self) -> &std::path::Path {
        self.sessions.dir()
    }

    /// The memories file, when memory is on.
    pub fn memories_file(&self) -> Option<PathBuf> {
        self.conf()
            .memory
            .as_ref()
            .map(|memory| memory.file().to_owned())
    }

    /// The model subagents of a conversation with `notes` use: the one the
    /// agent chose for them, else the config's; none when they use their
    /// parent's.
    pub fn subagent_model_for(&self, notes: &Notes) -> Option<String> {
        notes
            .crew()
            .model
            .or_else(|| self.conf().subagent_model.clone())
    }

    /// What conversation `id` held, for the agent to read: as the model reads
    /// it, or with `whole` everything it ever held, compacted parts included.
    pub fn thread_messages(&self, id: &SessionId, whole: bool) -> Result<Vec<Message>> {
        let messages = match whole {
            true => self.sessions.full_messages(id)?,
            false => self.sessions.messages(id)?,
        };
        // What its run in progress has said is not saved yet.
        Ok(match self.run(id) {
            Some(run) => messages.into_iter().take(run.history()).collect(),
            None => messages,
        })
    }

    /// The latest reply saved in conversation `id`.
    pub fn last_reply(&self, id: &SessionId) -> Option<String> {
        transcript::last_reply(&self.sessions.messages(id).ok()?)
    }

    /// Writes conversation `id` as Markdown on this host, for the agent to
    /// read and search, and returns where. With `whole` it holds every
    /// message the conversation ever had and what the tools did.
    pub fn export_markdown(&self, id: &SessionId, whole: bool) -> Result<PathBuf> {
        let messages = self.thread_messages(id, whole)?;
        let started = id
            .started()
            .map(|started| started.format("%Y-%m-%dT%H:%M:%S").to_string());
        let text = match whole {
            true => {
                transcript::detailed_document(id.as_str(), started.as_deref(), &messages, 4_000)
            }
            false => transcript::document(id.as_str(), started.as_deref(), &messages),
        }
        .context("nothing was said in it yet")?;
        let file = self.exports.join(format!(
            "{}{}.md",
            id.as_str(),
            if whole { "-full" } else { "" }
        ));
        crate::fsio::write_atomic(&file, text)
            .with_context(|| format!("cannot write {}", file.display()))?;
        Ok(file)
    }

    /// What each earlier answer in thread `id` changed, newest first, for
    /// `undo_changes`; `current` is the answer in progress, left out.
    pub fn undo_preview(
        &self,
        id: &SessionId,
        current: Option<&Turn>,
    ) -> Result<Vec<Vec<String>>, ThreadError> {
        let conf = self.conf();
        let checkpoints = conf.checkpoints.as_ref().ok_or_else(checkpoints_off)?;
        Ok(checkpoints.preview(id, current))
    }

    /// Puts back the files of the newest earlier answer in thread `id` that
    /// changed any, leaving the answer in progress, `current`, alone.
    pub fn undo_before(
        &self,
        id: &SessionId,
        current: Option<&Turn>,
    ) -> Result<Option<Undone>, ThreadError> {
        let conf = self.conf();
        let checkpoints = conf.checkpoints.as_ref().ok_or_else(checkpoints_off)?;
        checkpoints
            .undo_except(id, current)
            .map_err(ThreadError::Other)
    }

    /// Puts the files the latest answer in thread `id` that changed any
    /// back as they were before it; `None` when none is left to undo. The
    /// conversation stays as it is.
    pub fn undo(&self, id: &SessionId) -> Result<Option<Undone>, ThreadError> {
        let threads = self.lock();
        if threads.get(id).is_some_and(|thread| thread.run.is_some()) {
            return Err(ThreadError::Busy);
        }
        let conf = self.conf();
        let checkpoints = conf.checkpoints.as_ref().ok_or_else(|| {
            ThreadError::Other(anyhow::anyhow!(
                "checkpoints are off in the host's config (`checkpoints.enabled`)"
            ))
        })?;
        let undone = checkpoints.undo(id).map_err(ThreadError::Other)?;
        drop(threads);
        Ok(undone)
    }

    /// False when the approval is not waiting.
    pub fn answer(&self, id: &SessionId, approval: ApprovalId, decision: Decision) -> bool {
        self.run(id)
            .is_some_and(|run| run.answer(approval, decision))
    }

    /// Approval IDs are local to a run. Hold the same run across the check
    /// and decision so a late client cannot answer a replacement run.
    pub fn answer_run(
        &self,
        id: &SessionId,
        run: RunId,
        approval: ApprovalId,
        decision: Decision,
    ) -> bool {
        self.run(id)
            .is_some_and(|active| active.answer_for(run, approval, decision))
    }

    /// False when the thread is not answering.
    pub fn stop(&self, id: &SessionId) -> bool {
        let threads = self.lock();
        let Some(run) = threads.get(id).and_then(|thread| thread.run.as_ref()) else {
            return false;
        };
        if let Err(error) = self.pause_pending_follow_ups(id) {
            tracing::error!(%error, "could not pause queued replies; run not stopped");
            return false;
        }
        run.stop();
        true
    }

    /// Pauses the answer in progress in thread `id`, or resumes it; false when
    /// there is none to, or it is so already.
    pub fn pause(&self, id: &SessionId, paused: bool) -> bool {
        self.run(id).is_some_and(|run| match paused {
            true => run.pause(),
            false => run.resume(),
        })
    }

    /// Sets or clears the goal of thread `id`, for the answer in progress, if
    /// any, and those after it, telling every client.
    pub fn set_goal(&self, id: &SessionId, goal: Option<String>) {
        let goal = tidy_goal(goal);
        let mut threads = self.lock();
        let thread = self.thread(&mut threads, id);
        thread.notes.set_goal(goal.clone());
        if let Some(run) = &thread.run {
            run.set_goal(goal.clone());
            run.emit(Event::Client {
                action: ClientAction::SetGoal { goal },
            });
        }
        self.publish(&threads);
    }

    /// Has the model answering in thread `id` handed `steer` as soon as it
    /// can; false when the thread is not answering, or its answer is ending.
    pub async fn steer(&self, id: &SessionId, steer: Steer) -> bool {
        let Some(run) = self.run(id) else {
            return false;
        };
        let steering = self.steering(steer, &run).await;
        run.steer(steering)
    }

    /// Takes back the message `prompt` steering thread `id`; false when the
    /// model was already handed it, or the thread is not answering.
    pub fn unsteer(&self, id: &SessionId, prompt: &str) -> bool {
        self.run(id).is_some_and(|run| run.unsteer(prompt))
    }

    /// Takes up call `call` for `follower`; false when another client took
    /// it first, or it is no longer waited for.
    pub fn claim(&self, id: &SessionId, call: CallId, follower: FollowerId) -> bool {
        self.run(id).is_some_and(|run| run.claim(call, follower))
    }

    /// Shows `event` of a client's call as part of the run, under the
    /// subagent making it; false when the call is no longer waited for.
    pub fn sync(&self) -> &crate::sync::Store {
        &self.sync
    }

    pub fn call_event(&self, id: &SessionId, call: CallId, event: Event) -> bool {
        let Some(run) = self.run(id) else {
            return false;
        };
        let Some(claimed) = run.claimed(call) else {
            return false;
        };
        run.emit(match claimed.agent {
            Some(agent) => Event::Agent {
                agent,
                step: Box::new(event),
            },
            None => event,
        });
        true
    }

    /// Asks the run's clients `ask` for a client's call; `None` when the
    /// call is no longer waited for.
    pub async fn call_ask(&self, id: &SessionId, call: CallId, ask: Ask) -> Option<Decision> {
        let run = self.run(id)?;
        run.claimed(call)?;
        Some(run.ask(ask).await)
    }

    /// Ends a client's call; false when it was not waited for.
    pub fn finish(&self, id: &SessionId, call: CallId, result: CallResult) -> bool {
        self.run(id).is_some_and(|run| run.finish(call, result))
    }

    pub fn tools(&self, id: &SessionId) -> Tools {
        let permissions = match self.lock().get(id) {
            Some(thread) => thread.permissions.snapshot(),
            None => self.conf().permissions.snapshot(),
        };
        Tools {
            permissions,
            servers: self.conf().toolbox.servers(),
        }
    }

    /// Every memory, oldest first.
    pub fn memories(&self) -> Result<Vec<String>> {
        self.memory()?.all()
    }

    /// The skills the agent has now, found from where it works.
    pub fn skills(&self) -> Found {
        skills::find(&agent::working_directory())
    }

    /// The kinds of subagent the agent may start, found from where it works.
    pub fn agents(&self) -> Kinds {
        subagents::kinds(&agent::working_directory())
    }

    /// The subagents thread `id` started since the host did.
    pub fn subagents(&self, id: &SessionId) -> Vec<AgentInfo> {
        self.team(id).map(|team| team.roster()).unwrap_or_default()
    }

    /// What subagent `agent` of thread `id` said, and the task it works on.
    pub fn subagent(&self, id: &SessionId, agent: &AgentId) -> Option<AgentSnapshot> {
        self.team(id)?.snapshot(agent)
    }

    fn team(&self, id: &SessionId) -> Option<Arc<subagents::Team>> {
        self.crew.find(id)
    }

    /// The prompts the host's MCP servers offer.
    pub fn prompts(&self) -> Vec<crate::mcp::Prompt> {
        self.conf().toolbox.prompts()
    }

    pub fn project_sync(&self) -> crate::project_sync::Server<'_> {
        crate::project_sync::Server {
            projects: &self.projects,
            machine: self.name(),
        }
    }

    /// Register the actual repository on this machine, without adopting a copy.
    pub fn local_project(&self, dir: &std::path::Path) -> Option<String> {
        if !dir.is_absolute() {
            return None;
        }
        let info = crate::projects::detect(dir)?;
        self.projects
            .observe(&self.name, &info)
            .inspect_err(|error| tracing::warn!(%error, "cannot register local project"))
            .ok()
    }

    /// Every project the host knows, by name.
    pub fn projects(&self) -> std::collections::BTreeMap<String, crate::projects::Project> {
        self.projects.all()
    }

    /// False when there is no project `name`.
    pub fn change_project(&self, name: &str, change: &crate::projects::Change) -> Result<bool> {
        self.projects
            .update(name, |project| project.apply(change.clone()))
    }

    /// False when there is no project `name`.
    pub fn remove_project(&self, name: &str) -> Result<bool> {
        self.projects.remove(name)
    }

    /// False when `memory` was not saved.
    pub fn forget(&self, memory: &str) -> Result<bool> {
        self.memory()?.forget(memory)
    }

    /// False when it is already saved.
    pub fn remember(&self, memory: &str) -> Result<bool> {
        self.memory()?.remember(memory)
    }

    pub fn revise(&self, revision: &Revision) -> Result<()> {
        self.memory()?.revise(&revision.old, &revision.new)
    }

    /// Stops every run, so what each said so far is saved to its thread,
    /// and waits for that, for as long as `within`. A host about to go down
    /// does this first, or the turn in progress is lost with the process.
    pub async fn wind_down(&self, within: Duration) {
        self.closing.store(true, Ordering::SeqCst);
        let runs: Vec<_> = self
            .lock()
            .values()
            .filter_map(|thread| thread.run.clone())
            .collect();
        if !runs.is_empty() {
            tracing::info!(runs = runs.len(), "stopping runs to save what they said");
        }
        runs.iter().for_each(|run| run.stop());
        self.tasks.close();
        if tokio::time::timeout(within, self.tasks.wait())
            .await
            .is_err()
        {
            tracing::warn!("runs did not finish saving in time");
        }
    }

    /// Waits for runs to finish learning, which a host in a process that is
    /// about to exit must, and reports a failure no run reported. Starts no
    /// more runs.
    pub async fn settle(&self) {
        self.drain_status(Some(true));
        self.tasks.close();
        if !self.tasks.is_empty() {
            render::notice("remembering…");
        }
        self.tasks.wait().await;
        if let Some(failure) = self.take_memory_failure() {
            render::notice(&failure);
        }
    }

    fn current_project(&self, request: &RunRequest) -> Option<CurrentProject> {
        let remote = request
            .client
            .as_ref()
            .and_then(|client| Some((&client.lent.as_ref()?.machine, client.project.as_ref()?)));
        let local;
        let (machine, info) = if let Some(remote) = remote {
            remote
        } else if !matches!(self.hosting, Hosting::Served { .. }) {
            local = crate::projects::detect(&agent::working_directory())?;
            (&self.name, &local)
        } else {
            return None;
        };
        let name = self
            .projects
            .observe(machine, info)
            .inspect_err(|error| tracing::warn!(%error, "cannot register project"))
            .ok()?;
        Some(CurrentProject {
            name,
            machine: machine.clone(),
            memory: memory::ProjectScope::from_workspace(machine, info),
        })
    }

    fn agent(
        &self,
        id: &SessionId,
        thread: &Thread,
        run: &Arc<Run>,
        answering: &Answering,
        this: std::sync::Weak<Host>,
        current: Option<&CurrentProject>,
    ) -> Agent {
        let Answering {
            model,
            request,
            submission,
            skills,
            live: compaction,
            ..
        } = answering;
        let live = Live::new({
            let run = run.clone();
            move |text| {
                run.emit(Event::Output {
                    text: text.to_owned(),
                })
            }
        });
        let conf = self.conf();
        let system_prompt = request
            .options
            .system_prompt
            .as_deref()
            .unwrap_or(&conf.system_prompt);
        let spill = agent::spill_dir();
        let local = matches!(self.hosting, Hosting::Background);
        let machine = self.machine();
        let setting = Setting {
            hosting: self.hosting,
            host: &machine,
            client: request.client.as_ref().filter(|_| !local),
            submission,
            model: &request.options.model,
            started: id.started(),
            thread: id,
            sessions: self.sessions.dir(),
            shared: &conf.shared,
            synced: self.sync.dir(),
            memories: conf.memory.as_ref().map(|memory| memory.file()),
            skills: &skills.roots,
            spill: spill.as_deref(),
        };
        let kit = Kit {
            toolbox: conf.toolbox.clone(),
            host: self.name.clone(),
            lent: request
                .client
                .as_ref()
                .and_then(|client| client.lent.clone()),
            client_skills: request
                .client
                .as_ref()
                .map(|client| client.skills.clone())
                .unwrap_or_default(),
            run: run.clone(),
            projects: self.projects.clone(),
            directory: agent::run_directory(),
            turn: self.turn(id),
        };
        let kit_turn = kit.turn.clone();
        let permissions = current
            .and_then(|current| Some((&current.name, self.projects.get(&current.name)?)))
            .map_or_else(
                || thread.permissions.clone(),
                |(name, project)| Arc::new(thread.permissions.for_project(name, project.tools)),
            );
        let (mut tools, routes, local_mcp) =
            kit.tools(skills, &thread.seen, Some(live), None, permissions.clone());
        let notes = &thread.notes;
        use crate::toolbox::dynamic;
        let context = Arc::new(control::Context {
            host: this,
            run: run.clone(),
            thread: id.clone(),
            notes: notes.clone(),
            options: request.options.clone(),
            surface: request.surface,
            client: request.client.clone(),
            turn: kit_turn,
        });
        tools.extend([
            dynamic(compaction::Compact { run: run.clone() }),
            dynamic(tools::Todos {
                notes: notes.clone(),
            }),
            dynamic(tools::AskUser { run: run.clone() }),
            dynamic(tools::ExitPlan {
                run: run.clone(),
                notes: notes.clone(),
            }),
            dynamic(control::Threads {
                ctx: context.clone(),
            }),
            dynamic(control::ThreadMessage {
                ctx: context.clone(),
            }),
            dynamic(control::Undo {
                ctx: context.clone(),
            }),
            dynamic(control::Terminal {
                ctx: context.clone(),
            }),
            dynamic(control::EnterPlan {
                ctx: context.clone(),
            }),
            dynamic(control::Goal {
                ctx: context.clone(),
            }),
            dynamic(control::Settings {
                ctx: context.clone(),
            }),
            dynamic(control::Catalog {
                ctx: context.clone(),
            }),
            dynamic(control::Connections {
                run: run.clone(),
                submission: submission.clone(),
                routes: routes.clone(),
            }),
            dynamic(control::Subagents {
                ctx: context.clone(),
            }),
            dynamic(control::Init { ctx: context }),
            dynamic(crate::projects_tool::ProjectTool {
                projects: self.projects.clone(),
                run: run.clone(),
                host: self.name.clone(),
                client: request
                    .client
                    .as_ref()
                    .and_then(|client| client.lent.as_ref())
                    .map(|lent| lent.machine.clone()),
                client_project: request
                    .client
                    .as_ref()
                    .and_then(|client| client.project.clone()),
                current: current.map(|project| project.name.clone()),
            }),
        ]);
        if let Some(client) = request
            .client
            .as_ref()
            .filter(|client| client.lent.is_some())
        {
            tools.push(dynamic(wake::Resume {
                wakes: self.wakes.clone(),
                thread: id.clone(),
                run: run.clone(),
                client: client.clone(),
                machine: client
                    .lent
                    .as_ref()
                    .map(|lent| lent.machine.clone())
                    .unwrap_or_default(),
                options: request.options.clone(),
                surface: request.surface,
            }));
        }
        let artifacts = self.crew.team(id).artifacts.clone();
        tools.push(dynamic(crate::media::Compare(
            artifacts.clone(),
            crate::media::vision(model),
        )));
        tools.push(dynamic(crate::pdf_media::InspectPdf(
            artifacts.clone(),
            crate::media::vision(model),
        )));
        let workspace = current.and_then(|project| {
            self.projects
                .note(&project.name, &self.name, &project.machine)
        });
        if conf.subagents {
            let spawn = self.spawn(
                id,
                thread,
                request,
                kit,
                permissions.clone(),
                workspace.clone(),
            );
            tools.push(dynamic(subagents::Join(spawn.team.clone())));
            tools.push(dynamic(subagents::Resume(spawn.clone())));
            tools.push(dynamic(spawn));
        }
        if let (Some(memory), Some(scope)) = (&conf.memory, &answering.memory_scope) {
            tools.push(dynamic(memory::Recall {
                memory: memory.clone(),
                history: self.memory_history.clone(),
                scope: scope.clone(),
            }));
        }
        let routed_skills = routes.routable(skills::TOOL);
        let routed_read = routes.routable("read");
        let tools = crate::stock::prepare(tools, local_mcp, permissions.clone(), routes.clone());
        let hooks = ToolHooks::new(self.scope(id), run.clone());
        let mut context = crate::request_context::Workspace::new(setting.workspace());
        context.add("project", workspace);
        context.add(
            "project_instructions",
            thread
                .instructions
                .as_ref()
                .and_then(Instructions::preamble),
        );
        let mut turn = setting.turn();
        if let Some(catalog) = skills.catalog(&request.prompt) {
            turn.push('\n');
            turn.push_str(&catalog);
        }
        if let Some(ClientInfo {
            skills: client_skills,
            lent: Some(lent),
            ..
        }) = request.client.as_ref()
        {
            context.add(
                "client_mcp",
                lent.deferred
                    .as_ref()
                    .map(|deferred| crate::mcp::deferred::client_preamble(&lent.machine, deferred)),
            );
            if (routed_skills || routed_read)
                && let Some(catalog) = skills::client_catalog(
                    &lent.machine,
                    client_skills,
                    &request.prompt,
                    routed_skills,
                )
            {
                turn.push('\n');
                turn.push_str(&catalog);
            }
        }
        context.add("host_mcp", conf.toolbox.preamble());
        let policy = crate::request_context::policy(system_prompt);
        let preamble_tokens = context.estimated_tokens(&policy);
        let results = ResultLimit::new(conf.result_bytes, agent::spill());
        let mut builder =
            agent::builder(model, tools, routes, permissions, run.clone(), Some(hooks))
                .name("hey")
                .preamble(&policy)
                .add_hook(
                    crate::request_context::Present::new(model, context, turn, notes.clone())
                        .with_compaction(compaction.clone()),
                )
                .default_max_turns(conf.max_turns)
                .memory(self.sessions.store())
                .tool(results.reader())
                .add_hook(results)
                .add_hook(artifacts)
                .add_hook(run.record().clone())
                .add_hook(Delivery(run.clone()))
                .add_hook(compaction::Hook(compaction.clone(), preamble_tokens))
                .add_hook(crate::budget::Budget::new(
                    conf.max_turns,
                    Some(run.clone()),
                ))
                .add_hook(crate::recovery::Recovery);
        // Anthropic refuses a request without `max_tokens`, and the catalog
        // does not know every model's, so fall back to a safe amount.
        let max_tokens = conf.max_tokens.or_else(|| {
            model
                .reference()
                .starts_with("anthropic/")
                .then_some(32_000)
        });
        if let Some(max_tokens) = max_tokens {
            builder = builder.max_tokens(max_tokens);
        }
        builder.build()
    }

    /// A new answer's checkpoint in thread `id`, when checkpoints are on.
    fn turn(&self, id: &SessionId) -> Option<Arc<Turn>> {
        self.conf()
            .checkpoints
            .as_ref()
            .map(|checkpoints| checkpoints.turn_in(id, agent::run_directory()))
    }

    /// The tool that starts subagents with the run's tools, sharing the
    /// active workspace's permissions, on the configured model or the run's.
    fn spawn(
        &self,
        id: &SessionId,
        thread: &Thread,
        request: &RunRequest,
        kit: Kit,
        permissions: Arc<Permissions>,
        workspace: Option<String>,
    ) -> Spawn {
        Spawn {
            crew: self.crew.clone(),
            team: self.crew.team(id),
            kit,
            permissions,
            workspace,
            model: self
                .conf()
                .subagent_model
                .clone()
                .unwrap_or_else(|| request.options.model.clone()),
            thinking: request.options.thinking,
            notes: Some(thread.notes.clone()),
            kinds: subagents::kinds(&agent::working_directory()),
            hooks: Some(self.scope(id)),
            instructions: thread
                .instructions
                .as_ref()
                .and_then(Instructions::preamble),
        }
    }

    /// The config's hooks, run for thread `id`.
    fn scope(&self, id: &SessionId) -> Scope {
        Scope {
            hooks: self.conf().hooks.clone(),
            conversation: id.as_str().to_owned(),
            directory: agent::run_directory(),
        }
    }

    /// Answers into `run` until it ends or is stopped, then learns from an
    /// answer once its clients are let go. The agent saves the thread as
    /// each of its streams ends; what a run that did not answer said, and
    /// the summary it compacted to, are saved here.
    async fn drive(
        self: Arc<Self>,
        id: SessionId,
        run: Arc<Run>,
        agent: Agent,
        answering: Answering,
    ) {
        let Answering {
            model,
            request,
            skills,
            live,
            user_started,
            memory_scope,
            ..
        } = answering;
        let restart = request
            .client
            .clone()
            .map(|client| Wake::restart(request.options.clone(), client, request.surface));
        let conversing = async {
            let ending = self
                .converse(&id, &run, &agent, &model, request, &skills)
                .await;
            run.unpaused().await;
            ending
        };
        let ending = until_stopped(&run, conversing)
            .await
            .unwrap_or(Ending::Interrupted);
        run.close_pause();
        run.close_subagents().await;
        run.close_steers();
        if !run.seal_edit() {
            self.end(&id, &run, Ending::Interrupted, None);
            return;
        }
        self.keep(&id, &run, &ending);
        // A restart cut the run off: the next host starts it again.
        if matches!(ending, Ending::Interrupted)
            && self.closing.load(Ordering::SeqCst)
            && let Some(restart) = restart
        {
            self.wakes.set(&id, restart);
        }
        let answered = matches!(ending, Ending::Answered);
        // Index only the original user prompt of a saved answer, before
        // releasing the run so a rewind/delete cannot race this write.
        let memory_scope = memory_scope.filter(|_| answered && user_started);
        if let Some(scope) = &memory_scope
            && let Err(error) = self.memory_history.record(scope, run.id(), run.prompt())
        {
            tracing::warn!(thread = id.as_str(), %error, "cannot index memory history");
            run.emit(Event::Notice {
                text: "Could not index this prompt for memory recall.".into(),
            });
        }
        let mut context = live.context();
        if let Some(applied) = live.applied()
            && !self.save_summary(&id, &run, &applied)
        {
            context = None;
        }
        // Asked as the answer ended, with no model call left to make it.
        if let (Ending::Answered, Some(focus)) = (&ending, run.close_compactions()) {
            context = None;
            if let Some(Err(error)) =
                until_stopped(&run, self.compact_saved(&id, &run, live.compactor(), focus)).await
            {
                tracing::warn!(
                    thread = id.as_str(),
                    error = format!("{error:#}"),
                    "cannot compact"
                );
                run.emit(Event::Notice {
                    text: format!("not compacted: {error:#}"),
                });
            }
        }
        self.end(&id, &run, ending, context);
        if memory_scope.is_some()
            && let Some(note) = memory::personal_note(run.prompt())
            && let Err(error) = self.learn(note, &model).await
        {
            tracing::warn!(
                thread = id.as_str(),
                error = format!("{error:#}"),
                "memory not updated"
            );
            *self.lock_memory_failure() = Some(format!("memory not updated: {error:#}"));
        }
        if answered {
            self.rename(&id, &model).await;
        }
    }

    /// Has a model name the thread from what it holds now, keeping the
    /// name it has unless the topic shifted enough.
    async fn rename(&self, id: &SessionId, model: &Model) {
        let result = async {
            let namer = self
                .conf()
                .compaction
                .model
                .as_ref()
                .map(|reference| Model::connect(reference, &self.conf().providers))
                .transpose()?;
            let messages = self.sessions.messages(id)?;
            let current = self.sessions.names()?.remove(id);
            let naming = naming::name(
                namer.as_ref().unwrap_or(model),
                current.as_deref(),
                &messages,
            );
            let named = tokio::time::timeout(NAMING_TIMEOUT, naming)
                .await
                .context("naming took too long")??;
            match named {
                Some(name) if current.as_deref() != Some(&name) => {
                    self.sessions.set_name(id, &name)?;
                    anyhow::Ok(true)
                }
                _ => Ok(false),
            }
        }
        .await;
        match result {
            Ok(true) => self.publish(&self.lock()),
            Ok(false) => {}
            Err(error) => tracing::warn!(
                thread = id.as_str(),
                error = format!("{error:#}"),
                "thread not named"
            ),
        }
    }

    /// Compacts the thread as saved into `run`, `focus` saying what the
    /// summary should keep above all.
    async fn drive_compaction(
        self: Arc<Self>,
        id: SessionId,
        run: Arc<Run>,
        compactor: Compactor,
        focus: String,
    ) {
        let ending =
            match until_stopped(&run, self.compact_saved(&id, &run, &compactor, focus)).await {
                None => Ending::Interrupted,
                Some(Ok(())) => Ending::Answered,
                Some(Err(error)) => Ending::Failed {
                    error: format!("not compacted: {error:#}"),
                },
            };
        self.end(&id, &run, ending, None);
    }

    /// Replaces the older messages of the thread as saved with a summary,
    /// telling `run`'s clients.
    async fn compact_saved(
        &self,
        id: &SessionId,
        run: &Run,
        compactor: &Compactor,
        focus: String,
    ) -> Result<()> {
        let basis = self.sessions.basis(id)?;
        run.emit(Event::Notice {
            text: "compacting the conversation…".into(),
        });
        let reason = CompactReason::Asked { focus };
        let Some(summary) = compactor
            .summarize(&basis.messages, basis.from, &basis.state, &reason)
            .await?
        else {
            run.emit(Event::Notice {
                text: "nothing to compact yet".into(),
            });
            return Ok(());
        };
        let kept = basis
            .messages
            .get(summary.upto)
            .context("nothing is kept after the summary")?;
        anyhow::ensure!(
            self.sessions
                .summarize(id, summary.upto, kept, &summary.state)?,
            "the conversation changed while it was summarized"
        );
        tracing::info!(thread = id.as_str(), tokens = summary.before, "compacted");
        run.emit(summary.event());
        Ok(())
    }

    /// Saves the summary a run compacted to in place of what it replaced;
    /// false when it could not, as when the run's end saved the thread
    /// other than it was answered.
    fn save_summary(&self, id: &SessionId, run: &Run, applied: &Applied) -> bool {
        let failure = match self
            .sessions
            .summarize(id, applied.at, &applied.kept, &applied.state)
        {
            Ok(true) => return true,
            Ok(false) => "the conversation was saved otherwise".to_owned(),
            Err(error) => format!("{error:#}"),
        };
        tracing::warn!(thread = id.as_str(), failure, "cannot save a summary");
        run.emit(Event::Notice {
            text: format!("the summary is not saved, so it is compacted again when due: {failure}"),
        });
        false
    }

    /// Lets clients know `run` ended with `ending`, and the thread is free.
    fn end(&self, id: &SessionId, run: &Run, ending: Ending, context: Option<u64>) {
        match &ending {
            Ending::Failed { error } => {
                tracing::warn!(thread = id.as_str(), run = ?run.id(), error, "run failed")
            }
            Ending::Answered | Ending::Interrupted => {
                tracing::info!(thread = id.as_str(), run = ?run.id(), ?ending, "run ended")
            }
        }
        // Under the lock, so `open` sees either the run or all it saved,
        // and the thread is marked before any client hears it ended.
        let mut threads = self.lock();
        let discard = run.take_discard().map(|done| {
            let result = self.sessions.rewind(id, run.history());
            if result.is_ok() {
                self.wakes.forget(id);
                if let Some(team) = self.crew.find(id) {
                    team.artifacts.clear();
                }
            }
            (done, result)
        });
        let discarded = discard.as_ref().is_some_and(|(_, result)| result.is_ok());
        let snapshot = self.sessions.timed_messages(id);
        // Decided here rather than by a client saying it showed the end, which
        // comes too late for those that alert of an unseen one.
        let now = Instant::now();
        let attended = self.attention.any(now);
        let unseen = !discarded && !self.attention.on(id, now);
        if let Err(error) = self.sessions.mark(id, |mark| mark.unseen = unseen) {
            tracing::warn!(
                thread = id.as_str(),
                error = format!("{error:#}"),
                "cannot mark as new"
            );
            run.emit(Event::Notice {
                text: format!("not marked as new: {error:#}"),
            });
        }
        let (saved, last_message_at) = snapshot.map_or_else(
            |_| {
                let prior = threads
                    .get(id)
                    .and_then(|thread| thread.before_run_message_at);
                (run.history(), prior)
            },
            |(messages, last_message_at)| (messages.len(), last_message_at),
        );
        let answered = matches!(ending, Ending::Answered) && !discarded;
        self.finish_outbox_run(id, run, discarded);
        if !answered
            && !self.closing.load(Ordering::Acquire)
            && let Err(error) = self.pause_pending_follow_ups(id)
        {
            tracing::error!(%error, "could not pause queued replies after an incomplete turn");
        }
        run.emit(Event::End {
            ending,
            saved,
            last_message_at,
            attended,
        });
        for thread in threads.values_mut() {
            thread.ended.take_if(|ended| ended.at.elapsed() > RESUMABLE);
        }
        if let Some(thread) = threads.get_mut(id) {
            let ended = thread.run.take();
            thread.ended = ended.filter(|_| !discarded).map(|run| Ended {
                run,
                at: Instant::now(),
            });
            thread.context = context;
            thread.attended = attended;
        }
        self.publish(&threads);
        if let Some((done, result)) = discard {
            let _ = done.send(result);
        }
    }

    /// Saves what a run that did not answer said, which the agent leaves
    /// unsaved, unless the thread changed since its latest answer began, as
    /// when the agent saved an answer just as the run was stopped.
    fn keep(&self, id: &SessionId, run: &Run, ending: &Ending) {
        let reason = match ending {
            Ending::Answered => return,
            Ending::Interrupted if self.closing.load(Ordering::SeqCst) => {
                "the host restarted; go on from here"
            }
            Ending::Interrupted => "the user stopped the reply",
            Ending::Failed { error } => error,
        };
        let said = run.record().said(reason);
        if said.is_empty() {
            return;
        }
        let count = said.len();
        match self.sessions.append(id, run.record().held(), said) {
            Ok(true) => tracing::info!(
                thread = id.as_str(),
                messages = count,
                "saved what an unfinished run said"
            ),
            Ok(false) => tracing::info!(
                thread = id.as_str(),
                "an unfinished run's thread changed; saved nothing"
            ),
            Err(error) => {
                tracing::warn!(
                    thread = id.as_str(),
                    error = format!("{error:#}"),
                    "cannot save an unfinished run"
                );
                run.emit(Event::Notice {
                    text: format!("what was said is not saved: {error:#}"),
                });
            }
        }
    }

    /// Answers `request`, then what the user sent meanwhile that the model
    /// was not yet handed, until an answer leaves nothing waiting.
    async fn converse(
        &self,
        id: &SessionId,
        run: &Run,
        agent: &Agent,
        model: &Model,
        request: RunRequest,
        skills: &Found,
    ) -> Ending {
        let RunRequest {
            prompt,
            attachments,
            options,
            ..
        } = request;
        let scope = self.scope(id);
        // These hooks can invoke arbitrary commands before tool admission.
        let has_hooks = (run.history() == 0 && scope.has(HookEvent::SessionStart))
            || scope.has(HookEvent::UserPromptSubmit)
            || scope.has(HookEvent::PreCompact);
        if has_hooks && !run.begin_edit_sensitive_work() {
            return Ending::Interrupted;
        }
        let mut added = Vec::new();
        if run.history() == 0 && scope.has(HookEvent::SessionStart) {
            let verdict = scope
                .fire(HookEvent::SessionStart, None, serde_json::json!({}))
                .await;
            verdict.tell(run);
            added.extend(verdict.context());
        }
        if scope.has(HookEvent::UserPromptSubmit) {
            let fields = serde_json::json!({ "prompt": prompt });
            let verdict = scope.fire(HookEvent::UserPromptSubmit, None, fields).await;
            verdict.tell(run);
            if let Some(reason) = verdict.block {
                return Ending::Failed {
                    error: format!("a hook blocked the message: {reason}"),
                };
            }
            added.extend(verdict.context());
        }
        let mut message = self
            .message(
                &prompt,
                &attachments,
                skills,
                model,
                run,
                self.crew.team(id).artifacts.clone(),
            )
            .await;
        if let Message::User { content } = &mut message {
            if let Some(entry) = run.outbox_claim()
                && let Some(UserContent::Text(text)) = content.first_mut()
            {
                *text = outbox::receipt_text(std::mem::take(&mut text.text), Some(entry));
            }
            content.extend(added.into_iter().map(UserContent::text));
        }
        let team = self.crew.team(id);
        let (mut holds, mut stops, mut rounds) = (0, 0, 0);
        loop {
            let ending = self
                .respond(id, run, agent, message, options.thinking)
                .await;
            let waiting = match ending {
                Ending::Answered => run.last_steers(),
                Ending::Interrupted | Ending::Failed { .. } => Vec::new(),
            };
            if !waiting.is_empty() {
                if !run.begin_edit_sensitive_work() {
                    return Ending::Interrupted;
                }
                run.show_prompt_steers(&waiting);
                message = steer::message(waiting);
                continue;
            }
            if !matches!(ending, Ending::Answered) {
                return ending;
            }
            if let Some(reminder) = team.hold(run, &mut holds) {
                run.reopen_steers();
                message = Message::user(reminder);
                continue;
            }
            let reply = self
                .sessions
                .messages(id)
                .ok()
                .and_then(|messages| transcript::last_reply(&messages))
                .unwrap_or_default();
            let resumed = match self.stop_hooks(&scope, run, &reply, &mut stops).await {
                Some(reason) => Some(reason),
                None => {
                    self.pursue(run, model, run.goal().as_deref(), &reply, &mut rounds)
                        .await
                }
            };
            let Some(resumed) = resumed else {
                return ending;
            };
            // Taken again, as the run takes more messages while it goes on.
            run.reopen_steers();
            message = Message::user(resumed);
        }
    }

    /// Why a `Stop` hook sends the agent back to work after `reply`, at most
    /// [`MAX_STOP_BLOCKS`] times in a row.
    async fn stop_hooks(
        &self,
        scope: &Scope,
        run: &Run,
        reply: &str,
        stops: &mut usize,
    ) -> Option<String> {
        if !scope.has(HookEvent::Stop) || !run.begin_edit_sensitive_work() {
            return None;
        }
        let fields = serde_json::json!({ "last_reply": reply, "stop_hook_active": *stops > 0 });
        let verdict = scope.fire(HookEvent::Stop, None, fields).await;
        verdict.tell(run);
        let reason = verdict.block?;
        if *stops >= MAX_STOP_BLOCKS {
            run.emit(Event::Notice {
                text: format!(
                    "a Stop hook blocked {MAX_STOP_BLOCKS} times in a row; stopping anyway"
                ),
            });
            return None;
        }
        *stops += 1;
        run.emit(Event::Notice {
            text: format!("a Stop hook sent the agent back to work: {reason}"),
        });
        Some(reason)
    }

    /// What the agent is told to go on with when `reply` does not meet
    /// `goal`, as the judge decides, for at most `[goal] max_rounds`.
    async fn pursue(
        &self,
        run: &Run,
        model: &Model,
        goal: Option<&str>,
        reply: &str,
        rounds: &mut usize,
    ) -> Option<String> {
        let goal = goal?;
        let conf = self.conf();
        let reference = conf.goal.model.as_ref().or(conf.compaction.model.as_ref());
        let judge = match reference
            .map(|reference| Model::connect(reference, &conf.providers))
            .transpose()
        {
            Ok(judge) => judge,
            Err(error) => {
                tracing::warn!(error = format!("{error:#}"), "goal not judged");
                run.emit(Event::Notice {
                    text: format!("goal not judged: {error:#}"),
                });
                return None;
            }
        };
        run.emit(Event::Notice {
            text: "judging the goal…".into(),
        });
        let judged = until_stopped(
            run,
            goal::judge(judge.as_ref().unwrap_or(model), goal, reply),
        )
        .await?;
        match judged {
            Ok(judged) if judged.met => {
                run.emit(Event::Notice {
                    text: format!("goal met: {}", judged.reason)
                        .trim_end_matches([' ', ':'])
                        .to_owned(),
                });
                None
            }
            Ok(_) if *rounds >= conf.goal.max_rounds => {
                run.emit(Event::Notice {
                    text: format!(
                        "goal not met after {} rounds; stopping",
                        conf.goal.max_rounds
                    ),
                });
                None
            }
            Ok(judged) => {
                *rounds += 1;
                run.emit(Event::Notice {
                    text: format!(
                        "goal not met ({}/{}): {}",
                        rounds, conf.goal.max_rounds, judged.reason
                    ),
                });
                Some(goal::prompt(goal, &judged.reason))
            }
            Err(error) => {
                tracing::warn!(error = format!("{error:#}"), "goal not judged");
                run.emit(Event::Notice {
                    text: format!("goal not judged: {error:#}"),
                });
                None
            }
        }
    }

    /// Answers `message`, going on from where the answer got to while the
    /// model fails for a reason that may pass, as long as retries are left.
    async fn respond(
        &self,
        id: &SessionId,
        run: &Run,
        agent: &Agent,
        mut message: Message,
        thinking: Option<Thinking>,
    ) -> Ending {
        let mut attempts = Attempts::new(Backoff::MODEL);
        loop {
            let attempted = self
                .attempt(id, run, agent, message.clone(), thinking, &mut attempts)
                .await;
            // An answer that ended while paused still takes messages.
            run.unpaused().await;
            let error = match attempted {
                Ok(()) => return Ending::Answered,
                Err(error) => error,
            };
            let told = crate::log::chain(&error);
            let Some(retry) =
                retry::transient(&error).and_then(|transient| attempts.next(transient.asked))
            else {
                return Ending::Failed { error: told };
            };
            let Some(resumed) = self.resume(id, run, &told, message) else {
                return Ending::Failed { error: told };
            };
            message = resumed;
            tracing::warn!(thread = id.as_str(), run = ?run.id(), error = told, %retry, "model call failed");
            run.emit(Event::Notice {
                text: format!("{told}; {retry}"),
            });
            tokio::time::sleep(retry.delay).await;
        }
    }

    /// One try at answering `message`. The retries made start counting
    /// again once a tool call's result shows the answer got somewhere.
    async fn attempt(
        &self,
        id: &SessionId,
        run: &Run,
        agent: &Agent,
        message: Message,
        thinking: Option<Thinking>,
        attempts: &mut Attempts,
    ) -> Result<(), Box<PromptError>> {
        let runner = agent
            .prompt(message)
            .conversation(id.as_str())
            .tool_concurrency(gate::CONCURRENCY);
        let mut stream: StreamingResult = match thinking {
            Some(thinking) => runner.options(GenerationOptions::default().reasoning(thinking)),
            None => runner,
        }
        .stream();
        let mut steps = run::Steps::default();
        while let Some(item) = stream.next().await {
            let item = item.map_err(Box::new)?;
            if matches!(item, MultiTurnStreamItem::ToolResult { .. }) {
                attempts.reset();
            }
            steps
                .events(item)
                .into_iter()
                .for_each(|event| run.say(event));
        }
        Ok(())
    }

    /// What to answer after the answer to `message` failed for `reason`:
    /// `message` again when nothing past it was said, else a request to go
    /// on, once what was said is saved; `None` when it could not be.
    fn resume(&self, id: &SessionId, run: &Run, reason: &str, message: Message) -> Option<Message> {
        let said = run.record().said(reason);
        if said.len() <= 1 {
            return Some(message);
        }
        let failure = match self.sessions.append(id, run.record().held(), said) {
            Ok(true) => return Some(Message::user(CONTINUE)),
            Ok(false) => "the conversation changed meanwhile".to_owned(),
            Err(error) => format!("{error:#}"),
        };
        tracing::warn!(
            thread = id.as_str(),
            failure,
            "cannot save a failed answer to go on from"
        );
        None
    }

    /// Learns from a note explicitly marked for personal memory. Typed
    /// extraction forces a tool call, which some providers (such as GitHub
    /// Copilot, for some models) reject outright; when the model tried
    /// first fails this way, retries once against this host's default
    /// model, which is expected to support it.
    async fn learn(&self, note: &str, model: &Model) -> Result<()> {
        let conf = self.conf();
        let Some(memory) = &conf.memory else {
            return Ok(());
        };
        let configured = memory
            .model()
            .map(|reference| Model::connect(reference, &conf.providers))
            .transpose()?;
        let primary = configured.as_ref().unwrap_or(model);
        match memory.learn(primary, note).await {
            Ok(()) => Ok(()),
            Err(error) if primary.reference() != conf.defaults.model => {
                tracing::warn!(
                    model = primary.reference(),
                    error = format!("{error:#}"),
                    "memory not updated with this model; falling back to the default model"
                );
                let fallback = Model::connect(&conf.defaults.model, &conf.providers)?;
                memory.learn(&fallback, note).await
            }
            Err(error) => Err(error),
        }
    }

    fn memory(&self) -> Result<Arc<Memory>> {
        self.conf()
            .memory
            .clone()
            .context("memory is off in the host's config (`memory.enabled`)")
    }

    fn take_memory_failure(&self) -> Option<String> {
        self.lock_memory_failure().take()
    }

    fn lock_memory_failure(&self) -> MutexGuard<'_, Option<String>> {
        self.memory_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self, id: &SessionId) -> Option<Arc<Run>> {
        self.lock().get(id).and_then(|thread| thread.run.clone())
    }

    /// Tells clients what `threads` are doing now, if that changed: those
    /// that ran since the host started, and those with something new.
    fn publish(&self, threads: &HashMap<SessionId, Thread>) {
        let marks = self.sessions.marks().unwrap_or_default();
        let default = Mark::default();
        let mark = |id: &SessionId| marks.get(id).unwrap_or(&default);
        let ran = threads.iter().map(|(id, thread)| {
            let activity = Activity {
                run: thread.last,
                status: status(thread.run.as_deref(), mark(id)),
                archived: mark(id).archived,
                goal: thread.notes.goal(),
                attended: thread.attended,
            };
            (id.clone(), activity)
        });
        let marked = marks
            .iter()
            .filter(|(id, mark)| {
                (mark.unseen || mark.archived)
                    && !threads.contains_key(*id)
                    && !self.sessions.is_trashed(id).unwrap_or(false)
            })
            .map(|(id, mark)| {
                let activity = Activity {
                    run: None,
                    status: status(None, mark),
                    archived: mark.archived,
                    goal: None,
                    attended: false,
                };
                (id.clone(), activity)
            });
        let now: Activities = ran.chain(marked).collect();
        let mut happened = Vec::new();
        self.activity.send_if_modified(|activity| {
            let changed = *activity != now;
            if changed && self.pushes_activity() {
                happened.extend(now.iter().filter_map(|(id, next)| {
                    let new = crate::push::Happened::between(activity.get(id), next)?;
                    let no_alert = threads.get(id).is_some_and(|thread| thread.no_alert);
                    new.alerts(no_alert).then(|| (id.clone(), new))
                }));
            }
            *activity = now;
            changed
        });
        if happened.is_empty() {
            return;
        }
        let Some(fcm) = self.fcm() else { return };
        for (id, happened) in happened {
            let fcm = fcm.clone();
            self.tasks.spawn(async move {
                if let Err(error) = fcm.activity(happened, id.as_str()).await {
                    tracing::warn!(
                        thread = id.as_str(),
                        error = format!("{error:#}"),
                        "cannot alert the phone"
                    );
                }
            });
        }
    }

    /// Whether phones hear of what conversations do. Only a served host's can
    /// be opened from a phone, and runs a restart cuts off are no news.
    fn pushes_activity(&self) -> bool {
        matches!(self.hosting, Hosting::Served { .. }) && !self.closing.load(Ordering::Acquire)
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<SessionId, Thread>> {
        self.threads.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// When the config file last changed, if it exists.
fn config_stamp(file: Option<&std::path::Path>) -> Option<SystemTime> {
    std::fs::metadata(file?)
        .and_then(|meta| meta.modified())
        .ok()
}
