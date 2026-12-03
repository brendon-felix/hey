/* -------------------------------------------------------------------------- */
/*                               control/misc.rs                              */
/* -------------------------------------------------------------------------- */

//! `undo_changes`, `enter_plan`, `goal` and `init_agents_md`: the user's
//! `/undo`, `/plan`, `/goal` and `/init`.

use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{Context, ENTER_PLAN, GOAL, INIT, UNDO, failed, invalid};
use crate::protocol::{ClientAction, Event};

const UNDO_GUIDANCE: &str = "Puts back the files that earlier answers of this conversation \
changed, newest answer first, as the user's `/undo` does, leaving the conversation as it is. \
It covers files under the host's working directory changed by the file tools and the host's \
`shell`, not those on the user's machine, and not the changes you make in this answer. `preview` \
lists what each answer changed, without changing anything; `undo` puts back the newest answer's \
files and says which. Ask the user before undoing unless they asked for it.";

const PLAN_GUIDANCE: &str = "Enters plan mode, as the user's `/plan` does: from now on only \
tools that change nothing run (reading, searching, fetching, asking, subagents), until you present \
your plan with `exit_plan` and the user approves it. Use it when the user asks to plan before \
changing anything, or when a task is large or risky enough that they should agree to an approach \
first. Then investigate, and call `exit_plan` with the plan in Markdown: what you will change, \
where and how, in steps.";

const GOAL_GUIDANCE: &str = "Sets, shows or clears the goal this conversation works toward, as \
the user's `/goal` does: a condition that is judged after each answer, and until it is met, you \
are sent back to work with what is missing, up to a limit. Set one when the user gives a \
finishing condition to work until, such as \"all tests pass\". Clear it when it is met in a way \
the judge missed, too hard, or outdated, so you stop being sent back. A goal holds for this \
conversation's next messages too. `action`: `set` (with `condition`), `clear` or `show`.";

const INIT_GUIDANCE: &str = "Gives you the instructions for writing or updating the project's \
AGENTS.md, as the user's `/init` does. Call it when the user asks for an AGENTS.md, then follow \
what it returns, with your own tools.";

/// The tool that puts back files.
pub struct Undo {
    pub ctx: Arc<Context>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum UndoAction {
    Preview,
    Undo,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UndoArgs {
    pub action: UndoAction,
}

impl Tool for Undo {
    const NAME: &'static str = UNDO;
    type Args = UndoArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        UNDO_GUIDANCE.into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<UndoArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: UndoArgs,
    ) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        match args.action {
            UndoAction::Preview => {
                let answers = host
                    .undo_preview(&self.ctx.thread, self.ctx.turn.as_deref())
                    .map_err(|error| failed(error.to_string()))?;
                if answers.is_empty() {
                    return Ok("No earlier answer changed files that can be put back.".into());
                }
                let mut out = String::new();
                for (n, files) in answers.iter().enumerate() {
                    let which = match n {
                        0 => "Newest answer".to_owned(),
                        n => format!("{} answers back", n + 1),
                    };
                    out.push_str(&format!("{which} changed {} file(s):\n", files.len()));
                    for file in files {
                        out.push_str(&format!("  {file}\n"));
                    }
                }
                Ok(out)
            }
            UndoAction::Undo => {
                let Some(undone) = host
                    .undo_before(&self.ctx.thread, self.ctx.turn.as_deref())
                    .map_err(|error| failed(error.to_string()))?
                else {
                    return Ok("No earlier answer changed files that can be put back.".into());
                };
                let mut out = String::new();
                for path in &undone.restored {
                    out.push_str(&format!("restored {path}\n"));
                }
                for path in &undone.removed {
                    out.push_str(&format!("removed {path}\n"));
                }
                for failure in &undone.failed {
                    out.push_str(&format!("not undone: {failure}\n"));
                }
                out.push_str(&format!(
                    "Files only; the conversation is unchanged. {} earlier answer(s) can still be undone.",
                    undone.left
                ));
                Ok(out)
            }
        }
    }
}

/// The tool that enters plan mode.
pub struct EnterPlan {
    pub ctx: Arc<Context>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NoArgs {}

impl Tool for EnterPlan {
    const NAME: &'static str = ENTER_PLAN;
    type Args = NoArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        PLAN_GUIDANCE.into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<NoArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        _: NoArgs,
    ) -> Result<String, ToolExecutionError> {
        if self.ctx.notes.planning() {
            return Ok(
                "Already in plan mode; investigate, then present the plan with `exit_plan`.".into(),
            );
        }
        self.ctx.notes.set_planning(true);
        self.ctx.run.emit(Event::Plan { on: true });
        Ok(
            "Plan mode is on: only tools that change nothing run now. Investigate, then present \
            your plan with `exit_plan`; the user approves it before you change anything."
                .into(),
        )
    }
}

/// The tool that sets and clears the goal.
pub struct Goal {
    pub ctx: Arc<Context>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GoalAction {
    Set,
    Clear,
    Show,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GoalArgs {
    pub action: GoalAction,
    /// For `set`: the condition that, when met, ends the work, in a sentence.
    #[serde(default)]
    pub condition: Option<String>,
}

impl Tool for Goal {
    const NAME: &'static str = GOAL;
    type Args = GoalArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        GOAL_GUIDANCE.into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<GoalArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default().with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: GoalArgs,
    ) -> Result<String, ToolExecutionError> {
        let run = &self.ctx.run;
        match args.action {
            GoalAction::Show => Ok(match run.goal() {
                Some(goal) => format!("The goal: {goal}"),
                None => "No goal is set.".into(),
            }),
            GoalAction::Clear => {
                let had = run.goal().is_some();
                run.set_goal(None);
                // The terminal keeps it for the user's next messages; where none
                // does, the run's own is what counted.
                _ = self.ctx.terminal(ClientAction::SetGoal { goal: None });
                Ok(match had {
                    true => {
                        "The goal is cleared; this answer is no longer judged against it.".into()
                    }
                    false => "There was no goal.".into(),
                })
            }
            GoalAction::Set => {
                let condition = args
                    .condition
                    .map(|condition| condition.trim().to_owned())
                    .filter(|condition| !condition.is_empty())
                    .ok_or_else(|| invalid("`set` needs a `condition`"))?;
                run.set_goal(Some(condition.clone()));
                _ = self.ctx.terminal(ClientAction::SetGoal {
                    goal: Some(condition.clone()),
                });
                Ok(format!(
                    "The goal is set: {condition}. It is judged when you end your reply; until it \
                     is met you are sent back to work, up to the host's limit."
                ))
            }
        }
    }
}

/// The tool that gives the instructions for an AGENTS.md.
pub struct Init {
    pub ctx: Arc<Context>,
}

impl Tool for Init {
    const NAME: &'static str = INIT;
    type Args = NoArgs;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        INIT_GUIDANCE.into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<NoArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        _: NoArgs,
    ) -> Result<String, ToolExecutionError> {
        let cwd = self
            .ctx
            .client
            .as_ref()
            .and_then(|client| client.project.as_ref().map(|project| project.root.clone()))
            .map(|root| format!(" The user's project is at {root} on their machine."))
            .unwrap_or_default();
        Ok(format!("{}{cwd}", crate::instructions::INIT_PROMPT))
    }
}
