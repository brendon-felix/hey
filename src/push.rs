//! Alerts to the hey Android app through Firebase Cloud Messaging. Phones
//! register with the host, which sends to them with a service account.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use reqwest::{Client, StatusCode, Url, redirect};
use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::notify_tool::{PUSH, check};
use crate::protocol::{Activity, ThreadStatus};

const API: &str = "https://fcm.googleapis.com";
const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const MAX_DEVICES: usize = 16;

#[derive(Deserialize)]
struct Account {
    project_id: String,
    client_email: String,
    private_key: String,
    token_uri: String,
}

#[derive(Clone)]
pub struct Fcm(Arc<Inner>);

struct Inner {
    client: Client,
    account: Account,
    api: String,
    devices: PathBuf,
    /// Held while the registrations are read and written back.
    writing: Mutex<()>,
    access: tokio::sync::Mutex<Option<(String, Instant)>>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Alert {
    /// A short, neutral title (up to 80 characters).
    pub title: String,
    /// What changed or needs attention (up to 240 characters). No secrets or private details.
    pub message: String,
    /// ID of the hey conversation that tapping the alert opens.
    #[serde(default)]
    pub thread: Option<String>,
}

/// What a conversation did that the user should hear of. The text is fixed, as
/// it passes through Google and may show on the lock screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Happened {
    Asking,
    Finished,
}

impl Happened {
    /// What is new in `next`, if anything; the same rules as the clients'.
    pub fn between(old: Option<&Activity>, next: &Activity) -> Option<Self> {
        if next.attended
            || next.archived
            || next.run.is_none()
            || old.is_some_and(|old| old.archived)
        {
            return None;
        }
        let before = old.filter(|old| old.run == next.run).map(|old| old.status);
        match (next.status, before) {
            (ThreadStatus::Asking, before) if before != Some(ThreadStatus::Asking) => {
                Some(Self::Asking)
            }
            (ThreadStatus::Unseen, None | Some(ThreadStatus::Running | ThreadStatus::Asking)) => {
                Some(Self::Finished)
            }
            _ => None,
        }
    }

    /// Whether to tell the phone, given whether the asker wanted no alert of
    /// the end. A question always needs the user.
    pub fn alerts(self, no_alert: bool) -> bool {
        !no_alert || self == Self::Asking
    }

    /// The name the app knows it by.
    fn name(self) -> &'static str {
        match self {
            Self::Asking => "attention",
            Self::Finished => "finished",
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Asking => "A conversation needs your attention.",
            Self::Finished => "A run finished. Open hey to see the result.",
        }
    }
}

/// A phone's registration, as the app sends it.
#[derive(Deserialize)]
pub struct Device {
    /// Its Firebase installation ID.
    pub id: String,
}

impl Fcm {
    /// Reads the service account key at `key`; phones are kept in `devices`.
    pub fn new(key: &Path, devices: PathBuf) -> Result<Self> {
        let text = std::fs::read_to_string(key)
            .with_context(|| format!("cannot read notifications.fcm_key_file {}", key.display()))?;
        // Parse errors could quote the key, so they are not passed on.
        let account = serde_json::from_str(&text).map_err(|_| {
            anyhow::anyhow!("notifications.fcm_key_file is not a service account key")
        })?;
        Self::with_account(account, devices, API.into())
    }

    fn with_account(account: Account, devices: PathBuf, api: String) -> Result<Self> {
        let uri = Url::parse(&account.token_uri).context("invalid token_uri")?;
        ensure!(
            uri.scheme() == "https" || cfg!(test),
            "the service account's token_uri must use HTTPS"
        );
        Ok(Self(Arc::new(Inner {
            client: Client::builder()
                .redirect(redirect::Policy::none())
                .timeout(Duration::from_secs(10))
                .build()
                .context("cannot create the push HTTP client")?,
            account,
            api,
            devices,
            writing: Mutex::default(),
            access: tokio::sync::Mutex::default(),
        })))
    }

    pub fn register(&self, id: &str) -> Result<()> {
        ensure!(
            (1..=256).contains(&id.len()) && id.bytes().all(|c| c.is_ascii_graphic()),
            "invalid installation ID"
        );
        self.change(|devices| {
            devices.insert(id.to_owned());
            ensure!(devices.len() <= MAX_DEVICES, "too many devices registered");
            Ok(())
        })
    }

    pub fn unregister(&self, id: &str) -> Result<()> {
        self.change(|devices| {
            devices.remove(id);
            Ok(())
        })
    }

    fn devices(&self) -> Result<BTreeSet<String>> {
        match std::fs::read(&self.0.devices) {
            Ok(bytes) => serde_json::from_slice(&bytes).context("cannot read registered devices"),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
            Err(error) => Err(error).context("cannot read registered devices"),
        }
    }

    fn change(&self, edit: impl FnOnce(&mut BTreeSet<String>) -> Result<()>) -> Result<()> {
        let _writing = self
            .0
            .writing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        let before = self.devices()?;
        let mut devices = before.clone();
        edit(&mut devices)?;
        if devices != before {
            crate::fsio::write_atomic(&self.0.devices, serde_json::to_vec(&devices)?)
                .context("cannot save registered devices")?;
        }
        Ok(())
    }

    async fn access(&self) -> Result<String> {
        #[derive(Serialize)]
        struct Claims<'a> {
            iss: &'a str,
            scope: &'a str,
            aud: &'a str,
            iat: i64,
            exp: i64,
        }
        #[derive(Deserialize)]
        struct Granted {
            access_token: String,
            expires_in: u64,
        }
        let mut access = self.0.access.lock().await;
        if let Some((token, until)) = &*access
            && Instant::now() < *until
        {
            return Ok(token.clone());
        }
        let account = &self.0.account;
        let now = chrono::Utc::now().timestamp();
        let claims = Claims {
            iss: &account.client_email,
            scope: SCOPE,
            aud: &account.token_uri,
            iat: now,
            exp: now + 3600,
        };
        let key = jsonwebtoken::EncodingKey::from_rsa_pem(account.private_key.as_bytes())
            .map_err(|_| anyhow::anyhow!("the service account's private key is invalid"))?;
        let header = jsonwebtoken::Header::new(jsonwebtoken::Algorithm::RS256);
        let assertion = jsonwebtoken::encode(&header, &claims, &key)
            .map_err(|_| anyhow::anyhow!("cannot sign in to Firebase"))?;
        let response = self
            .0
            .client
            .post(&account.token_uri)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer"),
                ("assertion", assertion.as_str()),
            ])
            .send()
            .await
            .map_err(|_| anyhow::anyhow!("cannot reach Google to sign in"))?;
        ensure!(
            response.status().is_success(),
            "Google refused the service account (HTTP {})",
            response.status()
        );
        let granted: Granted = response
            .json()
            .await
            .map_err(|_| anyhow::anyhow!("unexpected sign-in response from Google"))?;
        let life = Duration::from_secs(granted.expires_in.saturating_sub(60));
        *access = Some((granted.access_token.clone(), Instant::now() + life));
        Ok(granted.access_token)
    }

    /// Tells the phones, if there are any, what happened in `thread`.
    pub async fn activity(&self, happened: Happened, thread: &str) -> Result<()> {
        if self.devices()?.is_empty() {
            return Ok(());
        }
        let data = json!({
            "title": "hey",
            "message": happened.message(),
            "thread": thread,
            "activity": happened.name(),
        });
        self.send(data).await.map(drop)
    }

    /// Sends to every registered phone and says how many Firebase accepted.
    async fn send(&self, data: Value) -> Result<usize> {
        let devices = self.devices()?;
        ensure!(
            !devices.is_empty(),
            "no phone is registered; turn on Notifications in the hey Android app"
        );
        let access = self.access().await?;
        let url = format!(
            "{}/v1/projects/{}/messages:send",
            self.0.api, self.0.account.project_id
        );
        let (mut accepted, mut problem) = (0, "no registered phone is reachable".to_owned());
        for device in devices {
            // Data only, so the app shows it and can respect its own setting.
            let body = json!({"message": {
                "fid": device, "data": data, "android": {"priority": "HIGH", "ttl": "86400s"},
            }});
            let sent = self.0.client.post(&url).bearer_auth(&access).json(&body);
            let response = match sent.send().await {
                Ok(response) => response,
                Err(_) => {
                    problem = "cannot reach Firebase".into();
                    continue;
                }
            };
            let status = response.status();
            if status.is_success() {
                accepted += 1;
                continue;
            }
            problem = format!("Firebase did not accept the alert (HTTP {status})");
            let gone = status == StatusCode::NOT_FOUND
                && response
                    .json::<Value>()
                    .await
                    .is_ok_and(|body| body.to_string().contains("\"UNREGISTERED\""));
            if gone {
                self.unregister(&device)?;
            }
        }
        if accepted == 0 {
            bail!(problem);
        }
        Ok(accepted)
    }

    /// Checks `alert`, then sends it.
    pub async fn alert(&self, alert: &Alert) -> Result<usize, ToolExecutionError> {
        let title = check("title", &alert.title, 80)?;
        let message = check("message", &alert.message, 240)?;
        let thread = alert.thread.as_deref();
        if thread.is_some_and(|id| {
            !(1..=128).contains(&id.len())
                || !id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        }) {
            return Err(ToolExecutionError::invalid_args(
                "thread must be a conversation ID",
            ));
        }
        let mut data = json!({"title": title, "message": message});
        if let Some(thread) = thread {
            data["thread"] = thread.into();
        }
        self.send(data)
            .await
            .map_err(|error| ToolExecutionError::new(ToolErrorKind::Other, format!("{error:#}")))
    }
}

impl Tool for Fcm {
    const NAME: &'static str = PUSH;
    type Args = Alert;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Send a push alert to the user's phone through the hey Android app, even when no hey client \
         is connected. Use only for explicitly requested alerts, meaningful changes the user asked \
         to watch for, or timely decisions they need to make. Never notify for routine replies, \
         progress, or 'nothing changed'. Combine related changes and keep text safe for third-party \
         delivery and the lock screen; leave private details in the thread."
            .into()
    }

    fn parameters(&self) -> Value {
        args_schema::<Alert>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(false)
            .with_open_world(true)
    }

    async fn call(&self, _context: &mut ToolContext, alert: Alert) -> Result<String, Self::Error> {
        let accepted = self.alert(&alert).await?;
        Ok(format!(
            "Firebase accepted the alert for {accepted} device(s); display is not confirmed."
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Json, Router, http::HeaderMap, response::IntoResponse, routing::post};

    fn fcm(dir: &Path, api: &str) -> Fcm {
        let account = Account {
            project_id: "test".into(),
            client_email: "sender@example.com".into(),
            private_key: "unused".into(),
            token_uri: format!("{api}/token"),
        };
        Fcm::with_account(account, dir.join("devices.json"), api.into()).unwrap()
    }

    #[tokio::test]
    async fn sends_to_phones_and_forgets_only_unregistered_ones() {
        let app = Router::new().route(
            "/v1/projects/test/messages:send",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer access");
                let message = &body["message"];
                assert_eq!(
                    message["data"],
                    json!({"title": "Hi", "message": "Look", "thread": "2026-a_b"})
                );
                match message["fid"].as_str().unwrap() {
                    "good" => Json(json!({"name": "sent"})).into_response(),
                    "gone" => (
                        StatusCode::NOT_FOUND,
                        Json(json!({"error": {"details": [{"errorCode": "UNREGISTERED"}]}})),
                    )
                        .into_response(),
                    _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let fcm = fcm(dir.path(), &api);
        *fcm.0.access.lock().await =
            Some(("access".into(), Instant::now() + Duration::from_secs(60)));
        let alert = |thread: &str| Alert {
            title: "Hi".into(),
            message: "Look".into(),
            thread: Some(thread.into()),
        };
        assert!(fcm.alert(&alert("2026-a_b")).await.is_err(), "no phones");
        for token in ["good", "gone", "busy"] {
            fcm.register(token).unwrap();
        }
        assert!(fcm.alert(&alert("../x")).await.is_err());
        assert_eq!(fcm.alert(&alert("2026-a_b")).await.unwrap(), 1);
        assert_eq!(
            fcm.devices().unwrap(),
            BTreeSet::from(["busy".into(), "good".into()])
        );
        fcm.unregister("good").unwrap();
        assert!(fcm.alert(&alert("2026-a_b")).await.is_err());
        server.abort();
    }

    #[tokio::test]
    async fn activity_names_the_thread_and_needs_no_phone() {
        let app = Router::new().route(
            "/v1/projects/test/messages:send",
            post(|Json(body): Json<Value>| async move {
                let data = &body["message"]["data"];
                match data["activity"] == "finished" && data["thread"] == "mine" {
                    true => Json(json!({"name": "sent"})).into_response(),
                    false => StatusCode::BAD_REQUEST.into_response(),
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let api = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        let dir = tempfile::tempdir().unwrap();
        let fcm = fcm(dir.path(), &api);
        fcm.activity(Happened::Finished, "mine").await.unwrap();
        *fcm.0.access.lock().await =
            Some(("access".into(), Instant::now() + Duration::from_secs(60)));
        fcm.register("phone").unwrap();
        fcm.activity(Happened::Finished, "mine").await.unwrap();
        assert!(fcm.activity(Happened::Asking, "mine").await.is_err());
        server.abort();
    }

    #[test]
    fn only_new_unattended_activity_is_told() {
        use ThreadStatus::{Asking, Idle, Running, Unseen};
        let activity = |status, run| Activity {
            run: Some(crate::protocol::RunId(run)),
            status,
            archived: false,
            goal: None,
            attended: false,
        };
        let between = |old, next| Happened::between(Some(&activity(old, 1)), &activity(next, 1));
        assert_eq!(between(Running, Asking), Some(Happened::Asking));
        assert_eq!(between(Running, Unseen), Some(Happened::Finished));
        assert_eq!(between(Asking, Unseen), Some(Happened::Finished));
        for (old, next) in [
            (Asking, Asking),
            (Asking, Running),
            (Unseen, Unseen),
            (Idle, Unseen),
            (Running, Idle),
        ] {
            assert_eq!(between(old, next), None, "{old:?} to {next:?}");
        }
        let done = activity(Unseen, 2);
        assert_eq!(
            Happened::between(Some(&activity(Unseen, 1)), &done),
            Some(Happened::Finished),
            "another run"
        );
        for quiet in [
            Activity {
                attended: true,
                ..done.clone()
            },
            Activity {
                archived: true,
                ..done.clone()
            },
            Activity { run: None, ..done },
        ] {
            assert_eq!(Happened::between(None, &quiet), None);
        }
    }

    #[test]
    fn no_alert_silences_the_end_but_not_a_question() {
        assert!(!Happened::Finished.alerts(true));
        assert!(Happened::Asking.alerts(true));
        assert!(Happened::Finished.alerts(false));
        let request = |json| serde_json::from_value::<crate::protocol::RunRequest>(json).unwrap();
        assert!(!request(json!({"prompt": "a", "model": "m"})).no_alert);
        assert!(request(json!({"prompt": "a", "model": "m", "no_alert": true})).no_alert);
    }

    #[test]
    fn registrations_are_checked_bounded_and_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let fcm = fcm(dir.path(), "http://127.0.0.1:1");
        assert!(fcm.register("").is_err() && fcm.register("a b").is_err());
        for n in 0..MAX_DEVICES {
            fcm.register(&format!("t{n}")).unwrap();
        }
        fcm.register("t0").unwrap();
        assert!(fcm.register("extra").is_err());
        assert_eq!(fcm.devices().unwrap().len(), MAX_DEVICES);
    }
}
