/* -------------------------------------------------------------------------- */
/*                                host/conf.rs                                */
/* -------------------------------------------------------------------------- */

//! What the host takes from its config file and can take again while it
//! runs: every answer, and every new conversation, reads the latest.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Result;

use crate::agent;
use crate::checkpoint::Checkpoints;
use crate::config::{self, Config, Providers};
use crate::hooks::Hooks;
use crate::memory::{self, Memory};
use crate::permissions::{Origin, Permissions};
use crate::protocol::Defaults;
use crate::subagents;
use crate::toolbox::Toolbox;
use crate::{compaction, control, projects, skills, tools, wake};

pub(super) struct Conf {
    pub defaults: Defaults,
    pub system_prompt: String,
    pub max_turns: usize,
    pub max_tokens: Option<u64>,
    pub result_bytes: usize,
    pub toolbox: Arc<Toolbox>,
    /// What the toolbox was made from, to keep its MCP connections while
    /// that is unchanged.
    toolbox_key: String,
    pub mcp_servers: std::collections::BTreeMap<String, config::McpServer>,
    pub providers: Providers,
    pub shared: PathBuf,
    pub memory: Option<Arc<Memory>>,
    pub compaction: config::Compaction,
    pub instructions: config::Instructions,
    pub checkpoints: Option<Arc<Checkpoints>>,
    pub goal: config::Goal,
    pub hooks: Arc<Hooks>,
    /// What new conversations start with.
    pub permissions: Arc<Permissions>,
    pub subagents: bool,
    pub subagent_model: Option<String>,
    pub remotes: Vec<String>,
}

impl Conf {
    /// What `config` gives, keeping from `previous` what is costly to make
    /// again and has not changed: the MCP connections and the checkpoints.
    pub fn build(config: &Config, previous: Option<&Conf>) -> Result<Self> {
        let toolbox_key = format!("{:?}", (&config.mcp_servers, &config.tools));
        let toolbox = match previous {
            Some(previous) if previous.toolbox_key == toolbox_key => previous.toolbox.clone(),
            _ => Arc::new(Toolbox::new(config)?),
        };
        let subagent_tools = config.subagents.enabled.then_some([
            subagents::TOOL,
            subagents::RESUME,
            subagents::JOIN,
        ]);
        let memory_tool = config.memory.enabled.then_some(memory::TOOL);
        let host_only = [
            skills::TOOL,
            compaction::TOOL,
            tools::TODO,
            tools::ASK_USER,
            tools::EXIT_PLAN,
            projects::TOOL,
            wake::TOOL,
            crate::results::CONTINUE,
            crate::media::COMPARE,
            crate::pdf_media::TOOL,
        ]
        .into_iter()
        .chain(control::names())
        .chain(subagent_tools.into_iter().flatten())
        .chain(memory_tool);
        let host_only = host_only.map(|name| (name, &Origin::Builtin));
        let permissions = Permissions::resolve(
            toolbox
                .origins()
                .iter()
                .map(|(name, origin)| (name.as_str(), origin))
                .chain(host_only),
            &config.tools,
        )
        .with_later(toolbox.later());
        let checkpoints = match (config.checkpoints.enabled, previous) {
            (false, _) => None,
            (true, Some(previous)) if previous.checkpoints.is_some() => {
                previous.checkpoints.clone()
            }
            (true, _) => Some(Arc::new(Checkpoints::new(
                &config::data_dir()?,
                agent::working_directory(),
            ))),
        };
        Ok(Self {
            defaults: Defaults {
                model: config.model.clone(),
                thinking: config.thinking,
            },
            system_prompt: config
                .system_prompt
                .clone()
                .unwrap_or_else(|| agent::DEFAULT_SYSTEM_PROMPT.into()),
            max_turns: config.max_turns,
            max_tokens: config.max_tokens,
            result_bytes: config.tools.result_bytes,
            toolbox,
            toolbox_key,
            mcp_servers: config.mcp_servers.clone(),
            providers: config.providers.clone(),
            shared: config.shared.dir()?,
            memory: Memory::open(&config.memory, &config.providers)?.map(Arc::new),
            compaction: config.compaction.clone(),
            instructions: config.instructions.clone(),
            checkpoints,
            goal: config.goal.clone(),
            hooks: Arc::new(Hooks::new(&config.hooks)?),
            permissions: Arc::new(permissions),
            subagents: config.subagents.enabled,
            subagent_model: config.subagents.model.clone(),
            remotes: config.remotes.keys().cloned().collect(),
        })
    }
}
