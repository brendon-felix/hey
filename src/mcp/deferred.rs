/* -------------------------------------------------------------------------- */
/*                              mcp/deferred.rs                               */
/* -------------------------------------------------------------------------- */

//! The tools that stand in for what MCP servers offer without describing
//! all of it on every call: `tool_search` and `mcp_call` for the tools of
//! deferred servers, `mcp_resources` and `mcp_read_resource` for resources.
//!
//! The stock agent activates discovered schemas, while the lending protocol
//! and legacy `mcp_call` use the stable gateway. Both check the target tool's
//! own `mcp:<server>:<tool>` rules.

use std::sync::Arc;

use rig_core::completion::{ToolAnnotations, ToolDefinition};
use rig_core::message::ToolName;
use rig_core::tool::{DynamicTool, ToolErrorKind, ToolExecutionError, ToolOutput};
use rig_rmcp::McpConnection;
use rmcp::model::ResourceContents;
use serde_json::{Value, json};

use super::Tool;
use crate::sh::Shell;

pub(crate) mod rank;
use rank::{Candidate, ranked};

pub const SEARCH: &str = "tool_search";
pub const CALL: &str = "mcp_call";
pub const RESOURCES: &str = "mcp_resources";
pub const READ_RESOURCE: &str = "mcp_read_resource";

/// Most tools one search gives back.
pub const MAX_FOUND: usize = 4;
pub const BUILTIN: &str = "builtin";

/// Known same-machine equivalents; similar names alone do not imply overlap.
/// A tool that runs another shell than the machine's built-in one, `shell`,
/// is no equivalent.
pub fn preferred_builtin(server: &str, tool: &str, shell: &Shell) -> Option<&'static str> {
    match (server, tool) {
        ("nu", "evaluate") => (shell.name() == "nu").then_some("shell"),
        ("macos", "Shell") => shell.posix().then_some("shell"),
        ("filesystem", "read_file" | "read_text_file") => Some("read"),
        ("filesystem", "list_directory") => Some("list"),
        ("filesystem", "write_file") => Some("write"),
        ("filesystem", "edit_file") => Some("edit"),
        ("filesystem", "move_file") => Some("move"),
        _ => None,
    }
}

/// Model-facing gateways use a JSON string so strict function schemas cannot
/// close the arbitrary argument object. Older callers can still send an object.
pub fn call_arguments(args: &Value) -> Option<Value> {
    let value = match args.get("arguments")? {
        Value::String(text) => serde_json::from_str(text).ok()?,
        value => value.clone(),
    };
    value.is_object().then_some(value)
}

/// Resolve the inner arguments used for dispatch, policy, and execution.
pub fn builtin_call<'a>(
    args: &'a Value,
    routes: &crate::route::Routes,
) -> Option<(&'a str, Value)> {
    if args.get("server")?.as_str()? != BUILTIN {
        return None;
    }
    let tool = args.get("tool")?.as_str()?;
    let mut inner = crate::lenient::normalize(tool, call_arguments(args)?);
    // For host-only tools an inner `machine` may be a tool parameter, not a route.
    if routes.shared(tool)
        && let Some(machine) = args[crate::route::ARG]
            .as_str()
            .filter(|name| !name.trim().is_empty())
    {
        inner[crate::route::ARG] = machine.into();
    }
    Some((tool, inner))
}

/// Validate the outer route before approval and again at gateway execution.
pub fn check_gateway(
    gateway: &str,
    args: &Value,
    routes: &crate::route::Routes,
) -> Result<(), String> {
    let target = if gateway == CALL && args["server"].as_str() == Some(BUILTIN) {
        args["tool"].as_str().unwrap_or(gateway)
    } else {
        gateway
    };
    routes.check_gateway_route(target, &args[crate::route::ARG])
}

pub fn resolved_builtin(
    tool: &str,
    args: &str,
    routes: &crate::route::Routes,
) -> Option<(String, String)> {
    if tool != CALL {
        return None;
    }
    let args: Value = serde_json::from_str(args).ok()?;
    let (tool, args) = builtin_call(&args, routes)?;
    Some((tool.to_owned(), args.to_string()))
}

/// Refuse the overlapping call before routing or asking, even if a model
/// guesses a name instead of discovering it. `shell` is that of the machine
/// the call runs on, which alone knows it.
pub fn overlap(tool: &str, args: &str, shell: &Shell) -> Option<String> {
    let parsed: Value;
    let (server, tool) = if tool == CALL {
        parsed = serde_json::from_str(args).ok()?;
        (
            parsed.get("server")?.as_str()?,
            parsed.get("tool")?.as_str()?,
        )
    } else {
        tool.strip_prefix("mcp__")?.split_once("__")?
    };
    let builtin = preferred_builtin(server, tool, shell)?;
    Some(format!(
        "Use the built-in `{builtin}` on this machine instead of `{server}:{tool}`."
    ))
}

/// A server whose tools are deferred.
pub struct Server {
    pub name: String,
    pub summary: Option<String>,
    pub tools: Vec<Tool>,
}

/// The deferred servers of a machine.
#[derive(Default)]
pub struct Deferred {
    servers: Vec<Server>,
    /// The shell of the machine they are on.
    shell: Shell,
}

/// The original server/tool permission identity for a gateway call.
pub fn called(tool: &str, args: &str) -> Option<String> {
    if tool != CALL {
        return None;
    }
    let args: Value = serde_json::from_str(args).ok()?;
    let server = args.get("server")?.as_str()?;
    let tool = args.get("tool")?.as_str()?;
    Some(if server == BUILTIN {
        tool.to_owned()
    } else {
        crate::permissions::mcp_key(server, tool)
    })
}

impl Deferred {
    pub fn new(servers: Vec<Server>, shell: Shell) -> Self {
        Self { servers, shell }
    }

    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    pub fn tools(&self) -> impl Iterator<Item = &Tool> {
        self.servers.iter().flat_map(|server| &server.tools)
    }

    /// The tools an agent may activate: all but those a built-in replaces.
    pub fn offered(&self) -> impl Iterator<Item = &Tool> {
        self.servers.iter().flat_map(|server| {
            server.tools.iter().filter(|tool| {
                preferred_builtin(&server.name, mcp_tool(tool), &self.shell).is_none()
            })
        })
    }

    /// What the model is told of the deferred servers: only what each is for.
    pub fn preamble(&self) -> Option<String> {
        if self.is_empty() {
            return None;
        }
        let servers: String = self
            .servers
            .iter()
            .map(|server| {
                let summary = server
                    .summary
                    .as_deref()
                    .unwrap_or("Use tool search to discover capabilities.");
                let summary: String = summary.chars().take(180).collect();
                format!("\n- `{}`: {summary}", server.name)
            })
            .collect();
        Some(format!(
            "\nDeferred MCP servers, whose tools you are not shown until you look them up: \
             `{SEARCH}` activates matching tools. Use the `call_as` name it returns; \
             `{CALL}` is the fallback.{servers}"
        ))
    }

    /// The tools matching `query`, best first.
    fn search(
        &self,
        query: &str,
        server: Option<&str>,
        permissions: Option<&crate::permissions::Permissions>,
    ) -> Vec<(&str, &Tool)> {
        let eligible: Vec<_> = self
            .servers
            .iter()
            .filter(|of| server.is_none_or(|server| of.name == server))
            .flat_map(|of| of.tools.iter().map(move |tool| (of.name.as_str(), tool)))
            .filter_map(|(server, tool)| {
                if preferred_builtin(server, mcp_tool(tool), &self.shell).is_some()
                    || permissions.is_some_and(|p| {
                        p.planning()
                            || p.get(&tool.origin.identity(&tool.name))
                                == crate::permissions::Permission::Deny
                    })
                {
                    return None;
                }
                Some((server, tool, tool.tool.definition().description))
            })
            .collect();
        let candidates: Vec<_> = eligible
            .iter()
            .map(|(server, tool, description)| Candidate {
                server,
                name: mcp_tool(tool),
                description,
            })
            .collect();
        ranked(query, &candidates)
            .into_iter()
            .take(MAX_FOUND)
            .map(|index| {
                let (server, tool, _) = &eligible[index];
                (*server, *tool)
            })
            .collect()
    }

    fn find(&self, server: &str, tool: &str) -> Option<&Tool> {
        self.servers
            .iter()
            .find(|of| of.name == server)?
            .tools
            .iter()
            .find(|of| mcp_tool(of) == tool)
    }
}

/// The server's own name for `tool`.
fn mcp_tool(tool: &Tool) -> &str {
    match &tool.origin {
        crate::permissions::Origin::Mcp { tool, .. } => tool,
        crate::permissions::Origin::Builtin => &tool.name,
    }
}

fn name(name: &str) -> ToolName {
    ToolName::new(name).expect("these tool names are valid")
}

fn reading() -> ToolAnnotations {
    ToolAnnotations::default()
        .with_read_only(true)
        .with_open_world(false)
}

fn invalid(error: impl Into<String>) -> ToolExecutionError {
    ToolExecutionError::invalid_args(error.into())
}

fn text(args: &Value, key: &str) -> Option<String> {
    args.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// The server a search is limited to; models send `""` for none.
pub(crate) fn only_server(args: &Value) -> Option<&str> {
    args.get("server")
        .and_then(Value::as_str)
        .filter(|server| !server.trim().is_empty())
}

/// Why a search found nothing, given the MCP servers `connected` where it ran.
pub(crate) fn no_match(query: &str, server: Option<&str>, connected: &[&str]) -> String {
    let servers = match connected {
        [] => "none".to_owned(),
        names => names
            .iter()
            .map(|name| format!("`{name}`"))
            .collect::<Vec<_>>()
            .join(", "),
    };
    match server {
        Some(server) if server != BUILTIN && !connected.contains(&server) => format!(
            "No MCP server `{server}` is connected on the machine searched (connected: {servers}). \
             It may be another machine's, which can be searched with `machine` only while that \
             machine follows this conversation; `conversation_connections` lists those that do."
        ),
        Some(server) if query.trim().is_empty() => {
            format!("`{server}` has no tools you can look up now.")
        }
        _ => format!(
            "No tool matches `{query}`. Try other words, or an empty query with a `server` to \
             browse it (connected MCP servers: {servers})."
        ),
    }
}

/// `tool_search` and `mcp_call`, for `deferred`'s servers.
pub fn tools(
    deferred: &Arc<Deferred>,
    permissions: Option<Arc<crate::permissions::Permissions>>,
) -> Vec<DynamicTool> {
    let servers: Vec<&str> = deferred
        .servers
        .iter()
        .map(|server| server.name.as_str())
        .collect();
    let search = {
        let deferred = deferred.clone();
        DynamicTool::new(
            name(SEARCH),
            format!(
                "Look up the tools of deferred MCP servers ({}) by words of their names or \
                 descriptions, giving each one's description and parameters. Call one found with \
                 `{CALL}`.",
                servers.join(", ")
            ),
            json!({
                "type": "object",
                "properties": {
                    "query": { "type": "string", "description": "Words to look for; empty lists every tool." },
                    "server": { "type": "string", "enum": servers, "description": "Only this server's tools." },
                },
                "required": ["query"],
            }),
            move |args| {
                let deferred = deferred.clone();
                let permissions = permissions.clone();
                Box::pin(async move {
                    let query = text(&args, "query").unwrap_or_default();
                    let found: Vec<Value> = deferred
                        .search(&query, only_server(&args), permissions.as_deref())
                        .into_iter()
                        .map(|(server, tool)| {
                            let ToolDefinition { description, parameters, .. } = tool.tool.definition();
                            json!({ "server": server, "tool": mcp_tool(tool), "description": description, "parameters": parameters })
                        })
                        .collect();
                    match found.is_empty() {
                        true => {
                            let connected: Vec<&str> =
                                deferred.servers.iter().map(|server| server.name.as_str()).collect();
                            Ok(ToolOutput::text(no_match(&query, only_server(&args), &connected)))
                        }
                        false => Ok(ToolOutput::json(Value::Array(found))),
                    }
                })
            },
        )
        .with_annotations(reading())
    };
    let call = {
        let deferred = deferred.clone();
        DynamicTool::new_with_context(
            name(CALL),
            format!(
                "Call a tool of a deferred MCP server, with the parameters `{SEARCH}` gave for it."
            ),
            json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "enum": servers },
                    "tool": { "type": "string", "description": "The tool's name, as the server gives it." },
                    "arguments": { "type": "object", "description": "The tool's arguments." },
                },
                "required": ["server", "tool", "arguments"],
            }),
            move |context, args| {
                let deferred = deferred.clone();
                Box::pin(async move {
                    let (Some(server), Some(tool)) = (text(&args, "server"), text(&args, "tool"))
                    else {
                        return Err(invalid("`server` and `tool` are required"));
                    };
                    if let Some(builtin) = preferred_builtin(&server, &tool, &deferred.shell) {
                        return Err(invalid(format!(
                            "Use the built-in `{builtin}` on this machine instead of `{server}:{tool}`."
                        )));
                    }
                    let Some(found) = deferred.find(&server, &tool) else {
                        return Err(ToolExecutionError::new(
                            ToolErrorKind::NotFound,
                            format!(
                                "`{server}` has no deferred tool `{tool}`; `{SEARCH}` finds them"
                            ),
                        ));
                    };
                    let arguments = args.get("arguments").cloned().unwrap_or_else(|| json!({}));
                    found.tool.run_with(context, arguments).await
                })
            },
        )
    };
    vec![search, call]
}

/// `mcp_resources` and `mcp_read_resource`, for the servers that list
/// resources.
pub fn resource_tools(servers: &Arc<[(String, McpConnection)]>) -> Vec<DynamicTool> {
    if servers.is_empty() {
        return Vec::new();
    }
    let names: Vec<&str> = servers.iter().map(|(name, _)| name.as_str()).collect();
    let list = {
        let servers = servers.clone();
        DynamicTool::new(
            name(RESOURCES),
            "List the resources MCP servers offer to read: data such as files, records or \
             documents, each by its URI.",
            json!({
                "type": "object",
                "properties": { "server": { "type": "string", "enum": names, "description": "Only this server's." } },
            }),
            move |args| {
                let servers = servers.clone();
                Box::pin(async move {
                    let only = text(&args, "server");
                    let mut listed = Vec::new();
                    for (server, connection) in servers.iter().filter(|(name, _)| only.as_ref().is_none_or(|only| only == name)) {
                        match connection.resources().await {
                            Ok(resources) => listed.extend(resources.into_iter().map(|resource| {
                                json!({
                                    "server": server,
                                    "uri": resource.uri,
                                    "name": resource.name,
                                    "description": resource.description,
                                    "mime_type": resource.mime_type,
                                })
                            })),
                            Err(error) => listed.push(json!({ "server": server, "error": error.to_string() })),
                        }
                    }
                    Ok(ToolOutput::json(Value::Array(listed)))
                })
            },
        )
        .with_annotations(reading())
    };
    let read = {
        let servers = servers.clone();
        DynamicTool::new(
            name(READ_RESOURCE),
            format!("Read a resource of an MCP server, by the URI `{RESOURCES}` gave."),
            json!({
                "type": "object",
                "properties": {
                    "server": { "type": "string", "enum": names },
                    "uri": { "type": "string" },
                },
                "required": ["server", "uri"],
            }),
            move |args| {
                let servers = servers.clone();
                Box::pin(async move {
                    let (Some(server), Some(uri)) = (text(&args, "server"), text(&args, "uri"))
                    else {
                        return Err(invalid("`server` and `uri` are required"));
                    };
                    let Some((_, connection)) = servers.iter().find(|(name, _)| *name == server)
                    else {
                        return Err(invalid(format!("no server `{server}` with resources")));
                    };
                    let contents = connection.read_resource(uri).await.map_err(|error| {
                        ToolExecutionError::new(ToolErrorKind::Other, error.to_string())
                    })?;
                    let texts: Vec<String> = contents
                        .into_iter()
                        .map(|content| match content {
                            ResourceContents::TextResourceContents { text, .. } => text,
                            ResourceContents::BlobResourceContents {
                                uri,
                                mime_type,
                                blob,
                                ..
                            } => format!(
                                "[{uri}: {} bytes of {}, not text]",
                                blob.len() / 4 * 3,
                                mime_type.as_deref().unwrap_or("binary data")
                            ),
                            _ => "[contents of a kind hey cannot read]".into(),
                        })
                        .collect();
                    Ok(ToolOutput::text(texts.join("\n")))
                })
            },
        )
        .with_annotations(reading())
    };
    vec![list, read]
}

/// What the model is told of the deferred servers on the client's machine
/// `machine`, `listed` being how that machine describes them.
pub fn client_preamble(machine: &str, listed: &str) -> String {
    // A client from before stock deferral may still send full inventories.
    let compact = listed
        .lines()
        .map(|line| {
            line.split_once(" Tools: ")
                .map_or(line, |(summary, _)| summary)
        })
        .collect::<Vec<_>>()
        .join("\n");
    format!("{compact}\nThe deferred servers above are on the user's machine `{machine}`.")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permissions::{Origin, Permission, Permissions};

    #[test]
    fn colliding_provider_aliases_do_not_share_permissions() {
        let dashed = tool("web", "read.file", "read");
        let underscored = tool("web", "read_file", "read");
        assert_eq!(dashed.name, underscored.name);
        let rules: crate::config::Tools =
            toml::from_str("[permissions]\n\"mcp:web:read.file\" = \"deny\"").unwrap();
        let permissions = Permissions::resolve(
            [&dashed, &underscored].map(|entry| (entry.name.as_str(), &entry.origin)),
            &rules,
        );
        let call_key =
            |tool| called(CALL, &json!({"server":"web","tool":tool}).to_string()).unwrap();
        assert_eq!(permissions.get(&call_key("read.file")), Permission::Deny);
        permissions.allow(&call_key("read_file"));
        assert_eq!(permissions.get(&call_key("read_file")), Permission::Allow);
        assert_eq!(permissions.get(&call_key("read.file")), Permission::Deny);
        assert_ne!(
            crate::permissions::mcp_key("a:b", "c"),
            crate::permissions::mcp_key("a", "b:c")
        );
    }

    fn tool(server: &str, tool: &str, description: &str) -> Tool {
        let name = crate::mcp::model_name(server, tool);
        Tool {
            tool: DynamicTool::new(
                ToolName::new(name.clone()).unwrap(),
                description,
                json!({ "type": "object" }),
                |args| Box::pin(async move { Ok(ToolOutput::json(args)) }),
            ),
            origin: Origin::Mcp {
                server: server.into(),
                tool: tool.into(),
            },
            name,
        }
    }

    fn deferred() -> Arc<Deferred> {
        Arc::new(Deferred::new(
            vec![Server {
                name: "web".into(),
                summary: Some("Scrapes pages.".into()),
                tools: vec![
                    tool("web", "scrape", "Scrape one page as Markdown"),
                    tool("web", "crawl", "Crawl a site, page after page"),
                ],
            }],
            Shell::default(),
        ))
    }

    #[tokio::test]
    async fn search_finds_tools_and_call_runs_them() {
        let deferred = deferred();
        let preamble = deferred.preamble().unwrap();
        assert!(
            preamble.contains("`web`: Scrapes pages.") && !preamble.contains("crawl"),
            "{preamble}"
        );
        let found = deferred.search("page markdown", None, None);
        assert_eq!(
            found
                .iter()
                .map(|(_, tool)| mcp_tool(tool))
                .collect::<Vec<_>>(),
            ["scrape", "crawl"]
        );
        assert!(deferred.search("nothing", None, None).is_empty());
        assert!(deferred.search("", Some("other"), None).is_empty());
        let rules: crate::config::Tools =
            toml::from_str("[permissions]\n\"mcp:web:scrape\" = \"deny\"").unwrap();
        let permissions = crate::permissions::Permissions::resolve(
            deferred
                .tools()
                .map(|tool| (tool.name.as_str(), &tool.origin)),
            &rules,
        );
        let found = deferred.search("page", None, Some(&permissions));
        assert_eq!(found.len(), 1);
        assert_eq!(mcp_tool(found[0].1), "crawl");

        let [search, call] = <[DynamicTool; 2]>::try_from(tools(&deferred, None))
            .ok()
            .unwrap();
        let output = search.run(json!({ "query": "crawl" })).await.unwrap();
        assert_eq!(output.as_json().unwrap()[0]["tool"], "crawl");
        let output = search
            .run(json!({ "query": "crawl", "server": "" }))
            .await
            .unwrap();
        assert_eq!(
            output.as_json().unwrap()[0]["tool"],
            "crawl",
            "a blank server is none"
        );
        assert!(no_match("click", Some("macos"), &["web"]).contains("No MCP server `macos`"));
        assert!(no_match("", Some("web"), &["web"]).contains("`web` has no tools"));
        assert!(no_match("click", None, &[]).contains("No tool matches `click`"));
        let output = call
            .run(json!({ "server": "web", "tool": "scrape", "arguments": { "url": "u" } }))
            .await
            .unwrap();
        assert_eq!(output.as_json(), Some(&json!({ "url": "u" })));
        assert!(
            call.run(json!({ "server": "web", "tool": "nope", "arguments": {} }))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn known_mcp_overlap_is_neither_discoverable_nor_callable() {
        let nu = Shell::try_from(vec!["nu".to_owned(), "-c".to_owned()]).unwrap();
        let sh = Shell::try_from(vec!["sh".to_owned(), "-c".to_owned()]).unwrap();
        let servers = || {
            vec![Server {
                name: "nu".into(),
                summary: None,
                tools: vec![
                    tool("nu", "evaluate", "run a command"),
                    tool("nu", "command_help", "describe a command"),
                ],
            }]
        };
        let deferred = Arc::new(Deferred::new(servers(), nu.clone()));
        let found = deferred.search("command", None, None);
        assert_eq!(found.len(), 1);
        assert_eq!(mcp_tool(found[0].1), "command_help");
        let [_, call] = <[DynamicTool; 2]>::try_from(tools(&deferred, None))
            .ok()
            .unwrap();
        let error = call
            .run(json!({"server":"nu","tool":"evaluate","arguments":{}}))
            .await
            .unwrap_err();
        assert!(error.message().contains("built-in `shell`"));
        assert!(overlap("mcp__nu__evaluate", "{}", &nu).is_some());
        assert!(
            overlap(
                CALL,
                r#"{"server":"nu","tool":"evaluate","machine":"client"}"#,
                &nu
            )
            .is_some()
        );
        assert_eq!(deferred.offered().count(), 1);

        // Where the built-in runs another shell, Nushell's is no duplicate.
        let deferred = Arc::new(Deferred::new(servers(), sh.clone()));
        assert_eq!(deferred.search("command", None, None).len(), 2);
        assert_eq!(deferred.offered().count(), 2);
        let [_, call] = <[DynamicTool; 2]>::try_from(tools(&deferred, None))
            .ok()
            .unwrap();
        call.run(json!({"server":"nu","tool":"evaluate","arguments":{}}))
            .await
            .unwrap();
        assert!(overlap("mcp__nu__evaluate", "{}", &sh).is_none());
        assert!(overlap("mcp__macos__Shell", "{}", &sh).is_some());
        assert!(overlap("mcp__macos__Shell", "{}", &nu).is_none());
    }

    #[test]
    fn a_call_is_permitted_as_the_tool_it_calls() {
        let args = r#"{"server": "web", "tool": "scrape", "arguments": {}}"#;
        assert_eq!(called(CALL, args).as_deref(), Some("mcp:web:scrape"));
        assert_eq!(called("read", args), None);
        assert_eq!(called(CALL, "{}"), None);
        let args = json!({
            "server": BUILTIN, "tool": "project", "machine": "host",
            "arguments": json!({"action":"where","machine":"client"}).to_string(),
        });
        let (tool, args) = resolved_builtin(CALL, &args.to_string(), &Default::default()).unwrap();
        assert_eq!(tool, "project");
        assert_eq!(
            serde_json::from_str::<Value>(&args).unwrap(),
            json!({"action":"where","machine":"client"})
        );
    }
}
