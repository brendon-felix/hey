/* -------------------------------------------------------------------------- */
/*                               repl/outbox.rs                               */
/* -------------------------------------------------------------------------- */

//! Messages sent while an answer is in progress, until it takes them: those
//! steering it, which the host hands the model at its next tool result, and
//! those queued, which each start an answer once the one before has ended.

use std::collections::{HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::host::outbox::{Delivery, Row, View};
use crate::render::{self, palette};

#[derive(Debug, Default)]
struct Messages {
    steering: Vec<String>,
    queued: VecDeque<String>,
    shared: Option<View>,
    /// The shared items on screen as part of the conversation.
    printed: HashSet<String>,
}

impl Messages {
    /// Whether `item` waits, rather than being on screen already. One the
    /// host could not deliver waits again, though it was printed.
    fn waits(&self, item: &Row) -> bool {
        item.state == Delivery::NeedsReview || !self.printed.contains(&item.id)
    }
}

/// Shared with the prompt, which shows what waits above the input.
#[derive(Debug, Clone, Default)]
pub struct Outbox(Arc<Mutex<Messages>>);

impl Outbox {
    /// Takes in what the host lists. An item it no longer does because the
    /// conversation holds it stays until [`Outbox::printed`].
    pub fn set_shared(&self, mut view: Option<View>) -> bool {
        let mut messages = self.lock();
        match (&mut view, messages.shared.take()) {
            (Some(view), Some(before)) => {
                let unprinted: Vec<_> = before
                    .items
                    .iter()
                    .filter(|item| {
                        view.delivered.contains(&item.id)
                            && !messages.printed.contains(&item.id)
                            && view.items.iter().all(|listed| listed.id != item.id)
                    })
                    .map(|item| Row {
                        state: Delivery::Claimed,
                        ..item.clone()
                    })
                    .collect();
                view.items.splice(..0, unprinted);
                messages.shared = Some(before);
            }
            (_, before) => messages.shared = before,
        }
        if messages.shared == view {
            return false;
        }
        messages.shared = view;
        true
    }

    /// The conversation on screen now shows the shared `items`.
    pub fn printed(&self, items: impl IntoIterator<Item = String>) {
        self.lock().printed.extend(items);
        // The prompt may have been drawn between the message and this.
        render::screen::repaint();
    }

    /// Forgets the shared outbox, as when another conversation is shown.
    pub fn forget_shared(&self) {
        let mut messages = self.lock();
        messages.shared = None;
        messages.printed.clear();
    }

    pub fn steering(&self, message: String) {
        self.lock().steering.push(message);
    }

    /// The model was handed `prompt`.
    pub fn steered(&self, prompt: &str) {
        let steering = &mut self.lock().steering;
        if let Some(at) = steering.iter().position(|message| message == prompt) {
            steering.remove(at);
        }
    }

    pub fn queue(&self, message: String) {
        self.lock().queued.push_back(message);
    }

    /// Queues `message` before the rest, to be sent first.
    pub fn queue_first(&self, message: String) {
        self.lock().queued.push_front(message);
    }

    pub fn next(&self) -> Option<String> {
        self.lock().queued.pop_front()
    }

    pub fn has_queued(&self) -> bool {
        !self.lock().queued.is_empty()
    }

    /// The messages steering, which the model will now not be handed, or
    /// which no longer concern this terminal.
    pub fn unsteered(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().steering)
    }

    /// What waits, in the order it is delivered: the messages steering,
    /// then those queued, and how many are steering.
    pub fn snapshot(&self) -> (Vec<String>, usize) {
        let messages = self.lock();
        let steering = messages.steering.len();
        let all = messages.steering.iter().chain(&messages.queued);
        (all.cloned().collect(), steering)
    }

    /// Replaces the queued messages.
    pub fn set_queued(&self, queued: impl IntoIterator<Item = String>) {
        self.lock().queued = queued.into_iter().collect();
    }

    /// Every message still waiting, oldest first: those steering, which the
    /// model will now not be handed, then those queued.
    pub fn take(&self) -> Vec<String> {
        let mut messages = self.lock();
        let queued = std::mem::take(&mut messages.queued);
        std::mem::take(&mut messages.steering)
            .into_iter()
            .chain(queued)
            .collect()
    }

    /// A row for each message, its first line cut to `width` columns.
    pub fn rows(&self, width: usize) -> Vec<String> {
        let palette = palette();
        let messages = self.lock();
        let steering = messages
            .steering
            .iter()
            .map(|message| ("↳ steering", message));
        let queued = messages
            .queued
            .iter()
            .map(|message| ("+ queued  ", message));
        let shared = messages.shared.iter().flat_map(|view| {
            view.items
                .iter()
                .filter(|item| messages.waits(item))
                .map(|item| {
                    let label = match item.state {
                        Delivery::NeedsReview => "! needs review",
                        Delivery::Claimed => "· delivering",
                        Delivery::Pending if item.kind == "steer" => "↳ steering",
                        Delivery::Pending if view.paused => "+ paused",
                        Delivery::Pending => "+ queued",
                    };
                    (label, &item.prompt)
                })
        });
        shared
            .chain(steering)
            .chain(queued)
            .map(|(label, message)| {
                let room = width.saturating_sub(label.chars().count() + 4);
                format!(
                    "  {} {}",
                    palette.muted.paint(label),
                    palette.input.paint(&render::clip(message, room))
                )
            })
            .collect()
    }

    fn lock(&self) -> MutexGuard<'_, Messages> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn view(items: &[(&str, Delivery)], delivered: &[&str]) -> Option<View> {
        Some(View {
            paused: false,
            items: items
                .iter()
                .map(|(id, state)| Row {
                    id: (*id).into(),
                    kind: "follow_up".into(),
                    prompt: "same text".into(),
                    state: *state,
                })
                .collect(),
            delivered: delivered.iter().map(|id| (*id).into()).collect(),
        })
    }

    #[test]
    fn a_shared_message_waits_until_it_is_printed_and_no_longer() {
        let outbox = Outbox::default();
        let shown = || outbox.rows(80).len();
        outbox.set_shared(view(
            &[("a", Delivery::Pending), ("b", Delivery::Pending)],
            &[],
        ));
        assert_eq!(shown(), 2);
        // Claimed, then saved, before this terminal printed it.
        outbox.set_shared(view(
            &[("a", Delivery::Claimed), ("b", Delivery::Pending)],
            &[],
        ));
        assert_eq!(shown(), 2);
        outbox.set_shared(view(&[("b", Delivery::Pending)], &["a"]));
        assert_eq!(shown(), 2);
        // Printing hides it at once, by ID rather than by its text.
        outbox.printed(["a".to_owned()]);
        assert_eq!(shown(), 1);
        outbox.set_shared(view(
            &[("a", Delivery::Claimed), ("b", Delivery::Pending)],
            &[],
        ));
        assert_eq!(shown(), 1);
        // Withdrawn, not delivered.
        outbox.set_shared(view(&[], &["a"]));
        assert_eq!(shown(), 0);
        // Printed, but its answer ended without saving it.
        outbox.set_shared(view(&[("a", Delivery::NeedsReview)], &[]));
        assert_eq!(shown(), 1);
    }
}
