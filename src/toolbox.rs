/* -------------------------------------------------------------------------- */
/*                                 toolbox.rs                                 */
/* -------------------------------------------------------------------------- */

//! The tools a machine runs for agents: the built-in ones, the web's and
//! its MCP servers'. A host has its own, and so does a remote client, whose
//! tools the host's agents can call on the client's machine.

mod runner_exec;
mod runner_read;
pub(crate) use runner_exec::NAME as RUNNER_EXEC;
pub(crate) use runner_read::NAME as RUNNER_READ;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use anyhow::{Context, Result};
use rig_core::completion::ToolDefinition;
use rig_core::message::ToolName;
use rig_core::serve::adapters::ToolAdapter;
use rig_core::tool::{DynamicTool, Tool, ToolErrorKind, ToolExecutionError};
use rig_tools::process::Launcher;
use rig_tools::workspace::{Stat, Workspace};
use rig_tools::{Delete, List, Live, Move, Read, Search, Seen, Shell};
use tokio::sync::watch;

use crate::agent;
use crate::config::{self, Config};
use crate::edit_many::EditMany;
use crate::file_tools::{Edit, Write};
use crate::lenient;
use crate::mcp::{self, deferred, deferred::Deferred};
use crate::move_many::MoveMany;
use crate::pdf::ReadPdf;
use crate::permissions::{Later, Origin, Permission, Permissions};
use crate::processes::{ProcessKill, ProcessList, ProcessOutput, SpawnProcess};
use crate::protocol::ServerReport;
use crate::read_many::ReadMany;
use crate::render;
use crate::table::Table;
use crate::web::{Download, Web};
use crate::workbench::Fenced;
use rig_rmcp::McpConnection;

/// The built-in tools every machine has, by name.
pub const BUILTIN: [&str; 19] = [
    Read::NAME,
    ReadMany::NAME,
    ReadPdf::NAME,
    List::NAME,
    Search::NAME,
    Write::NAME,
    Edit::NAME,
    EditMany::NAME,
    Move::NAME,
    MoveMany::NAME,
    Delete::NAME,
    Shell::NAME,
    SpawnProcess::NAME,
    ProcessOutput::NAME,
    ProcessList::NAME,
    ProcessKill::NAME,
    Table::NAME,
    crate::clipboard_tool::NAME,
    crate::notify_tool::NAME,
];

/// This machine's name: `HEY_MACHINE`, else its host name without the
/// domain, as `hostname -s` prints it. Rules in a config shared between
/// machines are kept apart by it.
pub fn machine_name() -> String {
    if let Some(name) = std::env::var("HEY_MACHINE")
        .ok()
        .filter(|name| !name.is_empty())
    {
        return name;
    }
    let host = gethostname::gethostname().to_string_lossy().into_owned();
    match host.split('.').next() {
        Some(short) if !short.is_empty() => short.to_owned(),
        _ => "localhost".into(),
    }
}

/// How long an answer waits for MCP servers still connecting before it
/// goes on without their tools.
pub const PATIENCE: Duration = Duration::from_secs(3);

pub struct Toolbox {
    web: Web,
    mcp: Arc<Mcp>,
    push: Option<crate::notify_tool::Push>,
    fcm: Option<crate::push::Fcm>,
}

/// The MCP servers, which connect in the background, each on its own: what
/// has connected so far is what a run is given, so a slow or dead server
/// holds up neither the prompt nor the others.
struct Mcp {
    web: Web,
    tools: config::Tools,
    push_configured: bool,
    /// Every server's name, in order.
    names: Vec<String>,
    /// A reconnect must not be overwritten by an older connection attempt.
    connecting: BTreeMap<String, tokio::sync::Mutex<()>>,
    outcomes: Mutex<BTreeMap<String, Result<mcp::Connected, String>>>,
    state: RwLock<Arc<Connected>>,
    /// How many servers have yet to connect or fail.
    pending: watch::Sender<usize>,
}

/// What the MCP servers that connected offer.
#[derive(Default)]
struct Connected {
    deferred: Arc<Deferred>,
    /// The servers that list resources, by name.
    resources: Arc<[(String, McpConnection)]>,
    prompts: Vec<mcp::Prompt>,
    connections: Vec<(String, McpConnection)>,
    servers: Vec<ServerReport>,
    /// The permission of every tool known, for conversations made before
    /// the tools were.
    rules: BTreeMap<String, Permission>,
}

impl Later for Mcp {
    fn rule(&self, tool: &str) -> Option<Permission> {
        self.snapshot().rules.get(tool).copied()
    }

    fn rules(&self) -> BTreeMap<String, Permission> {
        self.snapshot().rules.clone()
    }
}

impl Mcp {
    fn snapshot(&self) -> Arc<Connected> {
        self.state
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn connect(&self, name: &str, server: &config::McpServer) -> Result<()> {
        let _attempt = self.connecting[name].lock().await;
        let outcome = if name == deferred::BUILTIN {
            Err(anyhow::anyhow!(
                "`{name}` is reserved for hey's built-in tools"
            ))
        } else {
            mcp::connect_one(name, server).await
        };
        let result = outcome
            .as_ref()
            .map(|_| ())
            .map_err(|error| anyhow::anyhow!("{error:#}"));
        self.done(name, outcome);
        result
    }

    /// Takes in how connecting to `name` went, then offers what has
    /// connected.
    fn done(&self, name: &str, outcome: Result<mcp::Connected>) {
        if let Err(error) = &outcome {
            tracing::warn!(
                server = name,
                error = format!("{error:#}"),
                "MCP server unavailable"
            );
            render::notice(&format!("MCP server `{name}` unavailable: {error:#}"));
        }
        let mut outcomes = self.outcomes.lock().unwrap_or_else(PoisonError::into_inner);
        outcomes.insert(
            name.to_owned(),
            outcome.map_err(|error| format!("{error:#}")),
        );
        self.publish(&outcomes);
    }

    fn publish(&self, outcomes: &BTreeMap<String, Result<mcp::Connected, String>>) {
        let state = Arc::new(self.offer(outcomes));
        *self.state.write().unwrap_or_else(PoisonError::into_inner) = state;
        self.pending.send_replace(self.names.len() - outcomes.len());
    }

    /// Stock hey discovers MCP tools on demand, even on small servers.
    fn offer(&self, outcomes: &BTreeMap<String, Result<mcp::Connected, String>>) -> Connected {
        let mut connected = Connected::default();
        let mut deferred_servers = Vec::new();
        let mut resources = Vec::new();
        for name in &self.names {
            let report = match outcomes.get(name) {
                None => ServerReport {
                    name: name.clone(),
                    deferred: false,
                    tools: Ok(0),
                    pending: true,
                },
                Some(Err(error)) => ServerReport {
                    name: name.clone(),
                    deferred: false,
                    tools: Err(error.clone()),
                    pending: false,
                },
                Some(Ok(offered)) => {
                    if !offered.tools.is_empty() {
                        deferred_servers.push(deferred::Server {
                            name: name.clone(),
                            summary: offered.summary.clone(),
                            tools: offered.tools.clone(),
                        });
                    }
                    if offered.resources {
                        resources.push((name.clone(), offered.connection.clone()));
                    }
                    connected.prompts.extend(offered.prompts.iter().cloned());
                    connected
                        .connections
                        .push((name.clone(), offered.connection.clone()));
                    ServerReport {
                        name: name.clone(),
                        deferred: true,
                        tools: Ok(offered.tools.len()),
                        pending: false,
                    }
                }
            };
            connected.servers.push(report);
        }
        connected.deferred = Arc::new(Deferred::new(deferred_servers, self.tools.shell.clone()));
        connected.resources = resources.into();
        let origins = origins(&self.web, &connected, self.push_configured);
        connected.rules = Permissions::resolved(
            origins.iter().map(|(name, origin)| (name.as_str(), origin)),
            &self.tools,
        );
        connected
    }
}

/// Every tool's name and where it comes from, which its permission is
/// configured by.
fn origins(web: &Web, connected: &Connected, push: bool) -> Vec<(String, Origin)> {
    let builtin = BUILTIN
        .into_iter()
        .chain(web.tools())
        .chain(push.then_some(crate::notify_tool::PUSH))
        .chain((!crate::machine_runner::names().is_empty()).then_some(RUNNER_READ))
        .chain((!crate::machine_runner::exec_names().is_empty()).then_some(RUNNER_EXEC));
    let builtin = builtin.map(|name| (name.to_owned(), Origin::Builtin));
    let stand_ins = [deferred::SEARCH, deferred::CALL]
        .into_iter()
        .chain(
            [deferred::RESOURCES, deferred::READ_RESOURCE]
                .into_iter()
                .filter(|_| !connected.resources.is_empty()),
        )
        .map(|name| (name.to_owned(), Origin::Builtin));
    let mcp = connected.deferred.tools();
    let mcp = mcp.map(|tool| (tool.name.clone(), tool.origin.clone()));
    builtin.chain(stand_ins).chain(mcp).collect()
}

/// Where the built-in tools work.
pub struct Place {
    workspace: Arc<Fenced>,
    /// The directory relative paths start from and commands run in; `None`
    /// is this process's working directory.
    base: Option<PathBuf>,
    /// Whether paths outside `base` are refused.
    confine: bool,
    /// Where a running command's output goes as it comes.
    live: Option<Live>,
}

impl Place {
    /// Anywhere on this machine, from the working directory.
    pub fn here(live: Option<Live>) -> Self {
        Self::on(Arc::new(crate::workbench::Fenced::new(Vec::new())), live)
    }

    pub fn in_directory(mut self, directory: Option<PathBuf>) -> Self {
        self.base = directory;
        self
    }

    /// Anywhere `workspace` lets them, from the working directory.
    pub fn on(workspace: Arc<Fenced>, live: Option<Live>) -> Self {
        Self {
            workspace,
            base: None,
            confine: false,
            live,
        }
    }
}

impl Toolbox {
    /// The tools `config` gives this machine. Its MCP servers connect in the
    /// background, each on its own, and their tools join as they do.
    pub fn new(config: &Config) -> Result<Self> {
        let web = Web::new(config.tools.result_bytes)?;
        let push = config
            .notifications
            .ntfy_url
            .as_deref()
            .map(crate::notify_tool::Push::new)
            .transpose()?;
        let fcm = match &config.notifications.fcm_key_file {
            Some(_) if push.is_some() => {
                anyhow::bail!("set either `notifications.ntfy_url` or `fcm_key_file`, not both")
            }
            Some(key) => Some(crate::push::Fcm::new(
                &config::expand_path(key)?,
                config::data_dir()?.join("push-devices.json"),
            )?),
            None => None,
        };
        let names: Vec<String> = config.mcp_servers.keys().cloned().collect();
        let mcp = Arc::new(Mcp {
            web: web.clone(),
            tools: config.tools.clone(),
            push_configured: push.is_some() || fcm.is_some(),
            pending: watch::channel(names.len()).0,
            connecting: names
                .iter()
                .map(|name| (name.clone(), tokio::sync::Mutex::new(())))
                .collect(),
            names,
            outcomes: Mutex::default(),
            state: RwLock::default(),
        });
        mcp.publish(&BTreeMap::new());
        for (name, server) in &config.mcp_servers {
            if server.deferred {
                tracing::debug!(
                    server = name,
                    "ignoring legacy MCP deferred setting; stock hey always defers MCP tools"
                );
            }
            let (mcp, name, server) = (mcp.clone(), name.clone(), server.clone());
            tokio::spawn(async move {
                let _ = mcp.connect(&name, &server).await;
            });
        }
        Ok(Self {
            web,
            mcp,
            push,
            fcm,
        })
    }

    pub async fn reconnect_mcp(&self, name: &str, server: &config::McpServer) -> Result<()> {
        self.mcp.connect(name, server).await
    }

    /// Waits until every MCP server has connected or failed, but for at
    /// most `patience`: what a run starts with is then what is known.
    pub async fn settled(&self, patience: Duration) {
        let mut pending = self.mcp.pending.subscribe();
        _ = tokio::time::timeout(patience, pending.wait_for(|pending| *pending == 0)).await;
    }

    /// Where the permissions of tools that connected later are found.
    pub fn later(&self) -> Arc<dyn Later> {
        self.mcp.clone()
    }

    /// The shell this machine's commands run in.
    pub fn shell(&self) -> &crate::sh::Shell {
        &self.mcp.tools.shell
    }

    pub fn servers(&self) -> Vec<ServerReport> {
        self.mcp.snapshot().servers.clone()
    }

    /// What the model is told of the deferred MCP servers.
    pub fn preamble(&self) -> Option<String> {
        self.mcp.snapshot().deferred.preamble()
    }

    /// The prompts the MCP servers offer so far.
    pub fn prompts(&self) -> Vec<mcp::Prompt> {
        self.mcp.snapshot().prompts.clone()
    }

    /// The text of `prompt`, for the `arguments` typed after it.
    pub async fn prompt(&self, prompt: &mcp::Prompt, arguments: &str) -> Result<String> {
        let (server, name) = (&prompt.server, &prompt.name);
        let connected = self.mcp.snapshot();
        let (_, connection) = connected
            .connections
            .iter()
            .find(|(of, _)| of == server)
            .with_context(|| format!("no MCP server `{server}`"))?;
        mcp::get_prompt(connection, name, prompt.arguments(arguments)).await
    }

    /// Every tool's name and where it comes from, which its permission is
    /// configured by.
    pub fn origins(&self) -> Vec<(String, Origin)> {
        let push = self.push.is_some() || self.fcm.is_some();
        origins(&self.web, &self.mcp.snapshot(), push)
    }

    /// Where phones register for alerts, when Firebase is configured.
    pub fn fcm(&self) -> Option<crate::push::Fcm> {
        self.fcm.clone()
    }

    /// The tools of one agent working in `place`. `edit` and `write` refuse
    /// to clobber a file changed since `read` saw it, which takes all three
    /// sharing what was `seen`.
    pub fn tools(
        &self,
        seen: &Seen,
        place: Place,
        permissions: Option<Arc<Permissions>>,
    ) -> Vec<DynamicTool> {
        self.tools_from(seen, place, permissions, &self.mcp.snapshot())
    }

    /// Keep discovery and typed activation on the same connection snapshot.
    pub(crate) fn agent_tools(
        &self,
        seen: &Seen,
        place: Place,
        permissions: Arc<Permissions>,
    ) -> (Vec<DynamicTool>, Vec<mcp::Tool>) {
        let connected = self.mcp.snapshot();
        let mut tools = self.tools_from(seen, place, Some(permissions), &connected);
        // Only the host (including a local worker) has the broker. Never
        // publish the runner tool in a follower's lent toolbox definitions.
        let runners = crate::machine_runner::names();
        if !runners.is_empty() {
            tools.push(dynamic(runner_read::RunnerRead(runners)));
        }
        let exec_runners = crate::machine_runner::exec_names();
        if !exec_runners.is_empty() {
            tools.push(dynamic(runner_exec::RunnerExec(exec_runners)));
        }
        (tools, connected.deferred.offered().cloned().collect())
    }

    fn tools_from(
        &self,
        seen: &Seen,
        place: Place,
        permissions: Option<Arc<Permissions>>,
        connected: &Connected,
    ) -> Vec<DynamicTool> {
        let Place {
            workspace,
            base,
            confine,
            live,
        } = place;
        let workspace = Arc::new((*workspace).clone().with_shell(self.shell().clone()));
        let launcher = match &base {
            Some(dir) => Launcher::default().in_dir(dir),
            None => Launcher::default(),
        };
        let spawn = || SpawnProcess {
            workspace: workspace.clone(),
            launcher: launcher.clone(),
            confine,
            spill: agent::spill(),
        };
        let located = |tool| located(tool, workspace.clone(), base.clone(), confine);
        let background = located(in_shell(dynamic(spawn()), self.shell()));
        let shell = Shell {
            workspace: workspace.clone(),
            launcher,
            live,
            spill: agent::spill(),
            confine,
            ..Shell::default()
        };
        let shell = backgrounded(
            located(in_shell(dynamic(shell), self.shell())),
            background.clone(),
        );
        let builtin = [
            dynamic(Read {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
                seen: seen.clone(),
            }),
            dynamic(Write {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
                seen: seen.clone(),
            }),
            dynamic(Edit {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
                seen: seen.clone(),
            }),
            dynamic(EditMany {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
                seen: seen.clone(),
            }),
            dynamic(ReadMany(Read {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
                seen: seen.clone(),
            })),
            dynamic(ReadPdf {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
            }),
            dynamic(List {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
            }),
            dynamic(Search {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
            }),
            dynamic(Move {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
            }),
            dynamic(MoveMany {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
            }),
            dynamic(Delete {
                workspace: workspace.clone(),
                base: base.clone(),
                confine,
            }),
            dynamic(Download {
                http: self.web.http(),
                workspace,
                base,
                confine,
            }),
            shell.clone(),
            aliased(shell, ALIAS),
            background,
            dynamic(ProcessOutput),
            dynamic(ProcessList),
            dynamic(ProcessKill),
            dynamic(Table),
            dynamic(crate::clipboard_tool::Clipboard),
            dynamic(crate::notify_tool::Notify),
            dynamic(self.web.fetch()),
            dynamic(self.web.image_search()),
        ];
        let search = self.web.search().map(dynamic);
        let stand_ins = deferred::tools(&connected.deferred, permissions)
            .into_iter()
            .chain(deferred::resource_tools(&connected.resources));
        builtin
            .into_iter()
            .chain(search)
            .chain(self.push.clone().map(dynamic))
            .chain(self.fcm.clone().map(dynamic))
            .chain(stand_ins)
            .collect()
    }

    /// What each tool is, as an agent elsewhere is told of it.
    pub fn definitions(&self) -> Vec<ToolDefinition> {
        self.tools(&Seen::default(), Place::here(None), None)
            .iter()
            .map(DynamicTool::definition)
            .collect()
    }
}

/// `tool` as one defined at runtime, which a host can route to the machine
/// a call names, keeping what its annotations say it does.
pub fn dynamic<T: Tool + 'static>(tool: T) -> DynamicTool {
    let name = ToolName::new(T::NAME).expect("built-in tool names are valid");
    let (description, parameters) = (tool.description(), tool.parameters());
    let annotations = tool.annotations();
    let optional = lenient::optional_strings(&parameters);
    let tool = Arc::new(ToolAdapter::new(tool));
    DynamicTool::new_with_context(name, description, parameters, move |context, args| {
        let tool = tool.clone();
        let args = lenient::without_blanks(lenient::normalize(T::NAME, args), &optional);
        Box::pin(async move {
            tool.run_with(context, args)
                .await
                .map_err(|error| briefly(T::NAME, error))
        })
    })
    .with_annotations(annotations)
}

/// `tool`, which starts a command, saying which shell it runs in.
fn in_shell(tool: DynamicTool, shell: &crate::sh::Shell) -> DynamicTool {
    let definition = tool.definition();
    DynamicTool::new_with_context(
        definition.name,
        shell.describe(&definition.description),
        definition.parameters,
        move |context, args| {
            let tool = tool.clone();
            Box::pin(async move { tool.run_with(context, args).await })
        },
    )
    .with_annotations(definition.annotations)
}

/// `tool`, which starts a command, checking first that the directory it is to
/// start in is there: the system reports a missing one as if the shell itself
/// were missing.
fn located(
    tool: DynamicTool,
    workspace: Arc<Fenced>,
    base: Option<PathBuf>,
    confine: bool,
) -> DynamicTool {
    let definition = tool.definition();
    let name = definition.name.clone();
    DynamicTool::new_with_context(
        definition.name,
        definition.description,
        definition.parameters,
        move |context, args| {
            let args = lenient::normalize(name.as_str(), args);
            let cwd = args["cwd"].as_str().filter(|cwd| !cwd.is_empty());
            let dir = match cwd {
                Some(cwd) => {
                    Some(workspace.join(base.as_deref().unwrap_or(Path::new("")), Path::new(cwd)))
                }
                None => base.clone(),
            };
            // A confined tool refuses a directory outside its own itself, and
            // one that cannot be looked at is its to report too.
            let missing = dir
                .filter(|_| !confine)
                .filter(|dir| matches!(workspace.stat(dir), Ok(stat) if stat != Stat::Dir));
            let tool = tool.clone();
            Box::pin(async move {
                if let Some(dir) = missing {
                    return Err(ToolExecutionError::new(
                        ToolErrorKind::NotFound,
                        format!(
                            "the command did not run: its working directory `{}` is not a \
                             directory on `{}`, where this call ran. Correct `cwd`, or run the \
                             command on the machine that has it.",
                            dir.display(),
                            machine_name()
                        ),
                    ));
                }
                tool.run_with(context, args).await
            })
        },
    )
    .with_annotations(definition.annotations)
}

/// The longest part of an argument error the model is shown.
const ARGUMENT_ERROR: usize = 300;

/// `error`, when it is arguments that did not parse, without the arguments
/// it echoes: a long edit sent back whole costs the model its context and
/// does not say what was wrong.
fn briefly(tool: &str, error: ToolExecutionError) -> ToolExecutionError {
    if error.kind() != ToolErrorKind::InvalidArgs
        || !error
            .message()
            .starts_with("failed to parse tool arguments")
    {
        return error;
    }
    let message = error.message();
    let end = message
        .char_indices()
        .nth(ARGUMENT_ERROR)
        .map_or(message.len(), |(at, _)| at);
    let cut = if end < message.len() { "…" } else { "" };
    let hint = match tool {
        "edit" => {
            " `edits` must be a JSON array of {\"old_text\", \"new_text\"} objects (a \
             string holding that JSON works only if it is valid JSON); or send `path`, \
             `old_text` and `new_text` as top-level fields for one change. For a large \
             partial change, make several smaller edits."
        }
        "edit_many" => {
            " `files` must be a JSON array of {\"path\", \"edits\"} objects, where `edits` is \
             an array of {\"old_text\", \"new_text\"} objects."
        }
        _ => " Send the arguments as one JSON object that matches the tool's schema.",
    };
    ToolExecutionError::invalid_args(format!("{}{cut}.{hint}", &message[..end]))
}

/// The name other agents give `shell`, which models call it by.
pub const ALIAS: &str = "bash";

/// The policy shared by entry points that perform the same operation.
pub fn canonical(name: &str) -> &str {
    match name {
        ALIAS => Shell::NAME,
        ReadMany::NAME | ReadPdf::NAME => Read::NAME,
        MoveMany::NAME => Move::NAME,
        EditMany::NAME => Edit::NAME,
        _ => name,
    }
}

/// `tool` under another `name`, taking the same arguments, so that a model
/// that calls it by that name is not told it does not exist.
fn aliased(tool: DynamicTool, name: &str) -> DynamicTool {
    let definition = tool.definition();
    let description = format!("Same as `{}`.", definition.name);
    DynamicTool::new_with_context(
        ToolName::new(name).expect("alias names are valid"),
        description,
        definition.parameters,
        move |context, args| {
            let tool = tool.clone();
            Box::pin(async move { tool.run_with(context, args).await })
        },
    )
    .with_annotations(definition.annotations)
}

/// `shell`, which sends a call that asks for `run_in_background`, as Claude
/// Code's Bash tool takes it, to `spawn_process`. The schema stays `shell`'s.
fn backgrounded(shell: DynamicTool, spawn: DynamicTool) -> DynamicTool {
    let definition = shell.definition();
    DynamicTool::new_with_context(
        definition.name,
        definition.description,
        definition.parameters,
        move |context, args| {
            let background = args
                .get("run_in_background")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let tool = if background { &spawn } else { &shell };
            let tool = tool.clone();
            Box::pin(async move { tool.run_with(context, args).await })
        },
    )
    .with_annotations(definition.annotations)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_alerts_are_available_only_when_configured() {
        for (text, enabled) in [
            ("", false),
            (
                "[notifications]\nntfy_url = 'https://ntfy.example.com/hey'",
                true,
            ),
        ] {
            let config: Config = toml::from_str(text).unwrap();
            let toolbox = Toolbox::new(&config).unwrap();
            assert_eq!(
                toolbox
                    .definitions()
                    .iter()
                    .any(|tool| tool.name == crate::notify_tool::PUSH),
                enabled
            );
            assert_eq!(
                toolbox
                    .origins()
                    .iter()
                    .any(|(name, _)| name == crate::notify_tool::PUSH),
                enabled
            );
        }
    }

    #[tokio::test]
    async fn a_hung_server_does_not_hold_up_the_toolbox() {
        // `sleep` starts but never speaks MCP, so connecting waits for it.
        let config: Config = toml::from_str(
            r#"
            [mcp_servers.hung]
            command = "sleep"
            args = ["30"]
        "#,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let toolbox = Toolbox::new(&config).unwrap();
        assert!(started.elapsed() < Duration::from_millis(500));
        // A run waits only as long as it is told to for what is pending.
        let waited = std::time::Instant::now();
        toolbox.settled(Duration::from_millis(200)).await;
        assert!(waited.elapsed() < Duration::from_secs(2));
        let servers = toolbox.servers();
        assert!(servers[0].pending);
        assert!(toolbox.definitions().iter().any(|tool| tool.name == "read"));
    }

    #[tokio::test]
    async fn a_server_that_cannot_start_neither_delays_nor_blocks_the_toolbox() {
        let config: Config = toml::from_str(
            r#"
            [mcp_servers.broken]
            command = "/nonexistent/hey-test-server"
        "#,
        )
        .unwrap();
        let started = std::time::Instant::now();
        let toolbox = Toolbox::new(&config).unwrap();
        // Known at once, still connecting.
        assert!(started.elapsed() < Duration::from_millis(500));
        let servers = toolbox.servers();
        assert_eq!(servers.len(), 1);
        assert!(servers[0].pending || servers[0].tools.is_err());
        // It fails fast, and what then runs has the built-in tools.
        toolbox.settled(Duration::from_secs(5)).await;
        let servers = toolbox.servers();
        assert!(!servers[0].pending);
        assert!(servers[0].tools.is_err());
        assert!(toolbox.definitions().iter().any(|tool| tool.name == "read"));
    }

    #[tokio::test]
    async fn write_defaults_to_create_without_clobbering() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("a.txt");
        std::fs::write(&file, "old").unwrap();
        let toolbox = Toolbox::new(&Config::default()).unwrap();
        let tools = toolbox.tools(&Seen::default(), Place::here(None), None);
        let write = tools.iter().find(|tool| tool.name() == "write").unwrap();
        let result = write
            .run(serde_json::json!({"path": file, "content": "new"}))
            .await;
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "old");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn overwrite_requires_an_existing_current_file_and_reports_the_diff() {
        use rig_core::tool::{ChangeKind, FilesChanged, ToolContext};
        use serde_json::json;

        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("nested/a.txt");
        let toolbox = Toolbox::new(&Config::default()).unwrap();
        let tools = toolbox.tools(&Seen::default(), Place::here(None), None);
        let write = tools.iter().find(|tool| tool.name() == "write").unwrap();
        let read = tools.iter().find(|tool| tool.name() == "read").unwrap();
        assert_eq!(
            write.definition().parameters["properties"]["mode"]["enum"],
            json!(["create", "overwrite"])
        );
        let overwrite = json!({"path": file, "mode": "overwrite", "content": "new"});
        assert!(write.run(overwrite.clone()).await.is_err());
        assert!(!file.parent().unwrap().exists());
        assert!(
            write
                .run(json!({"path": file, "mode": "upsert", "content": "old"}))
                .await
                .is_err()
        );
        assert!(!file.exists());

        let mut context = ToolContext::new();
        write
            .run_with(
                &mut context,
                json!({"path": file, "mode": "create", "content": "old"}),
            )
            .await
            .unwrap();
        let created = context.result::<FilesChanged>().unwrap().unwrap();
        assert_eq!(created.0[0].kind, ChangeKind::Created);
        std::fs::write(&file, "external").unwrap();
        let error = write.run(overwrite.clone()).await.unwrap_err();
        assert!(error.message().contains("changed since"), "{error}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "external");

        read.run(json!({"path": file})).await.unwrap();
        let mut context = ToolContext::new();
        write.run_with(&mut context, overwrite).await.unwrap();
        let changes = context.result::<FilesChanged>().unwrap().unwrap();
        assert_eq!(changes.0[0].kind, ChangeKind::Modified);
        assert_eq!(changes.0[0].before_text.as_deref(), Some("external"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "new");
        assert_eq!(
            std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
            1
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn commands_run_in_the_configured_shell() {
        use serde_json::json;

        // `echo` stands in for a shell: it prints how it was called.
        let run = async |shell: &str| {
            let config = format!("[tools]\nshell = [\"{shell}\", \"-x\"]");
            let toolbox = Toolbox::new(&toml::from_str(&config).unwrap()).unwrap();
            let tools = toolbox.tools(&Seen::default(), Place::here(None), None);
            let find = |name: &str| tools.iter().find(|tool| tool.name() == name).unwrap();
            for name in ["shell", "spawn_process"] {
                let description = find(name).definition().description;
                assert!(
                    description.contains(&format!("`{shell} -x`")),
                    "{description}"
                );
                assert!(!description.contains("`sh -c`"), "{description}");
            }
            find("shell").run(json!({"command": "a | b"})).await
        };
        let output = run("echo").await.unwrap().into_content();
        let text = output[0].as_text().unwrap();
        assert!(text.starts_with("-x a | b\n"), "{text}");
        let error = run("hey-no-such-shell").await.unwrap_err();
        assert!(error.message().contains("`hey-no-such-shell`"), "{error}");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_missing_working_directory_is_named_and_a_blank_one_is_left_out() {
        use serde_json::json;

        let toolbox = Toolbox::new(&Config::default()).unwrap();
        let tools = toolbox.tools(&Seen::default(), Place::here(None), None);
        for name in ["shell", "bash", "spawn_process"] {
            let tool = tools.iter().find(|tool| tool.name() == name).unwrap();
            let error = tool
                .run(json!({"command": "true", "cwd": "/nonexistent/hey"}))
                .await
                .unwrap_err();
            assert_eq!(error.kind(), ToolErrorKind::NotFound);
            assert!(
                error
                    .message()
                    .contains("`/nonexistent/hey` is not a directory")
            );
            assert!(error.message().contains(&machine_name()));
            tool.run(json!({"command": "true", "cwd": ""}))
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn stale_edit_refuses_until_the_current_text_was_shown() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("a.txt");
        let filler = "filler\n".repeat(2000);
        std::fs::write(&file, format!("target\noriginal\n{filler}")).unwrap();
        let toolbox = Toolbox::new(&Config::default()).unwrap();
        let tools = toolbox.tools(&Seen::default(), Place::here(None), None);
        let read = tools.iter().find(|tool| tool.name() == "read").unwrap();
        let edit = tools.iter().find(|tool| tool.name() == "edit").unwrap();
        let read_args = serde_json::json!({"path": file, "offset": 1, "limit": 2});
        let edit_args =
            serde_json::json!({"path": file, "old_text": "target", "new_text": "updated"});
        read.run(read_args).await.unwrap();
        let external = format!("target\nchanged by another writer\n{filler}");
        std::fs::write(&file, &external).unwrap();
        // The text to replace is gone, so there is nothing to show: read first.
        let gone = serde_json::json!({"path": file, "old_text": "original", "new_text": "x"});
        for _ in 0..2 {
            let error = edit.run(gone.clone()).await.unwrap_err();
            assert_eq!(std::fs::read_to_string(&file).unwrap(), external);
            assert!(error.message().contains("changed since"), "{error}");
            assert!(error.message().contains("Use `read`"), "{error}");
        }
        // A unique anchor is refused too, but with the lines now around it.
        let error = edit.run(edit_args.clone()).await.unwrap_err();
        assert_eq!(std::fs::read_to_string(&file).unwrap(), external);
        assert!(error.message().contains("changed since"), "{error}");
        assert!(
            error.message().contains("changed by another writer"),
            "{error}"
        );
        assert!(error.message().len() < 1000, "{error}");
        let bad_batch = serde_json::json!({"path": file, "edits": [
            {"old_text": "target", "new_text": "updated"},
            {"old_text": "original", "new_text": "other"}
        ]});
        assert!(edit.run(bad_batch).await.is_err());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), external);
        edit.run(edit_args).await.unwrap();
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            external.replacen("target", "updated", 1)
        );
    }

    #[test]
    fn an_argument_error_is_cut_and_says_what_an_edit_takes() {
        let long = format!("failed to parse tool arguments: {}", "x".repeat(5000));
        let error = briefly("edit", ToolExecutionError::invalid_args(long));
        assert!(error.message().len() < 800);
        assert!(error.message().contains("array"));
        let other = ToolExecutionError::invalid_args("no such file");
        assert_eq!(briefly("edit", other).message(), "no such file");
    }
}
