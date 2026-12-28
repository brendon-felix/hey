/* -------------------------------------------------------------------------- */
/*                             subagents/spawn.rs                             */
/* -------------------------------------------------------------------------- */

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures::FutureExt;
use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

use super::tasks::Report;
use super::{Crew, Kind, Kinds, TOOL, Team, Turn};
use crate::config::Thinking;
use crate::hooks::{HookEvent, MAX_STOP_BLOCKS, Scope};
use crate::host::Run;
use crate::permissions::{Permissions, Reporter};
use crate::protocol::{AgentId, Ask, Decision, Event};
use crate::route::Kit;

/// Most agents one call starts.
const MAX_AGENTS: usize = 8;

/// Based on Zed's guidance for its `spawn_agent` tool.
const GUIDANCE: &str = "Starts subagents: agents that each work on one task with the tools you \
have, on the same machines, and reply with a report. Several tasks in one call run at the same \
time.

- A subagent does not see this conversation. Give each a self-contained message with all the \
context it needs (paths, the machine they are on, requirements, constraints) and say what to \
report.
- Pass `artifacts` with only the media handles this worker needs. No other media is forwarded.
- Delegate concrete, well-scoped tasks that materially advance the main task, not what one or two \
tool calls would do.
- Put independent tasks in one call so they run in parallel. Give agents that edit files disjoint \
sets of files.
- Do not repeat work you delegated: coordinate, and combine what the agents report.
- To follow up, call `resume_agent` with the returned agent ID and the new message. It remembers \
its earlier work until the host restarts.
- By default this waits for the reports. Set `wait: false` to get task IDs immediately, then use \
`join_agents` before ending your turn. Unfinished workers are interrupted when your turn ends. \
Task reports remain available in this conversation after the host restarts.";

/// The tool that starts subagents for a run, on the host, with the run's
/// tools.
#[derive(Clone)]
pub struct Spawn {
    pub crew: Arc<Crew>,
    pub team: Arc<Team>,
    pub kit: Kit,
    pub permissions: Arc<Permissions>,
    /// Workspace metadata already resolved by the parent run.
    pub workspace: Option<String>,
    pub model: String,
    pub thinking: Option<Thinking>,
    /// What the agent chose for its subagents, which wins over the above and
    /// may change while the run goes on.
    pub notes: Option<Arc<crate::notes::Notes>>,
    /// The kinds of agent a task may name as its `type`.
    pub kinds: Kinds,
    pub hooks: Option<Scope>,
    /// The project's `AGENTS.md` instructions, as the main agent has them.
    pub instructions: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SpawnArgs {
    /// The tasks, run at the same time.
    pub agents: Vec<TaskArgs>,
    /// Wait for reports (default true). False returns join handles for this turn's workers.
    #[serde(default = "wait_by_default")]
    pub wait: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TaskArgs {
    /// A few words shown to the user while it works, e.g. "Finding the config loader".
    #[serde(alias = "description")]
    pub label: String,
    /// What to do. A new agent knows nothing else, so give it all the context it needs; a
    /// follow-up needs only the new message.
    #[serde(alias = "prompt")]
    pub message: String,
    /// Media handles to share with this agent, in order (at most eight).
    #[serde(default)]
    #[schemars(length(max = 8))]
    pub artifacts: Vec<String>,
    /// The id of an agent from an earlier call, to continue its conversation; leave it out
    /// to start a new agent. Null or blank also starts a new agent.
    #[serde(default, deserialize_with = "nonblank_agent")]
    #[schemars(skip)]
    pub agent: Option<String>,
    /// The kind of agent to start, one of those the tool's description lists; leave it out
    /// for a general one. A follow-up keeps its agent's kind.
    #[serde(default, rename = "type", alias = "subagent_type")]
    pub kind: Option<String>,
}

/// Some model tool adapters fill unused optional strings with an empty value.
fn nonblank_agent<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<String>, D::Error> {
    Ok(Option::<String>::deserialize(deserializer)?.filter(|id| !id.trim().is_empty()))
}

fn wait_by_default() -> bool {
    true
}

fn storage_error(error: anyhow::Error) -> ToolExecutionError {
    ToolExecutionError::new(ToolErrorKind::Other, format!("{error:#}"))
}

impl Tool for Spawn {
    const NAME: &'static str = TOOL;
    type Args = SpawnArgs;
    type Output = Vec<Report>;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        describe(&self.kinds)
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<SpawnArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: SpawnArgs,
    ) -> Result<Vec<Report>, ToolExecutionError> {
        if args.agents.len() > MAX_AGENTS {
            return Err(ToolExecutionError::new(
                ToolErrorKind::InvalidArgs,
                format!("start at most {MAX_AGENTS} agents at once"),
            ));
        }
        self.launch(args.agents, args.wait).await
    }
}

pub struct Resume(pub Spawn);

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ResumeArgs {
    /// Exact ID from `spawn_agents` or `subagent_view`.
    pub agent_id: String,
    /// The new instruction or question; the agent has its original task.
    pub message: String,
    /// Wait for the report (default true). False returns a new task ID to join.
    #[serde(default = "wait_by_default")]
    pub wait: bool,
    /// Additional media handles to share with this agent, in order (at most eight).
    #[serde(default)]
    #[schemars(length(max = 8))]
    pub artifacts: Vec<String>,
}

impl Tool for Resume {
    const NAME: &'static str = super::RESUME;
    type Args = ResumeArgs;
    type Output = Report;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Follow up with a subagent whose conversation is still in memory. Use its agent ID and send only the new instruction or question. Set `wait: false` to get a new task ID for `join_agents`.".into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<ResumeArgs>()
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: ResumeArgs,
    ) -> Result<Report, ToolExecutionError> {
        let agent = AgentId(args.agent_id);
        let label = self
            .0
            .team
            .resumable(&agent)
            .map_err(ToolExecutionError::invalid_args)?;
        let mut reports = self
            .0
            .launch(
                vec![TaskArgs {
                    label,
                    message: args.message,
                    artifacts: args.artifacts,
                    agent: Some(agent.0),
                    kind: None,
                }],
                args.wait,
            )
            .await?;
        Ok(reports.remove(0))
    }
}

/// Read durable receipts and optionally wait for the still-running workers.
pub struct Join(pub Arc<Team>);

const MAX_JOIN: usize = 32;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JoinArgs {
    /// Exact task IDs from spawn/resume, not agent IDs. Omit to list up to 32 recent receipts.
    #[serde(default)]
    task_ids: Vec<String>,
    /// When listing without IDs, skip this many receipts, newest first.
    #[serde(default)]
    offset: usize,
    /// Wait for the specified tasks (default true). False checks without blocking.
    #[serde(default = "wait_by_default")]
    wait: bool,
}

impl Tool for Join {
    const NAME: &'static str = super::JOIN;
    type Args = JoinArgs;
    type Output = Vec<Report>;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Get subagent task reports from this conversation, including after a host restart. Omit `task_ids` to discover recent IDs and statuses without report text. Pass task IDs to wait for their final reports, or set `wait: false` to check without blocking. Pending tasks are interrupted, not rerun, if the turn ends or the host restarts.".into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<JoinArgs>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(true)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: JoinArgs,
    ) -> Result<Vec<Report>, ToolExecutionError> {
        if args.task_ids.is_empty() {
            return self
                .0
                .tasks
                .recent(args.offset, MAX_JOIN)
                .map_err(storage_error);
        }
        if args.offset != 0 {
            return Err(ToolExecutionError::invalid_args(
                "offset only applies when listing without task IDs",
            ));
        }
        if args.task_ids.len() > MAX_JOIN {
            return Err(ToolExecutionError::invalid_args(format!(
                "join at most {MAX_JOIN} tasks at once"
            )));
        }
        self.0
            .tasks
            .join(&args.task_ids, args.wait)
            .await
            .map_err(storage_error)
    }
}

impl Spawn {
    async fn launch(
        &self,
        args: Vec<TaskArgs>,
        wait: bool,
    ) -> Result<Vec<Report>, ToolExecutionError> {
        if args.is_empty() {
            return Ok(Vec::new());
        }
        let mut reports = Vec::with_capacity(args.len());
        let mut jobs = Vec::with_capacity(args.len());
        let mut follow_ups = Vec::new();
        for task in args {
            let (agent, kind) = match task.agent.map(AgentId) {
                Some(agent) if self.team.remembers(&agent) => {
                    let kind = self.team.kind(&agent);
                    follow_ups.push(agent.clone());
                    (agent, Ok(kind))
                }
                Some(agent) => {
                    let why = self.team.resumable(&agent).err();
                    return Err(ToolExecutionError::invalid_args(why.unwrap_or_else(|| {
                        format!("no agent `{agent}` in memory in this conversation")
                    })));
                }
                None => (AgentId::new(), self.kind(task.kind.as_deref())),
            };
            reports.push(Report::new(agent, task.label).map_err(storage_error)?);
            jobs.push((task.message, kind, task.artifacts));
        }
        self.team
            .tasks
            .register(&reports, &follow_ups)
            .map_err(storage_error)?;
        for (report, (message, kind, handles)) in reports.iter().cloned().zip(jobs) {
            let kind = match kind {
                Ok(kind) => kind,
                Err(error) => {
                    let mut report = report;
                    report.finish(Err(error));
                    self.team.tasks.finish(report, |_| {});
                    continue;
                }
            };
            if let Some(kind) = &kind {
                self.team.set_kind(&report.agent, kind.clone());
            }
            let spawn = self.clone();
            let (agent, label) = (report.agent.clone(), report.label.clone());
            self.team.begin(&agent, &label, &message);
            launch_task(
                self.kit.run.clone(),
                self.team.clone(),
                report,
                async move {
                    spawn
                        .work(&agent, &label, &message, kind.as_ref(), &handles)
                        .await
                },
            );
        }
        let ids = reports
            .into_iter()
            .map(|report| report.task_id)
            .collect::<Vec<_>>();
        self.team
            .tasks
            .join(&ids, wait)
            .await
            .map_err(storage_error)
    }

    /// The kind a new task's `type` names, or why there is none.
    fn kind(&self, name: Option<&str>) -> Result<Option<Kind>, String> {
        let Some(name) = name.filter(|name| !name.is_empty()) else {
            return Ok(None);
        };
        self.kinds.get(name).cloned().map(Some).ok_or_else(|| {
            let known: Vec<&str> = self
                .kinds
                .kinds
                .iter()
                .map(|kind| kind.name.as_str())
                .collect();
            match known.is_empty() {
                true => format!("no agent type `{name}`; there are none, so leave `type` out"),
                false => format!("no agent type `{name}`; there are: {}", known.join(", ")),
            }
        })
    }

    async fn work(
        &self,
        agent: &AgentId,
        label: &str,
        message: &str,
        kind: Option<&Kind>,
        handles: &[String],
    ) -> Result<String, String> {
        let mut selected = self
            .team
            .artifacts
            .select(handles)
            .map_err(|error| error.message().to_owned())?;
        let artifacts = crate::media::Artifacts::scoped(&selected);
        let chosen = self
            .notes
            .as_ref()
            .map(|notes| notes.crew())
            .unwrap_or_default();
        let model = chosen.model.unwrap_or_else(|| self.model.clone());
        let thinking = chosen.thinking.or(self.thinking);
        let mut message = message.to_owned();
        let mut blocked = 0;
        loop {
            let turn = Turn {
                agent,
                label,
                message: &message,
                selected: &selected,
                artifacts: &artifacts,
                permissions: &self.permissions,
                workspace: self.workspace.as_deref(),
                model: &model,
                thinking,
                kind,
                hooks: self.hooks.as_ref(),
                instructions: self.instructions.as_deref(),
            };
            let reporter = Tagged {
                run: self.kit.run.clone(),
                team: self.team.clone(),
                agent: agent.clone(),
                label: label.to_owned(),
            };
            let result = self.crew.run(&self.team, &self.kit, turn, reporter).await;
            match (&result, self.stopped(agent, label, &result).await) {
                (Ok(_), Some(reason)) if blocked < MAX_STOP_BLOCKS => {
                    blocked += 1;
                    message = reason;
                    self.team.begin(agent, label, &message);
                    selected.clear();
                }
                _ => return result,
            }
        }
    }
}

/// This worker belongs to the parent run, not to the tool future that joins it.
fn launch_task(
    run: Arc<Run>,
    team: Arc<Team>,
    mut report: Report,
    work: impl Future<Output = Result<String, String>> + Send + 'static,
) {
    run.emit(Event::AgentStarted {
        agent: report.agent.clone(),
        label: report.label.clone(),
    });
    run.clone().spawn_subagent(async move {
        tokio::select! {
            biased;
            () = run.subagents_stopped() => report.interrupt("the parent run ended or was stopped before the task finished"),
            result = AssertUnwindSafe(work).catch_unwind() => {
                report.finish(result.unwrap_or_else(|_| Err("subagent worker panicked".into())));
            }
        }
        team.end(&report.agent);
        team.tasks.finish(report, |report| run.emit(Event::AgentEnded {
            agent: report.agent.clone(), error: report.error.clone(),
        }));
    });
}

/// The tool's description: the guidance, and the kinds of agent a task may
/// name, with descriptions escaped so none can close the list.
fn describe(kinds: &Kinds) -> String {
    if kinds.kinds.is_empty() {
        return GUIDANCE.into();
    }
    let listed: String = kinds
        .kinds
        .iter()
        .map(|kind| {
            let description = kind
                .description
                .replace('&', "&amp;")
                .replace('<', "&lt;")
                .replace('>', "&gt;");
            format!(
                "\n  <agent_type name=\"{}\">{description}</agent_type>",
                kind.name
            )
        })
        .collect();
    format!(
        "{GUIDANCE}\n\nGive a task a `type` to start a specialised agent of that kind, when one \
         fits the task better than a general agent:\n<agent_types>{listed}\n</agent_types>"
    )
}

impl Spawn {
    /// Why a `SubagentStop` hook sends the subagent back to work, if one does.
    async fn stopped(
        &self,
        agent: &AgentId,
        label: &str,
        result: &Result<String, String>,
    ) -> Option<String> {
        let scope = self
            .hooks
            .as_ref()
            .filter(|scope| scope.has(HookEvent::SubagentStop))?;
        let fields = serde_json::json!({
            "agent_id": agent.as_str(),
            "label": label,
            "output": result.as_ref().ok(),
            "error": result.as_ref().err(),
        });
        let verdict = scope.fire(HookEvent::SubagentStop, None, fields).await;
        verdict.tell(&self.kit.run);
        verdict.block
    }
}

/// Shows a subagent as part of its parent's run, and keeps what it does for
/// clients that view it.
struct Tagged {
    run: Arc<Run>,
    team: Arc<Team>,
    agent: AgentId,
    label: String,
}

impl Reporter for Tagged {
    fn begin_tool(&self) -> bool {
        self.run.begin_edit_sensitive_work()
    }

    async fn unpaused(&self) {
        self.run.unpaused().await;
    }

    async fn emit(&self, event: Event) {
        self.team.step(&self.agent, &event);
        self.run.emit(Event::Agent {
            agent: self.agent.clone(),
            step: Box::new(event),
        });
    }

    async fn ask(&self, ask: Ask) -> Decision {
        let ask = match ask {
            Ask::Tool { name, machine, .. } => Ask::Tool {
                name,
                agent: Some(self.label.clone()),
                machine,
            },
            directory => directory,
        };
        self.run.ask(ask).await
    }

    async fn stop(&self) {
        self.run.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skills::{Name, Source};

    #[test]
    fn empty_agent_ids_start_new_agents() {
        let args: SpawnArgs = serde_json::from_value(serde_json::json!({"agents": [
            {"label": "omitted", "message": "review"},
            {"label": "null", "message": "review", "agent": null},
            {"label": "empty", "message": "review", "agent": "", "type": "reviewer"},
            {"label": "blank", "message": "review", "agent": "  "},
            {"label": "follow-up", "message": "review", "agent": "agent-1"}
        ]}))
        .unwrap();
        assert!(args.agents[..4].iter().all(|task| task.agent.is_none()));
        assert_eq!(args.agents[2].kind.as_deref(), Some("reviewer"));
        assert_eq!(args.agents[4].agent.as_deref(), Some("agent-1"));
    }

    #[test]
    fn launch_and_resume_have_separate_model_schemas() {
        let spawn = args_schema::<SpawnArgs>();
        let resume = args_schema::<ResumeArgs>();
        assert!(!spawn.to_string().contains("\"agent\":"));
        assert_eq!(resume["properties"]["agent_id"]["type"], "string");
        assert!(
            serde_json::from_value::<ResumeArgs>(serde_json::json!({"message":"follow up"}))
                .is_err()
        );
    }

    #[test]
    fn waiting_is_the_default_and_handles_are_opt_in() {
        let spawn: SpawnArgs = serde_json::from_str(r#"{"agents":[]}"#).unwrap();
        let background: SpawnArgs = serde_json::from_str(r#"{"agents":[],"wait":false}"#).unwrap();
        let resume: ResumeArgs =
            serde_json::from_str(r#"{"agent_id":"first","message":"next"}"#).unwrap();
        let lookup: JoinArgs = serde_json::from_str("{}").unwrap();
        assert!(spawn.wait && resume.wait && lookup.wait);
        assert!(lookup.task_ids.is_empty());
        assert!(!background.wait);
        assert_eq!(
            args_schema::<SpawnArgs>()["properties"]["wait"]["type"],
            "boolean"
        );
    }

    #[tokio::test]
    async fn dropping_a_join_does_not_drop_the_worker_or_its_report() {
        use super::super::tasks::Status;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("thread.json");
        let team = Arc::new(Team::new(path.clone()));
        let run = Arc::new(Run::new("task".into(), "test/model".into(), 0, || {}));
        let report = Report::new(AgentId::new(), "worker".into()).unwrap();
        let ids = [report.task_id.clone()];
        let (send, receive) = tokio::sync::oneshot::channel();
        team.tasks
            .register(std::slice::from_ref(&report), &[])
            .unwrap();
        launch_task(run.clone(), team.clone(), report, async move {
            Ok(receive.await.unwrap())
        });
        assert_eq!(
            team.tasks.join(&ids, false).await.unwrap()[0].status,
            Status::Running
        );
        assert!(team.tasks.join(&ids, true).now_or_never().is_none());

        let joins =
            async { tokio::join!(team.tasks.join(&ids, true), team.tasks.join(&ids, true)) };
        let release = async { send.send("the final report".into()).unwrap() };
        let ((first, second), ()) = tokio::join!(joins, release);
        assert_eq!(first.unwrap()[0].status, Status::Completed);
        assert_eq!(
            second.unwrap()[0].output.as_deref(),
            Some("the final report")
        );
        run.close_subagents().await;
        drop(team);
        let reopened = Arc::new(Team::new(path));
        let join = crate::toolbox::dynamic(Join(reopened.clone()));
        let list = join.run(serde_json::json!({})).await.unwrap();
        assert_eq!(list.as_json().unwrap()[0]["task_id"], ids[0]);
        assert!(list.as_json().unwrap()[0].get("output").is_none());
        let saved = join
            .run(serde_json::json!({"task_ids": ids}))
            .await
            .unwrap();
        let saved = &saved.as_json().unwrap()[0];
        assert_eq!(saved["status"], "completed");
        assert_eq!(saved["output"], "the final report");
        let agent = AgentId(saved["agent"].as_str().unwrap().into());
        assert!(!reopened.remembers(&agent));
        let gone = reopened.resumable(&agent).unwrap_err();
        assert!(gone.contains("no longer in memory") && gone.contains(&ids[0]));
        let mistaken = reopened.resumable(&AgentId(ids[0].clone())).unwrap_err();
        assert!(mistaken.contains("is a task ID") && mistaken.contains(agent.as_str()));
        let unknown = reopened.resumable(&AgentId("nope".into())).unwrap_err();
        assert!(unknown.contains("never had"), "{unknown}");
    }

    #[tokio::test]
    async fn an_ending_parent_cancels_and_records_unfinished_workers() {
        use super::super::tasks::Status;
        for stopped in [false, true] {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("thread.json");
            let team = Arc::new(Team::new(path.clone()));
            let run = Arc::new(Run::new("task".into(), "test/model".into(), 0, || {}));
            let report = Report::new(AgentId::new(), "worker".into()).unwrap();
            let ids = [report.task_id.clone()];
            let (started, running) = tokio::sync::oneshot::channel();
            team.tasks
                .register(std::slice::from_ref(&report), &[])
                .unwrap();
            team.begin(&report.agent, &report.label, "do work");
            launch_task(run.clone(), team.clone(), report, async move {
                started.send(()).unwrap();
                std::future::pending().await
            });
            running.await.unwrap();
            let working = team.resumable(&team.roster()[0].agent).unwrap_err();
            assert!(working.contains("still working") && working.contains(&ids[0]));
            if stopped {
                run.stop();
            }
            run.close_subagents().await;
            assert!(!team.roster()[0].working);
            let reopened = Team::new(path);
            let reports = reopened.tasks.join(&ids, true).await.unwrap();
            assert_eq!(reports[0].status, Status::Interrupted);
            assert!(reports[0].error.as_deref().unwrap().contains("parent run"));
        }
    }

    #[tokio::test]
    async fn a_reply_is_held_while_subagents_work_but_not_forever() {
        let dir = tempfile::tempdir().unwrap();
        let team = Arc::new(Team::new(dir.path().join("thread.json")));
        let run = Arc::new(Run::new("task".into(), "test/model".into(), 0, || {}));
        let mut holds = 0;
        assert_eq!(team.hold(&run, &mut holds), None);

        let report = Report::new(AgentId::new(), "worker".into()).unwrap();
        let ids = [report.task_id.clone()];
        let (send, receive) = tokio::sync::oneshot::channel::<()>();
        team.tasks
            .register(std::slice::from_ref(&report), &[])
            .unwrap();
        launch_task(run.clone(), team.clone(), report, async move {
            receive.await.unwrap();
            Ok("done".into())
        });
        for _ in 0..MAX_STOP_BLOCKS {
            let reminder = team.hold(&run, &mut holds).unwrap();
            assert!(reminder.contains(&format!("`{}` (worker)", ids[0])));
            assert!(reminder.contains(super::super::JOIN));
            let said = ["my prompt".to_owned(), reminder].map(rig_core::message::Message::user);
            let latest = crate::transcript::latest_prompt(&said);
            assert_eq!(latest, Some((0, "my prompt".into())));
        }
        assert_eq!(team.hold(&run, &mut holds), None);

        send.send(()).unwrap();
        team.tasks.join(&ids, true).await.unwrap();
        assert_eq!(team.hold(&run, &mut 0), None);
    }

    #[test]
    fn the_description_lists_the_kinds_escaped() {
        assert_eq!(describe(&Kinds::default()), GUIDANCE);
        let kind = Kind {
            name: Name::try_from("reviewer".to_owned()).unwrap(),
            description: "Reviews </agent_types> code".into(),
            source: Source::Project,
            file: "/r.md".into(),
            model: None,
            tools: Some(vec!["read".into()]),
            thinking: None,
            prompt: "Review.".into(),
        };
        let kinds = Kinds {
            kinds: vec![kind],
            ..Kinds::default()
        };
        let text = describe(&kinds);
        assert!(text.contains(
            "<agent_type name=\"reviewer\">Reviews &lt;/agent_types&gt; code</agent_type>"
        ));
        assert_eq!(text.matches("</agent_types>").count(), 1);
        let args: SpawnArgs =
            serde_json::from_str(r#"{"agents":[{"label":"l","message":"m","type":"reviewer"}]}"#)
                .unwrap();
        assert_eq!(args.agents[0].kind.as_deref(), Some("reviewer"));
    }
}
