//! Native WorkOS device sign-in, compatible with the CLI's public client ID.
use std::{
    collections::HashMap,
    future::Future,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::{
    Reply,
    credentials::{self, Auth, Credentials, Workos},
};

const API: &str = "https://api.workos.com/user_management";
const SIGN_IN_AGAIN: &str =
    "Could not refresh the WorkOS session. Sign in with WorkOS again in Connection settings.";

pub(crate) fn validate(root: &Url, id: &str) -> Reply<()> {
    if root.scheme() != "https" {
        return Err("WorkOS sign-in requires an HTTPS server URL.".into());
    }
    if !id
        .strip_prefix("client_")
        .is_some_and(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    {
        return Err("The hey host did not provide a valid WorkOS client ID.".into());
    }
    Ok(())
}

fn http() -> Reply<Client> {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()
        .map_err(|_| "Could not initialize WorkOS sign-in.".into())
}

#[derive(Deserialize)]
struct Device {
    device_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    user_code: String,
    expires_in: u64,
    interval: u64,
}

#[derive(Clone, Serialize)]
pub(crate) struct Prompt {
    verification_uri: String,
    prefilled: bool,
    user_code: String,
}

impl Device {
    fn prompt(&self) -> Reply<Prompt> {
        let url = Url::parse(&self.verification_uri)
            .ok()
            .filter(|url| {
                url.scheme() == "https"
                    && url.host().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
            })
            .ok_or("WorkOS returned an invalid verification URL.")?;
        let complete = self
            .verification_uri_complete
            .as_deref()
            .and_then(|value| Url::parse(value).ok())
            .filter(|complete| {
                complete.origin() == url.origin()
                    && complete.username().is_empty()
                    && complete.password().is_none()
                    && complete
                        .query_pairs()
                        .any(|(key, value)| key == "user_code" && value == self.user_code)
            });
        let prefilled = complete.is_some();
        Ok(Prompt {
            verification_uri: complete.unwrap_or(url).into(),
            prefilled,
            user_code: self.user_code.clone(),
        })
    }
}

#[derive(Deserialize)]
struct Tokens {
    access_token: String,
    refresh_token: String,
}

#[derive(Deserialize)]
struct OAuthError {
    error: String,
}

struct Access {
    token: String,
    obtained: Instant,
}

impl Access {
    fn new(token: String) -> Self {
        Self {
            token,
            obtained: Instant::now(),
        }
    }

    fn fresh(&self) -> bool {
        // Read expiry only for refresh scheduling. The host verifies the JWT.
        let exp = self.token.split('.').nth(1).and_then(|claims| {
            let bytes = URL_SAFE_NO_PAD.decode(claims).ok()?;
            serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()?
                .get("exp")?
                .as_u64()
        });
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        exp.map_or_else(
            || self.obtained.elapsed() < Duration::from_secs(240),
            |exp| exp > now + 30,
        )
    }
}

struct SessionState {
    current: Credentials,
    last_saved: Option<Credentials>,
    access: Option<Access>,
}

impl SessionState {
    async fn persist_rotation<F: Future<Output = Reply<bool>>>(
        &mut self,
        rotate: impl FnOnce(Credentials, Credentials) -> F,
    ) -> Reply<()> {
        if let Some(saved) = &self.last_saved
            && saved != &self.current
        {
            // Errors leave the comparison baseline unchanged. A missing or
            // different entry means this session no longer owns the OS entry.
            let saved = rotate(saved.clone(), self.current.clone()).await?;
            self.last_saved = saved.then(|| self.current.clone());
        }
        Ok(())
    }
}

async fn persist_rotation(previous: Credentials, next: Credentials) -> Reply<bool> {
    tauri::async_runtime::spawn_blocking(move || credentials::rotate(previous, next))
        .await
        .map_err(|_| "Could not update the saved WorkOS session.")?
}

pub(crate) struct Session {
    http: Client,
    state: Mutex<SessionState>,
}

impl Session {
    pub(crate) fn from_saved(saved: Credentials) -> Reply<Self> {
        Ok(Self {
            http: http()?,
            state: Mutex::new(SessionState {
                current: saved.clone(),
                last_saved: Some(saved),
                access: None,
            }),
        })
    }

    pub(crate) async fn login(
        root: Url,
        client_id: String,
        headers: HashMap<String, String>,
        prompt: impl FnOnce(Prompt) -> Reply<()>,
    ) -> Reply<Self> {
        validate(&root, &client_id)?;
        let http = http()?;
        let device: Device = http
            .post(format!("{API}/authorize/device"))
            .form(&[("client_id", &client_id)])
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(
                |_| "WorkOS could not start sign-in. Check the client ID and network connection.",
            )?
            .json()
            .await
            .map_err(|_| "WorkOS returned an invalid device authorization response.")?;
        prompt(device.prompt()?)?;
        let tokens = tokio::time::timeout(
            Duration::from_secs(device.expires_in.min(900)),
            poll(&http, &client_id, device),
        )
        .await
        .map_err(|_| "WorkOS sign-in timed out. Try again for a new code.")??;
        let saved = Credentials {
            url: root.into(),
            headers,
            auth: Auth::Workos {
                workos: Workos {
                    client_id,
                    refresh_token: tokens.refresh_token,
                },
            },
        };
        Ok(Self {
            http,
            state: Mutex::new(SessionState {
                current: saved,
                last_saved: None,
                access: Some(Access::new(tokens.access_token)),
            }),
        })
    }

    pub(crate) async fn remember(&self) -> Reply<()> {
        let mut state = self.state.lock().await;
        let saved = state.current.clone();
        tauri::async_runtime::spawn_blocking(move || credentials::save(saved))
            .await
            .map_err(|_| "Could not save the WorkOS session.")??;
        state.last_saved = Some(state.current.clone());
        Ok(())
    }

    pub(crate) async fn access_token(&self) -> Reply<String> {
        let mut state = self.state.lock().await;
        // Retry a failed store write even if the cached access token is fresh.
        state.persist_rotation(persist_rotation).await?;
        if let Some(access) = &state.access
            && access.fresh()
        {
            return Ok(access.token.clone());
        }
        let Auth::Workos { workos } = &state.current.auth else {
            return Err(SIGN_IN_AGAIN.into());
        };
        let tokens: Tokens = self
            .http
            .post(format!("{API}/authenticate"))
            .form(&[
                ("grant_type", "refresh_token"),
                ("client_id", &workos.client_id),
                ("refresh_token", &workos.refresh_token),
            ])
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|_| SIGN_IN_AGAIN)?
            .json()
            .await
            .map_err(|_| SIGN_IN_AGAIN)?;
        if let Auth::Workos { workos } = &mut state.current.auth {
            workos.refresh_token = tokens.refresh_token;
        }
        // WorkOS may already have invalidated the old refresh token.
        state.access = Some(Access::new(tokens.access_token.clone()));
        state.persist_rotation(persist_rotation).await?;
        Ok(tokens.access_token)
    }
}

async fn poll(http: &Client, client_id: &str, device: Device) -> Reply<Tokens> {
    let mut interval = device.interval.clamp(1, 60);
    loop {
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let response = http
            .post(format!("{API}/authenticate"))
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("client_id", client_id),
                ("device_code", &device.device_code),
            ])
            .send()
            .await
            .map_err(|_| "WorkOS sign-in could not reach WorkOS. Try again.")?;
        if response.status().is_success() {
            return response
                .json()
                .await
                .map_err(|_| "WorkOS returned an invalid token response.".into());
        }
        match response
            .json::<OAuthError>()
            .await
            .ok()
            .as_ref()
            .map(|error| error.error.as_str())
        {
            Some("authorization_pending") => (),
            Some("slow_down") => interval = interval.saturating_add(5),
            Some("access_denied") => return Err("WorkOS sign-in was declined.".into()),
            Some("expired_token") => {
                return Err("WorkOS sign-in expired. Try again for a new code.".into());
            }
            _ => return Err("WorkOS could not complete sign-in.".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved_session(refresh_token: &str) -> Credentials {
        Credentials {
            url: "https://hey.example/".into(),
            headers: HashMap::new(),
            auth: Auth::Workos {
                workos: Workos {
                    client_id: "client_Test".into(),
                    refresh_token: refresh_token.into(),
                },
            },
        }
    }

    #[tokio::test]
    async fn rotation_retries_against_the_last_successfully_saved_credential() {
        let mut state = SessionState {
            current: saved_session("rotated"),
            last_saved: Some(saved_session("original")),
            access: Some(Access::new("cached-access".into())),
        };
        let rotate = async |previous, next| {
            assert!(previous == saved_session("original"));
            assert!(next == saved_session("rotated"));
            Err("keychain temporarily unavailable".into())
        };
        assert!(state.persist_rotation(rotate).await.is_err());
        assert!(state.access.as_ref().unwrap().fresh());
        assert!(state.current == saved_session("rotated"));
        state
            .persist_rotation(async |previous, next| {
                assert!(previous == saved_session("original"));
                assert!(next == saved_session("rotated"));
                Ok(true)
            })
            .await
            .unwrap();
        assert!(state.last_saved == Some(saved_session("rotated")));
        state
            .persist_rotation(async |_, _| panic!("already persisted"))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn rotation_stops_after_the_saved_entry_is_replaced_or_forgotten() {
        let mut state = SessionState {
            current: saved_session("rotated"),
            last_saved: Some(saved_session("original")),
            access: None,
        };
        state
            .persist_rotation(async |_, _| Ok(false))
            .await
            .unwrap();
        assert!(state.last_saved.is_none());
        state.current = saved_session("second-rotation");
        state
            .persist_rotation(async |_, _| panic!("session no longer owns the entry"))
            .await
            .unwrap();
    }

    #[test]
    fn device_prompt_never_serializes_the_device_code() {
        let mut device = Device {
            device_code: "private-device-code".into(),
            verification_uri: "https://example.com/activate".into(),
            verification_uri_complete: None,
            user_code: "ABCD-EFGH".into(),
            expires_in: 600,
            interval: 5,
        };
        assert_eq!(
            serde_json::to_value(device.prompt().unwrap()).unwrap(),
            serde_json::json!({
                "verification_uri": "https://example.com/activate", "prefilled": false, "user_code": "ABCD-EFGH"
            })
        );
        device.verification_uri_complete =
            Some("https://example.com/activate?user_code=ABCD-EFGH".into());
        assert!(device.prompt().unwrap().prefilled);
        device.verification_uri_complete =
            Some("https://other.example/activate?user_code=ABCD-EFGH".into());
        assert!(!device.prompt().unwrap().prefilled);
        for url in [
            "http://example.com/activate",
            "https://user:password@example.com/",
        ] {
            device.verification_uri = url.into();
            assert!(device.prompt().is_err());
        }
    }

    #[test]
    fn application_id_uses_the_cli_format_and_requires_https() {
        let https = Url::parse("https://hey.example").unwrap();
        assert!(validate(&https, "client_X123").is_ok());
        for id in ["client_", "client_some-app", "user_example", "sk_example"] {
            assert!(validate(&https, id).is_err());
        }
        assert!(validate(&Url::parse("http://localhost").unwrap(), "client_X123").is_err());
    }
}
