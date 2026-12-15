//! Explicit desktop alerts, as distinct from the REPL's terminal status.

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

pub const NAME: &str = "desktop_notify";

pub struct Notify;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// A short, neutral title (up to 80 characters).
    pub title: String,
    /// What changed or needs attention (up to 240 characters). No secrets or internal details.
    pub message: String,
}

impl Tool for Notify {
    const NAME: &'static str = NAME;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Send an OS-level desktop notification without needing a terminal. Use only for an \
         explicitly requested alert, a meaningful change an unattended task was asked to watch, \
         or a timely decision that needs the user's attention. Never notify for routine replies, \
         progress, or 'nothing changed'. Combine related changes into one alert. Use the user's \
         machine if connected, not a headless remote host. Notifications may appear on the lock \
         screen: keep them neutral and leave sensitive details in the thread."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(false)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let title = check("title", &args.title, 80)?;
        let message = check("message", &args.message, 240)?;
        crate::desktop_notification::send(title, message)
            .await
            .map_err(|error| ToolExecutionError::new(ToolErrorKind::Other, format!("{error:#}")))?;
        Ok("Submitted the notification to the desktop on this machine.".into())
    }
}

fn check<'a>(field: &str, value: &'a str, max: usize) -> Result<&'a str, ToolExecutionError> {
    let value = value.trim();
    if value.is_empty() || value.chars().any(char::is_control) || value.chars().count() > max {
        return Err(ToolExecutionError::invalid_args(format!(
            "{field} must be a single line of 1–{max} characters without control characters"
        )));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_notification_text_and_rejects_controls() {
        assert_eq!(check("title", " RAS update ", 80).unwrap(), "RAS update");
        assert!(check("title", "\n ", 80).is_err());
        assert!(check("message", "two\nlines", 240).is_err());
        assert!(check("message", "escape\x1b", 240).is_err());
        assert!(check("title", &"é".repeat(80), 80).is_ok());
        assert!(check("title", &"é".repeat(81), 80).is_err());
        assert!(!crate::permissions::plans_with(NAME));
    }
}
