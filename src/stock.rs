//! The stock agent's small direct toolbox. The rest of the built-ins stay
//! behind the same discovery and call gateway as MCP, not in every request.

use std::sync::Arc;

use rig_core::completion::ToolAnnotations;
use rig_core::message::ToolName;
use rig_core::tool::{DynamicTool, ToolErrorKind, ToolExecutionError, ToolOutput};
use serde_json::{Value, json};

use crate::mcp::deferred::{
    BUILTIN, CALL, MAX_FOUND, SEARCH, builtin_call, call_arguments, preferred_builtin,
};
use crate::permissions::{Permission, Permissions, plans_with};
use crate::route::{ARG, Routes, Target};

pub const GUIDANCE: &str = "\nPrefer hey's built-in tools to MCP for the same operation on the same machine. Less common built-ins (such as background processes, planning, and subagents) are available through `tool_search` and `mcp_call`.";

const DIRECT: &[&str] = &[
    "read",
    "list",
    "search",
    "edit",
    "write",
    "shell",
    "fetch",
    "web_search",
    "skill",
    "ask_user",
];

pub fn tools(
    tools: Vec<DynamicTool>,
    permissions: Arc<Permissions>,
    routes: Arc<Routes>,
) -> Vec<DynamicTool> {
    let mut direct = Vec::new();
    let mut deferred = Vec::new();
    let mut mcp_search = None;
    let mut mcp_call = None;
    for tool in tools {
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
    if deferred.is_empty() && mcp_search.is_none() && mcp_call.is_none() {
        return direct;
    }
    let deferred = Arc::new(deferred);
    {
        let deferred = deferred.clone();
        let permissions = permissions.clone();
        let routes = routes.clone();
        let mut schema = gateway_schema(&mcp_search, false);
        schema["properties"]["query"] =
            json!({"type":"string", "description":"Capability or tool name to look for."});
        direct.push(DynamicTool::new_with_context(
            name(SEARCH),
            "Find a few relevant tool schemas. Prefer hey's built-ins; look up MCP only for capabilities they don't cover. Use the `server` and `tool` returned with `mcp_call`.",
            schema,
            move |context, args| {
                let (deferred, permissions, routes, mcp_search) = (deferred.clone(), permissions.clone(), routes.clone(), mcp_search.clone());
                Box::pin(async move {
                    let server = args.get("server").and_then(Value::as_str);
                    let query = args.get("query").and_then(Value::as_str).unwrap_or_default().to_owned();
                    let remote = matches!(routes.target_of(SEARCH, &args.to_string()), Ok(Target::Client(_)));
                    let planning = permissions.planning();
                    let mut found = if !remote && server.is_none_or(|s| s == BUILTIN) {
                        lookup(&deferred, &permissions, &routes, &query)
                    } else { Vec::new() };
                    if found.len() < MAX_FOUND
                        && (remote && (!planning || server.is_none_or(|s| s == BUILTIN))
                            || !remote && !planning && server != Some(BUILTIN))
                        && let Some(search) = mcp_search
                    {
                        let mut args = args;
                        if planning { args["server"] = json!(BUILTIN); }
                        let output = search.run_with(context, args).await?;
                        let results = output.as_json().cloned().or_else(|| {
                            output.as_content().iter().find_map(|block| serde_json::from_str(block.as_text()?).ok())
                        });
                        if let Some(Value::Array(results)) = results {
                            found.extend(results.into_iter().filter(|item| {
                                item.get("server").and_then(Value::as_str).zip(item.get("tool").and_then(Value::as_str))
                                    .is_some_and(|(server, tool)| {
                                        if server == BUILTIN {
                                            remote && deferred.iter().any(|entry| entry.name().as_str() == tool)
                                                && (!planning || plans_with(tool))
                                        } else {
                                            !planning && preferred_builtin(server, tool).is_none()
                                        }
                                    })
                            }).take(MAX_FOUND - found.len()));
                        }
                    }
                    if found.is_empty() {
                        Ok(ToolOutput::text(format!("No tool matches `{query}`.")))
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
                let invalid_arguments = || ToolExecutionError::invalid_args("Provide the tool name and `arguments` as a JSON object string matching the schema from `tool_search`.");
                if args.get("server").and_then(Value::as_str) == Some(BUILTIN) {
                    let (name, args) = builtin_call(&args, &routes).ok_or_else(invalid_arguments)?;
                    let tool = deferred.iter().find(|t| t.name().as_str() == name).ok_or_else(|| missing(name))?;
                    return tool.run_with(context, args).await;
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
    direct
}

fn lookup(
    tools: &[DynamicTool],
    permissions: &Permissions,
    routes: &Routes,
    query: &str,
) -> Vec<Value> {
    let mut found = Vec::new();
    let words: Vec<_> = query.split_whitespace().map(str::to_lowercase).collect();
    for tool in tools {
        let name = tool.name().as_str();
        if permissions.planning() && !plans_with(name) {
            continue;
        }
        if matches!(routes.target_of(name, "{}"), Ok(Target::Client(_)))
            || permissions.get(name) == Permission::Deny
        {
            continue;
        }
        let definition = tool.definition();
        let description = definition
            .description
            .split("\n\nRuns on")
            .next()
            .unwrap_or(&definition.description);
        let description_lower = description.to_lowercase();
        let score: usize = words
            .iter()
            .map(|word| {
                if name.contains(word) {
                    3
                } else if description_lower.contains(word) {
                    1
                } else {
                    0
                }
            })
            .sum();
        if score > 0 || words.is_empty() {
            let mut parameters = definition.parameters;
            if routes.routable(name)
                && let Some(properties) = parameters["properties"].as_object_mut()
            {
                properties.remove(ARG);
            }
            found.push((score, json!({"server": BUILTIN, "tool": name, "description": description, "parameters": parameters})));
        }
    }
    found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    found
        .into_iter()
        .take(MAX_FOUND)
        .map(|(_, item)| item)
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
    async fn gateway_passes_subagent_tasks_without_the_routing_field() {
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
        let stock = tools(vec![spawn], Arc::default(), Arc::default());
        let call = &stock[1];
        let tasks = json!({"agents":[{"label":"Check schema","message":"Check the schema."}]});
        for arguments in [tasks.clone(), json!(tasks.to_string())] {
            let output = call
                .run(json!({
                    "server": BUILTIN, "tool": "spawn_agents", "machine": "fermi",
                    "arguments": arguments,
                }))
                .await
                .unwrap();
            assert_eq!(output.as_json(), Some(&tasks));
        }
    }

    #[tokio::test]
    async fn gateway_decodes_arguments_for_mcp_and_rejects_non_objects() {
        let stock = tools(
            vec![tool(CALL, "MCP relay")],
            Arc::default(),
            Arc::default(),
        );
        let call = &stock[1];
        let args = json!({"server":"example", "tool":"check", "arguments":"{\"id\":42}"});
        let output = call.run(args).await.unwrap();
        assert_eq!(output.as_json().unwrap()["arguments"], json!({"id":42}));
        for arguments in ["[42]", "not JSON"] {
            let args = json!({"server":"example", "tool":"check", "arguments":arguments});
            let error = call.run(args).await.unwrap_err();
            assert!(error.message().contains("JSON object string"));
        }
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
    async fn stock_exposes_twelve_tools_and_defers_the_remainder() {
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
        let search = &stock[10];
        let call = &stock[11];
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
