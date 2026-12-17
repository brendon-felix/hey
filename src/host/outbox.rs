//! The host's write-ahead record for work accepted from an outbox client.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, atomic::Ordering};
use std::time::Duration;

use futures::StreamExt;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::protocol::{Ending, Event, RunRequest, Task};

use super::Host;
use crate::sessions::{SessionId, ThreadOrigin};
use crate::steer::Steer;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum Payload {
    FollowUp { request: Box<RunRequest> },
    Steer { run: u64, message: Steer },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Delivery {
    Pending,
    Claimed,
    NeedsReview,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct Item {
    pub id: String,
    #[serde(rename = "state")]
    pub delivery: Delivery,
    // Tracks steering handed to the live run so it can be removed from
    // the journal once the conversation is saved.
    #[serde(skip)]
    confirmed: bool,
    #[serde(flatten)]
    pub payload: Payload,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(super) struct Queue {
    pub paused: bool,
    pub items: Vec<Item>,
}

impl Queue {
    pub fn enqueue(&mut self, id: String, payload: Payload) -> Result<bool> {
        ensure!(
            !id.is_empty()
                && id.len() <= 64
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'),
            "invalid outbox item ID"
        );
        ensure!(self.items.len() < 64, "outbox is full");
        if self.items.iter().any(|item| item.id == id) {
            return Ok(false);
        }
        self.items.push(Item {
            id,
            delivery: Delivery::Pending,
            confirmed: false,
            payload,
        });
        Ok(true)
    }

    pub fn claim_follow_up(&mut self) -> Option<Item> {
        let item = self
            .items
            .iter_mut()
            .find(|item| matches!(item.payload, Payload::FollowUp { .. }))?;
        if self.paused || item.delivery != Delivery::Pending {
            return None;
        }
        item.delivery = Delivery::Claimed;
        Some(item.clone())
    }

    pub fn withdraw(&mut self, id: &str) -> bool {
        let before = self.items.len();
        self.items
            .retain(|item| item.id != id || item.delivery == Delivery::Claimed);
        self.items.len() != before
    }

    fn finish_steers(&mut self, run: u64, answered: bool) {
        self.items.retain_mut(|item| {
            if !matches!(item.payload, Payload::Steer { run: target, .. } if target == run) {
                return true;
            }
            if answered && item.confirmed {
                return false;
            }
            item.confirmed = false;
            item.delivery = Delivery::NeedsReview;
            true
        });
    }

    pub fn complete_claim(&mut self, id: &str) {
        self.items
            .retain(|item| item.id != id || item.delivery != Delivery::Claimed);
    }
}

/// Follow-up mutations serialize with starts under the thread lock; steering
/// claims serialize with withdrawals under the run's steering lock. Callers
/// acquire either outer lock before the journal lock, never the reverse.
pub(super) struct Outbox {
    path: PathBuf,
    threads: BTreeMap<SessionId, Queue>,
}

impl Outbox {
    pub fn open(path: PathBuf) -> Result<Self> {
        let mut threads: BTreeMap<SessionId, Queue> = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("invalid host outbox journal")?,
            Err(e) if e.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e).context("reading host outbox journal"),
        };
        let mut changed = false;
        for item in threads.values_mut().flat_map(|queue| &mut queue.items) {
            // Old run IDs are never reassigned. Even untouched steering is
            // retained for review, not injected into whatever run starts next.
            if item.delivery == Delivery::Claimed
                || item.delivery == Delivery::Pending
                    && matches!(item.payload, Payload::Steer { .. })
            {
                item.delivery = Delivery::NeedsReview;
                changed = true;
            }
        }
        if changed {
            crate::fsio::write_atomic(&path, serde_json::to_vec(&threads)?)
                .context("recovering host outbox journal")?;
        }
        Ok(Self { path, threads })
    }

    pub fn get(&self, id: &SessionId) -> Queue {
        self.threads.get(id).cloned().unwrap_or_default()
    }

    pub fn change<T>(
        &mut self,
        id: &SessionId,
        change: impl FnOnce(&mut Queue) -> Result<T>,
    ) -> Result<T> {
        let mut queue = self.get(id);
        let outcome = change(&mut queue)?;
        let mut next: BTreeMap<_, _> = self.threads.iter().filter(|(key, _)| *key != id).collect();
        if !queue.items.is_empty() || queue.paused {
            next.insert(id, &queue);
        }
        crate::fsio::write_atomic(&self.path, serde_json::to_vec(&next)?)
            .context("saving host outbox journal")?;
        if queue.items.is_empty() && !queue.paused {
            self.threads.remove(id);
        } else {
            self.threads.insert(id.clone(), queue);
        }
        Ok(outcome)
    }
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Submission {
    pub id: String,
    #[serde(flatten)]
    pub payload: Payload,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct View {
    pub paused: bool,
    pub items: Vec<Row>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Row {
    pub id: String,
    pub kind: String,
    pub prompt: String,
    pub state: Delivery,
}

pub(super) struct RunSteers {
    pub store: Arc<Mutex<Outbox>>,
    pub thread: SessionId,
}

impl RunSteers {
    pub fn accept(&self, id: String, run: u64, message: Steer) -> Result<bool> {
        lock(&self.store).change(&self.thread, |q| {
            q.enqueue(id, Payload::Steer { run, message })
        })
    }

    pub fn withdraw(&self, id: &str) -> Result<bool> {
        lock(&self.store).change(&self.thread, |q| Ok(q.withdraw(id)))
    }

    /// Record the claims whose handoff was observed by this run.
    pub fn confirm(&self, run: u64, ids: &[String]) {
        if !ids.is_empty()
            && let Some(queue) = lock(&self.store).threads.get_mut(&self.thread)
        {
            for item in &mut queue.items {
                if item.delivery == Delivery::Claimed
                    && matches!(item.payload, Payload::Steer { run: target, .. } if target == run)
                    && ids.contains(&item.id)
                {
                    item.confirmed = true;
                }
            }
        }
    }

    pub fn claim(&self, run: u64, messages: &[crate::steer::Steering]) -> Result<()> {
        let ids: Vec<_> = messages
            .iter()
            .filter_map(|m| m.outbox_id.as_deref())
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        lock(&self.store).change(&self.thread, |q| {
            for id in ids {
                let item = q.items.iter_mut().find(|item| item.id == id && item.delivery == Delivery::Pending
                    && matches!(item.payload, Payload::Steer { run: target, .. } if target == run))
                    .context("pending steering no longer exists")?;
                item.delivery = Delivery::Claimed;
            }
            Ok(())
        })
    }
}

fn lock(store: &Mutex<Outbox>) -> std::sync::MutexGuard<'_, Outbox> {
    store.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Outbox {
    fn view(&self, id: &SessionId) -> View {
        let queue = self.threads.get(id);
        View {
            paused: queue.is_some_and(|queue| queue.paused),
            items: queue
                .into_iter()
                .flat_map(|queue| &queue.items)
                // Claims are in flight, not waiting. Keep them in the journal
                // for crash recovery without exposing them in the queue.
                .filter(|item| item.delivery != Delivery::Claimed)
                .map(|item| {
                    let (kind, prompt) = match &item.payload {
                        Payload::FollowUp { request } => ("follow_up", &request.prompt),
                        Payload::Steer { message, .. } => ("steer", &message.prompt),
                    };
                    Row {
                        id: item.id.clone(),
                        kind: kind.into(),
                        prompt: prompt.clone(),
                        state: item.delivery,
                    }
                })
                .collect(),
        }
    }
}

impl Host {
    pub(super) fn has_outbox_items(&self, id: &SessionId) -> bool {
        lock(&self.outbox)
            .threads
            .get(id)
            .is_some_and(|queue| !queue.items.is_empty())
    }

    pub(crate) fn outbox(&self, id: &SessionId) -> View {
        lock(&self.outbox).view(id)
    }

    pub(crate) async fn queue_message(&self, id: &SessionId, entry: Submission) -> Result<bool> {
        match entry.payload {
            Payload::FollowUp { request } => {
                ensure!(
                    request.task == Task::Answer && !request.prompt.trim().is_empty(),
                    "expected a reply prompt"
                );
                let _threads = self.lock();
                if self.closing.load(Ordering::Acquire) || self.sessions.is_trashed(id)? {
                    return Ok(false);
                }
                lock(&self.outbox)
                    .change(id, |q| q.enqueue(entry.id, Payload::FollowUp { request }))
            }
            Payload::Steer { run, message } => {
                ensure!(
                    !message.prompt.trim().is_empty(),
                    "expected a steering prompt"
                );
                let Some(active) = self.run(id).filter(|active| active.id().0 == run) else {
                    return Ok(false);
                };
                let resolved = self.steering(message.clone(), &active).await;
                active.queue_steer(entry.id, message, resolved)
            }
        }
    }

    pub(crate) fn withdraw_outbox(&self, id: &SessionId, item: &str) -> Result<bool> {
        let threads = self.lock();
        if let Some(run) = threads.get(id).and_then(|thread| thread.run.as_ref()) {
            run.withdraw_queued(item)
        } else {
            lock(&self.outbox).change(id, |q| Ok(q.withdraw(item)))
        }
    }

    pub(crate) fn pause_outbox(&self, id: &SessionId, paused: bool) -> Result<()> {
        let _threads = self.lock();
        lock(&self.outbox).change(id, |q| {
            q.paused = paused;
            Ok(())
        })
    }

    pub(super) fn pause_pending_follow_ups(&self, id: &SessionId) -> Result<()> {
        let mut store = lock(&self.outbox);
        if store.threads.get(id).is_some_and(|queue| {
            !queue.paused
                && queue
                    .items
                    .iter()
                    .any(|item| matches!(item.payload, Payload::FollowUp { .. }))
        }) {
            store.change(id, |queue| {
                queue.paused = true;
                Ok(())
            })?;
        }
        Ok(())
    }

    pub(super) fn outbox_allows_start(&self, id: &SessionId, claimed: Option<&str>) -> bool {
        let queue = lock(&self.outbox).get(id);
        let first = queue
            .items
            .iter()
            .find(|item| matches!(item.payload, Payload::FollowUp { .. }));
        match claimed {
            Some(id) => {
                !queue.paused
                    && first.is_some_and(|item| item.id == id && item.delivery == Delivery::Claimed)
            }
            None => first.is_none_or(|item| item.delivery != Delivery::Claimed && queue.paused),
        }
    }

    pub(super) fn finish_outbox_steers(&self, id: &SessionId, run: u64, answered: bool) {
        let mut store = lock(&self.outbox);
        if let Some(queue) = store.threads.get(id)
            && queue.items.iter().any(
                |item| matches!(item.payload, Payload::Steer { run: target, .. } if target == run),
            )
            && let Err(error) = store.change(id, |q| {
                q.finish_steers(run, answered);
                Ok(())
            })
        {
            tracing::error!(%error, "could not reconcile queued steering");
        }
    }

    pub(crate) fn drain_status(&self, set: Option<bool>) -> (bool, usize) {
        let threads = self.lock();
        if let Some(value) = set {
            self.draining.store(value, Ordering::Release);
        }
        let active = threads
            .values()
            .filter(|thread| thread.run.is_some())
            .count();
        let claims = lock(&self.outbox)
            .threads
            .values()
            .flat_map(|queue| &queue.items)
            .filter(|item| {
                item.delivery == Delivery::Claimed
                    && matches!(item.payload, Payload::FollowUp { .. })
            })
            .count();
        (self.draining.load(Ordering::Acquire), active + claims)
    }

    pub(super) fn start_outbox(self: &Arc<Self>) {
        let host = Arc::downgrade(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let Some(host) = host.upgrade() else {
                    break;
                };
                host.dispatch_outbox();
            }
        });
    }

    fn dispatch_outbox(self: &Arc<Self>) {
        let threads = self.lock();
        if self.closing.load(Ordering::Acquire) || self.draining.load(Ordering::Acquire) {
            return;
        }
        let mut store = lock(&self.outbox);
        let ids = store
            .threads
            .iter()
            .filter(|(id, queue)| {
                !queue.paused
                    && !threads.get(*id).is_some_and(|thread| thread.run.is_some())
                    && queue
                        .items
                        .iter()
                        .find(|item| matches!(item.payload, Payload::FollowUp { .. }))
                        .is_some_and(|item| item.delivery == Delivery::Pending)
            })
            .map(|(id, _)| id.clone())
            .collect::<Vec<_>>();
        for id in ids {
            let entry = match store.change(&id, |q| Ok(q.claim_follow_up())) {
                Ok(Some(entry)) => entry,
                Ok(None) => continue,
                Err(error) => {
                    tracing::error!(%error, "could not claim queued reply");
                    continue;
                }
            };
            let host = self.clone();
            self.tasks.spawn(async move {
                host.send_queued(id, entry).await;
            });
        }
    }

    async fn send_queued(self: Arc<Self>, thread: SessionId, entry: Item) {
        let Payload::FollowUp { request } = entry.payload else {
            return;
        };
        let id = entry.id;
        let (answered, started) = match self
            .start_with_claim(
                thread.clone(),
                *request,
                None,
                ThreadOrigin::User,
                Some(&id),
                None,
            )
            .await
        {
            Ok(mut events) => {
                let mut answered = false;
                while let Some(event) = events.next().await {
                    if let Event::End { ending, .. } = event.event {
                        answered = matches!(ending, Ending::Answered);
                        break;
                    }
                }
                (answered, true)
            }
            Err(error) => {
                tracing::warn!(%error, "queued reply did not start");
                (false, false)
            }
        };
        let mut store = lock(&self.outbox);
        if let Err(error) = store.change(&thread, |q| {
            if answered {
                q.complete_claim(&id);
            } else if let Some(item) = q.items.iter_mut().find(|item| item.id == id) {
                let draining =
                    self.draining.load(Ordering::Acquire) || self.closing.load(Ordering::Acquire);
                item.delivery = if !started && (draining || q.paused) {
                    Delivery::Pending
                } else {
                    Delivery::NeedsReview
                };
            }
            Ok(())
        }) {
            tracing::error!(%error, "could not reconcile queued reply");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_preserves_fifo_but_does_not_repeat_an_ambiguous_claim() -> Result<()> {
        let nonce = getrandom::u64().expect("test directory nonce");
        let dir = std::env::temp_dir().join(format!("hey-outbox-test-{nonce}"));
        let path = dir.join("outbox.json");
        let thread: SessionId = "20261216-061207708".parse().expect("test thread ID");
        let mut store = Outbox::open(path.clone())?;
        let request: RunRequest =
            serde_json::from_value(serde_json::json!({"prompt": "next", "model": "test/model"}))?;
        for id in ["first", "second", "third"] {
            store.change(&thread, |queue| {
                queue.enqueue(
                    id.into(),
                    Payload::FollowUp {
                        request: Box::new(request.clone()),
                    },
                )
            })?;
        }
        let first = store
            .change(&thread, |queue| Ok(queue.claim_follow_up()))?
            .unwrap();
        assert_eq!(first.id, "first");
        assert_eq!(
            store
                .view(&thread)
                .items
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["second", "third"],
            "a dispatched follow-up is not a waiting message"
        );
        store.change(&thread, |queue| {
            queue.complete_claim(&first.id);
            Ok(())
        })?;
        let second = store
            .change(&thread, |queue| Ok(queue.claim_follow_up()))?
            .unwrap();
        assert_eq!(second.id, "second");
        let mut restored = Outbox::open(path)?;
        let view = restored.view(&thread);
        assert_eq!(view.items.len(), 2);
        assert_eq!(view.items[0].id, "second");
        assert_eq!(view.items[0].state, Delivery::NeedsReview);
        assert!(
            restored
                .change(&thread, |queue| Ok(queue.claim_follow_up()))?
                .is_none()
        );
        assert!(restored.change(&thread, |queue| Ok(queue.withdraw("second")))?);
        assert_eq!(
            restored
                .change(&thread, |queue| Ok(queue.claim_follow_up()))?
                .unwrap()
                .id,
            "third"
        );
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn claimed_steering_is_hidden_but_recoverable_until_saved() -> Result<()> {
        use rig_agent::agent::{AgentBuilder, MultiTurnStreamItem};
        use rig_core::completion::Usage;
        use rig_core::message::ToolName;
        use rig_core::test_utils::{MockCompletionModel, MockStreamEvent};
        use rig_core::tool::{DynamicTool, ToolOutput};
        use serde_json::json;

        let dir = std::env::temp_dir().join(format!(
            "hey-outbox-test-{}",
            getrandom::u64().expect("test directory nonce")
        ));
        let path = dir.join("outbox.json");
        let thread: SessionId = "20261216-061207708".parse().expect("test thread ID");
        let store = Arc::new(Mutex::new(Outbox::open(path.clone())?));
        let run = Arc::new(
            super::super::Run::new("start".into(), "test/model".into(), 0, || {}).with_outbox(
                RunSteers {
                    store: store.clone(),
                    thread: thread.clone(),
                },
            ),
        );
        let queue = |id: &str| {
            run.queue_steer(
                id.into(),
                Steer {
                    prompt: "same text".into(),
                    attachments: vec![],
                },
                crate::steer::Steering {
                    prompt: "same text".into(),
                    context: None,
                    outbox_id: None,
                },
            )
        };
        assert!(queue("first")?);
        let model = MockCompletionModel::from_stream_turns([
            vec![
                MockStreamEvent::tool_call("1", "note", json!({})),
                MockStreamEvent::final_response(Usage::default()),
            ],
            vec![
                MockStreamEvent::text("Done."),
                MockStreamEvent::final_response(Usage::default()),
            ],
        ]);
        let note = DynamicTool::new(
            ToolName::new("note").unwrap(),
            "",
            json!({ "type": "object" }),
            |_| Box::pin(async { Ok(ToolOutput::text("noted")) }),
        );
        let agent = AgentBuilder::new(model)
            .dynamic_tools(vec![note])
            .default_max_turns(5)
            .add_hook(crate::steer::Delivery(run.clone()))
            .build();
        let mut stream = agent.prompt("start").stream();
        let mut steps = super::super::run::Steps::default();
        while let Some(item) = stream.next().await {
            let item = item.expect("mock reply streams");
            if matches!(item, MultiTurnStreamItem::ToolResult { .. }) {
                assert_eq!(
                    lock(&store).get(&thread).items[0].delivery,
                    Delivery::Claimed
                );
                assert!(queue("second")?);
                assert!(steps.events(&run, item).iter().any(|event| {
                    matches!(event, Event::Steered { prompt } if prompt == "same text")
                }));
                break;
            }
        }
        let view = lock(&store).view(&thread);
        assert_eq!(view.items.len(), 1);
        assert_eq!(view.items[0].id, "second");
        assert_eq!(view.items[0].state, Delivery::Pending);
        while let Some(item) = stream.next().await {
            item.expect("mock reply finishes");
        }
        let waiting = run.last_steers();
        assert_eq!(
            lock(&store).get(&thread).items[1].delivery,
            Delivery::Claimed
        );
        assert!(lock(&store).view(&thread).items.is_empty());
        run.show_prompt_steers(&waiting);

        let recovered = Outbox::open(path.clone())?.view(&thread);
        assert_eq!(recovered.items.len(), 2);
        assert!(
            recovered
                .items
                .iter()
                .all(|row| row.state == Delivery::NeedsReview)
        );
        lock(&store).change(&thread, |q| {
            q.finish_steers(run.id().0, true);
            Ok(())
        })?;
        assert!(Outbox::open(path)?.view(&thread).items.is_empty());
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn steering_survives_restart_without_retargeting_and_withdraw_uses_id() -> Result<()> {
        let dir = std::env::temp_dir().join(format!(
            "hey-outbox-test-{}",
            getrandom::u64().expect("test directory nonce")
        ));
        let path = dir.join("outbox.json");
        let thread: SessionId = "20261216-061207708".parse().expect("test thread ID");
        let mut store = Outbox::open(path.clone())?;
        for id in ["first", "second"] {
            store.change(&thread, |q| {
                q.enqueue(
                    id.into(),
                    Payload::Steer {
                        run: 7,
                        message: Steer {
                            prompt: "same text".into(),
                            attachments: vec![],
                        },
                    },
                )
            })?;
        }
        assert!(store.change(&thread, |q| Ok(q.withdraw("second")))?);
        let mut restored = Outbox::open(path)?;
        let saved = restored.get(&thread);
        assert_eq!(saved.items.len(), 1);
        assert_eq!(saved.items[0].id, "first");
        assert_eq!(saved.items[0].delivery, Delivery::NeedsReview);
        assert!(
            restored
                .change(&thread, |q| Ok(q.claim_follow_up()))?
                .is_none()
        );
        restored.change(&thread, |q| {
            q.complete_claim("first");
            Ok(())
        })?;
        assert_eq!(restored.get(&thread).items.len(), 1);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
