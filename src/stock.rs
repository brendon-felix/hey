//! The stock agent's small initial toolbox and the deferred catalog it can activate.

mod activation;
pub(crate) use activation::{ActivateTools, Activation, Catalog, Operation};

use crate::mcp::Tool as McpTool;

use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::message::ToolName;
use rig_core::tool::{DynamicTool, ToolErrorKind, ToolExecutionError, ToolOutput};
use serde_json::{Value, json};

use crate::mcp::deferred::rank::{Candidate, ranked};
use crate::mcp::deferred::{
    BUILTIN, CALL, MAX_FOUND, SEARCH, builtin_call, call_arguments, check_gateway, no_match,
    only_server, preferred_builtin,
};
use crate::permissions::{Permission, Permissions, plans_with};
use crate::route::{ARG, Routes, Target};

pub const GUIDANCE: &str = "\nPrefer hey's built-in tools to MCP for the same operation on the same machine. \
    Use `tool_search` for capabilities not in your direct toolbox. Call its `call_as` name with typed arguments, including `machine` when the result specifies it. Activations last for this run; use `mcp_call` only as a fallback. \
    Deferred built-ins cover file moves and deletion, background processes, desktop notifications, \
    terminal tables and clipboard, plans and todos, memory, and conversation and subagent management.";

const DIRECT: &[&str] = &[
    "read",
    "read_many",
    crate::toolbox::RUNNER_READ,
    crate::toolbox::RUNNER_EXEC,
    "compare_images",
    crate::pdf_media::TOOL,
    "list",
    "search",
    "edit",
    "edit_many",
    "write",
    "shell",
    "fetch",
    "web_search",
    "image_search",
    "download",
    "skill",
    "ask_user",
    crate::control::CONNECTIONS,
    crate::projects::TOOL,
    crate::subagents::TOOL,
    crate::subagents::RESUME,
    crate::subagents::JOIN,
];

pub(crate) struct Stock {
    pub direct: Vec<DynamicTool>,
    pub catalog: Catalog,
}

/// The lending protocol uses discovery and the legacy gateway, not an agent registry.
pub fn tools(
    tools: Vec<DynamicTool>,
    permissions: Arc<Permissions>,
    routes: Arc<Routes>,
) -> Vec<DynamicTool> {
    prepare(tools, Vec::new(), permissions, routes).direct
}

pub(crate) fn prepare(
    tools: Vec<DynamicTool>,
    local_mcp: Vec<McpTool>,
    permissions: Arc<Permissions>,
    routes: Arc<Routes>,
) -> Stock {
    let mut direct = Vec::new();
    let mut deferred = Vec::new();
    let mut mcp_search = None;
    let mut mcp_call = None;
    for tool in tools {
        let tool = routes.guarded(tool);
        match tool.name().as_str() {
            SEARCH => mcp_search = Some(tool),
            CALL => mcp_call = Some(tool),
            n if DIRECT.contains(&n) => direct.push(tool),
            // Old clients may offer MCP tools directly. Never advertise those,
            // or duplicate shell and user-facing slash commands as tools.
            n if n.starts_with("mcp__") || n == crate::toolbox::ALIAS => {}
            _ => deferred.push(tool),
        }
    }
    let deferred = Arc::new(deferred);
    let local_mcp = if mcp_call.is_some() {
        local_mcp
    } else {
        Vec::new()
    };
    let catalog = Catalog::new(deferred.clone(), mcp_call.clone(), local_mcp);
    if deferred.is_empty() && mcp_search.is_none() && mcp_call.is_none() {
        return Stock { direct, catalog };
    }
    {
        let deferred = deferred.clone();
        let permissions = permissions.clone();
        let routes = routes.clone();
        // The servers of this machine, as its own search names them.
        let connected: Arc<[String]> = mcp_search
            .as_ref()
            .and_then(|tool| {
                serde_json::from_value(
                    tool.definition().parameters["properties"]["server"]["enum"].clone(),
                )
                .ok()
            })
            .unwrap_or_default();
        let mut schema = gateway_schema(&mcp_search, false);
        schema["properties"]["query"] = json!({
            "type":"string",
            "description":"A short capability query (e.g. 'list background jobs'), exact tool name, or server:tool."
        });
        direct.push(DynamicTool::new_with_context(
            name(SEARCH),
            "Find a few relevant tool schemas and activate them for subsequent calls. Prefer hey's built-ins; look up MCP only for capabilities they don't cover. Call the `call_as` name directly, or use `server` and `tool` with `mcp_call` if no name was activated.",
            schema,
            move |context, args| {
                let (deferred, permissions, routes, mcp_search, connected) = (deferred.clone(), permissions.clone(), routes.clone(), mcp_search.clone(), connected.clone());
                Box::pin(async move {
                    check_gateway(SEARCH, &args, &routes).map_err(ToolExecutionError::invalid_args)?;
                    let server = only_server(&args);
                    let mut explained = None;
                    let query = args.get("query").and_then(Value::as_str).unwrap_or_default().to_owned();
                    let route_args = args.to_string();
                    let target = routes.target_of(SEARCH, &route_args)
                        .map_err(ToolExecutionError::invalid_args)?;
                    let remote = matches!(target, Target::Client(_));
                    let planning = permissions.planning();
                    let mut found = if !remote && server.is_none_or(|s| s == BUILTIN) {
                        builtin_candidates(&deferred, &permissions, &routes)
                    } else { Vec::new() };
                    if (remote && (!planning || server.is_none_or(|s| s == BUILTIN))
                        || !remote && !planning && server != Some(BUILTIN))
                        && let Some(search) = mcp_search
                    {
                        let mut relay_args = args.clone();
                        if server.is_none() && let Some(args) = relay_args.as_object_mut() { args.remove("server"); }
                        if planning { relay_args["server"] = json!(BUILTIN); }
                        let output = search.run_with(context, relay_args).await?;
                        let results = output.as_json().cloned().or_else(|| {
                            output.as_content().iter().find_map(|block| serde_json::from_str(block.as_text()?).ok())
                        });
                        if remote && results.is_none() {
                            // The client says why, of the servers it has.
                            explained = output.as_content().iter().find_map(|block| block.as_text().map(str::to_owned));
                        }
                        if let Some(Value::Array(results)) = results {
                            found.extend(results.into_iter().filter(|item| {
                                tool_id(item).is_some_and(|(source, tool)| {
                                    server.is_none_or(|s| s == source) && if source == BUILTIN {
                                        remote && deferred.iter().any(|entry| entry.name().as_str() == tool)
                                            && (!planning || plans_with(tool))
                                            && routes.target_of(tool, &route_args).is_ok_and(|on| on == target)
                                    } else {
                                        !planning && preferred_builtin(source, tool).is_none()
                                    }
                                })
                            }));
                        }
                    }
                    let found = if remote {
                        // The selected machine already ranked its catalog.
                        found.into_iter().take(MAX_FOUND).collect::<Vec<_>>()
                    } else {
                        rank_results(&query, found)
                    };
                    if found.is_empty() {
                        let connected: Vec<&str> = connected.iter().map(String::as_str).collect();
                        Ok(ToolOutput::text(explained.unwrap_or_else(|| no_match(&query, server, &connected))))
                    } else {
                        Ok(ToolOutput::json(Value::Array(found)))
                    }
                })
            },
        ).with_annotations(ToolAnnotations::default().with_read_only(true).with_open_world(false)));
    }
    direct.push(DynamicTool::new_with_context(
        name(CALL),
        "Call a tool found by `tool_search`. Encode the parameters described by its schema as a JSON object string in `arguments`. For built-ins use `server: builtin`. Use `machine` only for routing; pass any tool-specific `machine` inside `arguments`.",
        gateway_schema(&mcp_call, true),
        move |context, args| {
            let (deferred, mcp_call, routes) = (deferred.clone(), mcp_call.clone(), routes.clone());
            Box::pin(async move {
                check_gateway(CALL, &args, &routes).map_err(ToolExecutionError::invalid_args)?;
                let invalid_arguments = || ToolExecutionError::invalid_args("Provide the tool name and `arguments` matching the schema from `tool_search` (a JSON object or a JSON object string).");
                if args.get("server").and_then(Value::as_str) == Some(BUILTIN) {
                    let (name, inner) = builtin_call(&args, &routes).ok_or_else(invalid_arguments)?;
                    let tool = deferred.iter().find(|t| t.name().as_str() == name).ok_or_else(|| missing(name))?;
                    return tool.run_with(context, inner).await;
                }
                if let Some((server, tool)) = args.get("server").and_then(Value::as_str).zip(args.get("tool").and_then(Value::as_str))
                    && let Some(builtin) = preferred_builtin(server, tool)
                {
                    return Err(ToolExecutionError::invalid_args(format!("Use the built-in `{builtin}` on this machine instead of `{server}:{tool}`.")));
                }
                let call = mcp_call.ok_or_else(|| missing(CALL))?;
                let arguments = call_arguments(&args).ok_or_else(invalid_arguments)?;
                let mut args = args;
                args["arguments"] = arguments;
                call.run_with(context, args).await
            })
        },
    ));
    Stock { direct, catalog }
}

fn builtin_candidates(
    tools: &[DynamicTool],
    permissions: &Permissions,
    routes: &Routes,
) -> Vec<Value> {
    let mut found = Vec::new();
    for tool in tools {
        let name = tool.name().as_str();
        if permissions.planning() && !plans_with(name) {
            continue;
        }
        if matches!(routes.target_of(name, "{}"), Ok(Target::Client(_)))
            || permissions.get(crate::toolbox::canonical(name)) == Permission::Deny
        {
            continue;
        }
        let definition = tool.definition();
        let description = definition
            .description
            .split("\n\nRuns on")
            .next()
            .unwrap_or(&definition.description);
        let mut parameters = definition.parameters;
        if routes.routable(name)
            && let Some(properties) = parameters["properties"].as_object_mut()
        {
            properties.remove(ARG);
        }
        found.push(json!({"server": BUILTIN, "tool": name, "description": description, "parameters": parameters}));
    }
    found
}

fn tool_id(item: &Value) -> Option<(&str, &str)> {
    Some((item.get("server")?.as_str()?, item.get("tool")?.as_str()?))
}

fn rank_results(query: &str, results: Vec<Value>) -> Vec<Value> {
    let (candidates, items): (Vec<_>, Vec<_>) = results
        .iter()
        .filter_map(|item| {
            let (server, name) = tool_id(item)?;
            let description = item
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default();
            Some((
                Candidate {
                    server,
                    name,
                    description,
                },
                item,
            ))
        })
        .unzip();
    ranked(query, &candidates)
        .into_iter()
        .take(MAX_FOUND)
        .map(|index| items[index].clone())
        .collect()
}

fn name(value: &str) -> ToolName {
    ToolName::new(value).expect("stock tool name is valid")
}

fn missing(name: &str) -> ToolExecutionError {
    ToolExecutionError::new(
        ToolErrorKind::NotFound,
        format!("No deferred tool `{name}`; use `{SEARCH}` to find available tools."),
    )
}

fn gateway_schema(mcp: &Option<DynamicTool>, call: bool) -> Value {
    let mut schema = if call {
        json!({"type":"object", "properties":{
            "server":{"type":"string", "description":"`builtin` or the MCP server returned by tool search."},
            "tool":{"type":"string"},
            "arguments":{"type":"string", "description":"JSON object encoded as a string, with the fields returned by tool_search. Use \"{}\" only when the tool needs no arguments."}
        },"required":["server","tool","arguments"]})
    } else {
        json!({"type":"object", "properties":{
            "server":{"type":"string", "description":"Limit to `builtin` or one MCP server."}
        },"required":["query"]})
    };
    if let Some(mut machine) = mcp
        .as_ref()
        .and_then(|tool| tool.definition().parameters["properties"].get(ARG).cloned())
    {
        // Strict schemas require each property; null still means no route override.
        machine["type"] = json!(["string", "null"]);
        if let Some(description) = machine["description"].as_str() {
            machine["description"] =
                json!(format!("{description} Use null for the default route."));
        }
        schema["properties"][ARG] = machine;
    }
    schema
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(n: &str, description: &str) -> DynamicTool {
        DynamicTool::new(name(n), description, json!({"type":"object"}), |args| {
            Box::pin(async move { Ok(ToolOutput::json(args)) })
        })
    }

    #[tokio::test]
    async fn stock_exposes_project_and_subagent_tools_directly() {
        let spawn = DynamicTool::new(
            name(crate::subagents::TOOL),
            "start workers",
            rig_core::tool::args_schema::<crate::subagents::SpawnArgs>(),
            |args| {
                Box::pin(async move {
                    serde_json::from_value::<crate::subagents::SpawnArgs>(args.clone())
                        .map_err(|error| ToolExecutionError::invalid_args(error.to_string()))?;
                    Ok(ToolOutput::json(args))
                })
            },
        );
        let stock = tools(
            vec![
                tool(crate::projects::TOOL, "manage projects"),
                spawn,
                tool(crate::subagents::RESUME, "follow up"),
                tool(crate::subagents::JOIN, "get reports"),
            ],
            Arc::default(),
            Arc::default(),
        );
        let names: Vec<_> = stock.iter().map(|t| t.name().as_str()).collect();
        assert_eq!(
            names,
            ["project", "spawn_agents", "resume_agent", "join_agents"]
        );
        let tasks = json!({"agents":[{"label":"Check schema","message":"Check the schema."}]});
        let output = stock[1].run(tasks.clone()).await.unwrap();
        assert_eq!(output.as_json(), Some(&tasks));
    }

    #[tokio::test]
    async fn gateway_decodes_arguments_for_mcp_and_rejects_non_objects() {
        let stock = tools(
            vec![tool(CALL, "MCP relay")],
            Arc::default(),
            Arc::default(),
        );
        let call = &stock[1];
        for arguments in [json!("{\"id\":42}"), json!({"id":42})] {
            let args = json!({"server":"example", "tool":"check", "arguments":arguments});
            let output = call.run(args).await.unwrap();
            assert_eq!(output.as_json().unwrap()["arguments"], json!({"id":42}));
        }
        for arguments in ["[42]", "not JSON"] {
            let args = json!({"server":"example", "tool":"check", "arguments":arguments});
            let error = call.run(args).await.unwrap_err();
            assert!(error.message().contains("JSON object string"));
        }
    }

    #[tokio::test]
    async fn a_gateway_call_rejects_non_host_routes_for_host_only_builtins() {
        let stock = tools(
            vec![DynamicTool::new(
                name("host_only"),
                "host-only test tool",
                json!({"type":"object", "properties":{"machine":{"type":"string"}}}),
                |args| Box::pin(async move { Ok(ToolOutput::json(args)) }),
            )],
            Arc::default(),
            Arc::new(Routes::host_only("fermi")),
        );
        let gateway = stock
            .iter()
            .find(|tool| tool.name().as_str() == CALL)
            .unwrap();
        let mut args = json!({
            "server": BUILTIN, "tool": "host_only", "machine": "laptop",
            "arguments": {"machine": "laptop"},
        });
        let error = gateway.run(args.clone()).await.unwrap_err();
        assert!(error.message().contains("host-only"));
        args[ARG] = json!("fermi");
        let result = gateway.run(args).await.unwrap();
        assert_eq!(result.as_json(), Some(&json!({"machine": "laptop"})));
    }

    #[test]
    fn strict_responses_schema_keeps_gateway_arguments_string_typed() {
        use rig_core::providers::openai::responses_api::ResponsesToolDefinition;

        let wire = ResponsesToolDefinition::strict_function(CALL, "", gateway_schema(&None, true));
        let wire = serde_json::to_value(wire).unwrap();
        assert_eq!(wire["strict"], true);
        assert_eq!(
            wire["parameters"]["properties"]["arguments"]["type"],
            "string"
        );
    }

    #[tokio::test]
    async fn discovery_eval_ranks_mcp_and_builtins_together() {
        let mcp_search = DynamicTool::new(name(SEARCH), "remote catalog", json!({}), |_| {
            Box::pin(async {
                Ok(ToolOutput::json(json!([
                    {"server":"jira", "tool":"issue", "description":"Look up a ticket."},
                    {"server":"github", "tool":"issue", "description":"Look up a ticket."},
                    {"server":"nu", "tool":"evaluate", "description":"Issue a command."}
                ])))
            })
        });
        let permissions = Arc::new(Permissions::default());
        let stock = tools(
            vec![
                tool(
                    "process_list",
                    "List background processes and report any issue.",
                ),
                tool(
                    "process_output",
                    "Read process output to diagnose an issue.",
                ),
                tool("process_kill", "Stop a process causing an issue."),
                tool("spawn_process", "Start a process to investigate an issue."),
                tool("move", "Move a file."),
                mcp_search,
            ],
            permissions.clone(),
            Arc::default(),
        );
        let search = stock.iter().find(|t| t.name().as_str() == SEARCH).unwrap();
        let cases = [
            (json!({"query":"issue"}), ("jira", "issue")),
            (json!({"query":"github:issue"}), ("github", "issue")),
            (
                json!({"query":"issue", "server":"github"}),
                ("github", "issue"),
            ),
            (
                json!({"query":"issue", "server":"builtin"}),
                (BUILTIN, "process_kill"),
            ),
            (
                json!({"query":"list background jobs"}),
                (BUILTIN, "process_list"),
            ),
            (json!({"query":"rename"}), (BUILTIN, "move")),
            (json!({"query":"rename", "server":""}), (BUILTIN, "move")),
        ];
        for (query, expected) in cases {
            let output = search.run(query.clone()).await.unwrap();
            let hits = output.as_json().unwrap().as_array().unwrap();
            assert_eq!(tool_id(&hits[0]), Some(expected), "{query}: {hits:?}");
            assert!(hits.len() <= MAX_FOUND);
            assert!(
                !hits
                    .iter()
                    .any(|hit| tool_id(hit) == Some(("nu", "evaluate")))
            );
        }
        permissions.set_planning(true);
        let output = search
            .run(json!({"query":"github:issue", "server":"github"}))
            .await
            .unwrap();
        assert!(output.as_json().is_none());
    }

    #[tokio::test]
    async fn desktop_notification_is_discoverable_outside_plan_mode() {
        let permissions = Arc::new(Permissions::default());
        let stock = tools(
            vec![crate::toolbox::dynamic(crate::notify_tool::Notify)],
            permissions.clone(),
            Arc::default(),
        );
        let search = stock.iter().find(|t| t.name().as_str() == SEARCH).unwrap();
        let query = json!({"query": "desktop_notify", "server": BUILTIN});
        let output = search.run(query.clone()).await.unwrap();
        assert_eq!(output.as_json().unwrap()[0]["tool"], "desktop_notify");
        permissions.set_planning(true);
        assert!(search.run(query).await.unwrap().as_json().is_none());
    }

    #[tokio::test]
    async fn stock_exposes_direct_tools_and_defers_the_remainder() {
        let permissions = Arc::new(Permissions::default());
        let mut available: Vec<_> = DIRECT.iter().map(|n| tool(n, "")).collect();
        available.extend([
            tool("bash", "shell alias"),
            tool("delete", "delete file"),
            tool("process_list", "list background processes"),
            tool("mcp__old__tool", "old direct MCP tool"),
        ]);
        let stock = tools(available, permissions.clone(), Arc::new(Routes::default()));
        let names: Vec<_> = stock.iter().map(|t| t.name().as_str()).collect();
        assert_eq!(names, [DIRECT, &[SEARCH, CALL]].concat());
        let search = &stock[DIRECT.len()];
        let call = &stock[DIRECT.len() + 1];
        let output = search
            .run(json!({"query":"background processes"}))
            .await
            .unwrap();
        assert_eq!(output.as_json().unwrap()[0]["tool"], "process_list");
        assert_eq!(output.as_json().unwrap()[0]["server"], BUILTIN);
        let output = call
            .run(json!({"server":BUILTIN,"tool":"process_list","arguments":{}}))
            .await
            .unwrap();
        assert_eq!(output.as_json(), Some(&json!({})));
        assert!(
            call.run(json!({"server":BUILTIN,"tool":"shell","arguments":{}}))
                .await
                .is_err()
        );
        let overlap = call
            .run(json!({"server":"nu","tool":"evaluate","arguments":{}}))
            .await
            .unwrap_err();
        assert!(overlap.message().contains("built-in `shell`"));
        permissions.set_planning(true);
        let output = search.run(json!({"query":"delete"})).await.unwrap();
        assert!(output.as_json().is_none());
    }
}
