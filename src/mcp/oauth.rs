//! Explicit browser sign-in for configured Streamable HTTP MCP servers.
mod store;

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::{
    Router,
    extract::RawQuery,
    http::{HeaderMap, StatusCode, header},
    routing::get,
};
use rmcp::transport::auth::{
    AuthClient, AuthorizationManager, AuthorizationRequest, AuthorizationSession, CredentialStore,
};
use serde::{Deserialize, Serialize};
use tokio::{net::TcpListener, sync::oneshot};
use url::Url;

use crate::config::{Config, McpServer, McpTransport, expand, expand_headers};
use store::Store;

const CALLBACK: &str = "/oauth/callback";
const FLOW_TIMEOUT: Duration = Duration::from_secs(300);
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) fn endpoint(raw: &str) -> Result<Url> {
    let url = Url::parse(&expand(raw)?).map_err(|_| anyhow!("invalid MCP OAuth server URL"))?;
    ensure!(
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "MCP OAuth requires a HTTPS URL without user info or fragments"
    );
    Ok(url)
}

fn http() -> Result<reqwest::Client> {
    // Never redirect a request carrying an access token to another endpoint.
    Ok(reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()?)
}

pub(super) async fn authenticated(
    name: &str,
    url: &Url,
    headers: &BTreeMap<String, String>,
) -> Result<AuthClient<reqwest::Client>> {
    let store = Store::new(name, url)?;
    let guidance = || anyhow!("MCP OAuth credentials unavailable; run `/mcp-login {name}` in hey");
    if !store
        .load()
        .await?
        .is_some_and(|stored| stored.token_response.is_some())
    {
        return Err(guidance());
    }
    let mut manager = AuthorizationManager::new(url.clone())
        .await
        .map_err(|_| anyhow!("could not initialize MCP OAuth"))?;
    // Discovery must use the same challenge as login, including when the server
    // publishes metadata only at a URL advertised in WWW-Authenticate.
    discover(&mut manager, url, headers).await?;
    // The SDK can clear credentials on an issuer change. Serialize that write
    // with login, logout and refresh.
    let _guard = store.acquire_refresh_guard().await?;
    manager.set_credential_store(store);
    if !manager
        .initialize_from_store()
        .await
        .map_err(|_| anyhow!("could not restore MCP OAuth credentials"))?
    {
        return Err(guidance());
    }
    Ok(AuthClient::new(http()?, manager))
}

async fn discover(
    manager: &mut AuthorizationManager,
    url: &Url,
    headers: &BTreeMap<String, String>,
) -> Result<()> {
    let response = http()?.post(url.clone())
        .headers(expand_headers::<reqwest::header::HeaderMap>(headers)?)
        .header(reqwest::header::ACCEPT, "application/json, text/event-stream")
        .json(&serde_json::json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"hey","version":env!("CARGO_PKG_VERSION")}
        }})).send().await.map_err(|_| anyhow!("could not contact the MCP server"))?;
    let status = response.status();
    let challenge = response
        .headers()
        .get(reqwest::header::WWW_AUTHENTICATE)
        .and_then(|value| value.to_str().ok());
    let metadata = manager
        .resolve_metadata_from_challenge(challenge)
        .await
        .map_err(|_| {
            anyhow!("could not discover MCP OAuth metadata (MCP endpoint returned {status})")
        })?;
    ensure!(
        metadata.source.is_discovered(),
        "the MCP server did not advertise OAuth metadata (MCP endpoint returned {status})"
    );
    manager.set_metadata(metadata.metadata);
    Ok(())
}

fn configured(server: &McpServer) -> Result<Url> {
    match &server.transport {
        McpTransport::Http {
            url, oauth: true, ..
        } => endpoint(url),
        _ => bail!("set `oauth = true` on the HTTP MCP server first"),
    }
}

fn find<'a>(config: &'a Config, name: &str) -> Result<&'a McpServer> {
    config
        .mcp_servers
        .get(name)
        .context("no MCP server by that name on this machine")
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Begin {
    pub name: String,
    pub port: u16,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Complete {
    pub name: String,
    pub query: String,
}

/// The host keeps the SDK session (including the PKCE verifier) in memory.
/// Neither the client nor the browser receives MCP credentials.
struct Pending {
    session: AuthorizationSession,
    state: String,
    url: Url,
    store: Store,
    expires: Instant,
}

impl Pending {
    async fn start(server: &McpServer, request: &Begin) -> Result<(Self, Url)> {
        let url = configured(server)?;
        let McpTransport::Http {
            headers,
            oauth_scopes,
            ..
        } = &server.transport
        else {
            unreachable!()
        };
        let redirect = redirect(request.port)?;
        let store = Store::new(&request.name, &url)?;
        let session = tokio::time::timeout(EXCHANGE_TIMEOUT, async {
            let mut manager = AuthorizationManager::new(url.clone())
                .await
                .map_err(|_| anyhow!("could not initialize MCP OAuth"))?;
            discover(&mut manager, &url, headers).await?;
            manager.set_credential_store(store.clone());
            let request = AuthorizationRequest::new(&redirect)
                .with_client_name("hey")
                .with_application_type("native")
                .with_initial_scope_selection()
                .with_scopes(oauth_scopes.iter().cloned());
            AuthorizationSession::new(manager, request)
                .await
                .map_err(|_| anyhow!("MCP OAuth client registration or authorization setup failed"))
        })
        .await
        .context("timed out setting up MCP OAuth")??;
        let auth_url = Url::parse(session.get_authorization_url())
            .map_err(|_| anyhow!("invalid OAuth authorization URL"))?;
        let state = authorization_state(&auth_url)?;
        Ok((
            Self {
                session,
                state,
                url,
                store,
                expires: Instant::now() + FLOW_TIMEOUT,
            },
            auth_url,
        ))
    }

    async fn complete(self, query: &str) -> Result<()> {
        ensure!(Instant::now() < self.expires, "MCP OAuth sign-in timed out");
        ensure!(valid_callback(query, &self.state), "invalid OAuth callback");
        ensure!(
            !url::form_urlencoded::parse(query.as_bytes()).any(|(key, _)| key == "error"),
            "OAuth sign-in was declined or failed at the provider"
        );
        tokio::time::timeout(EXCHANGE_TIMEOUT, async {
            let _guard = self.store.acquire_refresh_guard().await?;
            self.session
                .handle_callback_url(&format!("{}?{query}", self.session.redirect_uri))
                .await
                .map_err(|_| anyhow!("OAuth callback validation or token exchange failed"))?;
            Ok(())
        })
        .await
        .context("MCP OAuth token exchange timed out")?
    }
}

#[derive(Default)]
pub(crate) struct Logins(Mutex<BTreeMap<String, Pending>>);

impl Logins {
    pub async fn start(&self, server: &McpServer, request: Begin) -> Result<Url> {
        let (login, url) = Pending::start(server, &request).await?;
        let mut pending = self.lock();
        pending.retain(|_, login| Instant::now() < login.expires);
        ensure!(
            pending.len() < 32 || pending.contains_key(&request.name),
            "too many pending MCP sign-ins"
        );
        pending.insert(request.name, login);
        Ok(url)
    }

    pub async fn complete(&self, server: &McpServer, request: Complete) -> Result<()> {
        let url = configured(server)?;
        let login = {
            let mut pending = self.lock();
            pending.retain(|_, login| Instant::now() < login.expires);
            let login = pending
                .get(&request.name)
                .context("no pending MCP sign-in; start again with /mcp-login")?;
            ensure!(
                login.url == url,
                "MCP server changed during sign-in; start again with /mcp-login"
            );
            ensure!(
                valid_callback(&request.query, &login.state),
                "invalid OAuth callback; check that you are using the latest sign-in link"
            );
            // Consume only a matching callback, once, before exchanging its code.
            pending.remove(&request.name).expect("login just checked")
        };
        login.complete(&request.query).await
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, Pending>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

fn redirect(port: u16) -> Result<String> {
    ensure!(port != 0, "invalid MCP OAuth callback port");
    Ok(format!("http://{}:{port}{CALLBACK}", Ipv4Addr::LOCALHOST))
}

fn authorization_state(url: &Url) -> Result<String> {
    ensure!(
        url.scheme() == "https"
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.fragment().is_none(),
        "invalid OAuth authorization URL"
    );
    let mut states = url.query_pairs().filter(|(k, _)| k == "state");
    let (_, state) = states
        .next()
        .filter(|(_, s)| !s.is_empty())
        .context("OAuth authorization URL has no state")?;
    ensure!(
        states.next().is_none(),
        "OAuth authorization URL has multiple states"
    );
    Ok(state.into_owned())
}

/// The browser always calls back to the machine where the user ran hey.
/// In remote mode the client relays the query via the authenticated hey API.
pub(crate) struct Browser(TcpListener);

impl Browser {
    pub async fn bind(port: u16) -> Result<Self> {
        Ok(Self(
            TcpListener::bind((Ipv4Addr::LOCALHOST, port))
                .await
                .context("bind MCP OAuth callback")?,
        ))
    }

    pub fn port(&self) -> Result<u16> {
        Ok(self.0.local_addr()?.port())
    }

    pub async fn receive(self, auth_url: Url, open_browser: bool) -> Result<String> {
        let expected_state = authorization_state(&auth_url)?;
        let authority = self.0.local_addr()?.to_string();
        let (send, receive) = oneshot::channel::<String>();
        let send = Arc::new(Mutex::new(Some(send)));
        let expected_host = authority.clone();
        let app = Router::new().route(
            CALLBACK,
            get(
                move |headers: HeaderMap, RawQuery(query): RawQuery| async move {
                    let response = if headers
                        .get(header::HOST)
                        .is_some_and(|host| host == expected_host.as_str())
                        && let Some(query) = query.filter(|q| valid_callback(q, &expected_state))
                    {
                        match send
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .take()
                        {
                            Some(send) => {
                                let _ = send.send(query);
                                (
                                    StatusCode::OK,
                                    "Callback received. Check hey for the sign-in result.",
                                )
                            }
                            _ => (StatusCode::CONFLICT, "OAuth callback already received."),
                        }
                    } else {
                        (StatusCode::BAD_REQUEST, "Invalid OAuth callback.")
                    };
                    (
                        [
                            (header::CACHE_CONTROL, "no-store"),
                            (header::REFERRER_POLICY, "no-referrer"),
                        ],
                        response,
                    )
                },
            ),
        );
        let (stop, stopped) = oneshot::channel();
        let server = axum::serve(self.0, app).with_graceful_shutdown(async {
            let _ = stopped.await;
        });
        let mut server = std::pin::pin!(server.into_future());
        let callback = async {
            let auth_url_for_browser = auth_url.to_string();
            let opened = open_browser
                && tokio::task::spawn_blocking(move || open::that_detached(auth_url_for_browser))
                    .await
                    .is_ok_and(|result| result.is_ok());
            if opened {
                eprintln!(
                    "Finish signing in in your browser (five minutes). If it didn't open, visit:\n{auth_url}"
                );
            } else {
                eprintln!(
                    "Open this URL in a browser on the machine listening at {authority} (five minutes):\n{auth_url}"
                );
            }
            receive.await.context("OAuth callback listener stopped")
        };
        let result = tokio::select! {
            result = tokio::time::timeout(FLOW_TIMEOUT, callback) => result.context("MCP OAuth sign-in timed out"),
            result = &mut server => { result?; bail!("OAuth callback listener stopped"); },
        };
        let _ = stop.send(());
        let _ = tokio::time::timeout(Duration::from_secs(1), &mut server).await;
        result?
    }
}

pub(crate) async fn login(config: &Config, name: &str, port: Option<u16>) -> Result<()> {
    let server = find(config, name)?;
    let browser = Browser::bind(port.unwrap_or(0)).await?;
    let (login, url) = Pending::start(
        server,
        &Begin {
            name: name.into(),
            port: browser.port()?,
        },
    )
    .await?;
    // A fixed port may be forwarded over SSH; its browser need not be here.
    login
        .complete(&browser.receive(url, port.is_none()).await?)
        .await?;
    eprintln!("Signed in to MCP server {name}.");
    Ok(())
}

pub(crate) async fn logout(config: &Config, name: &str) -> Result<()> {
    let url = configured(find(config, name)?)?;
    let store = Store::new(name, &url)?;
    let _guard = store.acquire_refresh_guard().await?;
    store.clear().await?;
    eprintln!("Removed local OAuth credentials for MCP server {name}.");
    Ok(())
}

fn valid_callback(query: &str, expected_state: &str) -> bool {
    let (mut states, mut codes, mut errors, mut issuers) = (0, 0, 0, 0);
    for (name, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match name.as_ref() {
            "state" if value == expected_state => states += 1,
            "state" => return false,
            "code" if !value.is_empty() => codes += 1,
            "error" if !value.is_empty() => errors += 1,
            "iss" => issuers += 1,
            "code" | "error" => return false,
            _ => {}
        }
    }
    states == 1 && codes + errors == 1 && issuers <= 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn browser_accepts_a_callback_only_for_its_loopback_listener_and_state() {
        let browser = Browser::bind(0).await.unwrap();
        let callback = redirect(browser.port().unwrap()).unwrap();
        let authorization = Url::parse("https://example.com/authorize?state=here").unwrap();
        let listener = tokio::spawn(browser.receive(authorization, false));
        let http = reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let valid = format!("{callback}?code=example&state=here&iss=https%3A%2F%2Fexample.com");
        let bad_host = http
            .get(&valid)
            .header(header::HOST, "example.com")
            .send()
            .await
            .unwrap();
        assert_eq!(bad_host.status(), StatusCode::BAD_REQUEST);
        let bad_state = http
            .get(format!("{callback}?code=example&state=other"))
            .send()
            .await
            .unwrap();
        assert_eq!(bad_state.status(), StatusCode::BAD_REQUEST);
        let response = http.get(valid).send().await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::REFERRER_POLICY], "no-referrer");
        assert_eq!(
            listener.await.unwrap().unwrap(),
            "code=example&state=here&iss=https%3A%2F%2Fexample.com"
        );
    }

    #[tokio::test]
    async fn host_checks_server_and_state_before_consuming_a_pending_login() {
        let server = |url: &str| McpServer {
            transport: McpTransport::Http {
                url: url.into(),
                headers: BTreeMap::new(),
                oauth: true,
                oauth_scopes: Vec::new(),
            },
            tools: None,
            deferred: false,
        };
        let target = "https://example.com/mcp";
        let url = Url::parse(target).unwrap();
        let logins = Logins::default();
        let session = AuthorizationSession::for_scope_upgrade(
            AuthorizationManager::new(url.clone()).await.unwrap(),
            "https://example.com/authorize?state=here".into(),
            &redirect(12345).unwrap(),
        );
        logins.lock().insert(
            "docs".into(),
            Pending {
                session,
                state: "here".into(),
                store: Store::new("docs", &url).unwrap(),
                url,
                expires: Instant::now() + FLOW_TIMEOUT,
            },
        );
        let callback = |state| Complete {
            name: "docs".into(),
            query: format!("error=access_denied&state={state}"),
        };
        let err = logins
            .complete(&server("https://other.example.com/mcp"), callback("here"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("server changed"));
        let err = logins
            .complete(&server(target), callback("other"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("invalid OAuth callback"));
        let err = logins
            .complete(&server(target), callback("here"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("declined"));
        let err = logins
            .complete(&server(target), callback("here"))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("no pending MCP sign-in"));
    }

    #[test]
    fn browser_launch_requires_https_and_a_single_nonempty_state() {
        for url in [
            "file:///tmp/login?state=s",
            "http://example.com/?state=s",
            "https://example.com/?state=",
            "https://example.com/?state=s&state=s",
            "https://user@example.com/?state=s",
        ] {
            assert!(authorization_state(&Url::parse(url).unwrap()).is_err());
        }
        assert_eq!(
            authorization_state(&Url::parse("https://example.com/?state=s").unwrap()).unwrap(),
            "s"
        );
        assert!(redirect(0).is_err());
    }

    #[test]
    fn accepts_only_unambiguous_callbacks_for_this_login() {
        assert!(valid_callback("code=ok&state=a%2Bb", "a+b"));
        assert!(valid_callback("error=access_denied&state=state", "state"));
        for query in [
            "code=ok",
            "code=ok&state=other",
            "state=s&state=s&code=ok",
            "state=s&code=x&code=y",
            "state=s&code=x&error=y",
            "state=s&code=",
            "state=s&code=x&iss=a&iss=b",
        ] {
            assert!(!valid_callback(query, "s"), "{query}");
        }
    }

    #[test]
    fn oauth_endpoints_require_https_and_no_embedded_credentials() {
        assert!(endpoint("https://example.com/mcp?mode=native").is_ok());
        for url in [
            "http://example.com/mcp",
            "https://user:pass@example.com/mcp",
            "https://example.com/mcp#fragment",
        ] {
            assert!(endpoint(url).is_err());
        }
    }
}
