/* -------------------------------------------------------------------------- */
/*                               control/mod.rs                               */
/* -------------------------------------------------------------------------- */

//! The user's slash commands as tools, so they can ask for them in plain
//! language: browsing, resuming and forking conversations, messaging other
//! threads, copying, undoing, planning, goals, models, thinking, themes,
//! and listing what the agent has to work with.
//!
//! What only the terminal can do (copy to its clipboard, switch its theme,
//! clear it, exit) travels to it as an [`Event::Client`], which it carries out
//! once the answer ends. Everything else the host does at once.
//!
//! Tools are split by what they may do, as a tool is allowed or asked about
//! as a whole: those that only look or change the view are allowed by
//! default; those that start work or change files ask.

mod catalog;
mod connections;
mod misc;
mod settings;
mod subagents;
mod terminal;
mod threads;

use std::sync::{Arc, Weak};

use rig_core::tool::{ToolErrorKind, ToolExecutionError};

use crate::checkpoint::Turn;
use crate::host::{Host, Run};
use crate::notes::Notes;
use crate::protocol::{ClientAction, ClientInfo, Event, RunOptions, Surface};
use crate::sessions::SessionId;

pub use catalog::Catalog;
pub use connections::Connections;
pub use misc::{EnterPlan, Goal, Init, Undo};
pub use settings::Settings;
pub use subagents::Subagents;
pub use terminal::Terminal;
pub use threads::{ThreadMessage, Threads};

pub const THREADS: &str = "threads";
pub const THREAD_MESSAGE: &str = "thread_message";
pub const TERMINAL: &str = "terminal";
pub const UNDO: &str = "undo_changes";
pub const ENTER_PLAN: &str = "enter_plan";
pub const GOAL: &str = "goal";
pub const SETTINGS: &str = "settings";
pub const CATALOG: &str = "catalog";
pub const CONNECTIONS: &str = "conversation_connections";
pub const INIT: &str = "init_agents_md";
pub const SUBAGENTS: &str = "subagent_view";

/// The tools allowed without asking: they look, or change only what the
/// user sees or this conversation's own settings.
pub const ALLOWED: [&str; 9] = [
    THREADS,
    TERMINAL,
    ENTER_PLAN,
    GOAL,
    SETTINGS,
    CATALOG,
    INIT,
    SUBAGENTS,
    CONNECTIONS,
];

/// The tools that ask unless configured otherwise: they start work in
/// other threads, or put files back.
pub const ASKING: [&str; 2] = [THREAD_MESSAGE, UNDO];

/// The tools plan mode lets run: those that change nothing that matters.
pub const PLANNING: [&str; 7] = [
    THREADS,
    ENTER_PLAN,
    GOAL,
    SETTINGS,
    CATALOG,
    SUBAGENTS,
    CONNECTIONS,
];

/// Every tool here, for the host to give permissions to.
pub fn names() -> impl Iterator<Item = &'static str> {
    ALLOWED.into_iter().chain(ASKING)
}

/// What the tools of one run work with.
pub struct Context {
    pub host: Weak<Host>,
    pub run: Arc<Run>,
    pub thread: SessionId,
    pub notes: Arc<Notes>,
    /// The model and thinking this run answers with.
    pub options: RunOptions,
    pub surface: Surface,
    pub client: Option<ClientInfo>,
    /// The checkpoint of this answer, whose files `undo_changes` leaves alone.
    pub turn: Option<Arc<Turn>>,
}

impl Context {
    pub fn host(&self) -> Result<Arc<Host>, ToolExecutionError> {
        self.host
            .upgrade()
            .ok_or_else(|| failed("the host is shutting down"))
    }

    /// Has the terminal showing this conversation do `action` once the
    /// answer ends; refused where no terminal does.
    pub fn terminal(&self, action: ClientAction) -> Result<(), ToolExecutionError> {
        if self.surface.accepts_terminal_actions() {
            self.run.emit(Event::Client { action });
            Ok(())
        } else {
            Err(failed("this needs hey's interactive terminal"))
        }
    }
}

pub fn failed(text: impl Into<String>) -> ToolExecutionError {
    ToolExecutionError::new(ToolErrorKind::Other, text.into())
}

pub fn invalid(text: impl Into<String>) -> ToolExecutionError {
    ToolExecutionError::new(ToolErrorKind::InvalidArgs, text.into())
}

/// The last `max` characters of `text`, and how many were left out before.
pub fn tail(text: &str, max: usize) -> (&str, usize) {
    let total = text.chars().count();
    match total.checked_sub(max) {
        Some(skip) if skip > 0 => {
            let at = text.char_indices().nth(skip).map_or(0, |(at, _)| at);
            (&text[at..], skip)
        }
        _ => (text, 0),
    }
}

/// The first `max` characters of `text`, with a note of what was left out.
pub fn head(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((at, _)) => format!(
            "{}\n… ({} more characters)",
            &text[..at],
            text[at..].chars().count()
        ),
        None => text.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_and_head_cut_on_characters() {
        assert_eq!(tail("héllo wörld", 5), ("wörld", 6));
        assert_eq!(tail("short", 50), ("short", 0));
        assert_eq!(head("héllo wörld", 5), "héllo\n… (6 more characters)");
        assert_eq!(head("short", 50), "short");
    }

    #[test]
    fn plan_mode_allows_only_tools_that_are_allowed() {
        for tool in PLANNING {
            assert!(ALLOWED.contains(&tool), "{tool}");
        }
        for tool in ASKING {
            assert!(!PLANNING.contains(&tool), "{tool}");
        }
        assert_eq!(names().count(), ALLOWED.len() + ASKING.len());
    }
}
