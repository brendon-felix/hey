/* -------------------------------------------------------------------------- */
/*                               clipboard_tool.rs                            */
/* -------------------------------------------------------------------------- */

//! The `clipboard` tool: reads what is on the clipboard of the machine it
//! runs on, so the agent can use what the user copied. A tool of every
//! machine, so it runs on the user's own through a remote host, where the
//! clipboard they mean is. Writing is the user's terminal's, as `/copy`.

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use rig_tools::process::Launcher;
use schemars::JsonSchema;
use serde::Deserialize;

pub const NAME: &str = "clipboard";

/// The most text given back, so a huge paste cannot fill the context.
const MAX_CHARS: usize = 60_000;

pub struct Clipboard;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {}

impl Tool for Clipboard {
    const NAME: &'static str = NAME;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Reads the text on the system clipboard, as the user's paste does. Use it when the user \
         says to use what they copied. To put something on their clipboard, use `terminal` \
         `copy_text`."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        _: Args,
    ) -> Result<String, ToolExecutionError> {
        let text = rig_tools::blocking(|| {
            rig_tools::clipboard::read_text(&Launcher::default())
                .map_err(|error| ToolExecutionError::new(ToolErrorKind::Other, error.to_string()))
        })
        .await?;
        if text.trim().is_empty() {
            return Ok("The clipboard holds no text.".into());
        }
        match text.char_indices().nth(MAX_CHARS) {
            Some((at, _)) => Ok(format!(
                "{}\n… (the clipboard holds {} more characters)",
                &text[..at],
                text[at..].chars().count()
            )),
            None => Ok(text),
        }
    }
}
