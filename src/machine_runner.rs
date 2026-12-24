//! Opt-in broker for conversation-independent machine runners.
//! Runner credentials are accepted only on the two runner endpoints.

#[cfg(any(unix, windows))]
pub mod client;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path as RoutePath, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::{
    sync::oneshot,
    time::{Instant, timeout, timeout_at},
};

const MAX_READ: usize = 32 * 1024;
const JOB_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a job waits for an idle runner to poll.
const AVAILABLE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a job waits for a runner that has others running. A runner stops
/// polling when it is full, and older ones while they run any job.
const BUSY_TIMEOUT: Duration = Duration::from_secs(60);
const EXEC_HEADER: &str = "x-hey-runner-exec";
const MAX_COMMAND: usize = 8192;
const MAX_EXEC_SECONDS: u64 = 120;
const POLL_TIMEOUT: Duration = Duration::from_secs(20);
static RUNNERS: OnceLock<Arc<Broker>> = OnceLock::new();

type ReadResult = std::result::Result<String, String>;

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Job {
    pub id: String,
    pub path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub id: String,
    pub result: ReadResult,
}

struct Poll {
    tx: oneshot::Sender<Job>,
    allow_exec: bool,
}

#[derive(Default)]
struct Slot {
    waiting: Option<Poll>,
    /// Jobs handed to the runner and not yet reported, by ID.
    active: BTreeMap<String, oneshot::Sender<ReadResult>>,
}

struct Runner {
    allow_exec: bool,
    token_file: PathBuf,
    token_digest: [u8; 32],
    slot: Mutex<Slot>,
    /// Wakes one waiting job for each poll.
    ready: tokio::sync::Notify,
}

type Broker = BTreeMap<String, Runner>;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Enrollment {
    token_file: PathBuf,
    #[serde(default)]
    allow_exec: bool,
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
                allow_exec: entry.allow_exec,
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

pub fn exec_names() -> Vec<String> {
    RUNNERS
        .get()
        .into_iter()
        .flat_map(|b| b.iter().filter(|(_, runner)| runner.allow_exec))
        .map(|(name, _)| name.clone())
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
        if slot.waiting.as_ref().is_some_and(|p| !p.tx.is_closed()) {
            return StatusCode::CONFLICT.into_response();
        }
        slot.waiting = Some(Poll {
            tx,
            allow_exec: headers.get(EXEC_HEADER).is_some_and(|value| value == "1"),
        });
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
    let Some(tx) = runner.slot.lock().unwrap().active.remove(&report.id) else {
        return StatusCode::CONFLICT;
    };
    if tx.send(report.result).is_ok() {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::CONFLICT
    }
}

fn enrolled(name: &str) -> Result<&'static Runner> {
    RUNNERS
        .get()
        .and_then(|b| b.get(name))
        .context("runner is not enrolled on this host")
}

pub async fn read(name: &str, path: &str) -> Result<String> {
    dispatch(enrolled(name)?, path).await
}

pub async fn exec(name: &str, command: &str, timeout_secs: u64) -> Result<String> {
    dispatch_exec(enrolled(name)?, command, timeout_secs).await
}

async fn dispatch(runner: &Runner, path: &str) -> Result<String> {
    ensure!(
        !path.is_empty() && path.len() <= 1024,
        "invalid runner path length"
    );
    dispatch_job(runner, path, None, JOB_TIMEOUT).await
}

fn validate_exec(command: &str, timeout_secs: u64) -> Result<()> {
    ensure!(
        !command.trim().is_empty() && command.len() <= MAX_COMMAND && !command.contains('\0'),
        "command must be nonempty, at most {MAX_COMMAND} bytes, and contain no NUL"
    );
    ensure!(
        (1..=MAX_EXEC_SECONDS).contains(&timeout_secs),
        "timeout_secs must be between 1 and {MAX_EXEC_SECONDS}"
    );
    Ok(())
}

async fn dispatch_exec(runner: &Runner, command: &str, timeout_secs: u64) -> Result<String> {
    ensure!(
        runner.allow_exec,
        "command execution is disabled in the host registry"
    );
    validate_exec(command, timeout_secs)?;
    dispatch_job(
        runner,
        "",
        Some((command, timeout_secs)),
        Duration::from_secs(timeout_secs) + JOB_TIMEOUT,
    )
    .await
}

async fn dispatch_job(
    runner: &Runner,
    path: &str,
    exec: Option<(&str, u64)>,
    deadline: Duration,
) -> Result<String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random)
        .map_err(|_| anyhow::anyhow!("could not generate runner job ID"))?;
    let id: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let (tx, rx) = oneshot::channel();
    let started = Instant::now();
    let mut limit = AVAILABLE_TIMEOUT;
    loop {
        let ready = runner.ready.notified();
        {
            let mut slot = runner.slot.lock().unwrap();
            if exec.is_some()
                && slot
                    .waiting
                    .as_ref()
                    .is_some_and(|p| !p.tx.is_closed() && !p.allow_exec)
            {
                // The poll is still there for another job: pass the wakeup on.
                runner.ready.notify_one();
                bail!(
                    "command execution is not enabled by this runner (check runner version and config)"
                );
            }
            if let Some(poll) = slot.waiting.take()
                && poll
                    .tx
                    .send(Job {
                        id: id.clone(),
                        path: path.into(),
                        command: exec.map(|(command, _)| command.into()),
                        timeout_secs: exec.map(|(_, secs)| secs),
                    })
                    .is_ok()
            {
                slot.active.insert(id.clone(), tx);
                break;
            }
            if !slot.active.is_empty() {
                limit = BUSY_TIMEOUT;
            }
        }
        if timeout_at(started + limit, ready).await.is_err() {
            ensure!(
                limit != BUSY_TIMEOUT,
                "runner is busy with other jobs; this one did not run"
            );
            // Others may have taken every poll since this job last looked.
            ensure!(
                !runner.slot.lock().unwrap().active.is_empty(),
                "runner is not available; it may be offline or asleep"
            );
        }
    }
    let _guard = ActiveJob { runner, id };
    timeout(deadline, rx)
        .await
        .context(if exec.is_some() {
            "runner command result was not received; the command may have run"
        } else {
            "runner timed out"
        })?
        .context("runner disconnected")?
        .map_err(|error| {
            anyhow::anyhow!(
                "runner refused {}: {error}",
                if exec.is_some() { "command" } else { "read" }
            )
        })
}

#[cfg(test)]
mod broker_tests;

struct ActiveJob<'a> {
    runner: &'a Runner,
    id: String,
}

impl Drop for ActiveJob<'_> {
    fn drop(&mut self) {
        self.runner.slot.lock().unwrap().active.remove(&self.id);
    }
}
