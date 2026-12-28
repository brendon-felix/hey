/* -------------------------------------------------------------------------- */
/*                              control/catalog.rs                            */
/* -------------------------------------------------------------------------- */

//! `catalog`: what the agent can choose from or has to work with, read-only:
//! the values `settings` accepts (models, thinking levels, themes), and the
//! host, tools, MCP servers, skills, subagent kinds, projects and commands.

use std::fmt::Write as _;
use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

use super::{CATALOG, Context, failed};
use crate::config::Thinking;
use crate::permissions::Permission;

const GUIDANCE: &str = "Lists what you can choose from or work with, as the user's `/model`, \
`/think`, `/theme`, `/host`, `/tools`, `/skills`, `/agents`, `/projects` and `/help` show. Call it \
before `settings` to see the values it accepts. `what` is one of:\n\
- `models`: the models you can use, as `vendor/model`, with context window, whether they think \
and price; the one in use is marked. Use these for `settings` `model` and `subagent_model`.\n\
- `thinking`: the thinking levels, and the one in use.\n\
- `themes`: the highlighting themes, and the one in use.\n\
- `host`: the host you run on: its name, machine, working directory, how it is reached, the \
config file, and where conversations and memories are kept. For live followers, use \
`conversation_connections`.\n\
- `tools`: every tool with its permission (allow, confirm, deny) in this conversation, and \
whether plan mode lets it run.\n\
- `mcp`: the MCP servers and how connecting went, and the prompts they offer.\n\
- `skills`: the skills, how each is invoked, and why any did not load.\n\
- `agents`: the kinds of subagent you may start with `spawn_agents`, with their tools and model, \
and the subagents of this conversation so far, with their id and whether they work now.\n\
- `projects`: the projects the host knows, where each lives and its tool rules.\n\
- `commands`: the user's slash commands and the tool that does the same.";

pub struct Catalog {
    pub ctx: Arc<Context>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum What {
    Models,
    Thinking,
    Themes,
    Host,
    Tools,
    Mcp,
    Skills,
    Agents,
    Projects,
    Commands,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    pub what: What,
}

/// How a thinking level is described, `default` leaving it to the model.
pub fn thinking_levels() -> Vec<(&'static str, &'static str)> {
    let mut levels = vec![("default", "the model's own default")];
    levels.extend(Thinking::ALL.map(|level| {
        let about = match level {
            Thinking::Off => "no reasoning, where the model allows it",
            Thinking::Minimal => "the least reasoning",
            Thinking::Low => "a little",
            Thinking::Medium => "a fair amount",
            Thinking::High => "a lot",
            Thinking::Xhigh => "more still, where the model has it",
            Thinking::Max => "the most the model offers",
        };
        (level.as_str(), about)
    }));
    levels
}

/// The user's commands and what does the same for the agent.
const COMMANDS: &[(&str, &str, &str)] = &[
    (
        "/threads, /resume [thread]",
        "threads: list, read, resume, export",
        "thread_message starts or messages another",
    ),
    ("/new", "threads: new", ""),
    ("/fork", "threads: fork", ""),
    (
        "/edit",
        "",
        "the user picks a message to edit, in a fork or in place, or forks from any point",
    ),
    ("/copy, /copy-all", "terminal: copy", ""),
    (
        "/open [path]",
        "threads: export (a file the agent can read); terminal: open_markdown (the user's editor)",
        "",
    ),
    (
        "/pause, /resume, /stop",
        "",
        "the user holds, goes on with or ends the answer in progress",
    ),
    ("/compact [focus]", "compact", ""),
    ("/undo", "undo_changes", ""),
    (
        "/plan",
        "enter_plan (to leave, exit_plan with the plan)",
        "",
    ),
    ("/goal [condition]", "goal", ""),
    (
        "/model, /think, /theme",
        "settings (and catalog to see the values)",
        "",
    ),
    ("/host", "catalog: host", ""),
    (
        "/tools, /skills, /agents",
        "catalog: tools, mcp, skills, agents",
        "",
    ),
    ("/memories", "the memory tools (recall_memory)", ""),
    ("/projects", "project, catalog: projects", ""),
    ("/init", "init_agents_md", ""),
    ("/clear, /exit", "terminal: clear, exit", ""),
];

fn permission(permission: Permission) -> &'static str {
    match permission {
        Permission::Allow => "allow",
        Permission::Confirm => "confirm",
        Permission::Deny => "deny",
    }
}

impl Catalog {
    async fn models(&self) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let listing = host.models().await;
        let mut out = format!(
            "In use: {}{}\nSubagents use: {}\n\n",
            self.ctx.options.model,
            match &self.ctx.options.thinking {
                Some(level) => format!(", thinking {}", level.as_str()),
                None => String::new(),
            },
            host.subagent_model_for(&self.ctx.notes)
                .unwrap_or_else(|| "the same as you".into()),
        );
        for model in &listing.models {
            let mark = if model.reference == self.ctx.options.model {
                "*"
            } else {
                " "
            };
            let mut line = format!("{mark} {}", model.reference);
            if let Some(name) = &model.name {
                write!(line, " ({name})").ok();
            }
            if let Some(window) = model.context_window {
                write!(line, ", {}k context", window / 1000).ok();
            }
            if model.thinking {
                line.push_str(", thinks");
            }
            if let Some(price) = model.price {
                write!(
                    line,
                    ", ${}/${} per million tokens in/out",
                    price.input, price.output
                )
                .ok();
            }
            out.push_str(&line);
            out.push('\n');
        }
        if listing.models.is_empty() {
            out.push_str(
                "No models are listed: no vendor has an API key set, signed in or running.\n",
            );
        }
        for problem in &listing.problems {
            writeln!(out, "not listed: {problem}").ok();
        }
        Ok(out)
    }

    fn thinking(&self) -> String {
        let current = self
            .ctx
            .options
            .thinking
            .map_or("default", Thinking::as_str);
        let mut out = format!("In use: {current}\n\n");
        for (level, about) in thinking_levels() {
            let mark = if level == current { "*" } else { " " };
            writeln!(out, "{mark} {level}: {about}").ok();
        }
        out
    }

    fn themes(&self) -> String {
        let current = self
            .ctx
            .client
            .as_ref()
            .and_then(|client| client.theme.clone())
            .unwrap_or_default();
        let mut out = match current.is_empty() {
            true => "In use: none known (the terminal's own colours)\n\n".to_owned(),
            false => format!("In use: {current}\n\n"),
        };
        for theme in crate::render::themes() {
            let mark = if theme == current { "*" } else { " " };
            writeln!(out, "{mark} {theme}").ok();
        }
        out
    }

    fn tools(&self) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let tools = host.tools(&self.ctx.thread);
        let planning = self.ctx.notes.planning();
        let mut out = String::new();
        if planning {
            out.push_str("This conversation is in plan mode: only tools marked [plan] run.\n\n");
        }
        for (tool, rule) in tools.permissions {
            let plan = match crate::permissions::plans_with(&tool) {
                true => " [plan]",
                false => "",
            };
            writeln!(out, "{:<8} {tool}{plan}", permission(rule)).ok();
        }
        Ok(out)
    }

    fn mcp(&self) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let tools = host.tools(&self.ctx.thread);
        let mut out = String::new();
        if tools.servers.is_empty() {
            out.push_str("No MCP servers are configured (`[mcp_servers.<name>]` in the config).\n");
        }
        for server in &tools.servers {
            let state = match (&server.tools, server.pending) {
                (_, true) => "connecting".to_owned(),
                (Ok(count), _) => format!(
                    "{count} tools{}",
                    if server.deferred {
                        ", deferred (found with tool_search)"
                    } else {
                        ""
                    }
                ),
                (Err(error), _) => format!("failed: {error}"),
            };
            writeln!(out, "{}: {state}", server.name).ok();
        }
        let prompts = host.prompts();
        if !prompts.is_empty() {
            out.push_str("\nPrompts the servers offer (the user invokes them with `/name`):\n");
            for prompt in prompts {
                writeln!(
                    out,
                    "- {}:{}{}{}",
                    prompt.server,
                    prompt.name,
                    match prompt.arguments.is_empty() {
                        true => String::new(),
                        false => format!(" ({})", prompt.arguments.join(", ")),
                    },
                    prompt
                        .description
                        .map(|about| format!(": {about}"))
                        .unwrap_or_default()
                )
                .ok();
            }
        }
        Ok(out)
    }

    fn skills(&self) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let found = host.skills();
        let mut out = String::new();
        for skill in &found.skills {
            let who = match skill.invocation {
                crate::skills::Invocation::Auto => "",
                crate::skills::Invocation::Manual => ", only when the user invokes it",
            };
            writeln!(
                out,
                "/{0} or @skill:{0} ({1}{who}): {2}",
                skill.name,
                skill.source.as_str(),
                skill.description
            )
            .ok();
        }
        if found.skills.is_empty() {
            out.push_str("No skills. A skill is a folder holding a SKILL.md, in one of:\n");
            for (source, dir) in &found.roots {
                writeln!(out, "  {} ({})", dir.display(), source.as_str()).ok();
            }
        }
        for problem in &found.problems {
            writeln!(out, "not loaded: {problem}").ok();
        }
        Ok(out)
    }

    fn agents(&self) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let kinds = host.agents();
        let mut out = String::from("Kinds of subagent (`type` of a `spawn_agents` task):\n");
        for kind in &kinds.kinds {
            write!(
                out,
                "- {} ({}): {}",
                kind.name,
                kind.source.as_str(),
                kind.description
            )
            .ok();
            if let Some(tools) = &kind.tools {
                write!(out, " [tools: {}]", tools.join(" ")).ok();
            }
            if let Some(model) = &kind.model {
                write!(out, " [model: {model}]").ok();
            }
            if let Some(thinking) = kind.thinking {
                write!(out, " [thinking: {}]", thinking.as_str()).ok();
            }
            out.push('\n');
        }
        if kinds.kinds.is_empty() {
            out.push_str("  none; a general subagent is started when `type` is left out\n");
        }
        for problem in &kinds.problems {
            writeln!(out, "not loaded: {problem}").ok();
        }
        let crew = self.ctx.notes.crew();
        writeln!(
            out,
            "\nSubagent model here: {}; thinking: {}",
            host.subagent_model_for(&self.ctx.notes)
                .unwrap_or_else(|| "the same as yours".into()),
            crew.thinking
                .or(self.ctx.options.thinking)
                .map_or("default", Thinking::as_str)
        )
        .ok();
        let roster = host.subagents(&self.ctx.thread);
        if roster.is_empty() {
            out.push_str(
                "\nNo subagents have worked in this conversation since the host started.\n",
            );
        } else {
            out.push_str("\nSubagents of this conversation (follow up with their id):\n");
            for info in roster {
                writeln!(
                    out,
                    "- {} {}{}",
                    info.agent,
                    info.label,
                    if info.working { " (working now)" } else { "" }
                )
                .ok();
            }
        }
        Ok(out)
    }

    fn projects(&self) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let projects = host.projects();
        if projects.is_empty() {
            return Ok("The host knows no projects yet.".into());
        }
        let mut out = String::new();
        for (name, project) in projects {
            writeln!(out, "{name} (host copy: {:?})", project.host_copy).ok();
            if let Some(remote) = &project.remote {
                writeln!(out, "  git remote: {remote}").ok();
            }
            for (machine, path) in &project.locations {
                writeln!(out, "  {machine}: {path}").ok();
            }
            for (tool, rule) in &project.tools {
                writeln!(out, "  tool {tool}: {}", permission(*rule)).ok();
            }
        }
        Ok(out)
    }

    fn host(&self) -> Result<String, ToolExecutionError> {
        let host = self.ctx.host()?;
        let machine = host.machine();
        let mut out = format!(
            "Host: {} ({}, {})\nWorking directory: {}\nHosting: {}\n",
            host.name(),
            machine.os,
            machine.arch,
            machine.cwd.as_deref().unwrap_or("unknown"),
            host.hosting_description()
        );
        if let Some(config) = &machine.config {
            writeln!(out, "Config file: {config}").ok();
        }
        writeln!(out, "Conversations: {}", host.sessions_dir().display()).ok();
        if let Some(memories) = host.memories_file() {
            writeln!(out, "Memories: {}", memories.display()).ok();
        }
        writeln!(out, "This conversation: {}", self.ctx.thread.as_str()).ok();
        writeln!(out, "Version: hey {}", env!("CARGO_PKG_VERSION")).ok();
        if let Some(client) = self
            .ctx
            .client
            .as_ref()
            .filter(|client| !client.remote.is_empty())
        {
            writeln!(
                out,
                "Client context supplied for this run: {} ({}, {}), remote `{}` at {}",
                client.machine.hostname.as_deref().unwrap_or("unknown"),
                client.machine.os,
                client.machine.arch,
                client.remote,
                client.url
            )
            .ok();
        }
        let remotes = host.remotes();
        if !remotes.is_empty() {
            writeln!(out, "Remotes in the host's config: {}", remotes.join(", ")).ok();
        }
        Ok(out)
    }

    fn commands(&self) -> String {
        let mut out = String::from("The user's slash commands, and what does the same for you:\n");
        for (command, tool, _) in COMMANDS {
            writeln!(out, "{command:<28} → {tool}").ok();
        }
        out.push_str(
            "\nPlus `thread_message` (start or message other conversations), `spawn_agents`, \
             `resume_agent`, `join_agents`, and the memory and project tools.\n",
        );
        out
    }
}

impl Tool for Catalog {
    const NAME: &'static str = CATALOG;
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
        match args.what {
            What::Models => self.models().await,
            What::Thinking => Ok(self.thinking()),
            What::Themes => Ok(self.themes()),
            What::Host => self.host(),
            What::Tools => self.tools(),
            What::Mcp => self.mcp(),
            What::Skills => self.skills(),
            What::Agents => self.agents(),
            What::Projects => self.projects(),
            What::Commands => Ok(self.commands()),
        }
        .map_err(|error| failed(error.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thinking_levels_are_default_then_every_level() {
        let levels: Vec<&str> = thinking_levels()
            .into_iter()
            .map(|(level, _)| level)
            .collect();
        assert_eq!(
            levels,
            [
                "default", "off", "minimal", "low", "medium", "high", "xhigh", "max"
            ]
        );
    }
}
