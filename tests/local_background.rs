#![cfg(any(unix, windows))]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::sync::Notify;

struct Store(PathBuf);

impl Store {
    fn new() -> Self {
        let tmp = std::env::temp_dir();
        // Unix socket paths have a small length limit. Honor short TMPDIRs.
        #[cfg(unix)]
        let tmp = if tmp.as_os_str().len() <= 50 {
            tmp
        } else {
            PathBuf::from("/tmp")
        };
        let root = tmp.join(format!("hey-bg-{:x}", getrandom::u64().unwrap()));
        fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn process(&self, cwd: &Path) -> std::process::Command {
        let mut command = std::process::Command::new(env!("CARGO_BIN_EXE_hey"));
        command
            .arg("--config")
            .arg(self.0.join("hey.toml"))
            .current_dir(cwd)
            .env("HEY_TEST_ROOT", &self.0)
            .env("HEY_LOG", "off")
            .env("NO_PROXY", "127.0.0.1,localhost")
            .env_remove("OLLAMA_API_KEY")
            .stdin(Stdio::null());
        #[cfg(unix)]
        command
            .env("HOME", &self.0)
            .env("XDG_DATA_HOME", self.0.join("data"))
            .env("XDG_CACHE_HOME", self.0.join("cache"));
        command
    }

    fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::from(self.process(cwd));
        command.kill_on_drop(true);
        command
    }
}

impl Drop for Store {
    fn drop(&mut self) {
        let _ = self.process(&self.0).arg("--stop-local").output();
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[cfg(unix)]
const WORKER_ENDPOINT: &str = "agent.sock";
#[cfg(windows)]
const WORKER_ENDPOINT: &str = "endpoint.json";

fn worker_client(endpoint: &Path) -> reqwest::Client {
    let http = reqwest::Client::builder().no_proxy();
    #[cfg(unix)]
    let http = http.unix_socket(endpoint);
    #[cfg(windows)]
    let http = {
        #[derive(serde::Deserialize)]
        struct Endpoint {
            pipe: String,
        }
        let endpoint: Endpoint = serde_json::from_slice(&fs::read(endpoint).unwrap()).unwrap();
        http.windows_named_pipe(endpoint.pipe)
    };
    http.build().unwrap()
}

fn has_submitter_workspace(body: &Value) -> bool {
    body["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == "user")
        .flat_map(|message| {
            let content = &message["content"];
            content.as_str().into_iter().chain(
                content
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|part| part["text"].as_str()),
            )
        })
        .filter_map(|text| text.split_once("Your tools act on it, from "))
        .filter_map(|(_, text)| text.split_once(". That is the user's working directory"))
        .any(|(cwd, _)| Path::new(cwd).ends_with("submitter"))
}

#[tokio::test]
async fn a_scheduler_can_exit_and_a_later_client_can_follow_its_run() {
    let run = async {
        let root = Store::new();
        let first = root.0.join("first");
        let submitter = root.0.join("submitter");
        fs::create_dir(&first).unwrap();
        fs::create_dir(&submitter).unwrap();
        let repo = format!("fixture-{:x}", getrandom::u64().unwrap());
        let submitter = submitter.join(&repo).join("submitter");
        fs::create_dir_all(&submitter).unwrap();
        assert!(
            std::process::Command::new("git")
                .args(["init", "-q"])
                .current_dir(submitter.parent().unwrap())
                .status()
                .unwrap()
                .success()
        );
        let project_note = format!("The user is working in the project `{repo}`.");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let finish = Arc::new(Notify::new());
        let resume = finish.clone();
        let seen = Arc::new(AtomicBool::new(false));
        let saw_context = seen.clone();
        #[cfg(unix)]
        let hook_context = format!("hook in {}", submitter.canonicalize().unwrap().display());
        let model = Router::new().fallback(post(move |uri: axum::http::Uri, Json(body): Json<Value>| async move {
            assert!(uri.path().ends_with("/chat/completions"), "unexpected provider request: {uri}");
            if body["stream"] == true && body.to_string().contains("scheduled check") {
                // The worker started in `first`, but the run must use the
                // submitter's directory. The request check needs no shell.
                let correct_cwd = has_submitter_workspace(&body) && body.to_string().contains(&project_note);
                #[cfg(unix)]
                let correct_cwd = correct_cwd && body.to_string().contains(&hook_context);
                saw_context.store(correct_cwd, Ordering::SeqCst);
                resume.notified().await;
            }
            if body["stream"] != true {
                return ([("content-type", "application/json")], json!({
                    "id": "test", "object": "chat.completion", "created": 0, "model": "test",
                    "choices": [{"index": 0, "finish_reason": "stop", "message": {"role": "assistant", "content": "Scheduled check"}}]
                }).to_string());
            }
            let chunk = json!({"id":"test", "object":"chat.completion.chunk", "created":0, "model":"test",
                "choices":[{"index":0,"delta":{"role":"assistant","content":"finished after detach"},"finish_reason":"stop"}]});
            ([("content-type", "text/event-stream")], format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        }));
        let provider = tokio::spawn(async move { axum::serve(listener, model).await.unwrap() });
        let sessions = root.0.join("sessions");
        let config = format!(
            r#"
model = "ollama/test"
[sessions]
dir = "$HEY_TEST_ROOT/sessions"
markdown = false
[providers.ollama]
base_url = {url:?}
[memory]
enabled = false
[checkpoints]
enabled = false
[log]
dir = "$HEY_TEST_ROOT/logs"
[shared]
dir = "$HEY_TEST_ROOT/shared"
[sync]
dir = "$HEY_TEST_ROOT/sync"
"#
        );
        #[cfg(unix)]
        let config = config
            + r#"
[[hooks.UserPromptSubmit]]
command = '''printf '{"additional_context":"hook in %s"}' "$PWD"'''
"#;
        fs::write(root.0.join("hey.toml"), config).unwrap();

        let warm = root
            .command(&first)
            .args(["--local", "--print", "warm up"])
            .output()
            .await
            .unwrap();
        assert!(
            warm.status.success(),
            "{}",
            String::from_utf8_lossy(&warm.stderr)
        );
        let endpoint = sessions.join(".worker").join(WORKER_ENDPOINT);
        let http = worker_client(&endpoint);
        let project: Option<String> = http
            .post("http://localhost/v1/local/project")
            .json(&submitter)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(project.as_deref(), Some(repo.as_str()));
        // Forget the prompt registration so the headless run has to register it again.
        http.delete(format!("http://localhost/v1/projects/{repo}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let submitted = root
            .command(&submitter)
            .args(["--local", "--background", "scheduled check"])
            .output()
            .await
            .unwrap();
        assert!(
            submitted.status.success(),
            "{}",
            String::from_utf8_lossy(&submitted.stderr)
        );
        let id = String::from_utf8(submitted.stdout).unwrap();
        let id = id.trim();
        assert!(!id.is_empty());

        let second_host = root.command(&first).arg("--serve").output().await.unwrap();
        assert!(!second_host.status.success());
        assert!(
            String::from_utf8_lossy(&second_host.stderr)
                .contains("another hey host is already using this conversation store")
        );

        let threads: Value = http
            .get("http://localhost/v1/threads")
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        let active = threads
            .as_array()
            .unwrap()
            .iter()
            .find(|thread| thread["id"] == id)
            .expect("submitted thread is visible");
        assert_eq!(active["status"], "running");
        let tasks = http
            .get(format!("http://localhost/v1/threads/{id}/tasks"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        assert_eq!(tasks.headers()["cache-control"], "no-store");
        assert_eq!(tasks.json::<Value>().await.unwrap(), json!({"tasks": []}));
        let events = http
            .get(format!("http://localhost/v1/threads/{id}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        finish.notify_one();
        let events = events.text().await.unwrap();
        let snapshot: Value = serde_json::from_str(events.lines().next().unwrap()).unwrap();
        assert_eq!(snapshot["running"]["prompt"], "scheduled check");
        assert!(events.contains("finished after detach"), "{events}");
        assert!(
            seen.load(Ordering::SeqCst),
            "the provider did not see the submitter's working directory and project"
        );

        // The host keeps a goal set while nothing runs, and shows it to
        // whoever opens the conversation.
        let thread_url = format!("http://localhost/v1/threads/{id}");
        let snapshot = async || -> Value {
            let opened = http.get(&thread_url).send().await.unwrap();
            let text = opened.error_for_status().unwrap().text().await.unwrap();
            serde_json::from_str(text.lines().next().unwrap()).unwrap()
        };
        let set_goal = async |goal: Value| {
            let set = http.put(format!("{thread_url}/goal")).json(&goal);
            set.send().await.unwrap().error_for_status().unwrap();
        };
        set_goal(json!("the check is done")).await;
        assert_eq!(snapshot().await["goal"], "the check is done");
        // A client that kept goals itself sends null when it has none.
        finish.notify_one();
        let events = http
            .post(format!("{thread_url}/run"))
            .json(&json!({"prompt": "again", "model": "ollama/test", "goal": null}))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .text()
            .await
            .unwrap();
        assert!(events.contains("judging the goal"), "{events}");
        assert_eq!(snapshot().await["goal"], "the check is done");
        // An answer that ends is new, unless a focused client shows it, and
        // attended if any client is focused.
        let present = async |presence: Value| {
            let put = http.put("http://localhost/v1/presence").json(&presence);
            put.send().await.unwrap().error_for_status().unwrap();
        };
        let activity = async || -> Value {
            let mut stream = http
                .get("http://localhost/v1/activity")
                .send()
                .await
                .unwrap();
            let line = stream.chunk().await.unwrap().unwrap();
            let all: Value = serde_json::from_slice(&line).unwrap();
            all[id].clone()
        };
        let answer = async || {
            finish.notify_one();
            let run = http
                .post(format!("{thread_url}/run"))
                .json(&json!({"prompt": "again", "model": "ollama/test"}));
            let run = run.send().await.unwrap().error_for_status().unwrap();
            run.text().await.unwrap();
        };
        set_goal(Value::Null).await;
        answer().await;
        let now = activity().await;
        assert_eq!(now["status"], "unseen");
        assert!(now["attended"].is_null(), "{now}");
        present(json!({"client": "a", "focused": true, "thread": id})).await;
        assert_eq!(activity().await["status"], "idle", "read once looked at");
        answer().await;
        let now = activity().await;
        assert_eq!(
            (&now["status"], &now["attended"]),
            (&json!("idle"), &json!(true))
        );
        present(json!({"client": "a", "focused": true, "thread": null})).await;
        answer().await;
        let now = activity().await;
        assert_eq!(
            (&now["status"], &now["attended"]),
            (&json!("unseen"), &json!(true))
        );
        present(json!({"client": "a", "focused": false})).await;
        answer().await;
        assert!(activity().await["attended"].is_null());
        assert!(snapshot().await["goal"].is_null());

        http.delete(format!("http://localhost/v1/projects/{repo}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();

        let stopped = root
            .command(&first)
            .arg("--stop-local")
            .output()
            .await
            .unwrap();
        assert!(
            stopped.status.success(),
            "{}",
            String::from_utf8_lossy(&stopped.stderr)
        );
        assert!(!endpoint.exists(), "worker endpoint remains after shutdown");
        provider.abort();
    };
    tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .unwrap();
}
