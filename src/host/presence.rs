/* -------------------------------------------------------------------------- */
/*                              host/presence.rs                              */
/* -------------------------------------------------------------------------- */

//! Which clients the user is looking at, and what they show, so an answer
//! that ends in front of the user is read already and alerts nobody.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use crate::protocol::Presence;
use crate::sessions::SessionId;

/// How long a client counts as focused after it last said so, as one that
/// crashed or lost its connection never says otherwise. Clients repeat it
/// every 10 seconds.
const LEASE: Duration = Duration::from_secs(30);

/// The focused clients by ID, with what each shows and when it last said so.
#[derive(Default)]
pub struct Attention(Mutex<HashMap<String, (Option<SessionId>, Instant)>>);

impl Attention {
    pub fn update(&self, presence: Presence, now: Instant) {
        self.with(now, |focused| match presence.focused {
            true => _ = focused.insert(presence.client, (presence.thread, now)),
            false => _ = focused.remove(&presence.client),
        });
    }

    /// Whether any client is focused, whatever it shows.
    pub fn any(&self, now: Instant) -> bool {
        self.with(now, |focused| !focused.is_empty())
    }

    /// Whether a focused client shows `thread`.
    pub fn on(&self, thread: &SessionId, now: Instant) -> bool {
        self.with(now, |focused| {
            focused
                .values()
                .any(|(shown, _)| shown.as_ref() == Some(thread))
        })
    }

    fn with<T>(
        &self,
        now: Instant,
        work: impl FnOnce(&mut HashMap<String, (Option<SessionId>, Instant)>) -> T,
    ) -> T {
        let mut focused = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        focused.retain(|_, (_, at)| now.saturating_duration_since(*at) < LEASE);
        work(&mut focused)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_client_counts_until_it_loses_focus_or_goes_quiet() {
        let attention = Attention::default();
        let start = Instant::now();
        let mine: SessionId = "mine".parse().unwrap();
        let other: SessionId = "other".parse().unwrap();
        let says = |client: &str, focused, thread: Option<&SessionId>, now| {
            let presence = Presence {
                client: client.into(),
                focused,
                thread: thread.cloned(),
            };
            attention.update(presence, now);
        };
        assert!(!attention.any(start));

        says("terminal", true, Some(&mine), start);
        says("phone", true, None, start);
        assert!(attention.on(&mine, start) && !attention.on(&other, start));
        says("terminal", false, None, start);
        assert!(attention.any(start) && !attention.on(&mine, start));

        let later = start + LEASE / 2;
        says("phone", true, Some(&other), later);
        assert!(attention.on(&other, start + LEASE), "renewed");
        assert!(!attention.any(later + LEASE), "went quiet");
    }
}
