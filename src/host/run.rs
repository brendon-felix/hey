/* -------------------------------------------------------------------------- */
/*                                host/run.rs                                 */
/* -------------------------------------------------------------------------- */

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use futures::{Stream, StreamExt, stream};
use rig_agent::agent::MultiTurnStreamItem;
use rig_core::completion::Usage;
use rig_core::message::AssistantContent;
use rig_core::streaming::{Item, PartKind, StreamEvent};
use tokio::sync::{Notify, oneshot, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::record::Record;
use crate::compaction;
use crate::protocol::{
    AgentId, ApprovalId, Ask, Call, CallId, CallResult, Decision, Event, FollowerId, Logged, RunId,
    Running, Task,
};
use crate::steer::{self, Steering, Waiting};

/// A run in progress on a thread. The host owns it, not a client: clients
/// come and go, replaying and following its events, answering its
/// approvals and running its tool calls on their machines, while it
/// carries on.
pub struct Run {
    id: RunId,
    started: Instant,
    started_at: SystemTime,
    prompt: String,
    task: Task,
    /// The model answering, as `vendor/model`.
    model: String,
    /// How many messages the thread held when the run began.
    history: usize,
    /// Messages the user sent meanwhile, for the model to be handed.
    steers: Mutex<Waiting>,
    durable_steers: Option<super::outbox::RunSteers>,
    outbox_claim: Option<(String, String)>,
    /// Compactions asked for the next model call to make.
    compactions: Mutex<compaction::Requests>,
    /// The condition the answer is judged against, which the user's `/goal`
    /// set and the agent may set or clear as it works.
    goal: Mutex<Option<String>>,
    log: watch::Sender<Vec<Event>>,
    approvals: Mutex<HashMap<ApprovalId, oneshot::Sender<Decision>>>,
    calls: Mutex<Calls>,
    next_id: AtomicU64,
    pause: Mutex<Pause>,
    /// Wakes what waits for the run to be resumed, in the order it began to
    /// wait, which keeps tool calls in the order the model made them.
    unpaused: Notify,
    stop: CancellationToken,
    subagent_stop: CancellationToken,
    subagent_tasks: TaskTracker,
    edit: Mutex<Edit>,
    /// What the run said, for when it ends without saving it.
    record: Record,
    /// Called when whether the run waits for a client changes.
    asking_changed: Box<dyn Fn() + Send + Sync>,
    /// How long a call for a machine no client follows waits for one, for a
    /// run the host started as a client was only just connecting.
    patience: std::sync::OnceLock<Duration>,
}

/// Whether the user paused the run, and what the model said since.
#[derive(Default)]
struct Pause {
    paused: bool,
    /// The answer is over, so there is nothing left to pause.
    closed: bool,
    held: Vec<Event>,
}

/// Tool admission and quick discard share a lock: a tool cannot slip in
/// after the host decided that the answer was still safe to discard.
#[derive(Default)]
struct Edit {
    worked: bool,
    sealed: bool,
    discarding: bool,
    discard: Option<oneshot::Sender<anyhow::Result<()>>>,
}

const QUICK_EDIT_WINDOW: Duration = Duration::from_secs(10);

pub enum Discard {
    Accepted(oneshot::Receiver<anyhow::Result<()>>),
    Confirm(&'static str),
    Unavailable,
}

/// The tool calls clients run, and the clients that can: under one lock,
/// so a call is never handed to a client that has just left.
#[derive(Default)]
struct Calls {
    pending: HashMap<CallId, Pending>,
    /// The machine of each client following the run that runs tool calls.
    followers: HashMap<FollowerId, String>,
}

struct Pending {
    machine: String,
    agent: Option<AgentId>,
    /// The client running it; until one takes it up, any on its machine may.
    claimed: Option<FollowerId>,
    done: oneshot::Sender<CallResult>,
}

/// A claimed call: what the client reports of it is shown under the
/// subagent making it, if one does.
pub struct Claimed {
    pub agent: Option<AgentId>,
}

impl Calls {
    fn followed_on(&self, machine: &str) -> bool {
        self.followers.values().any(|follower| follower == machine)
    }
}

impl Run {
    pub fn new(
        prompt: String,
        model: String,
        history: usize,
        asking_changed: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        // Random rather than counted, so a restarted host cannot reuse the
        // id of a run a client has already shown.
        let id = RunId(getrandom::u64().unwrap_or_else(|_| {
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
            now.map_or(0, |since| since.as_nanos() as u64)
        }));
        let stop = CancellationToken::new();
        let subagent_stop = stop.child_token();
        Self {
            id,
            started: Instant::now(),
            started_at: SystemTime::now(),
            prompt,
            task: Task::Answer,
            model,
            history,
            steers: Mutex::default(),
            durable_steers: None,
            outbox_claim: None,
            compactions: Mutex::default(),
            goal: Mutex::default(),
            log: watch::Sender::default(),
            approvals: Mutex::default(),
            calls: Mutex::default(),
            next_id: AtomicU64::new(0),
            pause: Mutex::default(),
            unpaused: Notify::new(),
            stop,
            subagent_stop,
            subagent_tasks: TaskTracker::new(),
            edit: Mutex::default(),
            record: Record::default(),
            asking_changed: Box::new(asking_changed),
            patience: std::sync::OnceLock::new(),
        }
    }

    /// Starts the run working toward `goal`, if there is one.
    pub fn with_goal(self, goal: Option<String>) -> Self {
        *lock(&self.goal) = goal;
        self
    }

    /// The goal the answer is judged against now.
    pub fn goal(&self) -> Option<String> {
        lock(&self.goal).clone()
    }

    /// Works toward `goal` from the next judgement on; none clears it.
    pub fn set_goal(&self, goal: Option<String>) {
        *lock(&self.goal) = goal;
    }

    /// Has calls for a machine no client follows wait up to `patience` for
    /// one before failing.
    pub fn be_patient(&self, patience: Duration) {
        _ = self.patience.set(patience);
    }

    pub fn id(&self) -> RunId {
        self.id
    }

    /// Whether a client on `machine` follows the run, so it can run calls
    /// there, however late it joined.
    pub fn followed_on(&self, machine: &str) -> bool {
        lock(&self.calls).followed_on(machine)
    }

    /// The machines of the clients following the run now, sorted.
    pub fn followed_machines(&self) -> Vec<String> {
        let mut machines: Vec<String> = lock(&self.calls).followers.values().cloned().collect();
        machines.sort();
        machines.dedup();
        machines
    }

    pub fn with_task(mut self, task: Task) -> Self {
        self.task = task;
        self
    }

    pub fn editable(&self) -> bool {
        self.task == Task::Answer && !crate::wake::is_prompt(&self.prompt)
    }

    pub fn running(&self) -> Running {
        Running {
            prompt: self.prompt.clone(),
            queued: self.outbox_claim().map(|(id, _)| id.to_owned()),
        }
    }

    pub fn history(&self) -> usize {
        self.history
    }

    pub fn record(&self) -> &Record {
        &self.record
    }

    pub fn started_at(&self) -> SystemTime {
        self.started_at
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn model(&self) -> &str {
        &self.model
    }

    /// Has the model handed `steering` as soon as it can; false once the run
    /// takes no more.
    pub fn steer(&self, steering: Steering) -> bool {
        lock(&self.steers).push(steering)
    }

    pub(super) fn with_outbox(mut self, outbox: super::outbox::RunSteers) -> Self {
        self.durable_steers = Some(outbox);
        self
    }

    pub(super) fn with_outbox_claim(mut self, claim: Option<(String, String)>) -> Self {
        self.outbox_claim = claim;
        self
    }

    pub(super) fn outbox_claim(&self) -> Option<(&str, &str)> {
        self.outbox_claim
            .as_ref()
            .map(|(id, receipt)| (id.as_str(), receipt.as_str()))
    }

    pub(super) fn queue_steer(
        &self,
        id: String,
        message: crate::steer::Steer,
        mut resolved: Steering,
    ) -> anyhow::Result<bool> {
        let mut waiting = lock(&self.steers);
        if matches!(*waiting, Waiting::Closed) {
            return Ok(false);
        }
        let Some(outbox) = &self.durable_steers else {
            return Ok(false);
        };
        let Some(receipt) = outbox.accept(id.clone(), self.id.0, message)? else {
            return Ok(false);
        };
        resolved.outbox_entry = Some((id, receipt));
        Ok(waiting.push(resolved))
    }

    pub(super) fn withdraw_queued(&self, id: &str) -> anyhow::Result<bool> {
        let mut waiting = lock(&self.steers);
        let Some(outbox) = &self.durable_steers else {
            return Ok(false);
        };
        if !outbox.withdraw(id)? {
            return Ok(false);
        }
        waiting.withdraw_id(id);
        Ok(true)
    }

    fn claim_steers(&self, items: Vec<Steering>) -> Vec<Steering> {
        let Some(outbox) = &self.durable_steers else {
            return items;
        };
        match outbox.claim(self.id.0, &items) {
            Ok(()) => items,
            Err(error) => {
                tracing::error!(%error, "could not claim queued steering");
                items
                    .into_iter()
                    .filter(|item| item.outbox_entry.is_none())
                    .collect()
            }
        }
    }

    /// The next prompt in this run is the handoff when no tool carried it.
    pub(super) fn show_prompt_steers(&self, waiting: &[Steering]) {
        for steering in waiting {
            self.emit(Event::Steered {
                prompt: steering.prompt.clone(),
                queued: steering.outbox_entry.as_ref().map(|(id, _)| id.clone()),
            });
        }
    }

    /// Takes back the message `prompt` before the model is handed it; false
    /// when it already was.
    pub fn unsteer(&self, prompt: &str) -> bool {
        lock(&self.steers).withdraw(prompt)
    }

    /// The messages waiting, for the next tool result to hand over.
    pub fn take_steers(&self) -> Vec<Steering> {
        let mut waiting = lock(&self.steers);
        self.claim_steers(waiting.take())
    }

    /// The messages waiting as an answer ends; none, and the run takes no more.
    pub fn last_steers(&self) -> Vec<Steering> {
        let mut waiting = lock(&self.steers);
        self.claim_steers(waiting.take_last())
    }

    /// Takes messages again, as when the run goes on after it seemed to end.
    pub fn reopen_steers(&self) {
        lock(&self.steers).reopen();
    }

    /// Takes no more messages, dropping those waiting.
    pub fn close_steers(&self) {
        lock(&self.steers).close();
    }

    /// Has the next model call compact first, `focus` saying what the
    /// summary should keep above all; false once the run makes no more.
    pub fn compact(&self, focus: &str) -> bool {
        lock(&self.compactions).push(focus)
    }

    /// The focus of the compaction asked for, if one was.
    pub fn take_compaction(&self) -> Option<String> {
        lock(&self.compactions).take()
    }

    /// Takes no more compactions, returning the one asked and not made.
    pub fn close_compactions(&self) -> Option<String> {
        lock(&self.compactions).close()
    }

    /// Whether the run waits for a client to decide something.
    pub fn asking(&self) -> bool {
        !lock(&self.approvals).is_empty()
    }

    pub fn emit(&self, event: Event) {
        self.log.send_modify(|log| log.push(event));
    }

    /// Emits what the model streams, or holds it while the run is paused. The
    /// stream itself is still read, or its connection could time out.
    pub fn say(&self, event: Event) {
        let mut pause = lock(&self.pause);
        match pause.paused {
            true => pause.held.push(event),
            false => self.emit(event),
        }
    }

    /// Holds back the reply and starts no more model or tool calls, those of
    /// subagents included, until resumed; calls already running finish. False
    /// when paused already, ending, or only compacting.
    pub fn pause(&self) -> bool {
        let mut pause = lock(&self.pause);
        if pause.paused || pause.closed || self.stop.is_cancelled() || self.task == Task::Compact {
            return false;
        }
        pause.paused = true;
        self.emit(Event::Notice {
            text: "paused; /resume goes on, /stop ends it".into(),
        });
        true
    }

    /// Goes on from where the run was paused; false when it was not.
    pub fn resume(&self) -> bool {
        let mut pause = lock(&self.pause);
        if !pause.paused || self.stop.is_cancelled() {
            return false;
        }
        self.emit(Event::Notice {
            text: "resumed".into(),
        });
        self.unpause(&mut pause);
        true
    }

    /// Takes no more pauses, as the answer is over, and tells what was held.
    pub fn close_pause(&self) {
        let mut pause = lock(&self.pause);
        pause.closed = true;
        self.unpause(&mut pause);
    }

    /// What was held is told before anything waiting can say more.
    fn unpause(&self, pause: &mut Pause) {
        pause.held.drain(..).for_each(|event| self.emit(event));
        pause.paused = false;
        self.unpaused.notify_waiters();
    }

    /// Waits while the run is paused.
    pub async fn unpaused(&self) {
        loop {
            // Made before the check, so a resume in between is not missed.
            let unpaused = self.unpaused.notified();
            if !lock(&self.pause).paused {
                return;
            }
            unpaused.await;
        }
    }

    /// Waits for a client to decide `ask`.
    pub async fn ask(&self, ask: Ask) -> Decision {
        let id = ApprovalId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let (decide, decision) = oneshot::channel();
        lock(&self.approvals).insert(id, decide);
        (self.asking_changed)();
        self.emit(Event::Approval { id, ask });
        decision.await.unwrap_or(Decision::Stop)
    }

    pub fn answer_for(&self, run: RunId, id: ApprovalId, decision: Decision) -> bool {
        self.id == run && self.answer(id, decision)
    }

    /// False when `id` is not waiting, as when another client decided first.
    pub fn answer(&self, id: ApprovalId, decision: Decision) -> bool {
        let Some(decide) = lock(&self.approvals).remove(&id) else {
            return false;
        };
        (self.asking_changed)();
        self.emit(Event::Decided { id });
        decide.send(decision).is_ok()
    }

    /// Has a client following the run on `call.machine` run `call` there,
    /// for `agent` when a subagent makes it. Fails at once when no client
    /// there follows the run, and when the one running it stops following.
    /// Dropped, as when the run stops, it is withdrawn.
    pub async fn call(&self, call: Call, agent: Option<AgentId>) -> CallResult {
        let id = CallId(self.next_id.fetch_add(1, Ordering::Relaxed));
        let (done, result) = oneshot::channel();
        let patience = self.patience.get().copied().unwrap_or_default();
        let waited = Instant::now();
        while waited.elapsed() < patience && !lock(&self.calls).followed_on(&call.machine) {
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        {
            let mut calls = lock(&self.calls);
            if !calls.followed_on(&call.machine) {
                return Err(format!(
                    "no terminal on `{0}` is following this conversation, so the call could not \
                     run there; tools run on `{0}` only while the user has this conversation \
                     open in hey there. If this call matters, use `ask_user` to ask the user to \
                     open the conversation on `{0}` (or tell you how else to proceed) instead of \
                     retrying the same call",
                    call.machine
                ));
            }
            let pending = Pending {
                machine: call.machine.clone(),
                agent,
                claimed: None,
                done,
            };
            calls.pending.insert(id, pending);
        }
        let _withdraw = Withdraw { run: self, id };
        let machine = call.machine.clone();
        self.emit(Event::ClientCall { id, call });
        result.await.unwrap_or_else(|_| Err(went_away(&machine)))
    }

    /// Takes up call `id` for `follower`; false when another client took it
    /// first, it is no longer waited for, or it is for another machine.
    pub fn claim(&self, id: CallId, follower: FollowerId) -> bool {
        let claimed = {
            let mut calls = lock(&self.calls);
            let machine = calls.followers.get(&follower).cloned();
            match calls.pending.get_mut(&id) {
                Some(pending)
                    if pending.claimed.is_none() && machine.as_ref() == Some(&pending.machine) =>
                {
                    pending.claimed = Some(follower);
                    true
                }
                _ => false,
            }
        };
        if claimed {
            self.emit(Event::Claimed { id });
        }
        claimed
    }

    /// The subagent making a claimed call, while it is still waited for.
    pub fn claimed(&self, id: CallId) -> Option<Claimed> {
        lock(&self.calls)
            .pending
            .get(&id)
            .filter(|pending| pending.claimed.is_some())
            .map(|pending| Claimed {
                agent: pending.agent.clone(),
            })
    }

    /// Ends a claimed call with `result`; false when it was not waited for.
    pub fn finish(&self, id: CallId, result: CallResult) -> bool {
        let mut calls = lock(&self.calls);
        if !calls
            .pending
            .get(&id)
            .is_some_and(|pending| pending.claimed.is_some())
        {
            return false;
        }
        calls
            .pending
            .remove(&id)
            .is_some_and(|pending| pending.done.send(result).is_ok())
    }

    /// Marks work that may have effects outside the transcript. False if a
    /// discard has already been accepted and no more work should start.
    pub fn begin_edit_sensitive_work(&self) -> bool {
        let mut edit = lock(&self.edit);
        if edit.discarding {
            return false;
        }
        edit.worked = true;
        true
    }

    pub fn discard(&self, confirmed: bool) -> Discard {
        let mut edit = lock(&self.edit);
        if edit.sealed || edit.discarding {
            return Discard::Unavailable;
        }
        if !confirmed {
            if edit.worked {
                return Discard::Confirm(
                    "The answer has started tool or hook work, or taken a follow-up message.",
                );
            }
            if self.started.elapsed() >= QUICK_EDIT_WINDOW {
                return Discard::Confirm("The answer has been running for at least 10 seconds.");
            }
        }
        let (done, result) = oneshot::channel();
        edit.discarding = true;
        edit.discard = Some(done);
        self.stop();
        Discard::Accepted(result)
    }

    /// Once the answer finishes, no discard may race saving a compaction
    /// that changes the message index where this answer started.
    pub fn seal_edit(&self) -> bool {
        let mut edit = lock(&self.edit);
        edit.sealed = true;
        !edit.discarding
    }

    pub fn take_discard(&self) -> Option<oneshot::Sender<anyhow::Result<()>>> {
        lock(&self.edit).discard.take()
    }

    pub fn stop(&self) {
        self.stop.cancel();
    }

    pub async fn stopped(&self) {
        self.stop.cancelled().await;
    }

    pub fn spawn_subagent(&self, work: impl Future<Output = ()> + Send + 'static) {
        self.subagent_tasks.spawn(work);
    }

    pub async fn subagents_stopped(&self) {
        self.subagent_stop.cancelled().await;
    }

    /// The model's tool futures have been dropped. End any workers that still
    /// use this run's tools and wait until their outcomes have been recorded.
    pub async fn close_subagents(&self) {
        self.subagent_stop.cancel();
        self.subagent_tasks.close();
        self.subagent_tasks.wait().await;
    }

    /// The events after the first `after`, then each as it happens, until
    /// the run ends. A client on `machine` that runs tool calls follows the
    /// run for as long as it holds the stream.
    pub fn events(
        self: &Arc<Self>,
        machine: Option<String>,
        after: usize,
    ) -> impl Stream<Item = Logged> + Send + use<> {
        let following = machine.map(|machine| {
            let id = FollowerId(self.next_id.fetch_add(1, Ordering::Relaxed));
            lock(&self.calls).followers.insert(id, machine);
            Following {
                run: Arc::downgrade(self),
                id,
            }
        });
        let (run, started) = (self.id, self.started);
        let follower = following.as_ref().map(|following| following.id);
        let began = stream::once(async move {
            Logged {
                at: Some(after),
                event: Event::Began {
                    run,
                    elapsed: started.elapsed(),
                    follower,
                },
            }
        });
        let log = self.log.subscribe();
        // The stream holds `following`, so the client stops following the
        // run when it lets the stream go or the run ends.
        let logged = stream::unfold(Some((log, after, following)), |state| async move {
            let (mut log, mut read, following) = state?;
            loop {
                let (batch, len) = {
                    let events = log.borrow_and_update();
                    (
                        undecided(events.get(read..).unwrap_or_default(), read),
                        events.len(),
                    )
                };
                read = len;
                if !batch.is_empty() {
                    let ended = matches!(
                        batch.last(),
                        Some(Logged {
                            event: Event::End { .. },
                            ..
                        })
                    );
                    return Some((batch, (!ended).then_some((log, read, following))));
                }
                log.changed().await.ok()?;
            }
        })
        .flat_map(stream::iter);
        began.chain(logged)
    }

    /// `follower` stopped following: the calls it took up fail, and so do
    /// those waiting for a client on its machine when it was the last.
    fn unfollow(&self, follower: FollowerId) {
        let mut calls = lock(&self.calls);
        let Some(machine) = calls.followers.remove(&follower) else {
            return;
        };
        let followed = calls.followed_on(&machine);
        let lost: Vec<CallId> = calls
            .pending
            .iter()
            .filter(|(_, pending)| match pending.claimed {
                Some(claimed) => claimed == follower,
                None => pending.machine == machine && !followed,
            })
            .map(|(id, _)| *id)
            .collect();
        for id in lost {
            if let Some(pending) = calls.pending.remove(&id) {
                _ = pending.done.send(Err(went_away(&machine)));
            }
        }
    }
}

fn went_away(machine: &str) -> String {
    format!(
        "the terminal on `{machine}` running the call stopped following the conversation; if \
         this call matters, use `ask_user` to ask the user to reopen the conversation on \
         `{machine}` instead of retrying the same call"
    )
}

/// A client's following of the run, ended when dropped.
struct Following {
    run: Weak<Run>,
    id: FollowerId,
}

impl Drop for Following {
    fn drop(&mut self) {
        if let Some(run) = self.run.upgrade() {
            run.unfollow(self.id);
        }
    }
}

/// Removes a call once nothing waits for it.
struct Withdraw<'a> {
    run: &'a Run,
    id: CallId,
}

impl Drop for Withdraw<'_> {
    fn drop(&mut self) {
        lock(&self.run.calls).pending.remove(&self.id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `events`, the log's from its `from`th on, without the approvals they
/// also show decided and the calls they show claimed, so a client that
/// joins late is not asked about them.
fn undecided(events: &[Event], from: usize) -> Vec<Logged> {
    let decided = |id: &ApprovalId| {
        events
            .iter()
            .any(|event| matches!(event, Event::Decided { id: other } if other == id))
    };
    let claimed = |id: &CallId| {
        events
            .iter()
            .any(|event| matches!(event, Event::Claimed { id: other } if other == id))
    };
    events
        .iter()
        .zip(from + 1..)
        .filter(|(event, _)| match event {
            Event::Approval { id, .. } => !decided(id),
            Event::ClientCall { id, .. } => !claimed(id),
            _ => true,
        })
        .map(|(event, at)| Logged {
            at: Some(at),
            event: event.clone(),
        })
        .collect()
}

/// What a client needs to see of the agent's stream, timing the model's
/// reasoning as it goes. Tool calls are reported by the approval hook as
/// they are dispatched.
#[derive(Default)]
pub struct Steps {
    /// When the reasoning part now open began.
    reasoning: Option<Instant>,
}

impl Steps {
    pub fn events(&mut self, item: MultiTurnStreamItem) -> Vec<Event> {
        match item {
            MultiTurnStreamItem::StreamAssistantItem(Item::Event(event)) => self
                .thought_before(&event)
                .into_iter()
                .chain(self.part(event))
                .collect(),
            MultiTurnStreamItem::ToolResult { tool_result } => {
                let (result, prompts) = steer::split(tool_result);
                let steered = prompts.into_iter().map(|steered| Event::Steered {
                    prompt: steered.prompt,
                    queued: steered.queued,
                });
                std::iter::once(Event::ToolResult { result })
                    .chain(steered)
                    .collect()
            }
            MultiTurnStreamItem::CompletionCall(call) => tokens(&call.usage)
                .map(|tokens| Event::Context { tokens })
                .into_iter()
                .collect(),
            MultiTurnStreamItem::ModelTurnRetried { .. } => vec![Event::Notice {
                text: "retrying…".into(),
            }],
            _ => Vec::new(),
        }
    }

    /// Reasoning ends where the reply moves on, however much later a
    /// provider closes its part.
    fn thought_before(&mut self, event: &StreamEvent) -> Option<Event> {
        let moves_on = match event {
            StreamEvent::Start { kind, .. } => *kind != PartKind::Reasoning,
            StreamEvent::Text { .. } | StreamEvent::Arguments { .. } => true,
            StreamEvent::Reasoning { .. } | StreamEvent::End { .. } => false,
        };
        moves_on.then(|| self.thought()).flatten()
    }

    fn thought(&mut self) -> Option<Event> {
        let since = self.reasoning.take()?;
        Some(Event::Thought {
            duration: since.elapsed(),
        })
    }

    fn part(&mut self, event: StreamEvent) -> Option<Event> {
        match event {
            StreamEvent::Start {
                kind: PartKind::Reasoning,
                ..
            } => {
                self.reasoning.get_or_insert_with(Instant::now);
                None
            }
            StreamEvent::Start {
                kind: PartKind::ToolCall,
                name: Some(name),
                ..
            } => Some(Event::ToolCallStart { name: name.into() }),
            StreamEvent::Arguments { json, .. } => Some(Event::ToolCallArguments { json }),
            StreamEvent::Text { text, .. } => Some(Event::Text { text }),
            StreamEvent::Reasoning { text, .. } => Some(Event::Reasoning { text }),
            StreamEvent::End {
                content: AssistantContent::Reasoning(_),
                ..
            } => self.thought(),
            StreamEvent::End { .. } => Some(Event::PartEnd),
            _ => None,
        }
    }
}

fn tokens(usage: &Usage) -> Option<u64> {
    usage
        .total_tokens
        .or(match (usage.input_tokens, usage.output_tokens) {
            (None, None) => None,
            (input, output) => Some(input.unwrap_or(0) + output.unwrap_or(0)),
        })
}

#[cfg(test)]
mod tests {
    use futures::{FutureExt, StreamExt};

    use super::*;
    use crate::protocol::Ending;

    fn names(events: &[Event]) -> Vec<String> {
        events
            .iter()
            .map(|event| match event {
                Event::Began { .. } => "began".into(),
                Event::Text { text } => text.clone(),
                Event::Approval {
                    ask: Ask::Tool { name, .. },
                    ..
                } => format!("ask {name}"),
                Event::ClientCall { call, .. } => format!("call {}", call.tool),
                Event::Claimed { .. } => "claimed".into(),
                Event::Decided { .. } => "decided".into(),
                Event::End { .. } => "end".into(),
                Event::Thought { .. } => "thought".into(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn quick_edit_stops_the_run_and_prevents_new_tool_work() {
        let run = Run::new("typo".into(), "test/model".into(), 0, || {});
        let Discard::Accepted(done) = run.discard(false) else {
            panic!("a fresh response should not need confirmation");
        };
        run.stopped().await;
        assert!(run.stopped().now_or_never().is_some());
        assert!(!run.begin_edit_sensitive_work());
        assert!(!run.seal_edit());
        assert!(matches!(run.discard(true), Discard::Unavailable));
        run.take_discard().unwrap().send(Ok(())).unwrap();
        done.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn a_paused_run_holds_its_reply_and_waits_until_resumed() {
        let run = Run::new("hi".into(), "test/model".into(), 0, || {});
        let text = |text: &str| Event::Text { text: text.into() };
        assert!(!run.resume(), "not paused");
        assert!(run.unpaused().now_or_never().is_some());

        run.say(text("a"));
        assert!(run.pause());
        assert!(!run.pause(), "paused only once");
        run.say(text("b"));
        assert_eq!(run.log.borrow().len(), 2, "`b` is held");
        let mut waiting = Box::pin(run.unpaused());
        assert!(futures::poll!(&mut waiting).is_pending());

        assert!(run.resume());
        waiting.await;
        run.say(text("c"));
        let said: String = run
            .log
            .borrow()
            .iter()
            .filter_map(|event| match event {
                Event::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(said, "abc");

        assert!(run.pause());
        run.stop();
        assert!(!run.resume(), "a stopped run does not go on");
        run.say(text("d"));
        run.close_pause();
        assert!(matches!(run.log.borrow().last(), Some(Event::Text { text }) if text == "d"));
        assert!(!run.pause());
    }

    #[test]
    fn a_compaction_cannot_be_paused() {
        let run = Run::new(String::new(), "test/model".into(), 0, || {}).with_task(Task::Compact);
        assert!(!run.pause());
    }

    #[test]
    fn edit_confirmation_checks_elapsed_time_and_tool_admission() {
        let mut old = Run::new("typo".into(), "test/model".into(), 0, || {});
        old.started -= QUICK_EDIT_WINDOW;
        assert!(
            matches!(old.discard(false), Discard::Confirm(reason) if reason.contains("10 seconds"))
        );
        assert!(matches!(old.discard(true), Discard::Accepted(_)));

        let worked = Run::new("typo".into(), "test/model".into(), 0, || {});
        assert!(worked.begin_edit_sensitive_work());
        assert!(
            matches!(worked.discard(false), Discard::Confirm(reason) if reason.contains("tool"))
        );
        assert!(worked.seal_edit());
        assert!(matches!(worked.discard(true), Discard::Unavailable));
    }

    #[tokio::test]
    async fn late_clients_replay_the_run_without_decided_approvals() {
        let run = std::sync::Arc::new(Run::new("hi".into(), "test/model".into(), 0, || {}));
        let mut early = Box::pin(events(&run, None));
        run.emit(Event::Text { text: "a".into() });
        let asking = tokio::spawn({
            let run = run.clone();
            async move {
                let ask = Ask::Tool {
                    name: "shell".into(),
                    agent: None,
                    machine: None,
                };
                run.ask(ask).await
            }
        });
        let mut asked = Vec::new();
        while asked.len() < 3 {
            asked.extend(early.next().await);
        }
        assert_eq!(names(&asked), ["began", "a", "ask shell"]);
        assert!(matches!(asked[0], Event::Began { run: id, .. } if id == run.id()));
        let joined: Vec<Event> = events(&run, None).take(3).collect().await;
        assert_eq!(
            names(&joined),
            ["began", "a", "ask shell"],
            "a pending approval replays"
        );

        assert!(
            !run.answer_for(RunId(run.id().0 ^ 1), ApprovalId(0), Decision::Decline),
            "a stale client must not answer the same approval id in a different run"
        );
        assert!(run.answer_for(run.id(), ApprovalId(0), Decision::Once));
        assert!(
            !run.answer(ApprovalId(0), Decision::Decline),
            "decided only once"
        );
        assert_eq!(asking.await.unwrap(), Decision::Once);
        run.emit(Event::End {
            ending: Ending::Answered,
            saved: 2,
            last_message_at: None,
            attended: false,
        });

        let rest: Vec<Event> = early.collect().await;
        assert_eq!(names(&rest), ["decided", "end"]);
        let late: Vec<Event> = events(&run, None).collect().await;
        assert_eq!(names(&late), ["began", "a", "decided", "end"]);
    }

    #[tokio::test]
    async fn a_client_follows_again_from_the_last_event_it_got() {
        let run = Arc::new(Run::new("hi".into(), "test/model".into(), 0, || {}));
        let ask = |id: u64| Event::Approval {
            id: ApprovalId(id),
            ask: Ask::Tool {
                name: format!("tool {id}"),
                agent: None,
                machine: None,
            },
        };
        for event in [
            Event::Text { text: "a".into() },
            ask(0),
            Event::Decided { id: ApprovalId(0) },
            ask(1),
        ] {
            run.emit(event);
        }
        let positions = |logged: Vec<Logged>| -> Vec<(String, Option<usize>)> {
            logged
                .into_iter()
                .map(|logged| {
                    (
                        names(std::slice::from_ref(&logged.event)).remove(0),
                        logged.at,
                    )
                })
                .collect()
        };
        let first = positions(run.events(None, 0).take(4).collect().await);
        let expected = [("began", 0), ("a", 1), ("decided", 3), ("ask tool 1", 4)];
        assert_eq!(
            first,
            expected.map(|(name, at)| (name.to_owned(), Some(at))),
            "positions count the events left out"
        );

        run.emit(Event::Text { text: "b".into() });
        run.emit(Event::End {
            ending: Ending::Answered,
            saved: 2,
            last_message_at: None,
            attended: false,
        });
        let again = positions(run.events(None, 3).collect().await);
        let expected = [("began", 3), ("ask tool 1", 4), ("b", 5), ("end", 6)];
        assert_eq!(
            again,
            expected.map(|(name, at)| (name.to_owned(), Some(at)))
        );
    }

    #[tokio::test]
    async fn every_client_times_the_run_from_when_it_began() {
        let run = std::sync::Arc::new(Run::new("hi".into(), "test/model".into(), 0, || {}));
        std::thread::sleep(std::time::Duration::from_millis(20));
        let joined = Box::pin(events(&run, None)).next().await;
        assert!(
            matches!(joined, Some(Event::Began { elapsed, .. }) if elapsed.as_millis() >= 20),
            "{joined:?}"
        );
    }

    #[test]
    fn reasoning_ends_where_the_reply_moves_on() {
        use rig_core::message::Reasoning;
        use rig_core::streaming::Part;

        let (thinking, answer) = (Part::new(0), Part::new(1));
        let stream = [
            StreamEvent::Start {
                part: thinking,
                kind: PartKind::Reasoning,
                name: None,
            },
            StreamEvent::Reasoning {
                part: thinking,
                text: "hm".into(),
            },
            StreamEvent::Start {
                part: answer,
                kind: PartKind::Text,
                name: None,
            },
            StreamEvent::Text {
                part: answer,
                text: "hi".into(),
            },
            StreamEvent::End {
                part: thinking,
                content: AssistantContent::Reasoning(Reasoning::new("hm")),
            },
            StreamEvent::End {
                part: answer,
                content: AssistantContent::text("hi"),
            },
        ];
        let mut steps = Steps::default();
        let events: Vec<Event> = stream
            .into_iter()
            .flat_map(|event| {
                steps.events(MultiTurnStreamItem::StreamAssistantItem(Item::Event(event)))
            })
            .collect();
        assert_eq!(
            names(&events),
            ["Reasoning { text: \"hm\" }", "thought", "hi", "PartEnd"]
        );
    }

    fn call(tool: &str) -> Call {
        Call {
            machine: "laptop".into(),
            tool: tool.into(),
            args: "{}".into(),
            agent: None,
        }
    }

    /// The events of `run` from its start, without their positions.
    fn events(run: &Arc<Run>, machine: Option<String>) -> impl Stream<Item = Event> + use<> {
        run.events(machine, 0).map(|logged| logged.event)
    }

    /// Follows `run` from `machine`, returning the stream and its follower.
    async fn follow(
        run: &Arc<Run>,
        machine: &str,
    ) -> (impl Stream<Item = Event> + Unpin, FollowerId) {
        let mut events = Box::pin(events(run, Some(machine.into())));
        match events.next().await {
            Some(Event::Began {
                follower: Some(follower),
                ..
            }) => (events, follower),
            other => panic!("{other:?}"),
        }
    }

    async fn next_call(events: &mut (impl Stream<Item = Event> + Unpin)) -> CallId {
        loop {
            if let Some(Event::ClientCall { id, .. }) = events.next().await {
                return id;
            }
        }
    }

    #[tokio::test]
    async fn a_call_fails_at_once_without_a_terminal_on_its_machine() {
        let run = Arc::new(Run::new("hi".into(), "test/model".into(), 0, || {}));
        let error = run.call(call("read"), None).await.unwrap_err();
        assert!(error.contains("no terminal on `laptop`"), "{error}");

        let (_desk, _) = follow(&run, "desk").await;
        let error = run.call(call("read"), None).await.unwrap_err();
        assert!(
            error.contains("no terminal on `laptop`"),
            "another machine's terminal cannot run it"
        );
    }

    #[tokio::test]
    async fn one_terminal_on_the_machine_runs_a_call_and_its_leaving_fails_it() {
        let run = Arc::new(Run::new("hi".into(), "test/model".into(), 0, || {}));
        let (mut laptop, follower) = follow(&run, "laptop").await;
        let (_desk, desk) = follow(&run, "desk").await;

        let called = tokio::spawn({
            let run = run.clone();
            async move { run.call(call("read"), None).await }
        });
        let id = next_call(&mut laptop).await;
        assert!(run.claimed(id).is_none());
        assert!(
            !run.finish(id, Ok(Vec::new())),
            "only a claimed call finishes"
        );
        assert!(
            !run.claim(id, desk),
            "a terminal on another machine cannot take it"
        );
        assert!(run.claim(id, follower));
        assert!(!run.claim(id, follower), "taken only once");
        let joined: Vec<Event> = events(&run, None).take(2).collect().await;
        assert_eq!(
            names(&joined),
            ["began", "claimed"],
            "a late terminal is not offered it"
        );
        assert!(run.finish(id, Ok(Vec::new())));
        assert_eq!(called.await.unwrap(), Ok(Vec::new()));

        let called = tokio::spawn({
            let run = run.clone();
            async move { run.call(call("shell"), None).await }
        });
        let id = next_call(&mut laptop).await;
        assert!(run.claim(id, follower));
        drop(laptop);
        let error = called.await.unwrap().unwrap_err();
        assert!(error.contains("stopped following"), "{error}");
    }
}
