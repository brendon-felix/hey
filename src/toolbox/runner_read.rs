//! A bounded text read through the host's enrolled runner broker.

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{
    Tool, ToolContext, ToolErrorKind, ToolExecutionError, ToolOutput, args_schema,
};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use crate::machine_runner;

pub(crate) const NAME: &str = "runner_read";

pub(super) struct RunnerRead(pub(super) Vec<String>);

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct Args {
    /// The exact name of an enrolled runner. This is not a client machine name.
    runner: String,
    /// The text file's path relative to the runner's enrolled workspace root.
    path: String,
}

impl Tool for RunnerRead {
    const NAME: &'static str = NAME;
    type Args = Args;
    type Output = ToolOutput;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        let runners = self
            .0
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", ");
        format!(
            "Read a text file on a named enrolled runner. Use a relative path inside that \
             runner's workspace, not a local path or a path relative to the active project. \
             Enrolled runners: {runners}."
        )
    }

    fn parameters(&self) -> Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(true)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<ToolOutput, ToolExecutionError> {
        machine_runner::read(&args.runner, &args.path)
            .await
            .map(ToolOutput::text)
            .map_err(|error| ToolExecutionError::new(ToolErrorKind::Other, format!("{error:#}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn runner_read_names_runners_and_requires_an_explicit_runner_and_path() {
        let tool = RunnerRead(vec!["desk".into(), "build-mac".into()]);
        let description = tool.description();
        assert!(description.contains("`desk`, `build-mac`"));
        let parameters = tool.parameters();
        let required = parameters["required"].as_array().unwrap();
        assert_eq!(required.len(), 2);
        assert!(required.contains(&json!("runner")));
        assert!(required.contains(&json!("path")));
        for args in [
            json!({"path": "README.md"}),
            json!({"runner": "desk"}),
            json!({"runner": "desk", "path": "README.md", "machine": "desk"}),
        ] {
            assert!(serde_json::from_value::<Args>(args).is_err());
        }
        assert!(tool.annotations().read_only());
    }

    #[test]
    fn runner_read_has_a_separate_confirm_by_default_rule() {
        use crate::config::Tools;
        use crate::permissions::{Origin, Permission, Permissions};

        let names = [(NAME, &Origin::Builtin), ("read", &Origin::Builtin)];
        let permissions = Permissions::resolve(names, &Tools::default());
        assert_eq!(permissions.get("read"), Permission::Allow);
        assert_eq!(
            permissions.get(crate::toolbox::canonical(NAME)),
            Permission::Confirm
        );
        let project = permissions.for_project(
            "example",
            [(NAME.to_owned(), Permission::Deny)].into_iter().collect(),
        );
        assert_eq!(project.get(NAME), Permission::Deny);
        assert_eq!(permissions.get(NAME), Permission::Confirm);
    }
}
