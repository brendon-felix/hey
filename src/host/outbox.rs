//! The host's write-ahead record for work accepted from an outbox client.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError, atomic::Ordering};
use std::time::Duration;

use futures::StreamExt;
use rig_core::message::{Fingerprint, Message, Native, Text, ToolResultContent, UserContent};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::protocol::{Event, RunRequest, Task};

use super::Host;
use crate::sessions::{SessionId, Sessions, ThreadOrigin};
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
    // Host-generated, so retries and reused client IDs cannot match an older message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt: Option<String>,
    #[serde(flatten)]
    pub payload: Payload,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub(super) struct Queue {
    pub paused: bool,
    pub items: Vec<Item>,
    /// Items the last change found saved, for [`Outbox::change`] to note.
    #[serde(skip)]
    delivered: Vec<String>,
}

fn new_receipt() -> Result<String> {
    let mut nonce = [0u8; 16];
    getrandom::fill(&mut nonce)
        .map_err(|error| anyhow::anyhow!("creating outbox receipt: {error}"))?;
    Ok(nonce.iter().map(|byte| format!("{byte:02x}")).collect())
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
            receipt: Some(new_receipt()?),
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

    fn remove_saved(&mut self, receipts: &HashSet<String>) {
        let delivered = &mut self.delivered;
        self.items.retain(|item| {
            let kept = item.delivery == Delivery::Pending
                || !item
                    .receipt
                    .as_ref()
                    .is_some_and(|key| receipts.contains(key));
            if !kept {
                delivered.push(item.id.clone());
            }
            kept
        });
    }

    fn finish_run(&mut self, run: u64, follow_up: Option<&str>, receipts: &HashSet<String>) {
        self.remove_saved(receipts);
        for item in &mut self.items {
            if matches!(item.payload, Payload::Steer { run: target, .. } if target == run)
                || (follow_up == Some(item.id.as_str()) && item.delivery == Delivery::Claimed)
            {
                item.delivery = Delivery::NeedsReview;
            }
        }
    }
}

/// Follow-up mutations serialize with starts under the thread lock; steering
/// claims serialize with withdrawals under the run's steering lock. Callers
/// acquire either outer lock before the journal lock, never the reverse.
pub(super) struct Outbox {
    path: PathBuf,
    threads: BTreeMap<SessionId, Queue>,
    /// The latest items of each thread known saved, so a client whose view
    /// of the conversation is behind can tell them from withdrawn ones.
    delivered: BTreeMap<SessionId, Vec<String>>,
}

const DELIVERED: usize = 64;

impl Outbox {
    pub fn open(path: PathBuf, sessions: &Sessions) -> Result<Self> {
        let mut threads: BTreeMap<SessionId, Queue> = match fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("invalid host outbox journal")?,
            Err(e) if e.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => return Err(e).context("reading host outbox journal"),
        };
        let mut changed = false;
        for (id, queue) in &mut threads {
            if queue
                .items
                .iter()
                .any(|item| item.delivery != Delivery::Pending && item.receipt.is_some())
            {
                let before = queue.items.len();
                queue.remove_saved(&saved_receipts(sessions, id));
                changed |= before != queue.items.len();
            }
            for item in &mut queue.items {
                // Old run IDs are never reassigned. Untouched steering is
                // retained for review, not injected into another run.
                if item.delivery == Delivery::Claimed
                    || item.delivery == Delivery::Pending
                        && matches!(item.payload, Payload::Steer { .. })
                {
                    item.delivery = Delivery::NeedsReview;
                    changed = true;
                } else if item.delivery == Delivery::Pending && item.receipt.is_none() {
                    item.receipt = Some(new_receipt()?);
                    changed = true;
                }
            }
        }
        let delivered = threads
            .iter_mut()
            .map(|(id, queue)| (id.clone(), std::mem::take(&mut queue.delivered)))
            .filter(|(_, items)| !items.is_empty())
            .collect();
        threads.retain(|_, queue| queue.paused || !queue.items.is_empty());
        if changed {
            crate::fsio::write_atomic(&path, serde_json::to_vec(&threads)?)
                .context("recovering host outbox journal")?;
        }
        Ok(Self {
            path,
            threads,
            delivered,
        })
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
        let delivered = std::mem::take(&mut queue.delivered);
        if !delivered.is_empty() {
            let known = self.delivered.entry(id.clone()).or_default();
            known.extend(delivered);
            known.drain(..known.len().saturating_sub(DELIVERED));
        }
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
    /// Items no longer listed because the conversation holds them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub delivered: Vec<String>,
}

/// What a client asks of the outbox.
#[derive(Debug, Default, Clone, Copy, Serialize, Deserialize)]
pub(crate) struct Shown {
    /// List claimed items too, for a client that hides each once it draws
    /// it in the conversation. Older clients would show them twice.
    #[serde(default)]
    pub claimed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
    pub fn accept(&self, id: String, run: u64, message: Steer) -> Result<Option<String>> {
        lock(&self.store).change(&self.thread, |q| {
            if !q.enqueue(id, Payload::Steer { run, message })? {
                return Ok(None);
            }
            Ok(q.items.last().and_then(|item| item.receipt.clone()))
        })
    }

    pub fn withdraw(&self, id: &str) -> Result<bool> {
        lock(&self.store).change(&self.thread, |q| Ok(q.withdraw(id)))
    }

    pub fn claim(&self, run: u64, messages: &[crate::steer::Steering]) -> Result<()> {
        let ids: Vec<_> = messages
            .iter()
            .filter_map(|m| m.outbox_entry.as_ref().map(|(id, _)| id.as_str()))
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
    fn view(&self, id: &SessionId, shown: Shown) -> View {
        let queue = self.threads.get(id);
        View {
            paused: queue.is_some_and(|queue| queue.paused),
            items: queue
                .into_iter()
                .flat_map(|queue| &queue.items)
                .filter(|item| shown.claimed || item.delivery != Delivery::Claimed)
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
            delivered: match shown.claimed {
                true => self.delivered.get(id).cloned().unwrap_or_default(),
                false => Vec::new(),
            },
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

    pub(crate) fn outbox(&self, id: &SessionId, shown: Shown) -> View {
        lock(&self.outbox).view(id, shown)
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

    pub(super) fn outbox_claim(&self, thread: &SessionId, id: &str) -> Option<(String, String)> {
        let store = lock(&self.outbox);
        let item = store
            .threads
            .get(thread)?
            .items
            .iter()
            .find(|item| item.id == id)?;
        Some((item.id.clone(), item.receipt.clone()?))
    }

    pub(super) fn finish_outbox_run(&self, id: &SessionId, run: &super::Run, discarded: bool) {
        let run_id = run.id().0;
        let follow_up = run.outbox_claim().map(|(id, _)| id);
        let queue = lock(&self.outbox).get(id);
        if follow_up.is_none()
            && !queue.items.iter().any(|item| matches!(item.payload, Payload::Steer { run: target, .. } if target == run_id))
        {
            return;
        }
        let receipts = saved_receipts(&self.sessions, id);
        if let Err(error) = lock(&self.outbox).change(id, |q| {
            if discarded && let Some(claimed) = follow_up {
                // The user took this prompt back to edit it.
                q.items.retain(|item| item.id != claimed);
            }
            q.finish_run(run_id, follow_up, &receipts);
            Ok(())
        }) {
            tracing::error!(%error, "could not reconcile queued messages");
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
        let started = match self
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
                while let Some(event) = events.next().await {
                    if matches!(event.event, Event::End { .. }) {
                        return; // The host has already reconciled the saved conversation.
                    }
                }
                true
            }
            Err(error) => {
                tracing::warn!(%error, "queued reply did not start");
                false
            }
        };
        let receipts = saved_receipts(&self.sessions, &thread);
        let mut store = lock(&self.outbox);
        if let Err(error) = store.change(&thread, |q| {
            q.remove_saved(&receipts);
            if let Some(item) = q
                .items
                .iter_mut()
                .find(|item| item.id == id && item.delivery == Delivery::Claimed)
            {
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

// Rig's text blocks round-trip opaque native metadata. User and tool text
// is sent from the canonical `text`, so the receipt is not part of the prompt.
pub(crate) fn receipt_text(value: String, entry: Option<(&str, &str)>) -> Text {
    let mut text = Text::new(value);
    if let Some((id, receipt)) = entry {
        text.native = Some(Native {
            item: serde_json::json!({"hey_outbox_receipt": receipt, "hey_outbox_id": id}),
            fingerprint: Fingerprint::of(&text.text),
            baseline: None,
            edited: false,
            blob_slot: None,
        });
    }
    text
}

/// The outbox item `text` was, if it was queued.
pub(crate) fn queued_id(text: &Text) -> Option<&str> {
    text.native.as_ref()?.item.get("hey_outbox_id")?.as_str()
}

/// The outbox items `messages` hold.
pub(crate) fn queued_in(messages: &[Message]) -> Vec<String> {
    messages
        .iter()
        .flat_map(|message| noted_in(message, queued_id))
        .map(str::to_owned)
        .collect()
}

fn saved_receipts(sessions: &Sessions, id: &SessionId) -> HashSet<String> {
    match sessions.full_messages(id) {
        Ok(messages) => messages
            .iter()
            .flat_map(receipts_in)
            .map(str::to_owned)
            .collect(),
        Err(error) => {
            tracing::warn!(thread = id.as_str(), %error, "cannot verify outbox deliveries");
            HashSet::new()
        }
    }
}

fn receipts_in(message: &Message) -> impl Iterator<Item = &str> {
    fn receipt(text: &Text) -> Option<&str> {
        text.native
            .as_ref()?
            .item
            .get("hey_outbox_receipt")?
            .as_str()
    }
    noted_in(message, receipt)
}

fn noted_in(message: &Message, note: fn(&Text) -> Option<&str>) -> impl Iterator<Item = &str> {
    let Message::User { content } = message else {
        return Vec::new().into_iter();
    };
    let mut notes = Vec::new();
    for part in content {
        match part {
            UserContent::Text(text) => notes.extend(note(text)),
            UserContent::ToolResult(result) => {
                notes.extend(result.content.iter().filter_map(|part| match part {
                    ToolResultContent::Text(text) => note(text),
                    _ => None,
                }))
            }
            _ => (),
        }
    }
    notes.into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restart_preserves_fifo_but_does_not_repeat_an_ambiguous_claim() -> Result<()> {
        let nonce = getrandom::u64().expect("test directory nonce");
        let dir = std::env::temp_dir().join(format!("hey-outbox-test-{nonce}"));
        let path = dir.join("outbox.json");
        let sessions = Sessions::open(dir.join("sessions"), None)?;
        let thread: SessionId = "20261216-061207708".parse().expect("test thread ID");
        let mut store = Outbox::open(path.clone(), &sessions)?;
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
                .view(&thread, Shown::default())
                .items
                .iter()
                .map(|row| row.id.as_str())
                .collect::<Vec<_>>(),
            ["second", "third"],
            "a dispatched follow-up is not a waiting message"
        );
        // Simulate an interrupted answer that saved the user's prompt, then
        // a crash before the queue was updated. Identical wording in a
        // different submission is not evidence of that submission's delivery.
        let sent = Message::User {
            content: vec![UserContent::Text(receipt_text(
                "next".into(),
                first.receipt.as_deref().map(|receipt| ("first", receipt)),
            ))],
        };
        assert!(sessions.append(&thread, 0, vec![sent])?);
        let mut restored = Outbox::open(path.clone(), &sessions)?;
        assert_eq!(
            restored.view(&thread, Shown::default()).items[0].id,
            "second"
        );
        let second = restored
            .change(&thread, |queue| Ok(queue.claim_follow_up()))?
            .unwrap();
        assert_eq!(second.id, "second");
        let mut restored = Outbox::open(path, &sessions)?;
        let view = restored.view(&thread, Shown::default());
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
    async fn claimed_steering_is_listed_until_saved_and_recoverable() -> Result<()> {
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
        let sessions = Sessions::open(dir.join("sessions"), None)?;
        let thread: SessionId = "20261216-061207708".parse().expect("test thread ID");
        let store = Arc::new(Mutex::new(Outbox::open(path.clone(), &sessions)?));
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
                    outbox_entry: None,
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
            .memory(sessions.store())
            .add_hook(crate::steer::Delivery(run.clone()))
            .build();
        let mut stream = agent.prompt("start").conversation(thread.as_str()).stream();
        let mut steps = super::super::run::Steps::default();
        while let Some(item) = stream.next().await {
            let item = item.expect("mock reply streams");
            if matches!(item, MultiTurnStreamItem::ToolResult { .. }) {
                assert_eq!(
                    lock(&store).get(&thread).items[0].delivery,
                    Delivery::Claimed
                );
                assert!(queue("second")?);
                assert!(steps.events(item).iter().any(|event| {
                    matches!(event, Event::Steered { prompt, queued }
                        if prompt == "same text" && queued.as_deref() == Some("first"))
                }));
                break;
            }
        }
        let view = lock(&store).view(&thread, Shown::default());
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
        assert!(
            lock(&store)
                .view(&thread, Shown::default())
                .items
                .is_empty()
        );
        let claimed = Shown { claimed: true };
        let listed = lock(&store).view(&thread, claimed);
        assert_eq!(
            listed
                .items
                .iter()
                .map(|row| (row.id.as_str(), row.state))
                .collect::<Vec<_>>(),
            [("first", Delivery::Claimed), ("second", Delivery::Claimed)],
            "a claimed message stays listed for the client to hide once drawn"
        );
        assert!(listed.delivered.is_empty());
        run.show_prompt_steers(&waiting);

        let recovered = Outbox::open(path.clone(), &sessions)?.view(&thread, Shown::default());
        assert_eq!(recovered.items.len(), 1);
        assert_eq!(recovered.items[0].id, "second");
        assert_eq!(recovered.items[0].state, Delivery::NeedsReview);

        // Saving just the second steering prompt (as keep() does on an
        // interrupted answer) is sufficient; no successful answer is needed.
        let held = sessions.messages(&thread)?.len();
        assert!(sessions.append(&thread, held, vec![crate::steer::message(waiting)])?);
        lock(&store).change(&thread, |q| {
            q.finish_run(run.id().0, None, &saved_receipts(&sessions, &thread));
            Ok(())
        })?;
        let listed = lock(&store).view(&thread, claimed);
        assert!(listed.items.is_empty());
        assert_eq!(listed.delivered, ["first", "second"]);
        assert_eq!(
            queued_in(&sessions.messages(&thread)?),
            ["first", "second"],
            "saved messages name the items they were"
        );
        assert!(
            Outbox::open(path, &sessions)?
                .view(&thread, Shown::default())
                .items
                .is_empty()
        );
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
        let sessions = Sessions::open(dir.join("sessions"), None)?;
        let thread: SessionId = "20261216-061207708".parse().expect("test thread ID");
        let mut store = Outbox::open(path.clone(), &sessions)?;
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
        let mut restored = Outbox::open(path, &sessions)?;
        let saved = restored.get(&thread);
        assert_eq!(saved.items.len(), 1);
        assert_eq!(saved.items[0].id, "first");
        assert_eq!(saved.items[0].delivery, Delivery::NeedsReview);
        assert!(
            restored
                .change(&thread, |q| Ok(q.claim_follow_up()))?
                .is_none()
        );
        assert_eq!(restored.get(&thread).items.len(), 1);
        fs::remove_dir_all(dir)?;
        Ok(())
    }
}
