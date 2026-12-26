/* -------------------------------------------------------------------------- */
/*                                  focus.rs                                  */
/* -------------------------------------------------------------------------- */

//! Whether the user is looking at this terminal, and at which conversation,
//! told to the host so it alerts nobody of what they saw. Terminals report
//! focus only while asked to, and only while keys are read, as a report
//! would otherwise be echoed. One that never does counts as focused for a
//! while after each key.

use std::io::{IsTerminal, stdout};
use std::sync::{LazyLock, Mutex, PoisonError};
use std::time::{Duration, Instant};

use crossterm::event::{DisableFocusChange, EnableFocusChange, Event};
use tokio::sync::watch;
use tokio::task::AbortHandle;

use crate::backend::Backend;
use crate::protocol::Presence;
use crate::sessions::SessionId;

/// How often the host hears again that this terminal is focused, well
/// within the time it takes that for true.
const RENEW: Duration = Duration::from_secs(10);
/// How long after a key a terminal that does not report focus has it.
const IDLE: Duration = Duration::from_secs(300);
const TIMEOUT: Duration = Duration::from_secs(5);

static STATE: LazyLock<watch::Sender<State>> = LazyLock::new(|| watch::Sender::new(State::new()));
static REPORTER: Mutex<Option<AbortHandle>> = Mutex::new(None);

struct State {
    /// Tells this terminal from the host's other clients.
    client: String,
    /// What the terminal last reported, if it does.
    reported: Option<bool>,
    /// When a key was last pressed; none before [`follow`].
    input: Option<Instant>,
    thread: Option<SessionId>,
    left: bool,
}

impl State {
    fn new() -> Self {
        let id = getrandom::u64().unwrap_or_else(|_| u64::from(std::process::id()));
        Self {
            client: format!("{id:016x}"),
            reported: None,
            input: None,
            thread: None,
            left: false,
        }
    }

    fn focused(&self, now: Instant) -> bool {
        let recent = || {
            self.input
                .is_some_and(|at| now.saturating_duration_since(at) < IDLE)
        };
        !self.left && self.reported.unwrap_or_else(recent)
    }

    fn saw(&mut self, event: &Event, now: Instant) {
        match event {
            Event::FocusGained => self.reported = Some(true),
            Event::FocusLost => self.reported = Some(false),
            Event::Key(_) | Event::Paste(_) => {
                self.input = Some(now);
                // A report can be missed between two reads.
                self.reported = self.reported.map(|_| true);
            }
            _ => {}
        }
    }

    fn presence(&self, now: Instant) -> Presence {
        let focused = self.focused(now);
        Presence {
            client: self.client.clone(),
            focused,
            thread: self.thread.clone().filter(|_| focused),
        }
    }
}

/// Changes the state, waking the reporter only if the host should know.
fn update(change: impl FnOnce(&mut State, Instant)) {
    STATE.send_if_modified(|state| {
        let now = Instant::now();
        let before = state.presence(now);
        change(state, now);
        state.presence(now) != before
    });
}

/// Takes note of what an input event says of the focus.
pub fn saw(event: &Event) {
    update(|state, now| state.saw(event, now));
}

/// Asks the terminal to report focus, or no longer. Only in raw mode.
pub fn reports(on: bool) {
    _ = match on {
        true => crossterm::execute!(stdout(), EnableFocusChange),
        false => crossterm::execute!(stdout(), DisableFocusChange),
    };
}

/// Stops the reports while another program has the terminal, which may
/// leave them off.
pub fn lend() {
    reports(false);
    update(|state, _| state.reported = None);
}

pub fn focused() -> bool {
    STATE.borrow().focused(Instant::now())
}

/// Whether the user is known to look elsewhere; never so for output that
/// goes to no terminal.
pub fn away() -> bool {
    let state = STATE.borrow();
    state.input.is_some() && !state.focused(Instant::now())
}

/// Sets the conversation on screen, if any.
pub fn show(thread: Option<SessionId>) {
    update(|state, _| state.thread = thread);
}

/// Another conversation, or none, on screen until dropped.
pub struct Showing(Option<SessionId>);

impl Showing {
    pub fn new(thread: Option<SessionId>) -> Self {
        let before = STATE.borrow().thread.clone();
        show(thread);
        Self(before)
    }
}

impl Drop for Showing {
    fn drop(&mut self) {
        show(self.0.take());
    }
}

/// Keeps `backend` told of this terminal from now on, in place of the host
/// before it. The user just launched hey or typed a command, so is here.
pub fn follow(backend: Backend) {
    if !stdout().is_terminal() {
        return;
    }
    update(|state, now| state.input = Some(now));
    replace(Some(tokio::spawn(report(backend)).abort_handle()));
}

/// Tells `backend` this terminal is closing.
pub async fn leave(backend: &Backend) {
    if !replace(None) {
        return;
    }
    update(|state, _| state.left = true);
    let presence = STATE.borrow().presence(Instant::now());
    tell(backend, &presence).await;
}

/// Whether there was a reporter.
fn replace(reporter: Option<AbortHandle>) -> bool {
    let mut current = REPORTER.lock().unwrap_or_else(PoisonError::into_inner);
    let old = std::mem::replace(&mut *current, reporter);
    old.inspect(AbortHandle::abort).is_some()
}

async fn report(backend: Backend) {
    let mut state = STATE.subscribe();
    let mut told = None;
    loop {
        let presence = state.borrow_and_update().presence(Instant::now());
        if presence.focused || told.as_ref() != Some(&presence) {
            tell(&backend, &presence).await;
            told = Some(presence);
        }
        tokio::select! {
            _ = state.changed() => {}
            () = tokio::time::sleep(RENEW) => {}
        }
    }
}

async fn tell(backend: &Backend, presence: &Presence) {
    // Only alerts depend on it, and it is said again soon.
    match tokio::time::timeout(TIMEOUT, backend.present(presence)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::debug!(%error, "cannot tell the host of the focus"),
        Err(_) => tracing::debug!("telling the host of the focus timed out"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

    #[test]
    fn reports_decide_and_keys_stand_in_for_them() {
        let start = Instant::now();
        let key = Event::Key(KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE));
        let mut state = State::new();
        state.thread = Some("mine".parse().unwrap());
        assert!(!state.focused(start));

        state.saw(&key, start);
        assert!(state.focused(start));
        assert!(!state.focused(start + IDLE), "no reports and no keys");

        state.saw(&Event::FocusGained, start);
        assert!(state.focused(start + IDLE), "reported");
        assert!(state.presence(start).thread.is_some());

        state.saw(&Event::FocusLost, start);
        assert!(!state.focused(start));
        assert_eq!(state.presence(start).thread, None);
        state.saw(&key, start);
        assert!(state.focused(start), "a key only reaches a focused one");
        state.left = true;
        assert!(!state.focused(start));
    }
}
