//! A live view of this run's named, tool-capable followers, separate from
//! submission metadata, the route table and runner enrollment.

use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use super::CONNECTIONS;
use crate::host::Run;
use crate::preamble::Submission;
use crate::route::Routes;

const GUIDANCE: &str = "Check how the run's initial turn was submitted (when known), which named machines \
are following this run to take client tool calls right now, and the run's ordinary tool routes \
and separately enrolled runners. Use before asserting a user's machine is connected or absent. \
Named followers can join or leave, and unnamed viewers are not listed. A follower is not evidence \
of who submitted the turn or which interface they used.";

pub struct Connections {
    pub run: Arc<Run>,
    pub submission: Submission,
    pub routes: Arc<Routes>,
}

impl Connections {
    fn snapshot(&self) -> Value {
        let mut read = crate::machine_runner::names();
        let mut exec = crate::machine_runner::exec_names();
        read.sort_unstable();
        exec.sort_unstable();
        json!({
            "turn_submission": self.submission,
            "live_tool_follower_machines": self.run.followed_machines(),
            "ordinary_tool_routing": self.routes.connection_catalog(),
            "runner_enrollment": { "runner_read": read, "runner_exec": exec },
            "notes": [
                "Only named tool-capable followers are tracked here; an empty list does not mean nobody is watching.",
                "Ordinary tool routes are set for this run. A host-or-live-follower tool defaults to the host; to try a live follower, explicitly name its machine. Client-only routes use the lending client. A route is not a guarantee of tool availability or permission on a particular follower.",
                "Runner enrollment is configuration, not online status, and is separate from the machine argument on ordinary tools. Use runner names only with the runner tools."
            ],
        })
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {}

impl Tool for Connections {
    const NAME: &'static str = CONNECTIONS;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        GUIDANCE.into()
    }

    fn parameters(&self) -> Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(&self, _context: &mut ToolContext, _args: Args) -> Result<String, Self::Error> {
        Ok(self.snapshot().to_string())
    }
}

#[cfg(test)]
mod tests {
    use rig_core::message::ToolName;
    use rig_core::tool::{DynamicTool, ToolOutput};

    use super::*;
    use crate::protocol::{ClientInfo, Lent, Machine, RunRequest, Surface};
    use crate::route::Target;

    fn request() -> RunRequest {
        serde_json::from_value(json!({ "prompt": "hello", "model": "model" })).unwrap()
    }

    fn tool(name: &str) -> DynamicTool {
        DynamicTool::new(
            ToolName::new(name).unwrap(),
            "",
            json!({"type": "object"}),
            |_| Box::pin(async { Ok(ToolOutput::text("")) }),
        )
    }

    #[test]
    fn live_followers_change_without_rewriting_android_submission_or_tool_routes() {
        let mut request = request();
        request.surface = Surface::Android;
        let run = Arc::new(Run::new("hello".into(), "model".into(), 0, || {}));
        let connections = Connections {
            run: run.clone(),
            // Android may report its surface without identifying its machine or lending tools.
            submission: Submission::from_request(&request, None, None, false),
            routes: Arc::new(Routes::host_only("fermi")),
        };
        let viewer = run.events(None, 0);
        assert_eq!(
            connections.snapshot()["live_tool_follower_machines"],
            json!([])
        );
        let turing = run.events(Some("turing".into()), 0);
        let second_turing = run.events(Some("turing".into()), 0);
        let joined = connections.snapshot();
        assert_eq!(
            joined["turn_submission"],
            json!({ "machine": null, "surface": "Android" })
        );
        assert_eq!(joined["live_tool_follower_machines"], json!(["turing"]));
        assert_eq!(
            joined["ordinary_tool_routing"]["host_or_live_follower_tools"],
            json!([])
        );
        assert!(joined["runner_enrollment"]["runner_read"].is_array());
        drop(turing);
        assert_eq!(
            connections.snapshot()["live_tool_follower_machines"],
            json!(["turing"])
        );
        drop(second_turing);
        let left = connections.snapshot();
        assert_eq!(left["live_tool_follower_machines"], json!([]));
        assert_eq!(left["turn_submission"], joined["turn_submission"]);
        drop(viewer);
    }

    #[test]
    fn late_follower_can_run_shared_tools_without_being_the_submitter() {
        let request = request();
        let run = Arc::new(Run::new("hello".into(), "model".into(), 0, || {}));
        let lent = Lent {
            machine: "laptop".into(),
            tools: vec![tool("shell").definition(), tool("other").definition()],
            deferred: None,
            shell: None,
        };
        let routes = Routes::new("fermi", &lent, &[tool("shell")]).with_run(run.clone());
        let connections = Connections {
            run: run.clone(),
            submission: Submission::from_request(&request, Some("laptop"), None, false),
            routes: Arc::new(routes),
        };
        let _laptop = run.events(Some("laptop".into()), 0);
        let _turing = run.events(Some("turing".into()), 0);
        let joined = connections.snapshot();
        assert_eq!(
            joined["turn_submission"],
            json!({ "machine": "laptop", "surface": "unknown" })
        );
        assert_eq!(
            joined["live_tool_follower_machines"],
            json!(["laptop", "turing"])
        );
        assert_eq!(
            joined["ordinary_tool_routing"],
            json!({
                "default_host": "fermi", "lending_client": "laptop",
                "host_or_live_follower_tools": ["shell"], "lending_client_only_tools": ["other"]
            })
        );
        assert_eq!(
            connections
                .routes
                .target_of("shell", r#"{"machine":"turing"}"#),
            Ok(Target::Client("turing".into()))
        );
    }

    #[test]
    fn legacy_requests_and_host_continuations_do_not_claim_an_interface() {
        let mut request = request();
        assert_eq!(request.surface, Surface::Unknown);
        assert!(
            serde_json::to_value(&request)
                .unwrap()
                .get("surface")
                .is_none()
        );
        let unknown = Submission::from_request(&request, None, None, false);
        assert!(unknown.machine.is_none());
        assert_eq!(unknown.surface, "unknown");
        let local = Submission::from_request(&request, None, Some("fermi"), false);
        assert_eq!(local.machine.as_deref(), Some("fermi"));

        request.surface = Surface::Repl;
        request.client = Some(ClientInfo {
            machine: Machine {
                hostname: Some("not-the-alias".into()),
                ..Machine::here(None)
            },
            remote: "remote".into(),
            url: "http://example.test/".into(),
            lent: None,
            skills: Vec::new(),
            project: None,
            theme: None,
        });
        let queued = Submission::from_request(&request, None, None, false);
        assert_eq!(queued.machine.as_deref(), Some("not-the-alias"));
        assert_eq!(queued.surface, "interactive terminal");
        let automatic = Submission::from_request(&request, None, None, true);
        assert!(automatic.machine.is_none());
        assert_eq!(automatic.surface, "host continuation");
        request.surface = Surface::Thread;
        let internal = Submission::from_request(&request, None, None, false);
        assert!(internal.machine.is_none());
        assert_eq!(internal.surface, "another conversation's agent");
    }
}
