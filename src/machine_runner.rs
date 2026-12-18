//! Opt-in broker for conversation-independent, read-only machine runners.
//! Runner credentials are accepted only on the two runner endpoints.

#[cfg(unix)]
pub mod client;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{sync::oneshot, time::timeout};

const MAX_READ: usize = 32 * 1024;
const JOB_TIMEOUT: Duration = Duration::from_secs(10);
const POLL_TIMEOUT: Duration = Duration::from_secs(20);
static RUNNERS: OnceLock<Arc<Broker>> = OnceLock::new();

type ReadResult = std::result::Result<String, String>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub id: String,
    pub path: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub id: String,
    pub result: ReadResult,
}

#[derive(Default)]
struct Slot {
    waiting: Option<oneshot::Sender<Job>>,
    active: Option<(String, oneshot::Sender<ReadResult>)>,
}

struct Runner {
    token_file: PathBuf,
    token_digest: [u8; 32],
    slot: Mutex<Slot>,
    ready: tokio::sync::Notify,
}

type Broker = BTreeMap<String, Runner>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    token_file: PathBuf,
}

pub fn configure(path: &Path, conversation_token: &str) -> Result<()> {
    let body = std::fs::read_to_string(path).context("read runner enrollments")?;
    let mut enrolled = BTreeMap::new();
    let mut keys = std::collections::BTreeSet::<[u8; 32]>::new();
    keys.insert(Sha256::digest(conversation_token).into());
    for (name, entry) in
        toml::from_str::<BTreeMap<String, Enrollment>>(&body).context("parse runner enrollments")?
    {
        ensure!(valid_name(&name), "invalid runner name");
        ensure!(
            entry.token_file.is_absolute(),
            "runner token path must be absolute"
        );
        let token = std::fs::read_to_string(&entry.token_file).context("read runner credential")?;
        let token = token.trim();
        ensure!(
            token_valid(token),
            "runner credential must be 64 hex digits"
        );
        let token_digest = Sha256::digest(token).into();
        ensure!(
            keys.insert(token_digest),
            "runner credentials must be distinct from each other and the conversation credential"
        );
        enrolled.insert(
            name,
            Runner {
                token_file: entry.token_file,
                token_digest,
                slot: Mutex::default(),
                ready: tokio::sync::Notify::new(),
            },
        );
    }
    RUNNERS
        .set(Arc::new(enrolled))
        .map_err(|_| anyhow::anyhow!("runner broker already configured"))
}

pub fn names() -> Vec<String> {
    RUNNERS
        .get()
        .into_iter()
        .flat_map(|b| b.keys().cloned())
        .collect()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub fn routes() -> Option<Router> {
    RUNNERS.get().cloned().map(endpoints)
}

fn endpoints(broker: Arc<Broker>) -> Router {
    Router::new()
        .route("/v1/machine-runner/{name}/next", get(next))
        .route("/v1/machine-runner/{name}/report", post(report))
        .layer(DefaultBodyLimit::max(MAX_READ * 6 + 1024))
        .with_state(broker)
}

fn token_valid(token: &str) -> bool {
    token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

async fn authorized<'a>(
    broker: &'a Broker,
    name: &str,
    headers: &HeaderMap,
) -> Option<(&'a Runner, [u8; 32])> {
    let provided = headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")?;
    if !token_valid(provided) {
        return None;
    }
    let runner = broker.get(name)?;
    let expected = tokio::fs::read_to_string(&runner.token_file).await.ok()?;
    let expected = expected.trim();
    if !token_valid(expected) {
        return None;
    }
    let a: [u8; 32] = Sha256::digest(provided).into();
    let b: [u8; 32] = Sha256::digest(expected).into();
    if b != runner.token_digest {
        return None;
    }
    // Constant-time comparison; the hashes are also independent of token prefixes.
    let diff = std::hint::black_box(a)
        .into_iter()
        .zip(std::hint::black_box(b))
        .fold(0, |diff, (x, y)| diff | (x ^ y));
    (diff == 0).then_some((runner, a))
}

async fn next(
    State(broker): State<Arc<Broker>>,
    RoutePath(name): RoutePath<String>,
    headers: HeaderMap,
) -> Response {
    let Some((runner, credential)) = authorized(&broker, &name, &headers).await else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let (tx, rx) = oneshot::channel();
    {
        let mut slot = runner.slot.lock().unwrap();
        if slot.waiting.as_ref().is_some_and(|p| !p.is_closed()) || slot.active.is_some() {
            return StatusCode::CONFLICT.into_response();
        }
        slot.waiting = Some(tx);
        runner.ready.notify_one();
    }
    let response = match timeout(POLL_TIMEOUT, rx).await {
        Ok(Ok(job))
            if authorized(&broker, &name, &headers)
                .await
                .is_some_and(|(_, current)| current == credential) =>
        {
            Json(job).into_response()
        }
        Ok(Ok(_)) => StatusCode::UNAUTHORIZED.into_response(),
        _ => StatusCode::NO_CONTENT.into_response(),
    };
    let mut response = response;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    response
}

async fn report(
    State(broker): State<Arc<Broker>>,
    RoutePath(name): RoutePath<String>,
    headers: HeaderMap,
    Json(report): Json<Report>,
) -> StatusCode {
    let Some((runner, _)) = authorized(&broker, &name, &headers).await else {
        return StatusCode::UNAUTHORIZED;
    };
    if report.result.as_ref().map_or_else(|e| e.len(), |s| s.len()) > MAX_READ {
        return StatusCode::PAYLOAD_TOO_LARGE;
    }
    let mut slot = runner.slot.lock().unwrap();
    if !slot.active.as_ref().is_some_and(|(id, _)| id == &report.id) {
        return StatusCode::CONFLICT;
    }
    let (_, tx) = slot.active.take().expect("checked active job");
    if tx.send(report.result).is_ok() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CONFLICT
    }
}

pub async fn read(name: &str, path: &str) -> Result<String> {
    let runner = RUNNERS
        .get()
        .and_then(|b| b.get(name))
        .context("runner is not enrolled on this host")?;
    dispatch(runner, path).await
}

async fn dispatch(runner: &Runner, path: &str) -> Result<String> {
    ensure!(
        !path.is_empty() && path.len() <= 1024,
        "invalid runner path length"
    );
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|_| anyhow::anyhow!("could not generate runner job ID"))?;
    let id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let (tx, rx) = oneshot::channel();
    timeout(Duration::from_secs(2), async {
        loop {
            let ready = runner.ready.notified();
            {
                let mut slot = runner.slot.lock().unwrap();
                ensure!(slot.active.is_none(), "runner is busy");
                if let Some(poll) = slot.waiting.take()
                    && poll
                        .send(Job {
                            id: id.clone(),
                            path: path.into(),
                        })
                        .is_ok()
                {
                    slot.active = Some((id.clone(), tx));
                    break Ok(());
                }
            }
            ready.await;
        }
    })
    .await
    .context("runner is not available; it may be offline or asleep")??;
    let _guard = ActiveJob { runner, id };
    timeout(JOB_TIMEOUT, rx)
        .await
        .context("runner timed out")?
        .context("runner disconnected")?
        .map_err(|error| anyhow::anyhow!("runner refused read: {error}"))
}

#[cfg(test)]
mod broker_tests;

struct ActiveJob<'a> {
    runner: &'a Runner,
    id: String,
}

impl Drop for ActiveJob<'_> {
    fn drop(&mut self) {
        let mut slot = self.runner.slot.lock().unwrap();
        if slot.active.as_ref().is_some_and(|(id, _)| *id == self.id) {
            slot.active = None;
        }
    }
}
