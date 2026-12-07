/* -------------------------------------------------------------------------- */
/*                               skills/tool.rs                               */
/* -------------------------------------------------------------------------- */

use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Skill, TOOL};

/// Lists or loads the skills the model may invoke.
pub struct Load {
    pub skills: Arc<[Skill]>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LoadArgs {
    /// A skill name to load. Omit it to list the available skills.
    pub name: Option<String>,
}

impl Tool for Load {
    const NAME: &'static str = TOOL;
    type Args = LoadArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Lists available skills when called without a name, or loads a named skill's instructions. \
         When the task matches a skill's description, load it before starting on the task and \
         follow what it returns."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<LoadArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: LoadArgs,
    ) -> Result<String, ToolExecutionError> {
        let available = || {
            self.skills
                .iter()
                .filter(|skill| skill.invocation == super::Invocation::Auto)
        };
        let Some(name) = args.name else {
            let skills: Vec<_> = available().collect();
            return Ok(if skills.is_empty() {
                "No model-invocable skills on this machine.".into()
            } else {
                super::catalog(skills)
            });
        };
        let Some(skill) = available().find(|skill| skill.name.as_str() == name) else {
            return Err(ToolExecutionError::new(
                ToolErrorKind::NotFound,
                format!("no available skill `{name}`; call `skill` without a name to list skills"),
            ));
        };
        skill
            .content()
            .map_err(|error| ToolExecutionError::new(ToolErrorKind::Other, format!("{error:#}")))
    }
}
