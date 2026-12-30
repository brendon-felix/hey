use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rig_core::completion::ToolAnnotations;
use rig_core::message::{AssistantContent, ToolCall, ToolFunction};
use rig_core::test_utils::{MockCompletionModel, MockTurn};

use super::*;
use crate::mcp::deferred::{self, Deferred, Server};
use crate::permissions::{Origin, Reporter};
use crate::protocol::{Ask, Decision, Event, Lent};

#[derive(Default)]
struct Report {
    calls: Mutex<Vec<(String, Value, Option<String>)>>,
    asks: Mutex<Vec<String>>,
}

impl Reporter for Report {
    async fn emit(&self, event: Event) {
        if let Event::ToolCall {
            name,
            args,
            machine,
            ..
        } = event
        {
            self.calls
                .lock()
                .unwrap()
                .push((name, serde_json::from_str(&args).unwrap(), machine));
        }
    }

    async fn ask(&self, ask: Ask) -> Decision {
        let Ask::Tool { name, .. } = ask else {
            panic!("expected a tool approval")
        };
        self.asks.lock().unwrap().push(name);
        Decision::Always
    }

    async fn stop(&self) {
        panic!("unexpected stop")
    }
}

fn parameters() -> Value {
    json!({"type":"object","properties":{"id":{"type":"integer"}},"required":["id"]})
}

fn mcp(tool: &str, action: DynamicTool) -> McpTool {
    McpTool {
        name: crate::mcp::model_name("demo", tool),
        origin: Origin::Mcp {
            server: "demo".into(),
            tool: tool.into(),
        },
        tool: action,
    }
}

fn stand_ins(tools: Vec<McpTool>, permissions: Arc<Permissions>) -> Vec<DynamicTool> {
    let deferred = Arc::new(Deferred::new(
        vec![Server {
            name: "demo".into(),
            summary: None,
            tools,
        }],
        crate::sh::Shell::default(),
    ));
    deferred::tools(&deferred, Some(permissions))
}

fn permissions() -> Arc<Permissions> {
    let permissions = Arc::new(Permissions::default());
    permissions.allow(SEARCH);
    permissions
}

async fn run(
    script: &MockCompletionModel,
    tools: Vec<DynamicTool>,
    local: Vec<McpTool>,
    routes: Arc<Routes>,
    permissions: Arc<Permissions>,
) -> Arc<Report> {
    let model = crate::agent::Model::scripted("mock/typed", script.clone());
    let tools = crate::stock::prepare(tools, local, permissions.clone(), routes.clone());
    let report = Arc::<Report>::default();
    let agent = crate::agent::builder(&model, tools, routes, permissions, report.clone(), None)
        .default_max_turns(12)
        .build();
    tokio::time::timeout(
        Duration::from_secs(10),
        agent
            .prompt("Use the deferred tools.")
            .tool_concurrency(crate::gate::CONCURRENCY)
            .run(),
    )
    .await
    .expect("tool dispatch did not finish")
    .unwrap();
    report
}

#[tokio::test]
async fn discovered_mcp_schema_dispatches_directly_with_lossless_permission_and_plan_checks() {
    let permissions = permissions().for_project(
        "test",
        BTreeMap::from([(mcp_key("demo", "read_file"), Permission::Deny)]),
    );
    let permissions = Arc::new(permissions);
    let denied = alias("demo", "read_file", None);
    let activated = alias("demo", "read.file", None);
    assert_ne!(denied, activated);
    let script = MockCompletionModel::from_turns([
        MockTurn::tool_call("discover", SEARCH, json!({"query":"demo:read.file"})),
        MockTurn::tool_call("read", &activated, json!({"id":42})),
        MockTurn::tool_call("plan-mode", &activated, json!({"id":43})),
        MockTurn::tool_call(
            "legacy-plan-mode",
            CALL,
            json!({"server":"demo","tool":"read.file","arguments":"{\"id\":44}"}),
        ),
        MockTurn::text("Done"),
    ]);
    let ran = Arc::new(Mutex::new(Vec::new()));
    let recording = ran.clone();
    let state = permissions.clone();
    let allowed = mcp(
        "read.file",
        DynamicTool::new(
            name("fixture"),
            "Read a record.",
            parameters(),
            move |args| {
                recording.lock().unwrap().push(args.clone());
                state.set_planning(true);
                Box::pin(async move { Ok(ToolOutput::json(args)) })
            },
        )
        .with_annotations(ToolAnnotations::default().with_read_only(true)),
    );
    let blacklisted = mcp(
        "read_file",
        DynamicTool::new(
            name("fixture"),
            "Unrelated denied tool.",
            parameters(),
            |_| Box::pin(async { panic!("denied tool ran") }),
        ),
    );
    let local = vec![allowed, blacklisted];
    let tools = stand_ins(local.clone(), permissions.clone());
    let report = run(&script, tools, local, Arc::default(), permissions.clone()).await;
    assert_eq!(ran.lock().unwrap().as_slice(), [json!({"id":42})]);
    assert_eq!(
        report.asks.lock().unwrap().as_slice(),
        ["mcp:demo:read.file"]
    );
    assert_eq!(permissions.get("mcp:demo:read.file"), Permission::Allow);
    assert_eq!(permissions.get("mcp:demo:read_file"), Permission::Deny);
    assert!(report.calls.lock().unwrap().contains(&(
        mcp_key("demo", "read.file"),
        json!({"id":42}),
        None
    )));
    let requests = script.requests();
    assert_eq!(requests.len(), 5);
    assert!(
        !requests[0]
            .tools
            .iter()
            .any(|tool| tool.name.as_str() == activated)
    );
    let typed = requests[1]
        .tools
        .iter()
        .find(|tool| tool.name.as_str() == activated)
        .unwrap();
    assert_eq!(typed.parameters, parameters());
    assert!(typed.annotations.read_only());
    assert!(
        !requests[1]
            .tools
            .iter()
            .any(|tool| tool.name.as_str() == denied)
    );
    let history = serde_json::to_string(&requests[1].chat_history).unwrap();
    assert!(
        history.contains("call_as") && history.contains(&activated),
        "{history}"
    );
}

#[tokio::test]
async fn old_client_receives_typed_mcp_call_through_its_gateway_and_host_plan_mode_still_wins() {
    let permissions = permissions();
    let server = "demo";
    let tool = "check";
    let activated = alias(server, tool, Some("laptop"));
    assert_ne!(activated, alias(server, tool, None));
    let search = DynamicTool::new(name(SEARCH), "client discovery", parameters(), |args| {
        assert_eq!(args[ARG], "laptop");
        Box::pin(async {
            Ok(ToolOutput::text(json!([
            {"server":"demo","tool":"check","description":"Check a record","parameters":parameters()}
        ]).to_string()))
        })
    });
    let wire = Arc::new(Mutex::new(Vec::new()));
    let received = wire.clone();
    let state = permissions.clone();
    let call = DynamicTool::new(
        name(CALL),
        "client relay",
        json!({"type":"object","properties":{ARG:{"type":"string"}}}),
        move |args| {
            received.lock().unwrap().push(args.clone());
            state.set_planning(true);
            Box::pin(async move { Ok(ToolOutput::json(args)) })
        },
    );
    let tools = vec![search, call];
    let raw = [SEARCH, CALL].map(|n| {
        DynamicTool::new(name(n), "host tool", parameters(), |_| {
            Box::pin(async { unreachable!() })
        })
    });
    let lent = Lent {
        machine: "laptop".into(),
        tools: raw.iter().map(DynamicTool::definition).collect(),
        deferred: None,
        shell: None,
    };
    let routes = Arc::new(Routes::new("fermi", &lent, &raw));
    let script = MockCompletionModel::from_turns([
        MockTurn::tool_call(
            "discover",
            SEARCH,
            json!({"query":"demo:check",ARG:"laptop"}),
        ),
        MockTurn::tool_call("client-call", &activated, json!({"id":7})),
        MockTurn::tool_call("client-plan-mode", &activated, json!({"id":8})),
        MockTurn::text("Done"),
    ]);
    let report = run(&script, tools, vec![], routes, permissions).await;
    assert_eq!(
        wire.lock().unwrap().as_slice(),
        [json!({"server":"demo","tool":"check","arguments":{"id":7},ARG:"laptop"})]
    );
    assert!(
        report.asks.lock().unwrap().is_empty(),
        "the client asks, not the host"
    );
    assert!(report.calls.lock().unwrap().contains(&(
        mcp_key(server, tool),
        json!({"id":7}),
        Some("laptop".into())
    )));
    let requests = script.requests();
    assert!(
        requests[1]
            .tools
            .iter()
            .any(|tool| tool.name.as_str() == activated && tool.parameters == parameters())
    );
}

#[tokio::test]
async fn gate_uses_underlying_annotations_for_typed_and_legacy_calls() {
    let permissions = permissions();
    let completed = Arc::new(AtomicUsize::new(0));
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let reads = completed.clone();
    let reader = DynamicTool::new(
        name("process_list"),
        "List processes.",
        parameters(),
        move |args| {
            let reads = reads.clone();
            let barrier = barrier.clone();
            Box::pin(async move {
                barrier.wait().await;
                reads.fetch_add(1, Ordering::SeqCst);
                Ok(ToolOutput::json(args))
            })
        },
    )
    .with_annotations(ToolAnnotations::default().with_read_only(true));
    let checks = completed.clone();
    let writer = DynamicTool::new(
        name("process_kill"),
        "Stop a process.",
        parameters(),
        move |args| {
            assert_eq!(
                checks.fetch_add(1, Ordering::SeqCst),
                2,
                "mutation waits for both reads"
            );
            Box::pin(async move { Ok(ToolOutput::json(args)) })
        },
    );
    permissions.allow("process_list");
    permissions.allow("process_kill");
    let effect = |id, tool, args| {
        AssistantContent::ToolCall(ToolCall::from_wire(id, ToolFunction::new(name(tool), args)))
    };
    let script = MockCompletionModel::from_turns([
        MockTurn::tool_call("discover", SEARCH, json!({"query":"","server":BUILTIN})),
        MockTurn::from_contents([
            effect("read-a", "process_list", json!({"id":1})),
            effect(
                "read-b",
                CALL,
                json!({"server":BUILTIN,"tool":"process_list","arguments":{"id":2}}),
            ),
            effect("write", "process_kill", json!({"id":3})),
        ]),
        MockTurn::text("Done"),
    ]);
    let report = run(
        &script,
        vec![reader, writer],
        vec![],
        Arc::default(),
        permissions,
    )
    .await;
    assert_eq!(completed.load(Ordering::SeqCst), 3);
    assert!(report.asks.lock().unwrap().is_empty());
    let calls = report.calls.lock().unwrap();
    assert_eq!(
        calls
            .iter()
            .filter(|(tool, _, _)| tool == "process_list")
            .count(),
        2
    );
    assert_eq!(calls.last().unwrap().0, "process_kill");
}

#[tokio::test]
async fn a_deferred_tool_called_before_it_is_found_becomes_active_unless_it_is_denied() {
    let permissions = Arc::new(permissions().for_project(
        "test",
        BTreeMap::from([("delete".to_owned(), Permission::Deny)]),
    ));
    permissions.allow("process_list");
    permissions.allow(&mcp_key("demo", "check"));
    let ran = Arc::new(Mutex::new(Vec::new()));
    let fixture = |tool: &'static str| {
        let ran = ran.clone();
        DynamicTool::new(name(tool), "A fixture.", parameters(), move |args| {
            ran.lock().unwrap().push(tool);
            Box::pin(async move { Ok(ToolOutput::json(args)) })
        })
    };
    let check = alias("demo", "check", None);
    let script = MockCompletionModel::from_turns([
        MockTurn::tool_call("early", "process_list", json!({"id":1})),
        MockTurn::tool_call("again", "process_list", json!({"id":1})),
        MockTurn::tool_call("early-mcp", &check, json!({"id":2})),
        MockTurn::tool_call("again-mcp", &check, json!({"id":2})),
        MockTurn::tool_call("stale", "mcp__gone__tool_0123", json!({})),
        MockTurn::tool_call("denied", "delete", json!({"id":3})),
        MockTurn::text("Done"),
    ]);
    let local = vec![mcp("check", fixture("check"))];
    let mut tools = stand_ins(local.clone(), permissions.clone());
    tools.extend([fixture("process_list"), fixture("delete")]);
    let model = crate::agent::Model::scripted("mock/typed", script.clone());
    let routes = Arc::<Routes>::default();
    let stock = crate::stock::prepare(tools, local, permissions.clone(), routes.clone());
    let report = Arc::<Report>::default();
    crate::agent::builder(&model, stock, routes, permissions, report, None)
        .add_hook(crate::recovery::Recovery)
        .default_max_turns(12)
        .build()
        .prompt("Go.")
        .run()
        .await
        .unwrap();
    assert_eq!(ran.lock().unwrap().as_slice(), ["process_list", "check"]);
    let requests = script.requests();
    let offered = |request: usize, tool: &str| {
        requests[request]
            .tools
            .iter()
            .any(|entry| entry.name.as_str() == tool)
    };
    assert!(!offered(0, "process_list") && offered(1, "process_list"));
    assert!(!offered(2, &check) && offered(3, &check));
    assert!(!offered(6, "delete"));
    let history = serde_json::to_string(&requests[6].chat_history).unwrap();
    assert!(history.contains("It is now, so call it again"), "{history}");
    assert!(history.contains("not active in this run"), "{history}");
    assert!(
        history.contains("`delete` is not a tool you have"),
        "{history}"
    );
}
