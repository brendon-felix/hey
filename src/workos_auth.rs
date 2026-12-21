//! Optional human authentication for a hey remote, separate from runner and MCP credentials.
use std::{
    collections::BTreeSet,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use jsonwebtoken::{Algorithm, DecodingKey, Validation, decode, decode_header, jwk::JwkSet};
use serde::Deserialize;
use tokio::sync::Mutex;
use url::Url;

const API: &str = "https://api.workos.com";

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Policy {
    pub client_id: String,
    pub allowed_subjects: BTreeSet<String>,
}

pub(crate) fn client_id(id: &str) -> bool {
    id.strip_prefix("client_")
        .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

pub fn validate_policy(p: &Policy) -> bool {
    client_id(&p.client_id)
        && !p.allowed_subjects.is_empty()
        && p.allowed_subjects.iter().all(|id| {
            id.strip_prefix("user_")
                .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric()))
        })
}

fn http() -> Result<reqwest::Client> {
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(8))
        .build()?)
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
}

#[derive(Deserialize)]
struct Claims {
    sub: String,
    client_id: String,
    sid: String,
    #[serde(default)]
    act: Option<serde_json::Value>,
}

pub struct Verifier {
    policy: Policy,
    http: reqwest::Client,
    metadata: Discovery,
    keys: Mutex<KeyCache>,
}

struct KeyCache {
    loaded: Instant,
    attempted: Instant,
    keys: JwkSet,
}

impl Verifier {
    pub async fn new(policy: &Policy) -> Result<Self> {
        ensure!(
            validate_policy(policy),
            "invalid WorkOS host authorization policy"
        );
        let http = http()?;
        let metadata: Discovery = http
            .get(format!(
                "{API}/user_management/{}/.well-known/openid-configuration",
                policy.client_id
            ))
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let issuer_id = metadata
            .issuer
            .strip_prefix(&format!("{API}/user_management/"))
            .filter(|id| client_id(id))
            .context("unexpected WorkOS issuer")?;
        ensure!(
            metadata.jwks_uri == format!("{API}/sso/jwks/{issuer_id}"),
            "unexpected WorkOS JWKS URL"
        );
        let keys = fetch_keys(&http, &metadata).await?;
        Ok(Self {
            policy: Policy {
                client_id: policy.client_id.clone(),
                allowed_subjects: policy.allowed_subjects.clone(),
            },
            http,
            metadata,
            keys: Mutex::new(KeyCache {
                loaded: Instant::now(),
                attempted: Instant::now(),
                keys,
            }),
        })
    }

    pub async fn permits(&self, token: &str) -> bool {
        if token.len() > 8192 {
            return false;
        }
        let Ok(header) = decode_header(token) else {
            return false;
        };
        let Some(kid) = header.kid.filter(|kid| !kid.is_empty()) else {
            return false;
        };
        if header.alg != Algorithm::RS256 {
            return false;
        }
        let mut keys = self.keys.lock().await;
        let max_age = Duration::from_secs(300);
        if keys.attempted.elapsed() >= Duration::from_secs(30)
            && (keys.loaded.elapsed() >= max_age || keys.keys.find(&kid).is_none())
        {
            if let Ok(latest) = fetch_keys(&self.http, &self.metadata).await {
                keys.loaded = Instant::now();
                keys.keys = latest;
            }
            keys.attempted = Instant::now();
        }
        if keys.loaded.elapsed() >= max_age {
            return false;
        }
        let Some(key) = keys
            .keys
            .find(&kid)
            .and_then(|jwk| DecodingKey::from_jwk(jwk).ok())
        else {
            return false;
        };
        drop(keys);
        let mut validation = Validation::new(Algorithm::RS256);
        validation.set_issuer(&[&self.metadata.issuer]);
        validation.set_required_spec_claims(&["exp", "iss", "sub"]);
        // AuthKit omits aud by default. Bind to the signed client_id instead.
        validation.validate_aud = false;
        validation.leeway = 5;
        decode::<Claims>(token, &key, &validation)
            .is_ok_and(|value| allowed(&self.policy, &value.claims))
    }
}

async fn fetch_keys(http: &reqwest::Client, metadata: &Discovery) -> Result<JwkSet> {
    Ok(http
        .get(&metadata.jwks_uri)
        .send()
        .await?
        .error_for_status()?
        .json()
        .await?)
}

fn allowed(policy: &Policy, claims: &Claims) -> bool {
    claims.client_id == policy.client_id
        && claims.sid.starts_with("session_")
        && claims.act.is_none()
        && policy.allowed_subjects.contains(&claims.sub)
}

#[derive(Deserialize)]
struct Device {
    device_code: String,
    user_code: String,
    verification_uri: String,
    verification_uri_complete: Option<String>,
    expires_in: u64,
    interval: u64,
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

pub struct Session {
    id: String,
    http: reqwest::Client,
    state: Mutex<(Instant, Tokens)>,
}

impl Session {
    pub async fn login(id: &str) -> Result<Self> {
        ensure!(client_id(id), "invalid WorkOS client ID");
        let http = http()?;
        let device: Device = http
            .post(format!("{API}/user_management/authorize/device"))
            .form(&[("client_id", id)])
            .send()
            .await?
            .error_for_status()?
            .json()
            .await
            .context("invalid WorkOS device authorization response")?;
        let url =
            Url::parse(&device.verification_uri).context("invalid WorkOS verification URL")?;
        ensure!(
            url.scheme() == "https"
                && url.username().is_empty()
                && url.password().is_none()
                && url.host().is_some(),
            "invalid WorkOS verification URL"
        );
        let complete = device
            .verification_uri_complete
            .as_deref()
            .and_then(|value| Url::parse(value).ok())
            .filter(|complete| {
                complete.origin() == url.origin()
                    && complete.username().is_empty()
                    && complete.password().is_none()
                    && complete
                        .query_pairs()
                        .any(|(key, value)| key == "user_code" && value == device.user_code)
            });
        if let Some(complete) = complete {
            eprintln!(
                "Open {complete} and confirm code {} to sign in to this hey remote.",
                device.user_code
            );
        } else {
            eprintln!(
                "Open {url} and enter code {} to sign in to this hey remote.",
                device.user_code
            );
        }
        let deadline = Instant::now() + Duration::from_secs(device.expires_in.min(900));
        let mut interval = device.interval.clamp(1, 60);
        loop {
            let wait = Duration::from_secs(interval);
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                bail!("WorkOS sign-in timed out");
            };
            if wait >= remaining {
                bail!("WorkOS sign-in timed out");
            }
            tokio::time::sleep(wait).await;
            let response = http
                .post(format!("{API}/user_management/authenticate"))
                .form(&[
                    ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                    ("client_id", id),
                    ("device_code", &device.device_code),
                ])
                .send()
                .await?;
            if response.status().is_success() {
                let tokens = response
                    .json()
                    .await
                    .context("invalid WorkOS token response")?;
                return Ok(Self {
                    id: id.into(),
                    http,
                    state: Mutex::new((Instant::now(), tokens)),
                });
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
                Some("access_denied") => bail!("WorkOS sign-in was declined"),
                Some("expired_token") => bail!("WorkOS sign-in expired"),
                _ => bail!("WorkOS could not complete sign-in"),
            }
        }
    }

    pub async fn access_token(&self) -> Result<String> {
        let mut state = self.state.lock().await;
        // Read expiry only to schedule refresh; the host verifies every token.
        let exp = state.1.access_token.split('.').nth(1).and_then(|value| {
            use base64::Engine as _;
            let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(value)
                .ok()?;
            serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()?
                .get("exp")?
                .as_u64()
        });
        let epoch = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs();
        if exp.is_some_and(|exp| exp <= epoch + 30)
            || (exp.is_none() && state.0.elapsed() >= Duration::from_secs(240))
        {
            let response = self
                .http
                .post(format!("{API}/user_management/authenticate"))
                .form(&[
                    ("grant_type", "refresh_token"),
                    ("client_id", &self.id),
                    ("refresh_token", &state.1.refresh_token),
                ])
                .send()
                .await?;
            ensure!(
                response.status().is_success(),
                "could not refresh WorkOS session; reconnect to sign in again"
            );
            *state = (
                Instant::now(),
                response
                    .json()
                    .await
                    .context("invalid WorkOS refresh response")?,
            );
        }
        Ok(state.1.access_token.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requires_explicit_subject_and_matching_app_without_impersonation() {
        let policy = Policy {
            client_id: "client_hey".into(),
            allowed_subjects: ["user_owner".into()].into(),
        };
        assert!(validate_policy(&policy));
        let mut claims = Claims {
            sub: "user_owner".into(),
            client_id: "client_hey".into(),
            sid: "session_1".into(),
            act: None,
        };
        assert!(allowed(&policy, &claims));
        claims.act = Some(serde_json::json!({"sub":"admin"}));
        assert!(!allowed(&policy, &claims));
        claims.act = None;
        claims.client_id = "client_other".into();
        assert!(!allowed(&policy, &claims));
        claims.client_id = "client_hey".into();
        claims.sub = "user_uninvited".into();
        assert!(!allowed(&policy, &claims));
    }
}
