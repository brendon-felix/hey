//! Explicit alerts, as distinct from the REPL's terminal status.

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use reqwest::{Client, Url, redirect};
use rig_core::completion::ToolAnnotations;
use rig_core::tool::{Tool, ToolContext, ToolErrorKind, ToolExecutionError, args_schema};
use schemars::JsonSchema;
use serde::Deserialize;

pub const NAME: &str = "desktop_notify";

pub struct Notify;

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Args {
    /// A short, neutral title (up to 80 characters).
    pub title: String,
    /// What changed or needs attention (up to 240 characters). No secrets or internal details.
    pub message: String,
}

impl Tool for Notify {
    const NAME: &'static str = NAME;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Send an OS-level desktop notification without needing a terminal. Use only for an \
         explicitly requested alert, a meaningful change an unattended task was asked to watch, \
         or a timely decision that needs the user's attention. Never notify for routine replies, \
         progress, or 'nothing changed'. Combine related changes into one alert. Use the user's \
         machine if connected, not a headless remote host. Notifications may appear on the lock \
         screen: keep them neutral and leave sensitive details in the thread."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(false)
            .with_open_world(false)
    }

    async fn call(
        &self,
        _context: &mut ToolContext,
        args: Args,
    ) -> Result<String, ToolExecutionError> {
        let title = check("title", &args.title, 80)?;
        let message = check("message", &args.message, 240)?;
        crate::desktop_notification::send(title, message)
            .await
            .map_err(|error| ToolExecutionError::new(ToolErrorKind::Other, format!("{error:#}")))?;
        Ok("Submitted the notification to the desktop on this machine.".into())
    }
}

pub const PUSH: &str = "push_notify";

/// The destination is chosen in host config, never by the agent.
#[derive(Clone)]
pub struct Push {
    client: Client,
    endpoint: Url,
    topic: String,
    token: Option<String>,
}

impl Push {
    pub fn new(url: &str) -> Result<Self> {
        let token = match std::env::var("HEY_NTFY_TOKEN") {
            Ok(token) => Some(token),
            Err(std::env::VarError::NotPresent) => None,
            Err(_) => anyhow::bail!("HEY_NTFY_TOKEN must be valid text"),
        };
        Self::with_token(url, token)
    }

    fn with_token(url: &str, token: Option<String>) -> Result<Self> {
        let (endpoint, topic) = push_destination(url)?;
        let client = Client::builder()
            .redirect(redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .context("cannot create ntfy HTTP client")?;
        Ok(Self {
            client,
            endpoint,
            topic,
            token,
        })
    }

    async fn publish(&self, args: Args) -> Result<(), ToolExecutionError> {
        let title = check("title", &args.title, 80)?;
        let message = check("message", &args.message, 240)?;
        let request = self
            .client
            .post(self.endpoint.clone())
            .json(&serde_json::json!({
                "topic": self.topic,
                "title": title,
                "message": message,
            }));
        let request = match &self.token {
            Some(token) => request.bearer_auth(token),
            None => request,
        };
        // Don't expose the destination, credentials, or remote response body to the model.
        let response = request.send().await.map_err(|error| {
            push_error(if error.is_timeout() {
                "ntfy request timed out"
            } else {
                "could not send the ntfy request"
            })
        })?;
        if !response.status().is_success() {
            return Err(push_error(format!(
                "ntfy did not accept the alert (HTTP {})",
                response.status()
            )));
        }
        Ok(())
    }
}

fn push_destination(url: &str) -> Result<(Url, String)> {
    let mut url = Url::parse(url).map_err(|_| anyhow::anyhow!("invalid notifications.ntfy_url"))?;
    let loopback = url.host_str().is_some_and(|host| {
        host.trim_matches(['[', ']'])
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    });
    ensure!(
        url.scheme() == "https" || (url.scheme() == "http" && loopback),
        "notifications.ntfy_url must use HTTPS (HTTP is allowed for loopback only)"
    );
    ensure!(
        url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "notifications.ntfy_url must not contain credentials, a query, or a fragment"
    );
    let topic = url.path().strip_prefix('/').unwrap_or_default();
    ensure!(
        (1..=64).contains(&topic.len())
            && topic
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-')),
        "notifications.ntfy_url must end in a single ntfy topic (1–64 letters, digits, underscores, or hyphens)"
    );
    let topic = topic.to_owned();
    url.set_path("/");
    Ok((url, topic))
}

fn push_error(message: impl Into<String>) -> ToolExecutionError {
    ToolExecutionError::new(ToolErrorKind::Other, message.into())
}

impl Tool for Push {
    const NAME: &'static str = PUSH;
    type Args = Args;
    type Output = String;
    type Error = ToolExecutionError;

    fn description(&self) -> String {
        "Send a push alert to the user's configured ntfy topic, even when no hey client is \
         connected. Use only for explicitly requested alerts, meaningful changes the user asked \
         to watch for, or timely decisions they need to make. Never notify for routine replies, \
         progress, or 'nothing changed'. Combine related changes and keep text safe for third-party \
         delivery and the lock screen; leave private details in the thread."
            .into()
    }

    fn parameters(&self) -> serde_json::Value {
        args_schema::<Args>()
    }

    fn annotations(&self) -> ToolAnnotations {
        ToolAnnotations::default()
            .with_read_only(false)
            .with_open_world(true)
    }

    async fn call(&self, _context: &mut ToolContext, args: Args) -> Result<String, Self::Error> {
        self.publish(args).await?;
        Ok("ntfy accepted the alert; delivery to a device is not confirmed.".into())
    }
}

pub(crate) fn check<'a>(
    field: &str,
    value: &'a str,
    max: usize,
) -> Result<&'a str, ToolExecutionError> {
    let value = value.trim();
    if value.is_empty() || value.chars().any(char::is_control) || value.chars().count() > max {
        return Err(ToolExecutionError::invalid_args(format!(
            "{field} must be a single line of 1–{max} characters without control characters"
        )));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        response::Redirect,
        routing::post,
    };
    use serde_json::{Value, json};

    #[test]
    fn accepts_only_a_topic_on_https_or_loopback() {
        let (endpoint, topic) = push_destination("https://ntfy.example.com/hey-alerts").unwrap();
        assert_eq!(endpoint.as_str(), "https://ntfy.example.com/");
        assert_eq!(topic, "hey-alerts");
        assert!(push_destination("http://[::1]:8080/hey").is_ok());
        for url in [
            "http://ntfy.example.com/hey",
            "https://ntfy.example.com/",
            "https://ntfy.example.com/a/b",
            "https://ntfy.example.com/secret?token=secret",
            "https://user:secret@ntfy.example.com/hey",
            "https://ntfy.example.com/bad%20topic",
            "https://ntfy.example.com/hey#fragment",
        ] {
            assert!(push_destination(url).is_err());
        }
        assert!(!crate::permissions::plans_with(PUSH));
    }

    fn alert() -> Args {
        Args {
            title: "À vérifier".into(),
            message: "A decision needs your attention.".into(),
        }
    }

    async fn publisher(app: Router) -> (Push, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let push = Push::with_token(
            &format!("http://{}/private-topic", listener.local_addr().unwrap()),
            Some("test-token".into()),
        )
        .unwrap();
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        (push, task)
    }

    #[tokio::test]
    async fn publishes_unicode_with_bearer_auth_to_the_configured_topic() {
        let app = Router::new().route(
            "/",
            post(|headers: HeaderMap, Json(body): Json<Value>| async move {
                assert_eq!(headers["authorization"], "Bearer test-token");
                assert_eq!(
                    body,
                    json!({
                        "topic": "private-topic",
                        "title": "À vérifier",
                        "message": "A decision needs your attention."
                    })
                );
                StatusCode::OK
            }),
        );
        let (push, task) = publisher(app).await;
        push.publish(alert()).await.unwrap();
        task.abort();
    }

    #[tokio::test]
    async fn redirects_are_rejected_without_leaking_the_topic_or_token() {
        let app = Router::new()
            .route("/", post(|| async { Redirect::temporary("/elsewhere") }))
            .route("/elsewhere", post(|| async { StatusCode::OK }));
        let (push, task) = publisher(app).await;
        let error = push.publish(alert()).await.unwrap_err();
        assert!(error.message().contains("307"));
        assert!(!error.message().contains("private-topic"));
        assert!(!error.message().contains("test-token"));
        task.abort();
    }

    #[test]
    fn bounds_notification_text_and_rejects_controls() {
        assert_eq!(check("title", " RAS update ", 80).unwrap(), "RAS update");
        assert!(check("title", "\n ", 80).is_err());
        assert!(check("message", "two\nlines", 240).is_err());
        assert!(check("message", "escape\x1b", 240).is_err());
        assert!(check("title", &"é".repeat(80), 80).is_ok());
        assert!(check("title", &"é".repeat(81), 80).is_err());
        assert!(!crate::permissions::plans_with(NAME));
    }
}
