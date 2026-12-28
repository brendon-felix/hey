/* -------------------------------------------------------------------------- */
/*                                 server.rs                                  */
/* -------------------------------------------------------------------------- */

//! `hey --serve`: the host's operations over HTTP. Streams are
//! newline-delimited JSON, so a run can be followed with `curl -N`. A blank
//! line keeps a quiet stream open.

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use futures::{Stream, StreamExt, stream};
use serde::{Deserialize, Serialize};

use crate::host::{HEARTBEAT, Host, ThreadError};
use crate::protocol::{
    AgentId, ApprovalId, Ask, CallId, CallResult, Decision, EditLatest, Event, FollowerId,
    LatestEdit, MACHINE_HEADER, PROTOCOL_HEADER, PROTOCOL_VERSION, Presence, Revision, RunId,
    RunRequest, speaks_protocol,
};
use crate::sessions::SessionId;
use crate::steer::Steer;
use crate::{config, token};

pub async fn serve(host: Arc<Host>, config: &config::Server) -> Result<()> {
    let token: Arc<str> = token::host(&config.token)?.into();
    let workos = match &config.workos {
        Some(policy) => {
            anyhow::ensure!(
                config.listen.ip().is_loopback(),
                "WorkOS host auth requires a loopback listener behind HTTPS"
            );
            let policy = policy.clone();
            let ready = Arc::new(tokio::sync::OnceCell::new());
            let slot = Arc::downgrade(&ready);
            tokio::spawn(async move {
                while slot.strong_count() > 0 {
                    match crate::workos_auth::Verifier::new(&policy).await {
                        Ok(verifier) => {
                            if let Some(ready) = slot.upgrade() {
                                let _ = ready.set(verifier);
                            }
                            break;
                        }
                        Err(error) => {
                            tracing::warn!(%error, "WorkOS host authentication unavailable; retrying");
                            tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                        }
                    }
                }
            });
            Some(ready)
        }
        None => None,
    };
    let auth = Arc::new(HostAuth { token, workos });
    let app = remote_routes(routes(), auth, config.workos.as_ref()).with_state(host);
    let listener = tokio::net::TcpListener::bind(config.listen)
        .await
        .with_context(|| format!("cannot listen on {}", config.listen))?;
    println!("hey is hosting on http://{}", listener.local_addr()?);
    if let Some(runners) = crate::machine_runner::routes() {
        let sidecar = tokio::net::TcpListener::bind("127.0.0.1:7701")
            .await
            .context("cannot listen for machine runners on 127.0.0.1:7701")?;
        tokio::select! {
            result = axum::serve(listener, app) => result.context("the server stopped"),
            result = axum::serve(sidecar, runners) => result.context("the runner listener stopped"),
        }
    } else {
        axum::serve(listener, app)
            .await
            .context("the server stopped")
    }
}

#[cfg(any(unix, windows))]
pub async fn local<L: axum::serve::Listener>(
    listener: L,
    host: Arc<Host>,
    profile: Option<String>,
    stop: Arc<tokio::sync::Notify>,
) -> Result<()>
where
    L::Addr: std::fmt::Debug,
{
    // The local transport is accessible only to the owner's account.
    let app = routes()
        .route("/v1/local", get(move || async move { Json(profile) }))
        .route("/v1/local/project", post(local_project))
        .route(
            "/v1/local/stop",
            post(move || async move {
                stop.notify_one();
                StatusCode::NO_CONTENT
            }),
        )
        .layer(middleware::from_fn(protocol))
        .with_state(host);
    axum::serve(listener, app)
        .await
        .context("the local worker stopped")
}

#[cfg(any(unix, windows))]
async fn local_project(
    State(host): State<Arc<Host>>,
    Json(dir): Json<std::path::PathBuf>,
) -> Json<Option<String>> {
    Json(
        tokio::task::spawn_blocking(move || host.local_project(&dir))
            .await
            .ok()
            .flatten(),
    )
}

fn remote_routes<S: Clone + Send + Sync + 'static>(
    protected: Router<S>,
    auth: Arc<HostAuth>,
    workos_policy: Option<&crate::workos_auth::Policy>,
) -> Router<S> {
    let workos_client_id = workos_policy.map(|policy| policy.client_id.clone());
    // Add discovery after guarding the existing routes: clients need the public
    // ID before they can authenticate, even while the verifier is starting up.
    protected
        .layer(middleware::from_fn_with_state(auth, authorize))
        .route(
            "/v1/auth/workos",
            get(move || async move {
                let result = match workos_client_id {
                    Some(client_id) => Json(WorkosDiscovery { client_id }).into_response(),
                    None => StatusCode::NOT_FOUND.into_response(),
                };
                ([(header::CACHE_CONTROL, "no-store")], result)
            }),
        )
}

#[derive(Serialize)]
struct WorkosDiscovery {
    client_id: String,
}

fn routes() -> Router<Arc<Host>> {
    Router::new()
        .route("/v1/defaults", get(defaults))
        .route("/v1/models", get(models))
        .route("/v1/model", get(model))
        .route("/v1/threads", get(threads))
        .route("/v1/activity", get(activity))
        .route("/v1/presence", put(present))
        .route("/v1/shared", get(shared))
        .route("/v1/sync/{name}", get(sync_manifest))
        .route(
            "/v1/sync/{name}/file",
            put(sync_put)
                .delete(sync_remove)
                .layer(axum::extract::DefaultBodyLimit::max(
                    crate::sync::MAX_FILE as usize + 1024,
                )),
        )
        .route("/v1/skills", get(skills))
        .route("/v1/agents", get(agents))
        .route("/v1/prompts", get(prompts))
        .route("/v1/mcp/login", post(begin_mcp_login))
        .route("/v1/mcp/login/complete", post(complete_mcp_login))
        .route("/v1/threads/{id}", get(open).delete(delete))
        .route("/v1/threads/{id}/tasks", get(tasks))
        .route("/v1/threads/{id}/run", post(start).delete(stop))
        .route("/v1/threads/{id}/run/paused", put(pause))
        .route("/v1/threads/{id}/runs/{run}", get(follow))
        .route("/v1/threads/{id}/steer", post(steer).delete(unsteer))
        .route(
            "/v1/threads/{id}/outbox",
            get(get_outbox).post(queue_message),
        )
        .route("/v1/threads/{id}/outbox/pause", put(pause_outbox))
        .route(
            "/v1/threads/{id}/outbox/{item}",
            axum::routing::delete(withdraw_outbox),
        )
        .route("/v1/push", post(push_alert))
        .route(
            "/v1/push/devices",
            put(register_device).delete(unregister_device),
        )
        .route("/v1/drain", get(drain_status).put(set_drain))
        .route("/v1/threads/{id}/goal", put(set_goal))
        .route("/v1/threads/{id}/compact", post(compact))
        .route("/v1/threads/{id}/undo", post(undo))
        .route("/v1/threads/{id}/viewed", post(viewed))
        .route("/v1/threads/{id}/archived", put(archive))
        .route("/v1/threads/{id}/title", put(thread_title))
        .route("/v1/threads/{id}/pinned", put(thread_pinned))
        .route("/v1/threads/{id}/project", put(thread_project))
        .route("/v1/threads/{id}/fork", post(fork))
        .route("/v1/threads/{id}/fork-at", post(fork_at))
        .route("/v1/threads/{id}/rewind", post(rewind))
        .route("/v1/threads/{id}/edit-latest", post(edit_latest))
        .route("/v1/threads/{id}/plan", put(plan))
        .route("/v1/threads/{id}/approvals/{approval}", post(answer))
        .route(
            "/v1/threads/{id}/runs/{run}/approvals/{approval}",
            post(answer_run),
        )
        .route("/v1/threads/{id}/calls/{call}", post(finish))
        .route("/v1/threads/{id}/calls/{call}/claim", post(claim))
        .route("/v1/threads/{id}/calls/{call}/events", post(call_event))
        .route("/v1/threads/{id}/calls/{call}/asks", post(call_ask))
        .route("/v1/threads/{id}/tools", get(tools))
        .route("/v1/threads/{id}/agents", get(subagents))
        .route("/v1/threads/{id}/agents/{agent}", get(subagent))
        .route(
            "/v1/memories",
            get(memories).post(remember).put(revise).delete(forget),
        )
        .route("/v1/projects", get(projects))
        .route(
            "/v1/projects/{name}/git",
            get(project_git_tips).post(project_git_upload).layer(
                axum::extract::DefaultBodyLimit::max(crate::project_sync::MAX_BUNDLE),
            ),
        )
        .route("/v1/projects/{name}/git/task", get(project_git_download))
        .route(
            "/v1/projects/{name}",
            put(change_project).delete(remove_project),
        )
}

struct HostAuth {
    token: Arc<str>,
    workos: Option<Arc<tokio::sync::OnceCell<crate::workos_auth::Verifier>>>,
}

async fn authorize(State(auth): State<Arc<HostAuth>>, request: Request, next: Next) -> Response {
    let presented = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    match presented {
        Some(presented) if same(presented.as_bytes(), auth.token.as_bytes()) => {
            protocol(request, next).await
        }
        Some(presented)
            if let Some(workos) = auth.workos.as_ref().and_then(|ready| ready.get())
                && workos.permits(presented).await =>
        {
            protocol(request, next).await
        }
        _ => (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            "a valid token is required",
        )
            .into_response(),
    }
}

async fn protocol(request: Request, next: Next) -> Response {
    let announced = request
        .headers()
        .get(PROTOCOL_HEADER)
        .map(|value| value.to_str().unwrap_or(""));
    if !speaks_protocol(announced) {
        return (
            StatusCode::UPGRADE_REQUIRED,
            [(PROTOCOL_HEADER, PROTOCOL_VERSION.to_string())],
            format!(
                "this host speaks hey protocol {PROTOCOL_VERSION}, hey {} \
                 announced {}: update the older of the two",
                env!("CARGO_PKG_VERSION"),
                announced.unwrap_or("none"),
            ),
        )
            .into_response();
    }
    let mut response = next.run(request).await;
    response
        .headers_mut()
        .insert(PROTOCOL_HEADER, PROTOCOL_VERSION.into());
    response
}

/// Compares in time independent of where the inputs differ, so the token
/// cannot be guessed a byte at a time.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |diff, (x, y)| diff | (x ^ y)) == 0
}

type Reply<T> = Result<T, Failure>;

struct Failure(StatusCode, String);

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        match self.0.is_server_error() {
            true => tracing::error!(status = %self.0, error = %self.1, "request failed"),
            false => tracing::debug!(status = %self.0, error = %self.1, "request refused"),
        }
        (self.0, self.1).into_response()
    }
}

impl From<anyhow::Error> for Failure {
    fn from(error: anyhow::Error) -> Self {
        Self(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}"))
    }
}

async fn begin_mcp_login(
    State(host): State<Arc<Host>>,
    Json(request): Json<crate::mcp::oauth::Begin>,
) -> impl IntoResponse {
    let reply = host
        .begin_mcp_login(request)
        .await
        .map(Json)
        .map_err(mcp_login_error);
    ([(header::CACHE_CONTROL, "no-store")], reply)
}

async fn complete_mcp_login(
    State(host): State<Arc<Host>>,
    Json(request): Json<crate::mcp::oauth::Complete>,
) -> Reply<Json<Option<String>>> {
    host.complete_mcp_login(request)
        .await
        .map(Json)
        .map_err(mcp_login_error)
}

fn mcp_login_error(error: anyhow::Error) -> Failure {
    Failure(StatusCode::BAD_REQUEST, format!("{error:#}"))
}

fn fcm(host: &Host) -> Reply<crate::push::Fcm> {
    host.fcm().ok_or_else(|| {
        Failure(
            StatusCode::NOT_FOUND,
            "phone push is not configured (`notifications.fcm_key_file`)".into(),
        )
    })
}

async fn push_alert(
    State(host): State<Arc<Host>>,
    Json(alert): Json<crate::push::Alert>,
) -> Reply<StatusCode> {
    fcm(&host)?
        .alert(&alert)
        .await
        .map_err(|error| Failure(StatusCode::BAD_GATEWAY, error.message().to_owned()))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn register_device(
    State(host): State<Arc<Host>>,
    Json(device): Json<crate::push::Device>,
) -> Reply<StatusCode> {
    fcm(&host)?.register(&device.id).map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn unregister_device(
    State(host): State<Arc<Host>>,
    Json(device): Json<crate::push::Device>,
) -> Reply<StatusCode> {
    fcm(&host)?.unregister(&device.id).map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn defaults(State(host): State<Arc<Host>>) -> impl IntoResponse {
    Json(host.defaults())
}

async fn models(State(host): State<Arc<Host>>) -> impl IntoResponse {
    Json(host.models().await)
}

#[derive(Deserialize)]
struct ModelQuery {
    reference: String,
}

async fn model(
    State(host): State<Arc<Host>>,
    Query(query): Query<ModelQuery>,
) -> Reply<impl IntoResponse> {
    let info = host
        .model(&query.reference)
        .map_err(|error| Failure(StatusCode::BAD_REQUEST, format!("{error:#}")))?;
    Ok(Json(info))
}

async fn threads(State(host): State<Arc<Host>>) -> Reply<impl IntoResponse> {
    Ok(Json(host.threads()?))
}

/// What every thread is doing, a line each time that changes, and every
/// `HEARTBEAT` regardless.
async fn activity(State(host): State<Arc<Host>>, headers: HeaderMap) -> Response {
    ndjson_response(ndjson(host.attend(machine(&headers))))
}

/// Whether a client has the user's focus, which holds for 30 seconds.
async fn present(
    State(host): State<Arc<Host>>,
    Json(presence): Json<Presence>,
) -> Reply<StatusCode> {
    if !(1..=64).contains(&presence.client.len()) {
        return Err(Failure(
            StatusCode::BAD_REQUEST,
            "`client` must have 1 to 64 characters".into(),
        ));
    }
    host.present(presence)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn shared(State(host): State<Arc<Host>>) -> impl IntoResponse {
    Json(host.shared())
}

/// The machine a sync request is from, which its copies are kept under.
fn syncing(headers: &HeaderMap) -> Reply<String> {
    machine(headers).ok_or_else(|| {
        Failure(
            StatusCode::BAD_REQUEST,
            format!("`{MACHINE_HEADER}` is required to sync"),
        )
    })
}

fn refused(error: anyhow::Error) -> Failure {
    Failure(StatusCode::BAD_REQUEST, format!("{error:#}"))
}

async fn sync_manifest(
    State(host): State<Arc<Host>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Reply<impl IntoResponse> {
    let machine = syncing(&headers)?;
    let store = host.sync().clone();
    let manifest = tokio::task::spawn_blocking(move || store.manifest(&machine, &name))
        .await
        .map_err(anyhow::Error::from)?
        .map_err(refused)?;
    Ok(Json(manifest))
}

#[derive(Deserialize)]
struct SyncPath {
    path: String,
}

async fn sync_put(
    State(host): State<Arc<Host>>,
    Path(name): Path<String>,
    Query(SyncPath { path }): Query<SyncPath>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Reply<StatusCode> {
    let machine = syncing(&headers)?;
    host.sync()
        .put(&machine, &name, &path, &body)
        .await
        .map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn sync_remove(
    State(host): State<Arc<Host>>,
    Path(name): Path<String>,
    Query(SyncPath { path }): Query<SyncPath>,
    headers: HeaderMap,
) -> Reply<StatusCode> {
    let machine = syncing(&headers)?;
    host.sync()
        .remove(&machine, &name, &path)
        .await
        .map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn skills(State(host): State<Arc<Host>>) -> impl IntoResponse {
    Json(host.skills())
}

async fn agents(State(host): State<Arc<Host>>) -> impl IntoResponse {
    Json(host.agents())
}

async fn prompts(State(host): State<Arc<Host>>) -> impl IntoResponse {
    Json(host.prompts())
}

/// The machine a client that runs tool calls for the host names.
fn machine(headers: &HeaderMap) -> Option<String> {
    let name = headers.get(MACHINE_HEADER)?.to_str().ok()?;
    Some(name.to_owned()).filter(|name| !name.is_empty())
}

#[derive(Default, Deserialize)]
struct HistoryQuery {
    history_limit: Option<usize>,
    history_before: Option<usize>,
}

impl HistoryQuery {
    fn range(&self, len: usize) -> Reply<Option<std::ops::Range<usize>>> {
        let Some(limit) = self.history_limit else {
            return if self.history_before.is_none() {
                Ok(None)
            } else {
                Err(Failure(
                    StatusCode::BAD_REQUEST,
                    "history_before needs history_limit".into(),
                ))
            };
        };
        let end = self.history_before.unwrap_or(len);
        if end > len || limit == 0 {
            return Err(Failure(
                StatusCode::BAD_REQUEST,
                "invalid history range".into(),
            ));
        }
        Ok(Some(end.saturating_sub(limit.min(100))..end))
    }
}

#[cfg(test)]
mod history_tests {
    use super::*;

    #[test]
    fn history_ranges_are_bounded_and_do_not_change_unpaged_clients() {
        let range = |limit, before| {
            HistoryQuery {
                history_limit: limit,
                history_before: before,
            }
            .range(130)
        };
        assert_eq!(range(None, None).ok(), Some(None));
        assert_eq!(range(Some(40), None).ok(), Some(Some(90..130)));
        assert_eq!(range(Some(40), Some(90)).ok(), Some(Some(50..90)));
        assert_eq!(range(Some(40), Some(10)).ok(), Some(Some(0..10)));
        assert_eq!(range(Some(999), None).ok(), Some(Some(30..130)));
        assert!(range(Some(0), None).is_err());
        assert!(range(Some(40), Some(131)).is_err());
        assert!(range(None, Some(40)).is_err());
    }
}

#[derive(Serialize)]
struct HistorySnapshot {
    #[serde(flatten)]
    snapshot: crate::protocol::Snapshot,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_start: Option<usize>,
}

/// The thread's snapshot on the first line, then its live events. A page
/// before a cursor is a history-only read and does not join the run.
async fn open(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Query(query): Query<HistoryQuery>,
    headers: HeaderMap,
) -> Reply<Response> {
    let older = query.history_before.is_some();
    let opened = if older {
        host.open_history(&id)?
    } else {
        host.open(&id, machine(&headers))?
    };
    let mut snapshot = opened.snapshot;
    let range = query.range(snapshot.messages.len())?;
    let history_start = range.as_ref().map(|range| range.start);
    if let Some(range) = range {
        snapshot.messages.truncate(range.end);
        snapshot.messages.drain(..range.start);
    }
    let snapshot = stream::once(async move {
        HistorySnapshot {
            snapshot,
            history_start,
        }
    });
    let lines = ndjson(snapshot).chain(ndjson(
        opened.events.unwrap_or_else(|| stream::empty().boxed()),
    ));
    Ok(ndjson_response(lines))
}

#[derive(Serialize)]
struct TaskList {
    tasks: Vec<crate::notes::Todo>,
}

async fn tasks(State(host): State<Arc<Host>>, Path(id): Path<SessionId>) -> Reply<Response> {
    let list = tokio::task::spawn_blocking(move || host.tasks(&id))
        .await
        .map_err(anyhow::Error::from)??;
    let result = match list {
        Some(tasks) => Json(TaskList { tasks }).into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], result).into_response())
}

#[derive(Deserialize)]
struct After {
    after: usize,
}

/// Run `run`'s events after its first `after`, for a client whose stream of
/// them broke; 404 once the run is gone.
async fn follow(
    State(host): State<Arc<Host>>,
    Path((id, run)): Path<(SessionId, u64)>,
    Query(After { after }): Query<After>,
    headers: HeaderMap,
) -> Reply<Response> {
    let events = host
        .follow(&id, RunId(run), after, machine(&headers))
        .ok_or_else(|| {
            Failure(
                StatusCode::NOT_FOUND,
                "the run is no longer on the host".into(),
            )
        })?;
    Ok(ndjson_response(ndjson(events)))
}

async fn start(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    headers: HeaderMap,
    Json(mut request): Json<RunRequest>,
) -> Reply<Response> {
    // Older v1 hosts ignore this optional header and still accept the run.
    if headers
        .get("x-hey-surface")
        .is_some_and(|value| value == "android")
    {
        request.surface = crate::protocol::Surface::Android;
    }
    let events = host
        .start(id, request, machine(&headers))
        .await
        .map_err(|error| match error {
            ThreadError::Busy => Failure(StatusCode::CONFLICT, error.to_string()),
            ThreadError::Other(_) => Failure(StatusCode::BAD_REQUEST, error.to_string()),
        })?;
    Ok(ndjson_response(ndjson(events)))
}

async fn stop(State(host): State<Arc<Host>>, Path(id): Path<SessionId>) -> StatusCode {
    match host.stop(&id) {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::NOT_FOUND,
    }
}

/// Pauses the answer in progress with `true`, or resumes it with `false`; 409
/// when there is none to, or it is so already.
async fn pause(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(paused): Json<bool>,
) -> StatusCode {
    match host.pause(&id, paused) {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::CONFLICT,
    }
}

/// Sets the thread's goal, or clears it with a JSON null.
async fn set_goal(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(goal): Json<Option<String>>,
) -> StatusCode {
    host.set_goal(&id, goal);
    StatusCode::NO_CONTENT
}

async fn get_outbox(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Query(shown): Query<crate::host::outbox::Shown>,
) -> Json<crate::host::outbox::View> {
    Json(host.outbox(&id, shown))
}

async fn queue_message(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    headers: HeaderMap,
    Json(mut entry): Json<crate::host::outbox::Submission>,
) -> Reply<StatusCode> {
    if headers
        .get("x-hey-surface")
        .is_some_and(|value| value == "android")
        && let crate::host::outbox::Payload::FollowUp { request } = &mut entry.payload
    {
        request.surface = crate::protocol::Surface::Android;
    }
    Ok(if host.queue_message(&id, entry).await? {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CONFLICT
    })
}

async fn withdraw_outbox(
    State(host): State<Arc<Host>>,
    Path((id, item)): Path<(SessionId, String)>,
) -> Reply<StatusCode> {
    Ok(if host.withdraw_outbox(&id, &item)? {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CONFLICT
    })
}

async fn pause_outbox(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(paused): Json<bool>,
) -> Reply<StatusCode> {
    host.pause_outbox(&id, paused)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn drain_status(State(host): State<Arc<Host>>) -> Json<serde_json::Value> {
    drain_state(&host, None)
}

async fn set_drain(
    State(host): State<Arc<Host>>,
    Json(draining): Json<bool>,
) -> Json<serde_json::Value> {
    drain_state(&host, Some(draining))
}

fn drain_state(host: &Host, set: Option<bool>) -> Json<serde_json::Value> {
    let (draining, active_runs) = host.drain_status(set);
    Json(serde_json::json!({"draining": draining, "active_runs": active_runs}))
}

/// 409 when the thread is not answering, or its answer is ending.
async fn steer(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(steer): Json<Steer>,
) -> StatusCode {
    match host.steer(&id, steer).await {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::CONFLICT,
    }
}

/// Takes back a steering message, the body being its prompt; 409 when the
/// model was already handed it.
async fn unsteer(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(prompt): Json<String>,
) -> StatusCode {
    match host.unsteer(&id, &prompt) {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::CONFLICT,
    }
}

/// Compacts the answer in progress, the body saying what to focus on; 409
/// when the thread is not answering, or its answer is ending. A thread that
/// is not answering compacts on a run of its own.
async fn compact(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(focus): Json<String>,
) -> StatusCode {
    match host.compact_running(&id, &focus) {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::CONFLICT,
    }
}

/// Puts back the files of the latest answer that changed any: what was
/// undone, or null when nothing was left; 409 while the thread answers.
async fn undo(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
) -> Reply<impl IntoResponse> {
    let undone = host.undo(&id).map_err(|error| match error {
        ThreadError::Busy => Failure(StatusCode::CONFLICT, error.to_string()),
        ThreadError::Other(_) => Failure(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    })?;
    Ok(Json(undone))
}

async fn viewed(State(host): State<Arc<Host>>, Path(id): Path<SessionId>) -> Reply<StatusCode> {
    host.viewed(&id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn archive(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(archived): Json<bool>,
) -> Reply<StatusCode> {
    host.archive(&id, archived)?;
    Ok(StatusCode::NO_CONTENT)
}

fn marked(found: bool) -> StatusCode {
    if found {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

async fn thread_title(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(title): Json<String>,
) -> Reply<StatusCode> {
    let title = title.trim();
    if title.is_empty() || title.chars().count() > 160 || title.chars().any(char::is_control) {
        return Ok(StatusCode::BAD_REQUEST);
    }
    Ok(marked(host.update_thread_mark(&id, |mark| {
        mark.title = Some(title.into())
    })?))
}

async fn thread_pinned(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(pinned): Json<bool>,
) -> Reply<StatusCode> {
    Ok(marked(
        host.update_thread_mark(&id, |mark| mark.pinned = pinned)?,
    ))
}

async fn thread_project(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(project): Json<Option<String>>,
) -> Reply<StatusCode> {
    if project
        .as_ref()
        .is_some_and(|name| !host.projects().contains_key(name))
    {
        return Ok(StatusCode::BAD_REQUEST);
    }
    Ok(marked(
        host.update_thread_mark(&id, |mark| mark.project = project)?,
    ))
}

/// Puts the thread in plan mode, or takes it out, as the body says.
async fn plan(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(on): Json<bool>,
) -> StatusCode {
    host.set_plan(&id, on);
    StatusCode::NO_CONTENT
}

async fn fork(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
) -> Reply<impl IntoResponse> {
    let copy = host
        .fork(&id, None)
        .map_err(|error| Failure(StatusCode::BAD_REQUEST, format!("{error:#}")))?;
    Ok(Json(copy))
}

/// A copy of the thread's first messages, as many as the body says.
async fn fork_at(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(keep): Json<usize>,
) -> Reply<impl IntoResponse> {
    let copy = host
        .fork(&id, Some(keep))
        .map_err(|error| Failure(StatusCode::BAD_REQUEST, format!("{error:#}")))?;
    Ok(Json(copy))
}

/// Takes the thread back to its first messages, as many as the body says.
async fn rewind(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(keep): Json<usize>,
) -> Reply<StatusCode> {
    host.rewind(&id, keep).map_err(|error| match error {
        ThreadError::Busy => Failure(StatusCode::CONFLICT, error.to_string()),
        ThreadError::Other(_) => Failure(StatusCode::BAD_REQUEST, error.to_string()),
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn edit_latest(
    State(host): State<Arc<Host>>,
    Path(id): Path<SessionId>,
    Json(request): Json<EditLatest>,
) -> Reply<Json<LatestEdit>> {
    host.edit_latest(&id, request)
        .await
        .map(Json)
        .map_err(|error| Failure(StatusCode::INTERNAL_SERVER_ERROR, format!("{error:#}")))
}

async fn delete(State(host): State<Arc<Host>>, Path(id): Path<SessionId>) -> Reply<StatusCode> {
    host.delete(&id).map_err(|error| match error {
        ThreadError::Busy => Failure(StatusCode::CONFLICT, error.to_string()),
        ThreadError::Other(_) => Failure(StatusCode::INTERNAL_SERVER_ERROR, error.to_string()),
    })?;
    Ok(StatusCode::NO_CONTENT)
}

async fn answer(
    State(host): State<Arc<Host>>,
    Path((id, approval)): Path<(SessionId, u64)>,
    Json(decision): Json<Decision>,
) -> StatusCode {
    match host.answer(&id, ApprovalId(approval), decision) {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::CONFLICT,
    }
}

async fn answer_run(
    State(host): State<Arc<Host>>,
    Path((id, run, approval)): Path<(SessionId, u64, u64)>,
    Json(decision): Json<Decision>,
) -> StatusCode {
    match host.answer_run(&id, RunId(run), ApprovalId(approval), decision) {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::CONFLICT,
    }
}

async fn tools(State(host): State<Arc<Host>>, Path(id): Path<SessionId>) -> impl IntoResponse {
    Json(host.tools(&id))
}

async fn subagents(State(host): State<Arc<Host>>, Path(id): Path<SessionId>) -> impl IntoResponse {
    Json(host.subagents(&id))
}

async fn subagent(
    State(host): State<Arc<Host>>,
    Path((id, agent)): Path<(SessionId, String)>,
) -> Reply<impl IntoResponse> {
    let snapshot = host
        .subagent(&id, &AgentId(agent))
        .ok_or_else(|| Failure(StatusCode::NOT_FOUND, "no such subagent".into()))?;
    Ok(Json(snapshot))
}

/// Takes up a call for the client's view of the run named in the body;
/// 409 when another took it, or it is no longer waited for.
async fn claim(
    State(host): State<Arc<Host>>,
    Path((id, call)): Path<(SessionId, u64)>,
    Json(follower): Json<FollowerId>,
) -> StatusCode {
    match host.claim(&id, CallId(call), follower) {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::CONFLICT,
    }
}

async fn call_event(
    State(host): State<Arc<Host>>,
    Path((id, call)): Path<(SessionId, u64)>,
    Json(event): Json<Event>,
) -> StatusCode {
    match host.call_event(&id, CallId(call), event) {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::NOT_FOUND,
    }
}

/// The decision, once a client makes it, as the only line of a stream that
/// is kept open meanwhile: a question can wait longer than a proxy lets a
/// silent response. `null` when the call is no longer waited for.
async fn call_ask(
    State(host): State<Arc<Host>>,
    Path((id, call)): Path<(SessionId, u64)>,
    Json(ask): Json<Ask>,
) -> Response {
    let decision = stream::once(async move { host.call_ask(&id, CallId(call), ask).await });
    ndjson_response(ndjson(decision))
}

async fn finish(
    State(host): State<Arc<Host>>,
    Path((id, call)): Path<(SessionId, u64)>,
    Json(result): Json<CallResult>,
) -> StatusCode {
    match host.finish(&id, CallId(call), result) {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::NOT_FOUND,
    }
}

async fn memories(State(host): State<Arc<Host>>) -> Reply<impl IntoResponse> {
    Ok(Json(host.memories()?))
}

async fn forget(State(host): State<Arc<Host>>, Json(memory): Json<String>) -> Reply<StatusCode> {
    Ok(match host.forget(&memory)? {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::NOT_FOUND,
    })
}

/// 409 when it is already saved.
async fn remember(State(host): State<Arc<Host>>, Json(memory): Json<String>) -> Reply<StatusCode> {
    Ok(match host.remember(&memory)? {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::CONFLICT,
    })
}

async fn revise(
    State(host): State<Arc<Host>>,
    Json(revision): Json<Revision>,
) -> Reply<StatusCode> {
    host.revise(&revision)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn project_git_tips(
    State(host): State<Arc<Host>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Reply<Json<crate::project_sync::Tips>> {
    let source = syncing(&headers)?;
    tokio::task::spawn_blocking(move || host.project_sync().tips(&name, &source))
        .await
        .map_err(anyhow::Error::from)?
        .map(Json)
        .map_err(refused)
}

async fn project_git_upload(
    State(host): State<Arc<Host>>,
    Path(name): Path<String>,
    headers: HeaderMap,
    bytes: axum::body::Bytes,
) -> Reply<StatusCode> {
    let source = syncing(&headers)?;
    tokio::task::spawn_blocking(move || host.project_sync().receive(&name, &source, &bytes))
        .await
        .map_err(anyhow::Error::from)?
        .map_err(refused)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct ProjectTask {
    topic: String,
    have: Option<String>,
}

async fn project_git_download(
    State(host): State<Arc<Host>>,
    Path(name): Path<String>,
    Query(task): Query<ProjectTask>,
    headers: HeaderMap,
) -> Reply<Response> {
    let source = syncing(&headers)?;
    let bytes = tokio::task::spawn_blocking(move || {
        host.project_sync()
            .send(&name, &source, &task.topic, task.have.as_deref())
    })
    .await
    .map_err(anyhow::Error::from)?
    .map_err(refused)?;
    Ok(match bytes {
        Some(bytes) => {
            ([(header::CONTENT_TYPE, "application/octet-stream")], bytes).into_response()
        }
        None => StatusCode::NO_CONTENT.into_response(),
    })
}

async fn projects(State(host): State<Arc<Host>>) -> impl IntoResponse {
    Json(host.projects())
}

async fn change_project(
    State(host): State<Arc<Host>>,
    Path(name): Path<String>,
    Json(change): Json<crate::projects::Change>,
) -> Reply<StatusCode> {
    Ok(match host.change_project(&name, &change)? {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::NOT_FOUND,
    })
}

async fn remove_project(
    State(host): State<Arc<Host>>,
    Path(name): Path<String>,
) -> Reply<StatusCode> {
    Ok(match host.remove_project(&name)? {
        true => StatusCode::NO_CONTENT,
        false => StatusCode::NOT_FOUND,
    })
}

fn ndjson<T: Serialize>(
    items: impl Stream<Item = T> + Send + 'static,
) -> impl Stream<Item = serde_json::Result<String>> + Send + 'static {
    items.map(|item| serde_json::to_string(&item).map(|line| line + "\n"))
}

fn ndjson_response(
    lines: impl Stream<Item = serde_json::Result<String>> + Send + 'static,
) -> Response {
    (
        [(header::CONTENT_TYPE, "application/x-ndjson")],
        Body::from_stream(kept_open(lines)),
    )
        .into_response()
}

/// `lines`, with a blank line whenever they pause for a `HEARTBEAT`: proxies
/// such as Cloudflare's close a response that is silent for 100 seconds, as
/// a run is during a long tool call.
fn kept_open(
    lines: impl Stream<Item = serde_json::Result<String>> + Send + 'static,
) -> impl Stream<Item = serde_json::Result<String>> + Send + 'static {
    stream::unfold(lines.boxed(), |mut lines| async move {
        let line = tokio::select! {
            line = lines.next() => line?,
            () = tokio::time::sleep(HEARTBEAT) => Ok("\n".to_owned()),
        };
        Some((line, lines))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn workos_discovery_is_public_without_opening_protected_routes() {
        let auth = Arc::new(HostAuth {
            token: "test-host-token".into(),
            // Discovery is available while verification keys are still loading.
            workos: Some(Arc::new(tokio::sync::OnceCell::new())),
        });
        let policy = crate::workos_auth::Policy {
            client_id: "client_Public123".into(),
            allowed_subjects: ["user_Private123".into()].into(),
        };
        let app = remote_routes(
            Router::new().route("/v1/defaults", get(|| async { StatusCode::NO_CONTENT })),
            auth,
            Some(&policy),
        );
        let (base, _server) = serve_test(app).await;
        let client = reqwest::Client::new();

        let discovery = client
            .get(format!("{base}/v1/auth/workos"))
            .send()
            .await
            .unwrap();
        assert_eq!(discovery.status(), StatusCode::OK);
        assert_eq!(discovery.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(
            discovery.headers()[header::CONTENT_TYPE],
            "application/json"
        );
        assert_eq!(
            discovery.json::<serde_json::Value>().await.unwrap(),
            serde_json::json!({"client_id": "client_Public123"}),
        );

        let protected = client.get(format!("{base}/v1/defaults"));
        let unauthenticated = protected
            .try_clone()
            .unwrap()
            .header(PROTOCOL_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(
            unauthenticated.headers()[header::WWW_AUTHENTICATE],
            "Bearer"
        );

        let authenticated = protected.bearer_auth("test-host-token");
        let wrong_protocol = authenticated
            .try_clone()
            .unwrap()
            .header(PROTOCOL_HEADER, "0")
            .send()
            .await
            .unwrap();
        assert_eq!(wrong_protocol.status(), StatusCode::UPGRADE_REQUIRED);
        assert_eq!(
            wrong_protocol.headers()[PROTOCOL_HEADER],
            PROTOCOL_VERSION.to_string()
        );

        let allowed = authenticated
            .header(PROTOCOL_HEADER, PROTOCOL_VERSION)
            .send()
            .await
            .unwrap();
        assert_eq!(allowed.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            allowed.headers()[PROTOCOL_HEADER],
            PROTOCOL_VERSION.to_string()
        );
    }

    #[tokio::test]
    async fn workos_discovery_returns_uncacheable_not_found_when_disabled() {
        let auth = Arc::new(HostAuth {
            token: "test-host-token".into(),
            workos: None,
        });
        let (base, _server) = serve_test(remote_routes(Router::new(), auth, None)).await;
        let response = reqwest::get(format!("{base}/v1/auth/workos"))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        assert!(response.bytes().await.unwrap().is_empty());
    }

    async fn serve_test(app: Router) -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (base, server)
    }
}
