//! Activate only successful discovery hits, in the registry of the agent that
//! searched. An MCP alias is an opaque provider name, never a permission key.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, PoisonError};

use rig_agent::agent::{AgentHook, HookContext, OutcomeAction, OutcomeEvent};
use rig_agent::run::policy::{
    InvalidToolCallAction, InvalidToolCallContext, InvalidToolCallReason,
};
use rig_agent::tool::server::ToolServerHandle;
use rig_core::tool::{DynamicTool, ToolOutput};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{BUILTIN, CALL, MAX_FOUND, McpTool, SEARCH, name, tool_id};
use crate::mcp::deferred::{call_arguments, preferred_builtin, resolved_builtin};
use crate::permissions::{Origin, Permission, Permissions, mcp_key, plans_with};
use crate::route::{ARG, Routes, Target};

// Keep the request small even if the agent repeatedly browses the catalog.
const MAX_ACTIVE: usize = 16;

pub(crate) struct Catalog {
    builtins: Arc<Vec<DynamicTool>>,
    relay: Option<DynamicTool>,
    local: BTreeMap<String, DynamicTool>,
    /// The server and tool each provider alias of a local MCP tool stands for.
    aliases: BTreeMap<String, (String, String)>,
}

impl Catalog {
    pub(super) fn new(
        builtins: Arc<Vec<DynamicTool>>,
        relay: Option<DynamicTool>,
        local: Vec<McpTool>,
    ) -> Self {
        let aliases = local
            .iter()
            .filter_map(|tool| match &tool.origin {
                Origin::Mcp { server, tool } => {
                    Some((alias(server, tool, None), (server.clone(), tool.clone())))
                }
                Origin::Builtin => None,
            })
            .collect();
        let local = local
            .into_iter()
            .map(|tool| (tool.origin.identity(&tool.name), tool.tool))
            .collect();
        Self {
            builtins,
            relay,
            local,
            aliases,
        }
    }

    fn builtin(&self, name: &str) -> Option<&DynamicTool> {
        self.builtins
            .iter()
            .find(|tool| tool.name().as_str() == name)
    }
}

#[derive(PartialEq, Eq)]
struct McpBinding {
    key: String,
    client: Option<String>,
}

struct Active {
    name: String,
    mcp: Option<McpBinding>,
}

pub(crate) struct Activation {
    catalog: Catalog,
    registry: ToolServerHandle,
    routes: Arc<Routes>,
    permissions: Arc<Permissions>,
    active: Mutex<Vec<Active>>,
}

/// The identity, arguments, location, and gate classification of the operation
/// a deferred call actually performs, not of its transport wrapper.
pub(crate) struct Operation {
    pub name: String,
    pub args: String,
    pub target: Result<Target, String>,
    pub read_only: bool,
}

impl Activation {
    pub(crate) fn new(
        catalog: Catalog,
        registry: ToolServerHandle,
        routes: Arc<Routes>,
        permissions: Arc<Permissions>,
    ) -> Self {
        Self {
            catalog,
            registry,
            routes,
            permissions,
            active: Mutex::default(),
        }
    }

    fn active(&self) -> std::sync::MutexGuard<'_, Vec<Active>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn operation(&self, name: &str, args: &str) -> Option<Operation> {
        if let Some((name, args)) = resolved_builtin(name, args, &self.routes) {
            let target = self.routes.target_of(&name, &args);
            let read_only = self
                .catalog
                .builtin(&name)
                .is_some_and(|tool| tool.definition().annotations.read_only());
            return Some(Operation {
                name,
                args,
                target,
                read_only,
            });
        }
        if name == CALL {
            let parsed: Value = serde_json::from_str(args).ok()?;
            let server = parsed.get("server")?.as_str()?;
            let tool = parsed.get("tool")?.as_str()?;
            if server == BUILTIN {
                return None;
            }
            let name = mcp_key(server, tool);
            let target = self.routes.target_of(CALL, args);
            let read_only = matches!(target, Ok(Target::Host)) && self.local_reads(&name);
            return Some(Operation {
                name,
                args: call_arguments(&parsed)?.to_string(),
                target,
                read_only,
            });
        }
        let active = self.active();
        let bound = active
            .iter()
            .find(|entry| entry.name == name)?
            .mcp
            .as_ref()?;
        let target = match &bound.client {
            Some(client) => Ok(Target::Client(client.clone())),
            None => Ok(Target::Host),
        };
        Some(Operation {
            name: bound.key.clone(),
            args: args.to_owned(),
            target,
            read_only: bound.client.is_none() && self.local_reads(&bound.key),
        })
    }

    fn local_reads(&self, key: &str) -> bool {
        self.catalog
            .local
            .get(key)
            .is_some_and(|tool| tool.definition().annotations.read_only())
    }

    fn activate(&self, item: &Value, target: &Target) -> Option<String> {
        let (server, tool) = tool_id(item)?;
        let (registered, mcp) = if server == BUILTIN {
            let registered = self.catalog.builtin(tool)?.clone();
            if self.permissions.planning() && !plans_with(tool) {
                return None;
            }
            if matches!(target, Target::Host)
                && self.permissions.get(crate::toolbox::canonical(tool)) == Permission::Deny
            {
                return None;
            }
            (registered, None)
        } else {
            if self.permissions.planning() || preferred_builtin(server, tool).is_some() {
                return None;
            }
            let key = mcp_key(server, tool);
            let client = match target {
                Target::Host => None,
                Target::Client(client) => Some(client.clone()),
            };
            let alias = alias(server, tool, client.as_deref());
            let registered = if let Some(client) = client.as_deref() {
                self.client_mcp(item, server, tool, client, &alias)?
            } else {
                if self.permissions.get(&key) == Permission::Deny {
                    return None;
                }
                let tool = self.catalog.local.get(&key)?.clone();
                let definition = tool.definition();
                DynamicTool::new_with_context(
                    name(&alias),
                    definition.description,
                    definition.parameters,
                    move |context, args| {
                        let tool = tool.clone();
                        Box::pin(async move { tool.run_with(context, args).await })
                    },
                )
                .with_annotations(definition.annotations)
            };
            (registered, Some(McpBinding { key, client }))
        };
        let name = registered.name().as_str().to_owned();
        let mut active = self.active();
        if let Some(entry) = active.iter().find(|entry| entry.name == name) {
            // Never rebind an alias, even on a hash collision.
            return (entry.mcp == mcp).then_some(name);
        }
        if active.len() == MAX_ACTIVE {
            // Leave this hit usable through the legacy gateway. Never drop a
            // binding while an in-flight model request may still hold it.
            return None;
        }
        self.registry.add_dynamic_tool(registered);
        active.push(Active {
            name: name.clone(),
            mcp,
        });
        Some(name)
    }

    /// What to tell a model that called `name` before finding it with
    /// `tool_search`, now that it is active; nothing if it may not have it.
    /// The call itself is not run: it was written without the tool's schema.
    fn recover(&self, name: &str, args: &str) -> Option<String> {
        const UNRUN: &str = "Nothing ran, nor did any call sent along with it";
        let (server, tool) = match self.catalog.aliases.get(name) {
            Some((server, tool)) => (server.as_str(), tool.as_str()),
            None if self.catalog.builtin(name).is_some() => (BUILTIN, name),
            // An alias from an earlier run, or of a tool on a client.
            None if name.starts_with("mcp__") && !self.permissions.planning() => {
                return Some(format!(
                    "{UNRUN}: `{name}` is not active in this run. Find it again with `{SEARCH}`, \
                     on the machine it is on, and call the `call_as` name that gives."
                ));
            }
            None => return None,
        };
        let target = self.routes.target_of(name, args).unwrap_or(Target::Host);
        match self.activate(&json!({"server":server,"tool":tool}), &target) {
            Some(name) => Some(format!(
                "{UNRUN}: `{name}` was not active yet. It is now, so call it again, following its \
                 schema, and send the other calls again."
            )),
            None if self.active().len() == MAX_ACTIVE => Some(format!(
                "{UNRUN}: `{name}` is not active, and no more tools can be in this run. Call it \
                 through `{CALL}` with server `{server}` and tool `{tool}`; `{SEARCH}` gives its \
                 schema."
            )),
            None => None,
        }
    }

    fn client_mcp(
        &self,
        item: &Value,
        server: &str,
        tool: &str,
        client: &str,
        alias: &str,
    ) -> Option<DynamicTool> {
        let relay = self.catalog.relay.clone()?;
        let parameters = item.get("parameters")?.clone();
        if !parameters.is_object() || parameters["type"] != "object" {
            return None;
        }
        let description = item.get("description")?.as_str()?;
        let route = json!({ARG:client});
        if self.routes.target_of(CALL, &route.to_string()).ok()?
            != Target::Client(client.to_owned())
        {
            return None;
        }
        let (server, tool, client) = (server.to_owned(), tool.to_owned(), client.to_owned());
        // Old clients accept this wire call and still make their own permission decision.
        // They do not attest read-only annotations, so client MCP calls run alone.
        Some(DynamicTool::new_with_context(
            name(alias),
            format!("{description}\n\nRuns on `{client}` via `{server}`."),
            parameters,
            move |context, arguments| {
                let relay = relay.clone();
                let args = json!({"server":server,"tool":tool,"arguments":arguments,ARG:client});
                Box::pin(async move { relay.run_with(context, args).await })
            },
        ))
    }
}

pub(crate) struct ActivateTools(pub Arc<Activation>);

impl AgentHook for ActivateTools {
    async fn on_invalid_tool_call(
        &self,
        _ctx: &HookContext,
        event: &InvalidToolCallContext,
    ) -> Option<InvalidToolCallAction> {
        if event.allowed_tools.is_empty()
            || !matches!(event.reason, InvalidToolCallReason::UnknownTool)
        {
            return None;
        }
        let args = event.args.as_deref().unwrap_or("{}");
        self.0
            .recover(&event.tool_name, args)
            .map(InvalidToolCallAction::skip)
    }

    async fn on_outcome(&self, _ctx: &HookContext, event: OutcomeEvent<'_>) -> OutcomeAction {
        if event.tool_name() != Some(SEARCH) {
            return OutcomeAction::proceed();
        }
        let (Some(args), Some(result)) = (event.tool_args(), event.tool_result()) else {
            return OutcomeAction::proceed();
        };
        if result.is_skipped() || result.error().is_some() {
            return OutcomeAction::proceed();
        }
        let Ok(target) = self.0.routes.target_of(SEARCH, args) else {
            return OutcomeAction::proceed();
        };
        let output = result.output();
        let Some(mut found) = output.as_json().and_then(Value::as_array).cloned() else {
            return OutcomeAction::proceed();
        };
        for item in found.iter_mut().take(MAX_FOUND) {
            if let Some(fields) = item.as_object_mut() {
                fields.remove("call_as");
            }
            if let Some(name) = self.0.activate(item, &target) {
                if tool_id(item).is_some_and(|(server, _)| server == BUILTIN)
                    && self.0.routes.shared(&name)
                    && let Target::Client(client) = &target
                {
                    item[ARG] = client.clone().into();
                }
                item["call_as"] = name.into();
            }
        }
        OutcomeAction::rewrite_tool_output(&event, ToolOutput::json(Value::Array(found)))
    }
}

#[cfg(test)]
mod tests;

fn alias(server: &str, tool: &str, client: Option<&str>) -> String {
    let identity = json!([server, tool, client]).to_string();
    let hash = Sha256::digest(identity.as_bytes());
    let stem = crate::mcp::model_name(server, tool);
    let suffix: String = hash[..12]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{}_{suffix}", &stem[..stem.len().min(39)])
}
