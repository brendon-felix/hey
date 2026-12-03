/* -------------------------------------------------------------------------- */
/*                              control/terminal.rs                           */
/* -------------------------------------------------------------------------- */

//! `terminal`: what the user's `/copy`, `/copy-all`, `/open`, `/clear` and
//! `/exit` do. They are about the terminal showing the conversation, so the
//! host only asks it, and it does them once the answer ends.

use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Context, TERMINAL, invalid};
use crate::protocol::ClientAction;

const GUIDANCE: &str = "Does what only the user's hey terminal can, as their `/copy`, \
`/copy-all`, `/open`, `/clear` and `/exit` do; each happens once this answer ends.\n\
- `copy_reply`: puts your latest reply, as Markdown, on the user's clipboard. (Your reply is \
the one before this answer, as this one is not saved yet; to copy this one, use `copy_text`.)\n\
- `copy_all`: puts this whole conversation, as Markdown, on their clipboard.\n\
- `copy_text`: puts `text` on their clipboard; use it for something you wrote or found, such \
as a command or a snippet.\n\
- `open_markdown`: opens this conversation's Markdown file in their editor. To read the \
conversation yourself, including what a compaction replaced, use `threads` `export`.\n\
- `clear`: clears their screen.\n\
- `exit`: leaves hey. Only when the user asks to quit.\n\
To read what is on the user's clipboard, call `clipboard_read` with `machine` set to theirs. \
These need hey's interactive terminal, and fail elsewhere.";

pub struct Terminal {
    pub ctx: Arc<Context>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    CopyReply,
    CopyAll,
    CopyText,
    OpenMarkdown,
    Clear,
    Exit,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub action: Action,
    /// For `copy_text`: what to put on the clipboard.
    #[serde(default)]
    pub text: Option<String>,
}

impl Tool for Terminal {
    const NAME: &'static str = TERMINAL;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        GUIDANCE.into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let (action, told) = match args.action {
            Action::CopyReply => (
                ClientAction::Copy { all: false },
                "Copying the latest reply",
            ),
            Action::CopyAll => (ClientAction::Copy { all: true }, "Copying the conversation"),
            Action::CopyText => {
                let text = args
                    .text
                    .filter(|text| !text.is_empty())
                    .ok_or_else(|| invalid("`copy_text` needs `text`"))?;
                (ClientAction::CopyText { text }, "Copying the text")
            }
            Action::OpenMarkdown => (ClientAction::OpenMarkdown, "Opening the Markdown file"),
            Action::Clear => (ClientAction::Clear, "Clearing the screen"),
            Action::Exit => (ClientAction::Exit, "Exiting"),
        };
        self.ctx.terminal(action)?;
        Ok(format!("{told} once this answer ends."))
    }
}
