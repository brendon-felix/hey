use std::{collections::HashMap, net::IpAddr, path::PathBuf, sync::Arc, time::Duration};

use futures_util::StreamExt;
use reqwest::{Client, Method, RequestBuilder, Response, Url, header};
use serde::Deserialize;
use serde_json::Value;
use tauri::{Manager, State, ipc::Channel};
use tauri_plugin_notification::NotificationExt;
use tauri_plugin_opener::OpenerExt;
use tokio::sync::{Mutex, oneshot, watch};

use credentials::{Auth, Credentials};

#[cfg(target_os = "macos")]
mod chrome;
mod credentials;
mod window_actions;
mod workos;

type Reply<T> = Result<T, String>;

#[derive(Clone)]
struct Remote {
    root: Url,
    http: Client,
    workos: Option<Arc<workos::Session>>,
}

#[derive(Default)]
struct Workspace {
    remote: Mutex<Option<Remote>>,
    streams: Mutex<HashMap<String, oneshot::Sender<()>>>,
    workos_login: Mutex<Option<WorkosLogin>>,
}

enum WorkosLogin {
    Cancellable(watch::Sender<bool>),
    Saving,
}

const WORKOS_CANCELLED: &str = "WorkOS sign-in cancelled.";

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

fn origin(input: &str) -> Reply<Url> {
    let url = Url::parse(input.trim()).map_err(error)?;
    let local = url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    });
    if !(url.scheme() == "https" || local && url.scheme() == "http")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err("Use an HTTPS server origin (HTTP is allowed only on localhost).".into());
    }
    Ok(url)
}

fn sensitive(value: &str) -> Reply<header::HeaderValue> {
    let mut value = header::HeaderValue::from_str(value).map_err(error)?;
    value.set_sensitive(true);
    Ok(value)
}

impl Remote {
    fn new(url: &str, token: Option<&str>, headers: HashMap<String, String>) -> Reply<Self> {
        let root = origin(url)?;
        let mut defaults = header::HeaderMap::new();
        for (name, value) in headers {
            let name = header::HeaderName::try_from(name).map_err(error)?;
            if matches!(
                name.as_str(),
                "authorization" | "host" | "content-length" | "transfer-encoding" | "connection"
            ) {
                return Err(format!("Cannot override the {name} header"));
            }
            defaults.insert(name, sensitive(&value)?);
        }
        if let Some(token) = token {
            if token.trim().is_empty() {
                return Err("A hey server token is required.".into());
            }
            defaults.insert(
                header::AUTHORIZATION,
                sensitive(&format!("Bearer {}", token.trim()))?,
            );
        }
        defaults.insert("x-hey-protocol", header::HeaderValue::from_static("2"));
        let http = Client::builder()
            .default_headers(defaults)
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(75))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .map_err(error)?;
        Ok(Self {
            root,
            http,
            workos: None,
        })
    }

    async fn request(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Reply<RequestBuilder> {
        let url = api_url(&self.root, path)?;
        let mut req = self.http.request(method.clone(), url);
        if let Some(session) = &self.workos {
            let token = session.access_token().await?;
            req = req.header(
                header::AUTHORIZATION,
                sensitive(&format!("Bearer {token}"))?,
            );
        }
        Ok(match body {
            Some(mut body) => {
                let run = if path.ends_with("/outbox") {
                    body.get_mut("run")
                } else if path.ends_with("/edit-latest") {
                    body.pointer_mut("/target/run")
                } else {
                    None
                };
                if let Some(run) = run
                    && let Some(value) = run.as_str()
                {
                    *run = Value::from(value.parse::<u64>().map_err(error)?);
                }
                req.json(&body)
            }
            None if method == Method::PUT || method == Method::POST => req.json(&Value::Null),
            None => req,
        })
    }
}

fn api_url(root: &Url, path: &str) -> Reply<Url> {
    let url = root.join(path).map_err(error)?;
    if !path.starts_with("/v1/")
        || url.origin() != root.origin()
        || !url.path().starts_with("/v1/")
        || url.fragment().is_some()
    {
        return Err("Invalid hey API path.".into());
    }
    Ok(url)
}

async fn checked(req: RequestBuilder) -> Reply<Response> {
    let response = req.send().await.map_err(|e| error(e.without_url()))?;
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    // Do not surface arbitrary proxy HTML or disclose credentials echoed by an upstream.
    if status == reqwest::StatusCode::UNAUTHORIZED
        || status == reqwest::StatusCode::FORBIDDEN
        || status.is_redirection()
    {
        return Err(format!(
            "{status}: check the server token or WorkOS account and any proxy credentials."
        ));
    }
    if status == reqwest::StatusCode::UPGRADE_REQUIRED {
        return Err("The desktop app and server use different hey protocol versions.".into());
    }
    let mut response = response;
    let detail = response
        .chunk()
        .await
        .ok()
        .flatten()
        .map(|bytes| {
            String::from_utf8_lossy(&bytes[..bytes.len().min(1024)])
                .trim()
                .to_owned()
        })
        .unwrap_or_default();
    let detail = if detail.starts_with('<') || detail.is_empty() {
        String::new()
    } else {
        format!(": {detail}")
    };
    Err(format!("{status}{detail}"))
}

async fn verify_remote(remote: &Remote) -> Reply<Value> {
    let defaults = checked(remote.request(Method::GET, "/v1/defaults", None).await?)
        .await?
        .json::<Value>()
        .await
        .map_err(error)?;
    if defaults.get("model").and_then(Value::as_str).is_none() {
        return Err("This server did not return a hey model configuration.".into());
    }
    Ok(defaults)
}

async fn activate_remote(state: &Workspace, remote: Remote, defaults: Value) -> Value {
    let url = remote.root.to_string();
    *state.remote.lock().await = Some(remote);
    state.streams.lock().await.clear();
    serde_json::json!({"url": url, "defaults": defaults})
}

#[tauri::command]
async fn connect(
    state: State<'_, Workspace>,
    url: String,
    token: String,
    headers: HashMap<String, String>,
) -> Reply<Value> {
    install_credentials(
        &state,
        Credentials {
            url,
            headers,
            auth: Auth::Token { token },
        },
        true,
    )
    .await
}

async fn install_credentials(
    state: &Workspace,
    credentials: Credentials,
    remember: bool,
) -> Reply<Value> {
    let token = match &credentials.auth {
        Auth::Token { token } => Some(token.as_str()),
        Auth::Workos { .. } => None,
    };
    let mut remote = Remote::new(&credentials.url, token, credentials.headers.clone())?;
    if let Auth::Workos { workos } = &credentials.auth {
        workos::validate(&remote.root, &workos.client_id)?;
        remote.workos = Some(Arc::new(workos::Session::from_saved(credentials.clone())?));
    }
    let defaults = verify_remote(&remote).await?;
    if remember {
        tauri::async_runtime::spawn_blocking(move || credentials::save(credentials))
            .await
            .map_err(error)??;
    }
    Ok(activate_remote(state, remote, defaults).await)
}

async fn discover_workos(remote: &Remote) -> Reply<String> {
    if remote.root.scheme() != "https" {
        return Err("WorkOS sign-in requires an HTTPS server URL.".into());
    }
    let url = api_url(&remote.root, "/v1/auth/workos")?;
    let mut res = remote
        .http
        .get(url)
        .timeout(Duration::from_secs(10))
        .send()
        .await
        .map_err(|e| error(e.without_url()))?;
    if res.status() == reqwest::StatusCode::NOT_FOUND {
        return Err("This server does not offer WorkOS sign-in.".into());
    }
    if res.status() != reqwest::StatusCode::OK {
        return Err(format!(
            "WorkOS discovery failed ({}). Check the server and proxy settings.",
            res.status()
        ));
    }
    #[derive(Deserialize)]
    struct Discovery {
        client_id: String,
    }
    let mut body = Vec::new();
    while let Some(chunk) = res.chunk().await.map_err(|e| error(e.without_url()))? {
        if chunk.len() > 4096 - body.len() {
            return Err("Invalid WorkOS discovery response from the server.".into());
        }
        body.extend_from_slice(&chunk);
    }
    let discovery: Discovery = serde_json::from_slice(&body)
        .map_err(|_| "Invalid WorkOS discovery response from the server.")?;
    workos::validate(&remote.root, &discovery.client_id)?;
    Ok(discovery.client_id)
}

#[tauri::command]
async fn connect_workos(
    state: State<'_, Workspace>,
    url: String,
    headers: HashMap<String, String>,
    on_prompt: Channel<workos::Prompt>,
) -> Reply<Value> {
    sign_in_workos(&state, url, headers, on_prompt).await
}

async fn sign_in_workos(
    state: &Workspace,
    url: String,
    headers: HashMap<String, String>,
    on_prompt: Channel<workos::Prompt>,
) -> Reply<Value> {
    run_workos_login(
        state,
        async {
            let mut remote = Remote::new(&url, None, headers.clone())?;
            let client_id = discover_workos(&remote).await?;
            let session = Arc::new(
                workos::Session::login(remote.root.clone(), client_id, headers, |prompt| {
                    on_prompt
                        .send(prompt)
                        .map_err(|_| "Could not display the WorkOS sign-in code.".into())
                })
                .await?,
            );
            remote.workos = Some(Arc::clone(&session));
            let defaults = verify_remote(&remote).await?;
            Ok((remote, defaults, session))
        },
        async |(remote, defaults, session)| {
            session.remember().await?;
            Ok(activate_remote(state, remote, defaults).await)
        },
    )
    .await
}

async fn run_workos_login<T, R>(
    state: &Workspace,
    prepare: impl std::future::Future<Output = Reply<T>>,
    save_and_activate: impl AsyncFnOnce(T) -> Reply<R>,
) -> Reply<R> {
    let (send, mut cancel) = watch::channel(false);
    {
        let mut active = state.workos_login.lock().await;
        if active.is_some() {
            return Err("A WorkOS sign-in is already in progress.".into());
        }
        *active = Some(WorkosLogin::Cancellable(send));
    }
    let result = async {
        let prepared = tokio::select! {
            biased;
            _ = cancel.changed() => Err(WORKOS_CANCELLED.into()),
            result = prepare => result,
        }?;
        {
            let mut active = state.workos_login.lock().await;
            if *cancel.borrow() {
                return Err(WORKOS_CANCELLED.into());
            }
            // Linearize cancel vs. save before the blocking keychain write.
            // Once saving starts, finish saving and installing together.
            *active = Some(WorkosLogin::Saving);
        }
        save_and_activate(prepared).await
    }
    .await;
    *state.workos_login.lock().await = None;
    result
}

async fn request_workos_cancel(state: &Workspace) -> Reply<()> {
    match &*state.workos_login.lock().await {
        Some(WorkosLogin::Cancellable(active)) => {
            let _ = active.send(true);
            Ok(())
        }
        Some(WorkosLogin::Saving) => {
            Err("WorkOS sign-in is finishing; it is too late to cancel.".into())
        }
        None => Ok(()),
    }
}

#[tauri::command]
async fn cancel_workos(state: State<'_, Workspace>) -> Reply<()> {
    request_workos_cancel(&state).await
}

#[derive(Deserialize)]
struct Config {
    remote: Option<String>,
    #[serde(default)]
    remotes: HashMap<String, Profile>,
}

#[derive(Deserialize)]
struct Profile {
    url: String,
    token: Option<String>,
    token_file: Option<String>,
    #[serde(default)]
    workos: bool,
    workos_client_id: Option<String>,
    #[serde(default)]
    headers: HashMap<String, String>,
}

fn expand(value: &str) -> Reply<String> {
    let mut rest = value;
    let mut expanded = String::new();
    while let Some((text, after)) = rest.split_once("${") {
        let (key, tail) = after
            .split_once('}')
            .ok_or("Unclosed environment variable reference in hey.toml")?;
        expanded.push_str(text);
        expanded.push_str(&std::env::var(key).map_err(|_| format!("{key} is not available in this app's environment. Supply the proxy credentials in Connection settings or launch Hey from your shell."))?);
        rest = tail;
    }
    expanded.push_str(rest);
    Ok(expanded)
}

enum CliConnection {
    Token(Credentials),
    Workos {
        url: String,
        headers: HashMap<String, String>,
    },
}

fn profile(config_dir: PathBuf, home: PathBuf, explicit: bool) -> Reply<CliConnection> {
    let path = config_dir.join("hey").join("hey.toml");
    let cfg: Config = toml::from_str(
        &std::fs::read_to_string(path).map_err(|_| "Couldn't read your hey CLI configuration.")?,
    )
    .map_err(|_| "Couldn't parse your hey CLI configuration.")?;
    let selected = cfg.remote.as_deref().unwrap_or("fermi");
    let profile = cfg
        .remotes
        .get(selected)
        .ok_or("No active remote in your hey CLI configuration.")?;
    let headers = || {
        profile
            .headers
            .iter()
            .map(|(key, value)| Ok((key.clone(), expand(value)?)))
            .collect::<Reply<HashMap<_, _>>>()
    };
    if profile.workos || profile.workos_client_id.is_some() {
        if !explicit {
            return Err("Use Connection settings to sign in to a WorkOS CLI remote.".into());
        }
        if profile.token.is_some() || profile.token_file.is_some() {
            return Err(
                "The CLI profile cannot combine WorkOS sign-in with a token or token file.".into(),
            );
        }
        return Ok(CliConnection::Workos {
            url: profile.url.clone(),
            headers: headers()?,
        });
    }
    let token = if let Some(token) = &profile.token {
        expand(token)?
    } else if let Some(location) = &profile.token_file {
        let location = expand(location)?;
        let path = location
            .strip_prefix("~/")
            .or_else(|| location.strip_prefix("~\\"))
            .map_or_else(|| PathBuf::from(&location), |sub| home.join(sub));
        let path = if path.is_absolute() {
            path
        } else {
            config_dir.join("hey").join(path)
        };
        std::fs::read_to_string(path)
            .map_err(|_| "Couldn't read the token file specified in hey.toml.")?
    } else {
        return Err(
            "Your hey CLI profile doesn't specify a token or token file. Enter the token manually."
                .into(),
        );
    };
    Ok(CliConnection::Token(Credentials {
        url: profile.url.clone(),
        headers: headers()?,
        auth: Auth::Token { token },
    }))
}

async fn cli_profile(app: tauri::AppHandle, explicit: bool) -> Reply<CliConnection> {
    let dir = app.path().config_dir().map_err(error)?;
    let dir = std::env::var_os("XDG_CONFIG_HOME").map_or(dir, PathBuf::from);
    let home = app.path().home_dir().map_err(error)?;
    tauri::async_runtime::spawn_blocking(move || profile(dir, home, explicit))
        .await
        .map_err(error)?
}

#[tauri::command]
async fn connect_cli(app: tauri::AppHandle, state: State<'_, Workspace>) -> Reply<Value> {
    match cli_profile(app, false).await? {
        CliConnection::Token(credentials) => install_credentials(&state, credentials, false).await,
        CliConnection::Workos { .. } => {
            Err("Use Connection settings to sign in to a WorkOS CLI remote.".into())
        }
    }
}

#[tauri::command]
async fn import_cli(
    app: tauri::AppHandle,
    state: State<'_, Workspace>,
    on_prompt: Channel<workos::Prompt>,
) -> Reply<Value> {
    match cli_profile(app, true).await? {
        CliConnection::Token(credentials) => install_credentials(&state, credentials, true).await,
        CliConnection::Workos { url, headers } => {
            sign_in_workos(&state, url, headers, on_prompt).await
        }
    }
}

#[tauri::command]
async fn connect_saved(state: State<'_, Workspace>) -> Reply<Option<Value>> {
    let saved = tauri::async_runtime::spawn_blocking(credentials::load)
        .await
        .map_err(error)??;
    match saved {
        Some(saved) => install_credentials(&state, saved, false).await.map(Some),
        None => Ok(None),
    }
}

#[tauri::command]
async fn forget_saved_connection() -> Reply<()> {
    tauri::async_runtime::spawn_blocking(credentials::forget)
        .await
        .map_err(error)?
}

async fn remote(state: &Workspace) -> Reply<Remote> {
    state
        .remote
        .lock()
        .await
        .clone()
        .ok_or_else(|| "Connect to a hey server first.".into())
}

#[tauri::command]
async fn api_request(
    state: State<'_, Workspace>,
    method: String,
    path: String,
    body: Option<Value>,
    discard: bool,
) -> Reply<Value> {
    let method = match method.as_str() {
        "GET" => Method::GET,
        "POST" => Method::POST,
        "PUT" => Method::PUT,
        "DELETE" => Method::DELETE,
        _ => return Err("Unsupported hey API method.".into()),
    };
    let response = checked(remote(&state).await?.request(method, &path, body).await?).await?;
    if discard || response.status() == reqwest::StatusCode::NO_CONTENT {
        return Ok(Value::Null);
    }
    let mut value = response.json().await.map_err(error)?;
    if path.ends_with("/edit-latest") {
        normalize_run(&mut value);
    }
    Ok(value)
}

// Random u64 run IDs cannot round trip through JavaScript numbers.
fn normalize_run(value: &mut Value) {
    if let Some(fields) = value.as_object_mut() {
        for (name, value) in fields {
            if name == "run" {
                if let Some(run) = value.as_u64() {
                    *value = Value::String(run.to_string());
                }
            } else if value.is_object() {
                normalize_run(value);
            }
        }
    }
}

fn send_line(out: &Channel<Value>, line: &[u8]) -> Reply<()> {
    let mut value = serde_json::from_slice(line).map_err(error)?;
    normalize_run(&mut value);
    out.send(value).map_err(error)
}

async fn read_lines(response: Response, out: Channel<Value>, first_only: bool) -> Reply<()> {
    const MAX_LINE: usize = 64 * 1024 * 1024;
    let mut chunks = response.bytes_stream();
    let mut line = Vec::new();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(error)?;
        for part in chunk.split_inclusive(|&byte| byte == b'\n') {
            if part.len() + line.len() > MAX_LINE {
                return Err("The server sent an oversized event.".into());
            }
            line.extend_from_slice(part);
            if part.ends_with(b"\n") {
                if line.iter().any(|b| !b.is_ascii_whitespace()) {
                    send_line(&out, &line)?;
                    if first_only {
                        return Ok(());
                    }
                }
                line.clear();
            }
        }
    }
    if line.iter().any(|b| !b.is_ascii_whitespace()) {
        send_line(&out, &line)?;
    }
    Ok(())
}

#[tauri::command]
async fn api_stream(
    state: State<'_, Workspace>,
    id: String,
    path: String,
    on_event: Channel<Value>,
    first_only: bool,
) -> Reply<()> {
    let remote = remote(&state).await?;
    let (send, mut cancel) = oneshot::channel();
    state.streams.lock().await.insert(id.clone(), send);
    // Finish any token refresh before honoring stream cancellation: WorkOS
    // may already have rotated the credential when cancellation arrives.
    let result = match remote.request(Method::GET, &path, None).await {
        Ok(req) => tokio::select! {
            biased;
            _ = &mut cancel => Ok(()),
            result = async { read_lines(checked(req).await?, on_event, first_only).await } => result,
        },
        Err(err) => Err(err),
    };
    state.streams.lock().await.remove(&id);
    result
}

#[tauri::command]
async fn cancel_stream(state: State<'_, Workspace>, id: String) -> Reply<()> {
    state.streams.lock().await.remove(&id);
    Ok(())
}

#[tauri::command]
fn open_link(app: tauri::AppHandle, url: String) -> Reply<()> {
    let url = Url::parse(&url).map_err(error)?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("Only ordinary web links can be opened.".into());
    }
    app.opener()
        .open_url(url.as_str(), None::<&str>)
        .map_err(error)
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum DesktopNotification {
    Action,
    Completion,
}

// Keep notification content out of the webview's control. No plugin IPC permissions
// are needed: the typed command only exposes these two fixed messages.
#[tauri::command]
async fn show_desktop_notification(
    window: tauri::WebviewWindow,
    kind: DesktopNotification,
) -> Reply<()> {
    if window.label() != "main" || window.is_focused().map_err(error)? {
        return Ok(());
    }
    let body = match kind {
        DesktopNotification::Action => "A conversation needs your attention.",
        DesktopNotification::Completion => "A conversation run ended.",
    };
    window
        .app_handle()
        .notification()
        .builder()
        .title("Hey")
        .body(body)
        .show()
        .map_err(error)
}

pub fn run() {
    let builder = tauri::Builder::default()
        .manage(Workspace::default())
        .manage(window_actions::ShortcutListener::default());
    #[cfg(target_os = "macos")]
    let builder = builder
        .menu(window_actions::menu)
        .on_menu_event(window_actions::menu_event);
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_notification::init())
        .setup(|app| {
            #[cfg(target_os = "macos")]
            if let Some(window) = app.get_webview_window("main") {
                chrome::apply(&window)?;
            }
            #[cfg(not(target_os = "macos"))]
            let _ = app;
            Ok(())
        })
        .on_window_event(|window, event| {
            window_actions::on_window_event(window, event);
            #[cfg(target_os = "macos")]
            if window.label() == "main"
                && matches!(
                    event,
                    tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Focused(true)
                )
                && let Some(main) = window.app_handle().get_webview_window("main")
            {
                let _ = chrome::realign(&main);
            }
            #[cfg(not(target_os = "macos"))]
            let _ = (window, event);
        })
        .invoke_handler(tauri::generate_handler![
            connect,
            connect_workos,
            cancel_workos,
            connect_cli,
            import_cli,
            connect_saved,
            forget_saved_connection,
            api_request,
            api_stream,
            cancel_stream,
            open_link,
            show_desktop_notification,
            window_actions::desktop_shortcuts_ready,
            window_actions::desktop_menu_state,
            window_actions::desktop_window_action
        ])
        .build(tauri::generate_context!())
        .expect("could not start Hey desktop")
        .run(window_actions::on_run_event);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn cancelling_during_host_verification_does_not_save_or_activate() {
        let state = Workspace::default();
        let (verifying, started) = oneshot::channel();
        let sign_in = run_workos_login(
            &state,
            async {
                verifying.send(()).unwrap();
                std::future::pending::<Reply<()>>().await
            },
            async |()| -> Reply<()> { panic!("cancelled sign-in committed") },
        );
        let cancel = async {
            started.await.unwrap();
            request_workos_cancel(&state).await.unwrap();
        };
        let (result, ()) = tokio::join!(sign_in, cancel);
        assert_eq!(result.unwrap_err(), WORKOS_CANCELLED);
        assert!(state.workos_login.lock().await.is_none());
    }

    #[tokio::test]
    async fn cancel_reports_too_late_once_save_starts_and_prevents_overlapping_login() {
        let state = Workspace::default();
        let (saving, started) = oneshot::channel();
        let (finish, release) = oneshot::channel();
        let sign_in = run_workos_login(&state, async { Ok(()) }, async |()| {
            saving.send(()).unwrap();
            release.await.unwrap();
            Ok("activated")
        });
        let cancel = async {
            started.await.unwrap();
            assert!(
                request_workos_cancel(&state)
                    .await
                    .unwrap_err()
                    .contains("too late")
            );
            let next = run_workos_login(&state, async { Ok(()) }, async |()| Ok(())).await;
            assert!(next.unwrap_err().contains("already in progress"));
            finish.send(()).unwrap();
        };
        let (result, ()) = tokio::join!(sign_in, cancel);
        assert_eq!(result.unwrap(), "activated");
        assert!(state.workos_login.lock().await.is_none());
    }

    #[test]
    fn requests_never_escape_the_selected_origin_or_api() {
        let root = origin("https://hey.example").unwrap();
        assert!(api_url(&root, "/v1/threads/a?history_limit=40").is_ok());
        for path in [
            "//evil.example/v1/defaults",
            "/v1/../admin",
            "/v1/%2e%2e/admin",
            "/v1/foo#bar",
        ] {
            assert!(api_url(&root, path).is_err(), "{path}");
        }
        assert!(origin("http://localhost:7700").is_ok());
        assert!(origin("http://hey.example").is_err());
        assert!(origin("https://user@hey.example").is_err());
    }
}
