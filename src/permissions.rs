/* -------------------------------------------------------------------------- */
/*                               permissions.rs                               */
/* -------------------------------------------------------------------------- */

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use rig_agent::agent::{
    AgentHook, CompletionCallAction, CompletionCallEvent, DispatchAction, DispatchEvent,
    HookContext, OutcomeAction, OutcomeEvent,
};
use rig_core::message::CallId;
use serde::{Deserialize, Serialize};

use crate::gate::Gate;
use crate::host::Run;
use crate::protocol::{Ask, Decision, Event};
use crate::route::{Routes, Target};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Permission {
    Allow,
    Confirm,
    Deny,
}

pub fn default_rules() -> BTreeMap<String, Permission> {
    // Starting a subagent asks nothing, as its tools ask as their own rules
    // say. Loading a skill only reads instructions the user installed,
    // which `read` could read anyway; what following them does asks as usual.
    // Compacting changes only what the model reads, and keeps what it replaced.
    // The todo list, questions to the user and the plan put to the user
    // change nothing outside the conversation, and the last two ask anyway.
    // Reading or listing background processes changes nothing.
    // Looking up deferred tools only reads their descriptions.
    let tools = [
        "read",
        crate::media::COMPARE,
        crate::pdf_media::TOOL,
        "list",
        "search",
        "process_output",
        "process_list",
        crate::results::CONTINUE,
        crate::subagents::TOOL,
        crate::subagents::RESUME,
        crate::subagents::JOIN,
        crate::skills::TOOL,
        crate::compaction::TOOL,
        crate::tools::TODO,
        crate::tools::ASK_USER,
        crate::tools::EXIT_PLAN,
        crate::mcp::deferred::SEARCH,
        crate::memory::TOOL,
        // `adopt` asks the user itself, and the rest only read or note.
        crate::projects::TOOL,
        // Only leaves a note for the host to act on.
        crate::wake::TOOL,
        // Reads the clipboard the user would paste.
        crate::clipboard_tool::NAME,
    ];
    tools
        .into_iter()
        .chain(crate::control::ALLOWED)
        .map(|tool| (tool.to_owned(), Permission::Allow))
        .collect()
}

/// The tools plan mode lets run: those that change nothing. Subagents
/// share their conversation's permissions, so theirs are held to it too.
const PLANNING: &[&str] = &[
    "read",
    "read_many",
    "read_pdf",
    crate::toolbox::RUNNER_READ,
    crate::media::COMPARE,
    crate::pdf_media::TOOL,
    "list",
    "search",
    "process_output",
    "process_list",
    crate::results::CONTINUE,
    "fetch",
    "web_search",
    "image_search",
    crate::clipboard_tool::NAME,
    crate::skills::TOOL,
    crate::compaction::TOOL,
    crate::subagents::TOOL,
    crate::subagents::RESUME,
    crate::subagents::JOIN,
    crate::tools::TODO,
    crate::tools::ASK_USER,
    crate::tools::EXIT_PLAN,
    crate::mcp::deferred::SEARCH,
    crate::memory::TOOL,
    crate::mcp::deferred::RESOURCES,
    crate::mcp::deferred::READ_RESOURCE,
];

/// Whether plan mode lets `tool` run.
pub fn plans_with(tool: &str) -> bool {
    PLANNING.contains(&tool) || crate::control::PLANNING.contains(&tool)
}

/// What the model is told of a call plan mode does not let run.
pub fn planning_refusal(tool: &str) -> String {
    format!(
        "`{tool}` is not allowed: this conversation is in plan mode, where only tools that change \
         nothing run. Investigate with read-only tools, then present your plan with `{}`; once the \
         user approves it, plan mode ends and you can carry it out.",
        crate::tools::EXIT_PLAN
    )
}

/// Where a tool the model can call comes from, which decides the key its
/// permission is configured under.
#[derive(Debug, Clone)]
pub enum Origin {
    Builtin,
    Mcp { server: String, tool: String },
}

impl Origin {
    /// Lossless permission identity, independent of provider aliases.
    pub fn identity(&self, name: &str) -> String {
        match self {
            Self::Builtin => name.to_owned(),
            Self::Mcp { server, tool } => mcp_key(server, tool),
        }
    }

    /// The config keys that apply, most specific first.
    fn keys(&self, name: &str) -> Vec<String> {
        match self {
            Origin::Builtin => vec![name.to_owned()],
            Origin::Mcp { server, tool } => {
                vec![mcp_key(server, tool), mcp_server_key(server)]
            }
        }
    }
}

fn mcp_server_key(server: &str) -> String {
    format!("mcp:{}", server.replace('%', "%25").replace(':', "%3A"))
}

pub fn mcp_key(server: &str, tool: &str) -> String {
    format!("{}:{tool}", mcp_server_key(server))
}

/// Where the rules of tools that appear after startup are found, such as
/// those of MCP servers that are still connecting.
pub trait Later: Send + Sync + 'static {
    fn rule(&self, tool: &str) -> Option<Permission>;
    fn rules(&self) -> BTreeMap<String, Permission>;
}

#[derive(Clone, Default)]
struct Source(Option<Arc<dyn Later>>);

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Source")
    }
}

/// The permission of every tool the agent offers, by the name the model
/// calls it. Each thread has its own, as "always allow" applies to one thread.
#[derive(Debug, Default)]
pub struct Permissions {
    rules: Arc<Mutex<BTreeMap<String, Permission>>>,
    /// Rules for tools that came after these were resolved; the
    /// conversation's own rules win.
    later: Source,
    /// Plan mode: only tools that change nothing run.
    planning: Arc<AtomicBool>,
    /// A snapshot of the active project's rules for this run.
    project: Option<ProjectRules>,
    /// "Always allow" decisions made in a project stay in that project.
    project_grants: Arc<Mutex<BTreeMap<String, BTreeSet<String>>>>,
}

#[derive(Debug)]
struct ProjectRules {
    name: String,
    rules: BTreeMap<String, Permission>,
}

impl ProjectRules {
    fn get(&self, tool: &str) -> Option<Permission> {
        self.rules.get(tool).copied().or_else(|| {
            // Legacy project rules used lossy aliases. Honor a denial (fail
            // closed) but never transfer a legacy grant to a colliding tool.
            let (server, name) = tool.strip_prefix("mcp:")?.split_once(':')?;
            let server = server.replace("%3A", ":").replace("%25", "%");
            let alias = crate::mcp::model_name(&server, name);
            (self.rules.get(&alias) == Some(&Permission::Deny)).then_some(Permission::Deny)
        })
    }
}

impl Permissions {
    pub fn resolve<'a>(
        tools: impl IntoIterator<Item = (&'a str, &'a Origin)>,
        config: &crate::config::Tools,
    ) -> Self {
        Self::from_rules(Self::resolved(tools, config), Source::default())
    }

    /// Also applies the rules `later` finds, for tools that appear once
    /// this exists.
    pub fn with_later(mut self, later: Arc<dyn Later>) -> Self {
        self.later = Source(Some(later));
        self
    }

    /// The permission `config` gives each of `tools`.
    pub fn resolved<'a>(
        tools: impl IntoIterator<Item = (&'a str, &'a Origin)>,
        config: &crate::config::Tools,
    ) -> BTreeMap<String, Permission> {
        let permission = |name: &str, origin: &Origin| {
            if config.allow_all {
                return Permission::Allow;
            }
            origin
                .keys(name)
                .iter()
                .find_map(|key| config.permissions.get(key))
                .copied()
                .unwrap_or(config.default)
        };
        tools
            .into_iter()
            .map(|(name, origin)| (origin.identity(name), permission(name, origin)))
            .collect()
    }

    fn from_rules(rules: BTreeMap<String, Permission>, later: Source) -> Self {
        Self {
            rules: Arc::new(Mutex::new(rules)),
            later,
            ..Self::default()
        }
    }

    pub fn get(&self, tool: &str) -> Permission {
        if let Some(project) = &self.project {
            let rule = project.get(tool);
            if rule == Some(Permission::Deny) {
                return Permission::Deny;
            }
            if self
                .grants()
                .get(&project.name)
                .is_some_and(|tools| tools.contains(tool))
            {
                return Permission::Allow;
            }
            if let Some(rule) = rule {
                return rule;
            }
        }
        let own = self.lock().get(tool).copied();
        own.or_else(|| self.later.0.as_ref()?.rule(tool))
            .unwrap_or(Permission::Confirm)
    }

    pub fn snapshot(&self) -> BTreeMap<String, Permission> {
        let mut rules = self
            .later
            .0
            .as_ref()
            .map(|later| later.rules())
            .unwrap_or_default();
        rules.extend(self.lock().clone());
        if let Some(project) = &self.project {
            rules.extend(project.rules.clone());
            if let Some(grants) = self.grants().get(&project.name) {
                rules.extend(grants.iter().map(|tool| (tool.clone(), Permission::Allow)));
            }
            for (tool, rule) in &mut rules {
                if project.get(tool) == Some(Permission::Deny) {
                    *rule = Permission::Deny;
                }
            }
        }
        rules
    }

    pub fn fork(&self) -> Self {
        Self::from_rules(self.lock().clone(), self.later.clone())
    }

    pub fn planning(&self) -> bool {
        self.planning.load(Ordering::Relaxed)
    }

    pub fn set_planning(&self, on: bool) {
        self.planning.store(on, Ordering::Relaxed);
    }

    /// Take the rules of the current project without changing the thread's
    /// base rules. Share plan mode and approvals with this run's subagents.
    pub fn for_project(&self, name: &str, rules: BTreeMap<String, Permission>) -> Self {
        Self {
            rules: self.rules.clone(),
            later: self.later.clone(),
            planning: self.planning.clone(),
            project: Some(ProjectRules {
                name: name.into(),
                rules,
            }),
            project_grants: self.project_grants.clone(),
        }
    }

    pub fn allow(&self, tool: &str) {
        if let Some(project) = &self.project {
            self.grants()
                .entry(project.name.clone())
                .or_default()
                .insert(tool.to_owned());
        } else {
            self.lock().insert(tool.to_owned(), Permission::Allow);
        }
    }

    fn grants(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, BTreeSet<String>>> {
        self.project_grants
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Permission>> {
        self.rules.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Where an agent's tool calls are shown and its questions asked: the run
/// it is part of, on this host or a remote one.
pub trait Reporter: Send + Sync + 'static {
    fn emit(&self, event: Event) -> impl Future<Output = ()> + Send;

    fn begin_tool(&self) -> bool {
        true
    }

    /// Waits while the user has the run paused.
    fn unpaused(&self) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }

    /// Waits for a client to decide `ask`.
    fn ask(&self, ask: Ask) -> impl Future<Output = Decision> + Send;

    /// Stops the whole run, as Ctrl+C at a question does.
    fn stop(&self) -> impl Future<Output = ()> + Send;
}

impl Reporter for Run {
    fn begin_tool(&self) -> bool {
        self.begin_edit_sensitive_work()
    }

    async fn unpaused(&self) {
        Run::unpaused(self).await;
    }

    async fn emit(&self, event: Event) {
        Run::emit(self, event);
    }

    async fn ask(&self, ask: Ask) -> Decision {
        Run::ask(self, ask).await
    }

    async fn stop(&self) {
        Run::stop(self);
    }
}

/// Claims tool work before any pre-tool hook can run. When a fresh answer
/// is being discarded, even its first tool must not begin. While the run is
/// paused, no tool or model call does.
pub struct ToolAdmission<R>(pub Arc<R>);

impl<R: Reporter> AgentHook for ToolAdmission<R> {
    async fn on_dispatch(&self, _ctx: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        if event.tool_name().is_some() {
            self.0.unpaused().await;
            if !self.0.begin_tool() {
                return DispatchAction::stop("The user discarded this answer.");
            }
        }
        DispatchAction::proceed()
    }

    async fn on_completion_call(
        &self,
        _ctx: &HookContext,
        _event: CompletionCallEvent<'_>,
    ) -> CompletionCallAction {
        self.0.unpaused().await;
        CompletionCallAction::continue_run()
    }
}

/// Lets each tool call through `gate`, then reports it and gates it on its
/// permission, asking the run's clients when it needs confirming. A call
/// `routes` sends to a client is gated there, by the client's own config.
/// A call is reported only once the gate lets it run, so the output a
/// command shows as it runs is never shown under a call that came after it.
pub struct Approval<R> {
    permissions: Arc<Permissions>,
    reporter: Arc<R>,
    gate: Gate,
    routes: Arc<Routes>,
    activation: Arc<crate::stock::Activation>,
    /// Held while a call is reported and decided, so each question shows
    /// right under its own call.
    deciding: tokio::sync::Mutex<()>,
}

impl<R> Approval<R> {
    pub(crate) fn new(
        permissions: Arc<Permissions>,
        reporter: Arc<R>,
        gate: Gate,
        routes: Arc<Routes>,
        activation: Arc<crate::stock::Activation>,
    ) -> Self {
        Self {
            permissions,
            reporter,
            gate,
            routes,
            activation,
            deciding: tokio::sync::Mutex::default(),
        }
    }
}

impl<R: Reporter> AgentHook for Approval<R> {
    async fn on_dispatch(&self, _ctx: &HookContext, event: DispatchEvent<'_>) -> DispatchAction {
        let Some(name) = event.tool_name() else {
            return DispatchAction::proceed();
        };
        let args = event.tool_args().unwrap_or_default();
        use crate::mcp::deferred::{CALL, SEARCH, check_gateway};
        if matches!(name, CALL | SEARCH)
            && let Ok(parsed) = serde_json::from_str(args)
            && let Err(error) = check_gateway(name, &parsed, &self.routes)
        {
            return DispatchAction::skip(error);
        }
        if let Some(message) = crate::mcp::deferred::overlap(name, args) {
            return DispatchAction::skip(message);
        }
        let operation = self.activation.operation(name, args);
        let (name, args, target, admission) = match operation {
            Some(crate::stock::Operation {
                name,
                args,
                target,
                read_only,
            }) => (
                name,
                args,
                target,
                self.gate.admit_classified(read_only).await,
            ),
            None if name == CALL => {
                return DispatchAction::skip(
                    "Provide `server`, `tool`, and `arguments` as a JSON object or a JSON object string.",
                );
            }
            None => (
                name.to_owned(),
                args.to_owned(),
                self.routes.target_of(name, args),
                self.gate.admit(name).await,
            ),
        };
        // The user may have paused while the call waited its turn, or while
        // it was being approved.
        self.reporter.unpaused().await;
        let action = {
            let _deciding = self.deciding.lock().await;
            self.decide(&name, &args, target, event.call_id).await
        };
        self.reporter.unpaused().await;
        // Only a call that runs keeps its admission: rig reports no outcome
        // for one stopped here, whose admission would keep the calls behind
        // it waiting for good.
        if matches!(action, DispatchAction::Proceed) {
            self.gate.hold(event.id, admission);
        }
        action
    }

    async fn on_outcome(&self, _ctx: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        self.gate.release(event.id);
        if let (Some(tool), Some(error)) = (
            event.tool_name(),
            event.tool_result().and_then(|result| result.error()),
        ) {
            tracing::warn!(tool, call = ?event.call_id, %error, "tool call failed");
        }
        OutcomeAction::proceed()
    }
}

impl<R: Reporter> Approval<R> {
    async fn decide(
        &self,
        name: &str,
        args: &str,
        target: Result<Target, String>,
        call: Option<&CallId>,
    ) -> DispatchAction {
        tracing::info!(tool = name, call = ?call, ?target, "tool call");
        let machine = match &target {
            Ok(Target::Client(machine)) => Some(machine.clone()),
            _ => None,
        };
        let call = Event::ToolCall {
            name: name.to_owned(),
            args: args.to_owned(),
            machine,
            call: call.cloned(),
        };
        self.reporter.emit(call).await;
        // Before routing, so a call to the user's machine is held to it too.
        if self.permissions.planning() && !plans_with(name) {
            let notice = Event::Notice {
                text: "denied in plan mode".into(),
            };
            self.reporter.emit(notice).await;
            return DispatchAction::skip(planning_refusal(name));
        }
        match target {
            Ok(Target::Host) => {}
            Ok(Target::Client(_)) => return DispatchAction::proceed(),
            Err(error) => return DispatchAction::skip(error),
        }
        let name = crate::toolbox::canonical(name);
        match self.permissions.get(name) {
            Permission::Allow => DispatchAction::proceed(),
            Permission::Deny => {
                let notice = Event::Notice {
                    text: "denied by config".into(),
                };
                self.reporter.emit(notice).await;
                DispatchAction::skip(format!("The user's configuration does not allow `{name}`."))
            }
            Permission::Confirm => {
                let ask = Ask::Tool {
                    name: name.to_owned(),
                    agent: None,
                    machine: None,
                };
                match self.reporter.ask(ask).await {
                    Decision::Once => DispatchAction::proceed(),
                    Decision::Always => {
                        self.permissions.allow(name);
                        DispatchAction::proceed()
                    }
                    Decision::Decline | Decision::Answer(_) => {
                        DispatchAction::skip("The user declined this tool call.")
                    }
                    Decision::Stop => DispatchAction::stop("The user stopped the run."),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Tools;

    #[tokio::test]
    async fn a_paused_run_calls_neither_the_model_nor_a_tool_until_resumed() {
        use std::sync::atomic::AtomicUsize;

        use rig_agent::agent::AgentBuilder;
        use rig_core::message::ToolName;
        use rig_core::test_utils::{MockCompletionModel, MockTurn};
        use rig_core::tool::{DynamicTool, ToolOutput};
        use serde_json::json;

        /// Pauses the run as the model's first turn calls a tool.
        struct PauseAtTool(Arc<Run>);
        impl AgentHook for PauseAtTool {
            async fn on_dispatch(
                &self,
                _ctx: &HookContext,
                event: DispatchEvent<'_>,
            ) -> DispatchAction {
                if event.tool_name().is_some() {
                    assert!(self.0.pause());
                }
                DispatchAction::proceed()
            }
        }

        async fn settle() {
            for _ in 0..100 {
                tokio::task::yield_now().await;
            }
        }

        let model = MockCompletionModel::from_turns([
            MockTurn::tool_call("1", "note", json!({})),
            MockTurn::text("done"),
        ]);
        let ran = Arc::new(AtomicUsize::new(0));
        let counted = ran.clone();
        let note = DynamicTool::new(
            ToolName::new("note").unwrap(),
            "",
            json!({ "type": "object" }),
            move |_| {
                counted.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(ToolOutput::text("noted")) })
            },
        );
        let run = Arc::new(Run::new("q".into(), "openai/mock".into(), 0, || {}));
        let agent = AgentBuilder::new(model.clone())
            .dynamic_tools(vec![note])
            .add_hook(PauseAtTool(run.clone()))
            .add_hook(ToolAdmission(run.clone()))
            .default_max_turns(4)
            .build();

        assert!(run.pause());
        let answering = tokio::spawn(async move { agent.prompt("q").run().await.map(drop) });
        settle().await;
        assert_eq!(model.requests().len(), 0, "no model call while paused");

        assert!(run.resume());
        settle().await;
        assert_eq!(model.requests().len(), 1);
        assert_eq!(ran.load(Ordering::SeqCst), 0, "no tool call while paused");

        assert!(run.resume());
        answering.await.unwrap().unwrap();
        assert_eq!(ran.load(Ordering::SeqCst), 1);
        assert_eq!(model.requests().len(), 2);
    }

    #[test]
    fn project_rules_and_approvals_do_not_escape_to_other_workspaces() {
        let thread = Permissions::default();
        let one = thread.for_project(
            "one",
            BTreeMap::from([
                ("shell".into(), Permission::Allow),
                ("write".into(), Permission::Confirm),
            ]),
        );
        assert_eq!(one.get("shell"), Permission::Allow);
        assert_eq!(one.get("write"), Permission::Confirm);
        one.allow("write");
        assert_eq!(one.snapshot()["write"], Permission::Allow);
        let two = thread.for_project("two", BTreeMap::new());
        assert_eq!(two.get("shell"), Permission::Confirm);
        assert_eq!(two.get("write"), Permission::Confirm);
        assert_eq!(thread.get("shell"), Permission::Confirm);
        assert_eq!(thread.get("write"), Permission::Confirm);
        let one_again = thread.for_project("one", BTreeMap::new());
        assert_eq!(one_again.get("write"), Permission::Allow);
        let denied =
            thread.for_project("one", BTreeMap::from([("write".into(), Permission::Deny)]));
        assert_eq!(denied.get("write"), Permission::Deny);
        assert_eq!(denied.snapshot()["write"], Permission::Deny);
        thread.set_planning(true);
        assert!(one.planning() && two.planning());
    }

    fn resolve(config: &str) -> Permissions {
        let config: Tools = toml::from_str(config).unwrap();
        let search = Origin::Mcp {
            server: "web".into(),
            tool: "search".into(),
        };
        let fetch = Origin::Mcp {
            server: "web".into(),
            tool: "fetch".into(),
        };
        Permissions::resolve(
            [
                ("read", &Origin::Builtin),
                ("shell", &Origin::Builtin),
                ("mcp__web__search", &search),
                ("mcp__web__fetch", &fetch),
            ],
            &config,
        )
    }

    #[test]
    fn rules_for_tools_that_connect_later_apply_to_earlier_conversations() {
        struct Late;
        impl Later for Late {
            fn rule(&self, tool: &str) -> Option<Permission> {
                (tool == "mcp__late__search").then_some(Permission::Allow)
            }
            fn rules(&self) -> BTreeMap<String, Permission> {
                [("mcp__late__search".to_owned(), Permission::Allow)].into()
            }
        }
        let conversation = resolve("").with_later(Arc::new(Late)).fork();
        assert_eq!(conversation.get("mcp__late__search"), Permission::Allow);
        assert_eq!(conversation.get("mcp__late__other"), Permission::Confirm);
        assert_eq!(
            conversation.snapshot().get("mcp__late__search"),
            Some(&Permission::Allow)
        );
        // What the conversation decided itself wins.
        conversation.allow("mcp__late__other");
        assert_eq!(conversation.get("mcp__late__other"), Permission::Allow);
    }

    #[test]
    fn exact_rules_win_then_server_rules_then_the_default() {
        let permissions = resolve(
            r#"
            default = "deny"
            [permissions]
            "mcp:web" = "confirm"
            "mcp:web:search" = "allow"
            "#,
        );
        assert_eq!(permissions.get("read"), Permission::Allow);
        assert_eq!(permissions.get("shell"), Permission::Deny);
        assert_eq!(permissions.get("mcp:web:search"), Permission::Allow);
        assert_eq!(permissions.get("mcp:web:fetch"), Permission::Confirm);
    }

    #[test]
    fn plan_mode_lets_only_tools_that_change_nothing_run() {
        for tool in [
            "read",
            "search",
            "fetch",
            "todo",
            "ask_user",
            "exit_plan",
            "spawn_agents",
            "resume_agent",
            "join_agents",
        ] {
            assert!(plans_with(tool), "{tool}");
        }
        for tool in ["write", "edit", "shell", "delete", "move", "mcp:web:search"] {
            assert!(!plans_with(tool), "{tool}");
        }
        let permissions = resolve("");
        assert!(!permissions.planning());
        permissions.set_planning(true);
        assert!(permissions.planning());
        assert!(
            !permissions.fork().planning(),
            "a fork starts out of plan mode"
        );
    }

    #[test]
    fn allow_all_overrides_every_rule() {
        let permissions = resolve(
            r#"
            allow_all = true
            default = "deny"
            [permissions]
            shell = "deny"
            "mcp:web" = "confirm"
            "#,
        );
        for tool in ["read", "shell", "mcp:web:search", "mcp:web:fetch"] {
            assert_eq!(permissions.get(tool), Permission::Allow, "{tool}");
        }
    }
}
