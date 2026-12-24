//! Bounded non-interactive shell commands on explicitly enabled runners.

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{
    Tool, ToolContext, ToolErrorKind, ToolExecutionError, ToolOutput, args_schema,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

pub(crate) const NAME: &str = "runner_exec";

pub(super) struct RunnerExec(pub(super) Vec<String>);

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Args {
    /// The exact enrolled runner name, not a client machine name.
    runner: String,
    /// A command for the runner's shell: /bin/sh on Unix or Windows PowerShell on Windows.
    command: String,
    /// Maximum run time, from 1 to 120 seconds (default: 30).
    timeout_secs: Option<u64>,
}

impl Tool for RunnerExec {
    const NAME: &'static str = NAME;
    type Args = Args;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        format!(
            "Run a non-interactive shell command in the enrolled root of a named runner. Waits for \
             completion and returns bounded output and exit status; not a persistent shell. \
             The command runs with the runner account's filesystem and network access. \
             Host-enabled runners: {}.",
            self.0.join(", ")
        )
    }

    fn parameters(&self) -> Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(false)
            .with_destructive(true)
            .with_open_world(true)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<ToolOutput, ToolExecutionError> {
        crate::machine_runner::exec(&args.runner, &args.command, args.timeout_secs.unwrap_or(30))
            .await
            .map(ToolOutput::text)
            .map_err(|error| ToolExecutionError::new(ToolErrorKind::Other, format!("{error:#}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        config::Tools,
        permissions::{Origin, Permission, Permissions},
    };

    #[test]
    fn execution_has_separate_approval_and_is_not_read_only() {
        let permissions = Permissions::resolve([(NAME, &Origin::Builtin)], &Tools::default());
        assert_eq!(permissions.get(NAME), Permission::Confirm);
        assert!(!RunnerExec(vec!["desk".into()]).annotations().read_only());
    }
}
