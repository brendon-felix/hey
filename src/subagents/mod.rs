/* -------------------------------------------------------------------------- */
/*                              subagents/mod.rs                              */
/* -------------------------------------------------------------------------- */

//! Subagents: agents the main agent starts on the host to work on one task
//! each. They have its tools, so they work on the host or on the client
//! that lends its own, as their calls say.

mod answer;
mod kinds;
mod spawn;
mod tasks;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Instant;

use rig_agent::agent::Agent;
use rig_memory::MemoryStore;
use rig_tools::Seen;

use crate::agent::{self, Model};
use crate::config::{Config, Providers, Thinking};
use crate::hooks::{MAX_STOP_BLOCKS, Scope, ToolHooks};
use crate::host::{Record, Run};
use crate::permissions::{Permissions, Reporter};
use crate::protocol::{AgentId, AgentInfo, AgentSnapshot, Event, Working};
use crate::results::ResultLimit;
use crate::retry::{Attempts, Backoff};
use crate::route::{Kit, Tag};
use crate::sessions::SessionId;
use crate::skills;

pub use kinds::{Kind, Kinds, find as kinds};
#[cfg(test)]
pub(crate) use spawn::SpawnArgs;
pub use spawn::{Join, Resume, Spawn};

/// The name the model calls the tool that starts subagents by.
pub const TOOL: &str = "spawn_agents";
pub const RESUME: &str = "resume_agent";
pub const JOIN: &str = "join_agents";

/// How the reminder to join working subagents starts, which tells it from
/// what the user typed once it is saved.
pub const HELD: &str = "Your reply ended while subagents you started were still working: `task-";

const PROMPT: &str = "You are a subagent of hey, working on one task that the main agent \
delegated to you. You cannot see its conversation or ask the user anything: the task is all you \
know. Use your tools rather than guessing. When you are done, reply with a short report of what \
you found or changed, naming files by path and the machine they are on: that reply is all the \
main agent sees.";

/// The parts of the main agent's guidance that a subagent needs as much.
const GUIDANCE: &str = "\nGuidance:\n\
- Change files only with the file tools, never through the shell: `edit` (its `edits` array takes \
many changes in one call), `write`, `move` and `delete`. Never use `sed`, `awk`, `perl`, `python`, \
`tee`, `echo >`, `cat >`, heredocs or any other command to write or patch a file, even for a big \
change. Before each shell call, ask whether it changes a file; if so, use a file tool. Likewise \
`read`, `search` and `list` rather than `cat`, `grep`, `ls` or `find`. Keep the shell for what \
the tools cannot do, such as builds, tests and git.\n\
- Tool arguments are one JSON object each. `edit` takes `path` and either `old_text` and \
`new_text` for one change, or `edits`, a real JSON array of such pairs, not a string of JSON.\n\
- When calls do not depend on one another, make them in the same step; calls that only read run \
together, others one after another.\n\
- Never invent paths, output or results; learn a file's real path before editing it, and read \
only the parts of large files that matter. Bound commands that may run long by a timeout or the \
background.\n\
- Never claim something passed unless you ran it and saw it pass. Do not commit, push, delete or \
revert work you did not make, and do not hardcode or expose secrets.\n\
- If a tool call is refused or cannot run, say so in your report instead of retrying it or \
working around the refusal.\n\
- Tools with a `machine` argument run on the machine it names; files are on that machine only.";

/// What the host needs to run subagents: the model settings its config
/// gives them, and what each conversation's subagents have done.
pub struct Crew {
    settings: RwLock<Settings>,
    directory: PathBuf,
    teams: Mutex<HashMap<SessionId, Arc<Team>>>,
}

/// The model settings the config gives subagents, read again as it changes.
#[derive(Clone)]
struct Settings {
    providers: Providers,
    max_turns: usize,
    max_tokens: Option<u64>,
    result_bytes: usize,
}

impl Settings {
    fn of(config: &Config) -> Self {
        Self {
            providers: config.providers.clone(),
            max_turns: config.max_turns,
            max_tokens: config.max_tokens,
            result_bytes: config.tools.result_bytes,
        }
    }
}

/// A conversation's subagents.
pub struct Team {
    tasks: tasks::Tasks,
    pub(crate) artifacts: crate::media::Artifacts,
    /// Their conversations, for follow-ups.
    store: MemoryStore,
    seen: Mutex<HashMap<AgentId, Seen>>,
    /// The kind each agent started as, which its follow-ups keep.
    kinds: Mutex<HashMap<AgentId, Kind>>,
    /// Every agent, in the order they first started, for clients to view.
    roster: Mutex<Vec<Member>>,
}

struct Member {
    agent: AgentId,
    /// The label of its latest task.
    label: String,
    task: Option<Task>,
}

/// A task a subagent works on, until its conversation saves it.
struct Task {
    message: String,
    started: Instant,
    steps: Vec<Event>,
}

/// One turn of a subagent's conversation.
pub struct Turn<'a> {
    pub agent: &'a AgentId,
    pub label: &'a str,
    pub message: &'a str,
    pub selected: &'a [crate::media::Entry],
    pub artifacts: &'a crate::media::Artifacts,
    /// Use the parent run's permissions, not those of an earlier workspace.
    pub permissions: &'a Arc<Permissions>,
    pub workspace: Option<&'a str>,
    pub model: &'a str,
    pub thinking: Option<Thinking>,
    /// The kind of agent, whose prompt, tools, model and thinking it has.
    pub kind: Option<&'a Kind>,
    /// The conversation's hooks, which the subagent's tool calls run too.
    pub hooks: Option<&'a Scope>,
    /// The project's `AGENTS.md` instructions, for the end of the prompt.
    pub instructions: Option<&'a str>,
}

impl Crew {
    pub fn new(config: &Config, directory: PathBuf) -> Self {
        Self {
            settings: RwLock::new(Settings::of(config)),
            directory,
            teams: Mutex::default(),
        }
    }

    /// Takes the model settings of a reloaded `config`.
    pub fn configure(&self, config: &Config) {
        *self
            .settings
            .write()
            .unwrap_or_else(PoisonError::into_inner) = Settings::of(config);
    }

    fn settings(&self) -> Settings {
        self.settings
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The subagents of conversation `thread`.
    pub fn team(&self, thread: &SessionId) -> Arc<Team> {
        let mut teams = lock(&self.teams);
        let team = teams
            .entry(thread.clone())
            .or_insert_with(|| Arc::new(Team::new(self.path(thread))));
        team.clone()
    }

    fn path(&self, thread: &SessionId) -> PathBuf {
        self.directory.join(format!("{}.json", thread.as_str()))
    }

    pub fn forget(&self, thread: &SessionId) -> std::io::Result<()> {
        let mut teams = lock(&self.teams);
        match std::fs::remove_file(self.path(thread)) {
            Ok(()) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        teams.remove(thread);
        Ok(())
    }

    /// The subagents of conversation `thread`, if it has had any since the
    /// host started.
    pub fn find(&self, thread: &SessionId) -> Option<Arc<Team>> {
        lock(&self.teams).get(thread).cloned()
    }

    /// Runs `turn` with the tools of `kit`, reporting its tool calls and
    /// asking its questions through `reporter`. Gives the agent's final
    /// reply.
    pub async fn run(
        &self,
        team: &Team,
        kit: &Kit,
        turn: Turn<'_>,
        reporter: impl Reporter,
    ) -> Result<String, String> {
        let model_name = turn
            .kind
            .and_then(|kind| kind.model.as_deref())
            .unwrap_or(turn.model);
        let model = Model::connect(model_name, &self.settings().providers)
            .map_err(|error| format!("{error:#}"))?;
        let thinking = turn.kind.and_then(|kind| kind.thinking).or(turn.thinking);
        let refused = thinking.and_then(|level| Some((level, model.refuses(level)?)));
        if let Some((level, reason)) = &refused {
            let level = level.as_str();
            tracing::warn!(model = model_name, level, reason, "thinking level not used");
            reporter
                .emit(Event::Notice {
                    text: format!(
                        "`{model_name}` does not take thinking level `{level}` ({reason}); using \
                         the model's default"
                    ),
                })
                .await;
        }
        let thinking = thinking.filter(|_| refused.is_none());
        let reporter = Arc::new(reporter);
        let record = Record::default();
        let agent = self.agent(team, kit, &turn, &model, reporter.clone(), record.clone());
        answer::Answer {
            agent: &agent,
            id: turn.agent,
            store: &team.store,
            record: &record,
            thinking,
            reporter: &*reporter,
        }
        .to(
            crate::media::prompt(turn.message, turn.selected),
            Attempts::new(Backoff::MODEL),
            // Its steps so far are in its conversation now.
            || team.begin(turn.agent, turn.label, answer::CONTINUE),
        )
        .await
    }

    fn agent(
        &self,
        team: &Team,
        kit: &Kit,
        turn: &Turn<'_>,
        model: &Model,
        reporter: Arc<impl Reporter>,
        record: Record,
    ) -> Agent {
        let tag = Tag {
            agent: turn.agent.clone(),
            label: turn.label.to_owned(),
        };
        let cwd = kit
            .directory
            .clone()
            .unwrap_or_else(agent::working_directory);
        let host_skills = skills::find(&cwd);
        let (mut tools, routes, local_mcp) = kit.tools(
            &host_skills,
            &team.seen(turn.agent),
            None,
            Some(tag),
            turn.permissions.clone(),
        );
        tools.extend([
            crate::toolbox::dynamic(crate::media::Compare(
                turn.artifacts.clone(),
                crate::media::vision(model),
            )),
            crate::toolbox::dynamic(crate::pdf_media::InspectPdf(
                turn.artifacts.clone(),
                crate::media::vision(model),
            )),
        ]);
        if let Some(kind) = turn.kind {
            tools.retain(|tool| kind.allows(tool.name()));
        }
        let can_load = tools
            .iter()
            .any(|tool| tool.name().as_str() == skills::TOOL);
        let can_read = tools.iter().any(|tool| tool.name().as_str() == "read");
        let routed_skills = routes.routable(skills::TOOL);
        let routed_read = routes.routable("read");
        let hooks = turn
            .hooks
            .map(|scope| ToolHooks::new(scope.clone(), kit.run.clone()));
        let client = kit.lent.as_ref().map(|lent| lent.machine.as_str());
        let prompt = turn.kind.map_or(PROMPT, |kind| kind.prompt.as_str());
        let builder = agent::builder(
            model,
            crate::stock::prepare(tools, local_mcp, turn.permissions.clone(), routes.clone()),
            routes,
            turn.permissions.clone(),
            reporter,
            hooks,
        )
        .name("hey subagent")
        .preamble(prompt)
        .append_preamble(&environment(&cwd, &kit.host, client))
        .append_preamble(GUIDANCE);
        let builder = match turn.workspace {
            Some(workspace) => builder.append_preamble(workspace),
            None => builder,
        };
        let builder = match agent::spill_dir() {
            Some(dir) => builder.append_preamble(&format!(
                "\nTool output too long to give you whole is kept whole in {}.",
                dir.display()
            )),
            None => builder,
        };
        let builder = match turn.instructions {
            Some(instructions) => builder.append_preamble(instructions),
            None => builder,
        };
        let builder = match kit.toolbox.preamble() {
            Some(deferred) => builder.append_preamble(&deferred),
            None => builder,
        };
        let builder = match can_load
            .then(|| host_skills.catalog(turn.message))
            .flatten()
        {
            Some(catalog) => builder.append_preamble(&catalog),
            None => builder,
        };
        let builder = match kit.lent.as_ref().and_then(|lent| {
            lent.deferred
                .as_deref()
                .map(|listed| crate::mcp::deferred::client_preamble(&lent.machine, listed))
        }) {
            Some(deferred) => builder.append_preamble(&deferred),
            None => builder,
        };
        // Reading the files is the fallback for old clients, not a way around
        // an allowlist that leaves out the routed loader.
        let on_client = kit.lent.as_ref().filter(|_| {
            if routed_skills {
                can_load
            } else {
                routed_read && can_read
            }
        });
        let builder = match on_client.and_then(|lent| {
            skills::client_catalog(
                &lent.machine,
                &kit.client_skills,
                turn.message,
                routed_skills,
            )
        }) {
            Some(catalog) => builder.append_preamble(&catalog),
            None => builder,
        };
        let settings = self.settings();
        let results = ResultLimit::new(settings.result_bytes, agent::spill());
        let mut builder = builder
            .default_max_turns(settings.max_turns)
            .add_hook(crate::budget::Budget::new(settings.max_turns, None))
            .add_hook(crate::recovery::Recovery)
            .add_hook(crate::media::Present(
                crate::media::vision(model),
                crate::media::ollama(model),
            ))
            .memory(team.store.clone())
            .tool(results.reader())
            .add_hook(results)
            .add_hook(turn.artifacts.clone())
            .add_hook(record);
        if let Some(max_tokens) = settings.max_tokens {
            builder = builder.max_tokens(max_tokens);
        }
        builder.build()
    }
}

impl Team {
    fn new(path: PathBuf) -> Self {
        Self {
            tasks: tasks::Tasks::open(path),
            artifacts: crate::media::Artifacts::default(),
            store: MemoryStore::default(),
            seen: Mutex::default(),
            kinds: Mutex::default(),
            roster: Mutex::default(),
        }
    }

    /// The kind `agent` started as, if any.
    fn kind(&self, agent: &AgentId) -> Option<Kind> {
        lock(&self.kinds).get(agent).cloned()
    }

    fn set_kind(&self, agent: &AgentId, kind: Kind) {
        lock(&self.kinds).insert(agent.clone(), kind);
    }

    /// Whether `agent` said anything in this conversation before.
    pub fn remembers(&self, agent: &AgentId) -> bool {
        rig_memory::load(&self.store, agent.as_str())
            .is_ok_and(|conversation| !conversation.messages().is_empty())
    }

    /// The label of `agent` if it can be followed up with, else why not and
    /// what to do instead.
    fn resumable(&self, agent: &AgentId) -> Result<String, String> {
        // Only a hint, so an unreadable ledger is as good as an empty one.
        let tasks = self.tasks.recent(0, usize::MAX).unwrap_or_default();
        let member = self
            .roster()
            .into_iter()
            .find(|member| &member.agent == agent);
        let last = tasks.iter().find(|task| &task.agent == agent);
        let running = last.filter(|task| task.status == tasks::Status::Running);
        if running.is_some() || member.as_ref().is_some_and(|member| member.working) {
            let task = running.map_or("its task".into(), |task| format!("`{}`", task.task_id));
            return Err(format!(
                "Subagent `{agent}` is still working, so it cannot take a follow-up yet. Wait for \
                 {task} with `{JOIN}`, then resume it."
            ));
        }
        if self.remembers(agent) {
            return Ok(member
                .map(|member| member.label)
                .or_else(|| last.map(|task| task.label.clone()))
                .unwrap_or_else(|| "Follow-up".into()));
        }
        if let Some(task) = last {
            return Err(format!(
                "Subagent `{agent}` ({}) is no longer in memory: the host restarted since, or it \
                 ended before it answered. Do not retry. Read what it reported with `{JOIN}` and \
                 task `{}`, then give a new agent that context with `{TOOL}`.",
                task.label, task.task_id
            ));
        }
        if let Some(task) = tasks.iter().find(|task| task.task_id == agent.as_str()) {
            return Err(format!(
                "`{agent}` is a task ID; the agent that did it is `{}`.",
                task.agent
            ));
        }
        let known: Vec<String> = self
            .roster()
            .into_iter()
            .filter(|member| !member.working && self.remembers(&member.agent))
            .map(|member| format!("`{}` ({})", member.agent, member.label))
            .collect();
        Err(match known.is_empty() {
            true => format!(
                "This conversation never had a subagent `{agent}`, and has none to follow up \
                 with; start one with `{TOOL}`."
            ),
            false => format!(
                "This conversation never had a subagent `{agent}`. Those you can follow up with: \
                 {}.",
                known.join(", ")
            ),
        })
    }

    /// What the main agent is told when it ends its reply while subagents
    /// still work, which ending the run would interrupt; at most
    /// [`MAX_STOP_BLOCKS`] times, as `holds` counts.
    pub fn hold(&self, run: &Run, holds: &mut usize) -> Option<String> {
        let working: Vec<String> = self
            .tasks
            .recent(0, usize::MAX)
            .unwrap_or_default()
            .into_iter()
            .filter(|task| task.status == tasks::Status::Running)
            .map(|task| format!("`{}` ({})", task.task_id, task.label))
            .collect();
        // `HELD` ends with the start of the first task's ID.
        if working.is_empty() {
            return None;
        }
        let count = working.len();
        if *holds >= MAX_STOP_BLOCKS {
            run.emit(Event::Notice {
                text: format!(
                    "the agent did not wait for its subagents after {MAX_STOP_BLOCKS} reminders; \
                     interrupting {count}"
                ),
            });
            return None;
        }
        *holds += 1;
        run.emit(Event::Notice {
            text: format!("subagents still working: {count}; sent the agent back to join them"),
        });
        Some(format!(
            "{HELD}{}. Ending now would interrupt them and lose their work. Call `{JOIN}` with \
             these task IDs and wait for their reports, then finish your reply with what they \
             found.",
            working.join(", ").trim_start_matches("`task-")
        ))
    }

    fn seen(&self, agent: &AgentId) -> Seen {
        lock(&self.seen).entry(agent.clone()).or_default().clone()
    }

    /// `agent` starts work on `message`, under `label`.
    fn begin(&self, agent: &AgentId, label: &str, message: &str) {
        let task = Task {
            message: message.to_owned(),
            started: Instant::now(),
            steps: Vec::new(),
        };
        let mut roster = lock(&self.roster);
        match roster.iter_mut().find(|member| &member.agent == agent) {
            Some(member) => {
                member.label = label.to_owned();
                member.task = Some(task);
            }
            None => roster.push(Member {
                agent: agent.clone(),
                label: label.to_owned(),
                task: Some(task),
            }),
        }
    }

    fn step(&self, agent: &AgentId, event: &Event) {
        let mut roster = lock(&self.roster);
        let task = roster
            .iter_mut()
            .find(|member| &member.agent == agent)
            .and_then(|member| member.task.as_mut());
        if let Some(task) = task {
            task.steps.push(event.clone());
        }
    }

    /// `agent` is done with its task, which its conversation holds if it
    /// went well.
    fn end(&self, agent: &AgentId) {
        if let Some(member) = lock(&self.roster)
            .iter_mut()
            .find(|member| &member.agent == agent)
        {
            member.task = None;
        }
    }

    pub fn roster(&self) -> Vec<AgentInfo> {
        lock(&self.roster)
            .iter()
            .map(|member| AgentInfo {
                agent: member.agent.clone(),
                label: member.label.clone(),
                working: member.task.is_some(),
            })
            .collect()
    }

    pub fn snapshot(&self, agent: &AgentId) -> Option<AgentSnapshot> {
        let (label, working) = {
            let roster = lock(&self.roster);
            let member = roster.iter().find(|member| &member.agent == agent)?;
            let working = member.task.as_ref().map(|task| Working {
                message: task.message.clone(),
                elapsed: task.started.elapsed(),
                steps: task.steps.clone(),
            });
            (member.label.clone(), working)
        };
        let messages = rig_memory::load(&self.store, agent.as_str())
            .map(|conversation| {
                conversation
                    .messages()
                    .iter()
                    .map(|message| rig_core::message::Message::clone(message))
                    .collect()
            })
            .unwrap_or_default();
        Some(AgentSnapshot {
            label,
            messages,
            working,
        })
    }
}

/// Where a subagent works, for the end of its system prompt.
fn environment(dir: &Path, host: &str, client: Option<&str>) -> String {
    let client = client
        .map(|client| {
            format!(
                "\n- The user's machine: `{client}`; tools with a `machine` argument can run there"
            )
        })
        .unwrap_or_default();
    let windows = match std::env::consts::OS {
        "windows" => {
            "\n- This machine runs Windows: in `shell` calls use only shells and commands Windows \
             supports (PowerShell, cmd or the named shell), not `sh`, bash, `&&`, `$(...)`, \
             `/dev/null` or Unix tools; prefer the dedicated file tools"
        }
        _ => "",
    };
    format!(
        "\nEnvironment:\n- Machine: `{host}` ({}, {}), where your tools run\n- Working directory: \
         {}{client}{windows}\n- Date: {}",
        std::env::consts::OS,
        std::env::consts::ARCH,
        dir.display(),
        chrono::Local::now().format("%Y-%m-%d"),
    )
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}
