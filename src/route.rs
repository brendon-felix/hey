/* -------------------------------------------------------------------------- */
/*                                  route.rs                                  */
/* -------------------------------------------------------------------------- */

//! Which machine each of an agent's tools runs on: the host, or the remote
//! client following the run, which lends its own tools. A tool both offer
//! takes a `machine` argument, which every call to it names.

use std::collections::HashMap;
use std::sync::Arc;

use rig_core::completion::ToolDefinition;
use rig_core::tool::{DynamicTool, ToolErrorKind, ToolExecutionError, ToolOutput};
use rig_tools::{Live, Seen};
use serde_json::{Value, json};

use crate::checkpoint::{self, Turn};
use crate::host::Run;
use crate::projects::Projects;
use crate::protocol::{AgentId, Call, Lent};
use crate::skills::{self, Found};
use crate::toolbox::{Place, Toolbox, dynamic};

/// The argument that names the machine a call runs on.
pub const ARG: &str = "machine";

/// What a run's agents can call: this host's tools, and those the client
/// that started the run lends.
#[derive(Clone)]
pub struct Kit {
    pub toolbox: Arc<Toolbox>,
    /// This host's name.
    pub host: String,
    pub lent: Option<Lent>,
    /// The skills on the client's machine, which its agents load there.
    pub client_skills: Vec<crate::skills::Skill>,
    pub run: Arc<Run>,
    /// Where projects live, to tell which machine a path is on.
    pub projects: Arc<Projects>,
    /// The local worker run's working directory, also used by its subagents.
    pub directory: Option<std::path::PathBuf>,
    /// Where the answer keeps the files its calls on the host change, for
    /// `/undo`; `None` when checkpoints are off.
    pub turn: Option<Arc<Turn>>,
}

/// A subagent, which the calls it makes on the client are shown under.
#[derive(Clone)]
pub struct Tag {
    pub agent: AgentId,
    pub label: String,
}

impl Kit {
    /// The tools of one agent, sharing what it has `seen` and showing a
    /// running command's output through `live`; `tag` names a subagent.
    pub fn tools(
        &self,
        host_skills: &Found,
        seen: &Seen,
        live: Option<Live>,
        tag: Option<Tag>,
        permissions: Arc<crate::permissions::Permissions>,
    ) -> (Vec<DynamicTool>, Arc<Routes>, Vec<crate::mcp::Tool>) {
        let (mut own, local_mcp) = self.toolbox.agent_tools(
            seen,
            Place::here(live).in_directory(self.directory.clone()),
            permissions,
        );
        let loader = host_skills.loader();
        // Even an empty host catalog needs a loader when the client lends one,
        // so `skill` can name any machine following the run.
        if !loader.skills.is_empty()
            || self.lent.as_ref().is_some_and(|lent| {
                lent.tools
                    .iter()
                    .any(|tool| tool.name.as_str() == skills::TOOL)
            })
        {
            own.push(dynamic(loader));
        }
        let own: Vec<DynamicTool> = match &self.turn {
            None => own,
            Some(turn) => own
                .into_iter()
                .map(|tool| match tool.name().as_str() {
                    "write" | "edit" | "edit_many" | "move" | "move_many" | "delete" => {
                        checkpoint::files(tool, turn.clone(), self.directory.clone())
                    }
                    "shell" | "bash" => checkpoint::shell(tool, turn.clone()),
                    _ => tool,
                })
                .collect(),
        };
        let Some(lent) = &self.lent else {
            let routes = Routes::host_only(&self.host)
                .with_projects(self.projects.clone())
                .with_shell(self.toolbox.shell().clone());
            return (own, Arc::new(routes), local_mcp);
        };
        let routes = Arc::new(
            Routes::new(&self.host, lent, &own)
                .with_run(self.run.clone())
                .with_projects(self.projects.clone())
                .with_shell(self.toolbox.shell().clone()),
        );
        let mut tools: Vec<DynamicTool> = own
            .into_iter()
            .map(|tool| match routes.on.get(tool.name().as_str()) {
                Some(On::Either) => self.either(tool, &routes, tag.clone()),
                _ => tool,
            })
            .collect();
        let client_only = lent
            .tools
            .iter()
            .filter(|tool| routes.on.get(tool.name.as_str()) == Some(&On::Client))
            .map(|tool| self.client_only(tool.clone(), &lent.machine, tag.clone()));
        tools.extend(client_only);
        (tools, routes, local_mcp)
    }

    /// `tool`, run on the host or the client as the call's `machine` says.
    fn either(&self, tool: DynamicTool, routes: &Arc<Routes>, tag: Option<Tag>) -> DynamicTool {
        let definition = tool.definition();
        let (host, client) = (&self.host, routes.client.as_deref().unwrap_or_default());
        let description = format!(
            "{}\n\nRuns on the machine `{ARG}` names: `{host}`, where you run, or `{client}`, the user's machine.",
            definition.description
        );
        let parameters = with_machine(definition.parameters, host, client);
        // Later clients may join the conversation, so the machines are not
        // fixed here: a call names one that follows it now.
        let description = format!(
            "{description} A machine of the user's that opens this conversation while it runs can be named too; a call naming one that is not following it fails and lists those that are."
        );
        let name = definition.name.clone();
        let shell = self.lent.as_ref().and_then(|lent| lent.shell.as_deref());
        let description = match shell {
            Some(shell)
                if matches!(name.as_str(), "shell" | "spawn_process")
                    && shell != self.toolbox.shell().label() =>
            {
                format!(
                    "{description} On `{client}` the command runs with `{shell}` instead: write \
                     it in that shell's syntax there. Other machines may use yet another shell."
                )
            }
            _ => description,
        };
        let (run, routes) = (self.run.clone(), routes.clone());
        DynamicTool::new_with_context(
            definition.name,
            description,
            parameters,
            move |context, mut args| {
                let (tool, run, routes, name, tag) = (
                    tool.clone(),
                    run.clone(),
                    routes.clone(),
                    name.clone(),
                    tag.clone(),
                );
                Box::pin(async move {
                    let machine = take_machine(&mut args);
                    match routes.target(name.as_str(), machine.as_deref()) {
                        Ok(Target::Host) => match routes.misplaced(&args) {
                            Some(error) => Err(ToolExecutionError::invalid_args(error)),
                            None => tool.run_with(context, args).await,
                        },
                        Ok(Target::Client(machine)) => {
                            call(&run, machine, name.as_str(), args, tag).await
                        }
                        Err(error) => Err(ToolExecutionError::invalid_args(error)),
                    }
                })
            },
        )
        .with_annotations(definition.annotations)
    }

    /// A tool only the client has, run there.
    fn client_only(
        &self,
        definition: ToolDefinition,
        machine: &str,
        tag: Option<Tag>,
    ) -> DynamicTool {
        let description = format!(
            "{}\n\nRuns on `{machine}`, the user's machine.",
            definition.description
        );
        let (run, machine) = (self.run.clone(), machine.to_owned());
        let name = definition.name.clone();
        DynamicTool::new_with_context(
            definition.name,
            description,
            definition.parameters,
            move |_context, args| {
                let (run, machine, name, tag) =
                    (run.clone(), machine.clone(), name.clone(), tag.clone());
                Box::pin(async move { call(&run, machine, name.as_str(), args, tag).await })
            },
        )
        .with_annotations(definition.annotations)
    }
}

/// Has the client on `machine` run `tool`, through `run`.
async fn call(
    run: &Run,
    machine: String,
    tool: &str,
    args: Value,
    tag: Option<Tag>,
) -> Result<ToolOutput, ToolExecutionError> {
    let call = Call {
        machine,
        tool: tool.to_owned(),
        args: client_arguments(tool, args).to_string(),
        agent: tag.as_ref().map(|tag| tag.label.clone()),
    };
    let content = run
        .call(call, tag.map(|tag| tag.agent))
        .await
        .map_err(|error| ToolExecutionError::new(ToolErrorKind::Other, error))?;
    match content.is_empty() {
        true => Ok(ToolOutput::text("")),
        false => ToolOutput::content(content),
    }
}

fn client_arguments(tool: &str, mut args: Value) -> Value {
    // Old clients reject the unknown mode rather than silently upserting when
    // a caller omitted it. Never fall back to their unguarded write semantics.
    if tool == "write"
        && let Some(object) = args.as_object_mut()
    {
        object.entry("mode").or_insert_with(|| json!("create"));
    }
    args
}

/// Where a call runs.
#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Host,
    Client(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum On {
    Client,
    /// The host, or the client when the call names it.
    Either,
}

/// Which of an agent's tools run on the client, alone or as the call says.
/// Every other runs on the host.
#[derive(Default)]
pub struct Routes {
    host: String,
    client: Option<String>,
    on: HashMap<String, On>,
    /// The run, whose followers include clients that joined after it began.
    run: Option<Arc<Run>>,
    projects: Option<Arc<Projects>>,
    /// The shell the host's commands run in.
    shell: crate::sh::Shell,
}

impl std::fmt::Debug for Routes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Routes")
            .field("host", &self.host)
            .field("client", &self.client)
            .field("on", &self.on)
            .finish()
    }
}

impl Routes {
    pub(crate) fn host_only(host: &str) -> Self {
        Self {
            host: host.to_owned(),
            ..Self::default()
        }
    }

    /// Check the gateway's outer routing field, without interpreting a
    /// host-only tool's inner `machine` domain parameter as a route.
    pub fn check_gateway_route(&self, tool: &str, machine: &Value) -> Result<(), String> {
        let machine = match machine {
            Value::Null => return Ok(()),
            Value::String(machine) if machine.trim().is_empty() => return Ok(()),
            Value::String(machine) => machine,
            _ => return Err(format!("`{ARG}` must be a machine name or null")),
        };
        match self.on.get(tool) {
            None if *machine != self.host => Err(format!(
                "`{tool}` is host-only and cannot run on `{machine}`. Omit the outer `{ARG}` to use the host.{}",
                runner_hint(machine)
            )),
            Some(On::Client) if Some(machine.as_str()) != self.client.as_deref() => Err(format!(
                "`{tool}` is only available on `{}`; cannot route it to `{machine}`.",
                self.client.as_deref().unwrap_or_default()
            )),
            _ => self.target(tool, Some(machine)).map(|_| ()),
        }
    }

    pub(crate) fn new(host: &str, lent: &Lent, own: &[DynamicTool]) -> Self {
        let on = lent
            .tools
            .iter()
            .filter_map(|tool| {
                // The output store, runner broker, and run status are host-owned.
                if matches!(
                    tool.name.as_str(),
                    crate::results::CONTINUE
                        | crate::control::CONNECTIONS
                        | crate::toolbox::RUNNER_READ
                        | crate::toolbox::RUNNER_EXEC
                ) {
                    return None;
                }
                let shared = own.iter().find(|own| own.name() == &tool.name);
                let on = match shared {
                    None => On::Client,
                    // A tool with an argument of the same name stays the host's.
                    Some(own) if own.definition().parameters["properties"].get(ARG).is_some() => {
                        return None;
                    }
                    Some(_) => On::Either,
                };
                Some((tool.name.as_str().to_owned(), on))
            })
            .collect();
        Self {
            host: host.to_owned(),
            client: Some(lent.machine.clone()),
            on,
            run: None,
            projects: None,
            shell: crate::sh::Shell::default(),
        }
    }

    /// Has calls also reach clients that follow `run` from now on.
    pub fn with_run(mut self, run: Arc<Run>) -> Self {
        self.run = Some(run);
        self
    }

    pub fn with_projects(mut self, projects: Arc<Projects>) -> Self {
        self.projects = Some(projects);
        self
    }

    pub fn with_shell(mut self, shell: crate::sh::Shell) -> Self {
        self.shell = shell;
        self
    }

    /// Why a call must use a built-in tool instead, when it runs on the host.
    /// A client answers for its own calls, as its shell may differ.
    pub fn overlap(&self, tool: &str, args: &str) -> Option<String> {
        match self.target_of(tool, args) {
            Ok(Target::Client(_)) => None,
            _ => crate::mcp::deferred::overlap(tool, args, &self.shell),
        }
    }

    /// `tool`, when it runs only on the host, taking a `machine` that names
    /// the host and explaining why it cannot run on another. Agents name one
    /// out of habit, since the tools take it whenever a client is connected.
    pub(crate) fn guarded(self: &Arc<Self>, tool: DynamicTool) -> DynamicTool {
        use crate::mcp::deferred::{CALL, SEARCH};
        use crate::toolbox::{RUNNER_EXEC, RUNNER_READ};

        let definition = tool.definition();
        let name = definition.name.clone();
        // The gateways check their route themselves, and a runner is named by
        // `runner`: a `machine` beside it would be ambiguous.
        if self.host.is_empty()
            || self.routable(name.as_str())
            || matches!(name.as_str(), SEARCH | CALL | RUNNER_READ | RUNNER_EXEC)
            || definition.parameters["properties"].get(ARG).is_some()
        {
            return tool;
        }
        let routes = self.clone();
        DynamicTool::new_with_context(
            definition.name,
            definition.description,
            definition.parameters,
            move |context, mut args| {
                let machine = take_machine(&mut args).filter(|machine| !machine.trim().is_empty());
                let error = match machine {
                    Some(machine) if machine != routes.host => Some(format!(
                        "`{name}` did not run: it cannot run on `{machine}` now, only on `{}`, \
                         where it runs without `{ARG}`.{}",
                        routes.host,
                        runner_hint(&machine)
                    )),
                    _ => routes.misplaced(&args),
                };
                let tool = tool.clone();
                Box::pin(async move {
                    match error {
                        Some(error) => Err(ToolExecutionError::invalid_args(error)),
                        None => tool.run_with(context, args).await,
                    }
                })
            },
        )
        .with_annotations(definition.annotations)
    }

    /// Why a command cannot start on the host in the `cwd` of `args`: it is
    /// not there, but in a project's copy on another machine.
    fn misplaced(&self, args: &Value) -> Option<String> {
        let cwd = args.get("cwd")?.as_str()?;
        if std::path::Path::new(cwd).is_dir() {
            return None;
        }
        let (machine, project) = self.projects.as_ref()?.holding(cwd, &self.host)?;
        let reach = if self.machines().contains(&machine) {
            format!(" Set `{ARG}` to `{machine}` to run it there.")
        } else {
            match runner_hint(&machine) {
                hint if hint.is_empty() => {
                    format!(" `{machine}` is not following this conversation.")
                }
                hint => hint,
            }
        };
        Some(format!(
            "the command did not run: `{cwd}` is not on `{}`, but in `{project}` on `{machine}`.{reach}",
            self.host
        ))
    }

    /// Every machine a call can name: the host, the client that began the
    /// run, and those following it.
    fn machines(&self) -> Vec<String> {
        let mut machines = vec![self.host.clone()];
        machines.extend(self.client.clone());
        if let Some(run) = &self.run {
            machines.extend(run.followed_machines());
        }
        let mut seen = std::collections::HashSet::new();
        machines.retain(|machine| seen.insert(machine.clone()));
        machines
    }

    pub(crate) fn connection_catalog(&self) -> Value {
        let mut shared = Vec::new();
        let mut client_only = Vec::new();
        for (tool, on) in &self.on {
            match on {
                On::Either => &mut shared,
                On::Client => &mut client_only,
            }
            .push(tool.as_str());
        }
        shared.sort_unstable();
        client_only.sort_unstable();
        json!({
            "default_host": self.host,
            "lending_client": self.client,
            "host_or_live_follower_tools": shared,
            "lending_client_only_tools": client_only,
        })
    }

    pub fn routable(&self, tool: &str) -> bool {
        self.on.contains_key(tool)
    }

    pub fn shared(&self, tool: &str) -> bool {
        self.on.get(tool) == Some(&On::Either)
    }

    /// Where a call to `tool` with `args` runs.
    pub fn target_of(&self, tool: &str, args: &str) -> Result<Target, String> {
        let args: Value = serde_json::from_str(args).unwrap_or_default();
        self.target(tool, args.get(ARG).and_then(Value::as_str))
    }

    /// Where a call to `tool` naming `machine` runs. A call to a tool both
    /// have that names none runs on the host.
    fn target(&self, tool: &str, machine: Option<&str>) -> Result<Target, String> {
        let client = || self.client.clone().unwrap_or_default();
        match (
            self.on.get(tool),
            machine.filter(|name| !name.trim().is_empty()),
        ) {
            (None, _) => Ok(Target::Host),
            (Some(On::Client), _) => Ok(Target::Client(client())),
            (Some(On::Either), Some(machine)) if machine == self.host => Ok(Target::Host),
            (Some(On::Either), Some(machine)) if Some(machine) == self.client.as_deref() => {
                Ok(Target::Client(client()))
            }
            // A client that joined after the run began.
            (Some(On::Either), Some(machine))
                if self
                    .run
                    .as_ref()
                    .is_some_and(|run| run.followed_on(machine)) =>
            {
                Ok(Target::Client(machine.to_owned()))
            }
            // A call that leaves it out runs where the model runs.
            (Some(On::Either), None) => Ok(Target::Host),
            (Some(On::Either), Some(machine)) => Err(format!(
                "no machine `{machine}` is following this conversation; `{ARG}` is one of: {}.{}",
                self.machines()
                    .iter()
                    .map(|machine| format!("`{machine}`"))
                    .collect::<Vec<_>>()
                    .join(", "),
                runner_hint(machine)
            )),
        }
    }
}

/// How to reach `machine` when it is an enrolled runner, which has permissions
/// of its own, so that a call is never sent there unasked.
fn runner_hint(machine: &str) -> String {
    let named = |names: Vec<String>| names.iter().any(|name| name == machine);
    if named(crate::machine_runner::exec_names()) {
        format!(
            " It is an enrolled runner: `{}` with `runner: \"{machine}\"` runs a command there.",
            crate::toolbox::RUNNER_EXEC
        )
    } else if named(crate::machine_runner::names()) {
        format!(
            " It is an enrolled runner: `{}` with `runner: \"{machine}\"` reads a file there.",
            crate::toolbox::RUNNER_READ
        )
    } else {
        String::new()
    }
}

/// `parameters` with the optional `machine` argument, which names `host` or
/// `client`.
fn with_machine(mut parameters: Value, host: &str, client: &str) -> Value {
    let argument = json!({
        "type": "string",
        "description": format!(
            "The machine it runs on: `{host}`, where you run (the default), or the name of a user's machine following this conversation, such as `{client}`."
        ),
    });
    if let Some(schema) = parameters.as_object_mut() {
        let properties = schema.entry("properties").or_insert_with(|| json!({}));
        if let Some(properties) = properties.as_object_mut() {
            properties.insert(ARG.to_owned(), argument);
        }
    }
    parameters
}

/// Takes the `machine` argument out of `args`, which the tool itself does
/// not take.
fn take_machine(args: &mut Value) -> Option<String> {
    let machine = args.as_object_mut()?.remove(ARG)?;
    machine.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use rig_core::message::ToolName;

    use super::*;

    fn tool(name: &str, parameters: Value) -> DynamicTool {
        DynamicTool::new(ToolName::new(name).unwrap(), "", parameters, |_| {
            Box::pin(async { Ok(ToolOutput::text("")) })
        })
    }

    fn routes_with(client_tools: &[&str]) -> Routes {
        let own = [
            tool(
                "read",
                json!({ "type": "object", "properties": { "path": {} } }),
            ),
            dynamic(Found::default().loader()),
            tool("move_many", json!({"type":"object"})),
            tool(
                "mcp__x__y",
                json!({ "type": "object", "properties": { "machine": {} } }),
            ),
        ];
        let lent = Lent {
            machine: "laptop".into(),
            tools: client_tools
                .iter()
                .map(|name| tool(name, json!({ "type": "object" })).definition())
                .collect(),
            deferred: None,
            shell: None,
        };
        Routes::new("fermi", &lent, &own)
    }

    fn routes() -> Routes {
        routes_with(&["read", "mcp__nu__run", "mcp__x__y"])
    }

    #[test]
    fn writes_sent_to_clients_cannot_fall_back_to_legacy_upsert() {
        let create = client_arguments("write", json!({"path":"a", "content":"new"}));
        assert_eq!(create["mode"], "create");
        assert!(serde_json::from_value::<rig_tools::WriteArgs>(create.clone()).is_err());
        assert!(serde_json::from_value::<crate::file_tools::WriteArgs>(create).is_ok());
        let overwrite = json!({"path":"a", "content":"new", "mode":"overwrite"});
        assert_eq!(client_arguments("write", overwrite.clone()), overwrite);
        assert!(serde_json::from_value::<rig_tools::WriteArgs>(overwrite).is_err());
        let edit = json!({"path":"a", "old_text":"a", "new_text":"b"});
        assert_eq!(client_arguments("edit", edit.clone()), edit);
    }

    #[test]
    fn host_only_tools_cannot_be_lent_by_a_client() {
        for name in [
            crate::results::CONTINUE,
            crate::control::CONNECTIONS,
            crate::toolbox::RUNNER_READ,
            crate::toolbox::RUNNER_EXEC,
        ] {
            let routes = routes_with(&[name]);
            assert!(!routes.routable(name));
            assert_eq!(routes.target_of(name, "{}"), Ok(Target::Host));
            assert!(routes.check_gateway_route(name, &json!("laptop")).is_err());
        }
    }

    #[test]
    fn batch_moves_require_a_client_that_lends_them() {
        let old = routes_with(&["move"]);
        assert!(
            old.check_gateway_route("move_many", &json!("laptop"))
                .is_err()
        );
        let updated = routes_with(&["move", "move_many"]);
        assert!(
            updated
                .check_gateway_route("move_many", &json!("laptop"))
                .is_ok()
        );
        assert_eq!(
            updated.target_of("move_many", r#"{"machine":"laptop"}"#),
            Ok(Target::Client("laptop".into()))
        );
    }

    #[test]
    fn skill_routes_to_the_starting_client_and_later_followers_when_lent() {
        let run = Arc::new(Run::new("hi".into(), "test/model".into(), 0, || {}));
        let routes = routes_with(&[skills::TOOL]).with_run(run.clone());
        let legacy = routes_with(&["read"]).with_run(run.clone());
        assert!(routes.routable(skills::TOOL));
        assert!(!legacy.routable(skills::TOOL));
        assert_eq!(routes.target_of(skills::TOOL, "{}"), Ok(Target::Host));
        assert_eq!(
            routes.target_of(skills::TOOL, r#"{"machine": "laptop"}"#),
            Ok(Target::Client("laptop".into()))
        );
        let desk = r#"{"machine": "desk"}"#;
        assert!(routes.target_of(skills::TOOL, desk).is_err());
        let following = run.events(Some("desk".into()), 0);
        assert_eq!(
            routes.target_of(skills::TOOL, desk),
            Ok(Target::Client("desk".into()))
        );
        assert_eq!(legacy.target_of(skills::TOOL, desk), Ok(Target::Host));
        drop(following);
        assert!(routes.target_of(skills::TOOL, desk).is_err());
    }

    #[test]
    fn calls_to_a_tool_both_have_name_the_machine_and_others_run_where_the_tool_is() {
        let routes = routes();
        let laptop = || Ok(Target::Client("laptop".into()));
        assert_eq!(
            routes.target_of("read", r#"{"path": "a"}"#),
            Ok(Target::Host),
            "left out, it is the host"
        );
        assert_eq!(
            routes.target_of("read", r#"{"machine": "fermi"}"#),
            Ok(Target::Host)
        );
        assert_eq!(
            routes.target_of("read", r#"{"machine": "laptop"}"#),
            laptop()
        );
        assert!(
            routes
                .target_of("read", r#"{"machine": "desk"}"#)
                .unwrap_err()
                .contains("no machine `desk`")
        );
        assert_eq!(
            routes.target_of("skill", r#"{"machine": "laptop"}"#),
            Ok(Target::Host),
            "the host's own"
        );
        assert_eq!(
            routes.target_of("mcp__nu__run", "{}"),
            laptop(),
            "the client's own"
        );
        assert_eq!(
            routes.target_of("mcp__x__y", r#"{"machine": "laptop"}"#),
            Ok(Target::Host),
            "a tool with its own `machine` argument stays the host's"
        );
    }

    #[tokio::test]
    async fn a_host_only_tool_takes_the_hosts_name_and_explains_any_other() {
        let routes = Arc::new(Routes::host_only("fermi"));
        let echo = DynamicTool::new(
            ToolName::new("shell").unwrap(),
            "",
            json!({"type": "object", "properties": {"command": {"type": "string"}}}),
            |args| Box::pin(async move { Ok(ToolOutput::json(args)) }),
        );
        let tool = routes.guarded(echo);
        for machine in ["fermi", ""] {
            let output = tool
                .run(json!({"command": "a", "machine": machine}))
                .await
                .unwrap();
            assert_eq!(output.as_json(), Some(&json!({"command": "a"})));
        }
        let error = tool
            .run(json!({"command": "a", "machine": "turing"}))
            .await
            .unwrap_err();
        assert!(
            error.message().contains("cannot run on `turing`"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn a_directory_of_another_machines_copy_names_that_machine() {
        let temp = tempfile::tempdir().unwrap();
        let projects =
            Projects::open(temp.path().join("projects.toml"), temp.path().join("dir")).unwrap();
        let info = crate::projects::ProjectInfo {
            root: "/nonexistent/turing/hey".into(),
            remote: None,
            branch: None,
            head: None,
        };
        projects.observe("turing", &info).unwrap();
        let routes = Routes::host_only("fermi").with_projects(Arc::new(projects));
        let error = routes
            .misplaced(&json!({"cwd": "/nonexistent/turing/hey/src"}))
            .unwrap();
        assert!(error.contains("on `turing`"), "{error}");
        for cwd in ["/nonexistent/turing/heyday", "", "/"] {
            assert_eq!(routes.misplaced(&json!({"cwd": cwd})), None, "{cwd}");
        }
    }

    #[test]
    fn the_gateway_preserves_machine_routing_for_shared_tools() {
        let routes = routes();
        let mut call = json!({
            "server": "builtin", "tool": "read", "machine": "laptop",
            "arguments": {"path": "a", "machine": "fermi"},
        });
        let (tool, args) = crate::mcp::deferred::builtin_call(&call, &routes).unwrap();
        assert_eq!(
            routes.target_of(tool, &args.to_string()),
            Ok(Target::Client("laptop".into()))
        );
        call[ARG] = Value::Null;
        let (tool, args) = crate::mcp::deferred::builtin_call(&call, &routes).unwrap();
        assert_eq!(routes.target_of(tool, &args.to_string()), Ok(Target::Host));
    }

    #[test]
    fn the_machine_argument_is_optional_and_taken_out_before_the_tool_sees_it() {
        let parameters = with_machine(
            json!({ "type": "object", "required": ["path"] }),
            "fermi",
            "laptop",
        );
        assert_eq!(parameters["properties"]["machine"]["type"], "string");
        assert_eq!(parameters["required"], json!(["path"]));

        let mut args = json!({ "path": "a", "machine": "laptop" });
        assert_eq!(take_machine(&mut args).as_deref(), Some("laptop"));
        assert_eq!(args, json!({ "path": "a" }));
    }
}
