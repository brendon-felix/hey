/* -------------------------------------------------------------------------- */
/*                                  notes.rs                                  */
/* -------------------------------------------------------------------------- */

//! What a conversation keeps on the host besides its messages: whether it
//! is in plan mode, its goal, and the agent's todo list. Saved beside the
//! conversations, so they outlast the host.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::config::Thinking;
use crate::permissions::Permissions;

/// One item of the agent's todo list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Todo {
    /// What to do, in a few words.
    pub text: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    /// Also spelled as other agents' todo tools do.
    #[serde(alias = "completed", alias = "complete", alias = "cancelled")]
    Done,
}

impl TodoStatus {
    /// How a list shows it.
    pub fn mark(self) -> &'static str {
        match self {
            TodoStatus::Pending => "☐",
            TodoStatus::InProgress => "◐",
            TodoStatus::Done => "✔",
        }
    }
}

/// `todos` as a summary keeps them, in Markdown.
pub fn todo_section(todos: &[Todo]) -> Option<String> {
    if todos.is_empty() {
        return None;
    }
    let items: Vec<String> = todos
        .iter()
        .map(|todo| {
            let mark = match todo.status {
                TodoStatus::Pending => "[ ]",
                TodoStatus::InProgress => "[~]",
                TodoStatus::Done => "[x]",
            };
            format!("- {mark} {}", todo.text)
        })
        .collect();
    Some(format!("## Todo list\n{}", items.join("\n")))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Saved {
    #[serde(default)]
    plan: bool,
    #[serde(default)]
    todos: Vec<Todo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    goal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subagent_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    subagent_thinking: Option<Thinking>,
}

/// What the agent chose for its subagents in this conversation, over the
/// config's and its own.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Crew {
    pub model: Option<String>,
    pub thinking: Option<Thinking>,
}

/// A conversation's notes. Plan mode lives in its tool permissions, which
/// its subagents share, so their calls are held to it too.
pub struct Notes {
    file: Option<PathBuf>,
    permissions: Arc<Permissions>,
    todos: Mutex<Vec<Todo>>,
    /// The condition `/goal` set, which each answer works toward.
    goal: Mutex<Option<String>>,
    crew: Mutex<Crew>,
}

impl Notes {
    /// The notes saved in `file`, if any, applying plan mode to
    /// `permissions`; without a file, kept only in memory.
    pub fn load(file: Option<PathBuf>, permissions: Arc<Permissions>) -> Self {
        let saved: Saved = file
            .as_ref()
            .and_then(|file| std::fs::read_to_string(file).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        permissions.set_planning(saved.plan);
        Self {
            file,
            permissions,
            todos: Mutex::new(saved.todos),
            goal: Mutex::new(saved.goal),
            crew: Mutex::new(Crew {
                model: saved.subagent_model,
                thinking: saved.subagent_thinking,
            }),
        }
    }

    /// Reads only the saved tasks, without creating a live thread or changing its permissions.
    pub fn saved_todos(file: &std::path::Path) -> anyhow::Result<Vec<Todo>> {
        match std::fs::read_to_string(file) {
            Ok(text) => Ok(serde_json::from_str::<Saved>(&text)?.todos),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(error) => Err(error.into()),
        }
    }

    /// The model and thinking level chosen for this conversation's subagents.
    pub fn crew(&self) -> Crew {
        self.crew
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_crew(&self, crew: Crew) {
        *self.crew.lock().unwrap_or_else(PoisonError::into_inner) = crew;
        self.save();
    }

    pub fn planning(&self) -> bool {
        self.permissions.planning()
    }

    pub fn set_planning(&self, on: bool) {
        self.permissions.set_planning(on);
        self.save();
    }

    pub fn goal(&self) -> Option<String> {
        self.goal
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn set_goal(&self, goal: Option<String>) {
        *self.goal.lock().unwrap_or_else(PoisonError::into_inner) = goal;
        self.save();
    }

    pub fn todos(&self) -> Vec<Todo> {
        self.lock().clone()
    }

    pub fn set_todos(&self, todos: Vec<Todo>) {
        *self.lock() = todos;
        self.save();
    }

    fn save(&self) {
        let Some(file) = &self.file else {
            return;
        };
        let crew = self.crew();
        let saved = Saved {
            plan: self.planning(),
            todos: self.todos(),
            goal: self.goal(),
            subagent_model: crew.model,
            subagent_thinking: crew.thinking,
        };
        let json = match serde_json::to_vec(&saved) {
            Ok(json) => json,
            Err(error) => {
                tracing::warn!(file = %file.display(), %error, "cannot serialize a conversation's notes");
                return;
            }
        };
        if let Err(error) = crate::fsio::write_atomic(file, json) {
            tracing::warn!(file = %file.display(), %error, "cannot save a conversation's notes");
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Todo>> {
        self.todos.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notes_outlast_the_host() {
        let file = std::env::temp_dir().join(format!("hey-notes-test-{}.json", std::process::id()));
        let todos = vec![Todo {
            text: "write tests".into(),
            status: TodoStatus::InProgress,
        }];
        let notes = Notes::load(Some(file.clone()), Arc::default());
        notes.set_planning(true);
        notes.set_todos(todos.clone());
        notes.set_goal(Some("all tests pass".into()));
        let crew = Crew {
            model: Some("openai/mini".into()),
            thinking: Some(Thinking::Low),
        };
        notes.set_crew(crew.clone());

        let permissions = Arc::new(Permissions::default());
        assert_eq!(Notes::saved_todos(&file).unwrap(), todos);
        let again = Notes::load(Some(file.clone()), permissions.clone());
        assert!(permissions.planning(), "plan mode reaches the permissions");
        assert_eq!(again.todos(), todos);
        assert_eq!(again.crew(), crew);
        assert_eq!(again.goal().as_deref(), Some("all tests pass"));
        again.set_goal(None);
        assert_eq!(Notes::load(Some(file.clone()), permissions).goal(), None);
        assert_eq!(
            todo_section(&todos).as_deref(),
            Some("## Todo list\n- [~] write tests")
        );
        _ = std::fs::remove_file(file);
    }
}
