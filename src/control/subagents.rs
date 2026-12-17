/* -------------------------------------------------------------------------- */
/*                            control/subagents.rs                            */
/* -------------------------------------------------------------------------- */

//! `subagent_view`: the user's `/view <agent>` for the agent. Starting and
//! following up with subagents use `spawn_agents` and `resume_agent`; this reads what they did,
//! including one that is still working.

use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Context, SUBAGENTS, failed, invalid, tail};
use crate::protocol::{AgentInfo, Event};
use crate::transcript;

const READ_CHARS: usize = 8_000;
const READ_MAX: usize = 40_000;
const RESULT_CHARS: usize = 1_500;

const GUIDANCE: &str = "Looks at the subagents you started in this conversation, as the user's \
`/outline <agent>` does. `list` gives each with its id, label and whether it works now. `read` \
gives what one said and did (`agent` is its id or words of its label): its conversation, and \
for one still working, the task and the steps so far. `detail` adds the tool calls and results. \
Use `spawn_agents` to start one and `resume_agent` to follow up while its conversation is in memory. \
For saved task reports, including after a host restart, use `join_agents`. To choose their model or \
thinking, use `settings`.";

pub struct Subagents {
    pub ctx: Arc<Context>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    List,
    Read,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub action: Action,
    /// `read`: the subagent's id, or words of its label.
    #[serde(default)]
    pub agent: Option<String>,
    /// `read`: how many of the last characters to give; default 8000, at most 40000.
    #[serde(default)]
    pub last_chars: Option<usize>,
    /// `read`: include tool calls and results.
    #[serde(default)]
    pub detail: bool,
}

/// The subagent `query` names: by id, else the best match of its label.
pub fn find<'a>(roster: &'a [AgentInfo], query: &str) -> Option<&'a AgentInfo> {
    let query = query.trim();
    roster
        .iter()
        .find(|info| info.agent.as_str() == query)
        .or_else(|| {
            let lower = query.to_lowercase();
            roster
                .iter()
                .find(|info| info.label.to_lowercase().contains(&lower))
        })
}

impl Tool for Subagents {
    const NAME: &'static str = SUBAGENTS;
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
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let roster = host.subagents(&self.ctx.thread);
        match args.action {
            Action::List => match roster.is_empty() {
                true => Ok(
                    "No subagents have worked in this conversation since the host started.".into(),
                ),
                false => Ok(roster
                    .iter()
                    .map(|info| {
                        format!(
                            "{}  {}{}",
                            info.agent,
                            info.label,
                            if info.working { "  (working now)" } else { "" }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("\n")),
            },
            Action::Read => {
                let query = args
                    .agent
                    .as_deref()
                    .filter(|query| !query.trim().is_empty())
                    .ok_or_else(|| invalid("`read` needs `agent`; `list` shows them"))?;
                let info = find(&roster, query).ok_or_else(|| {
                    invalid(format!("no subagent matches {query:?}; `list` shows them"))
                })?;
                let snapshot = host
                    .subagent(&self.ctx.thread, &info.agent)
                    .ok_or_else(|| failed("the host no longer has this subagent"))?;
                let text = match args.detail {
                    true => transcript::detailed(&snapshot.messages, RESULT_CHARS),
                    false => transcript::thread(&snapshot.messages),
                };
                let mut out = format!("Subagent {} ({}):\n\n", info.agent, snapshot.label);
                if let Some(working) = &snapshot.working {
                    out.push_str(&format!(
                        "Working for {}s on: {}\nSteps so far: {}\n\n",
                        working.elapsed.as_secs(),
                        working.message,
                        steps(&working.steps)
                    ));
                }
                let wanted = args.last_chars.unwrap_or(READ_CHARS).clamp(1, READ_MAX);
                let (shown, left_out) = tail(&text, wanted);
                if left_out > 0 {
                    out.push_str(&format!(
                        "(the earlier {left_out} characters are left out; `last_chars` gives more)\n\n"
                    ));
                }
                out.push_str(shown);
                Ok(out)
            }
        }
    }
}

/// How many steps of each kind a task has taken so far.
fn steps(events: &[Event]) -> String {
    let calls = events
        .iter()
        .filter(|event| matches!(event, Event::ToolCall { .. }))
        .count();
    format!("{calls} tool call(s)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::protocol::AgentId;

    fn info(agent: &str, label: &str) -> AgentInfo {
        AgentInfo {
            agent: AgentId(agent.into()),
            label: label.into(),
            working: false,
        }
    }

    #[test]
    fn a_subagent_is_found_by_id_or_by_words_of_its_label() {
        let roster = [
            info("a1b2c3", "Finding the config loader"),
            info("d4e5f6", "Running tests"),
        ];
        assert_eq!(find(&roster, "d4e5f6").unwrap().label, "Running tests");
        assert_eq!(find(&roster, "CONFIG").unwrap().agent.as_str(), "a1b2c3");
        assert!(find(&roster, "deploy").is_none());
    }
}
