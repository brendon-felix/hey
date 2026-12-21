//! Explicit browser sign-in for configured Streamable HTTP MCP servers.
mod store;

use std::collections::BTreeMap;
use std::net::Ipv4Addr;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use axum::{Router, extract::RawQuery, http::StatusCode, routing::get};
use rmcp::transport::auth::{
    AuthClient, AuthorizationManager, AuthorizationRequest, AuthorizationSession, CredentialStore,
};
use tokio::{net::TcpListener, sync::mpsc};
use url::Url;

use crate::config::{Config, McpTransport, expand, expand_headers};
use store::Store;

const CALLBACK: &str = "/oauth/callback";
const FLOW_TIMEOUT: Duration = Duration::from_secs(300);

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
    let guidance = || {
        anyhow!(
            "MCP OAuth credentials unavailable; run `hey --mcp-login {name}` on the machine running hey"
        )
    };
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

fn configured<'a>(config: &'a Config, name: &str) -> Result<(&'a McpTransport, Url)> {
    let server = config
        .mcp_servers
        .get(name)
        .context("no MCP server by that name on this machine")?;
    match &server.transport {
        transport @ McpTransport::Http {
            url, oauth: true, ..
        } => Ok((transport, endpoint(url)?)),
        _ => bail!("set `oauth = true` on the remote MCP server first"),
    }
}

pub(crate) async fn login(config: &Config, name: &str, port: u16) -> Result<()> {
    let (transport, url) = configured(config, name)?;
    let McpTransport::Http {
        headers,
        oauth_scopes,
        ..
    } = transport
    else {
        unreachable!()
    };
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .await
        .context("bind MCP OAuth callback")?;
    let redirect = format!("http://{}{CALLBACK}", listener.local_addr()?);
    let store = Store::new(name, &url)?;
    // Only the explicit CLI command contacts the browser/registration flow.
    let session = tokio::time::timeout(Duration::from_secs(30), async {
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

    let (send, mut receive) = mpsc::channel::<String>(1);
    let auth_url = Url::parse(session.get_authorization_url())
        .map_err(|_| anyhow!("invalid OAuth authorization URL"))?;
    let expected_state = auth_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .context("OAuth authorization URL has no state")?;
    let app = Router::new().route(
        CALLBACK,
        get(move |RawQuery(query): RawQuery| {
            let send = send.clone();
            let expected_state = expected_state.clone();
            async move {
                let Some(query) = query.filter(|q| valid_callback(q, &expected_state)) else {
                    return (StatusCode::BAD_REQUEST, "Invalid OAuth callback.");
                };
                if send.try_send(query).is_err() {
                    return (StatusCode::CONFLICT, "OAuth callback already received.");
                }
                (
                    StatusCode::OK,
                    "Callback received. Check the terminal for the sign-in result.",
                )
            }
        }),
    );
    // Let axum flush the browser response before the CLI exits.
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let server = axum::serve(listener, app).with_graceful_shutdown(async {
        let _ = stopped.await;
    });
    let mut server = std::pin::pin!(server.into_future());
    // Keep serving while the token exchange completes.
    let callback = async {
        let query = receive
            .recv()
            .await
            .context("OAuth callback listener stopped")?;
        ensure!(
            !url::form_urlencoded::parse(query.as_bytes()).any(|(key, _)| key == "error"),
            "OAuth sign-in was declined or failed at the provider"
        );
        let _guard = store.acquire_refresh_guard().await?;
        session
            .handle_callback_url(&format!("{redirect}?{query}"))
            .await
            .map_err(|_| anyhow!("OAuth callback validation or token exchange failed"))?;
        Ok::<_, anyhow::Error>(())
    };
    eprintln!(
        "Open this URL in your browser:\n{auth_url}\n\nWaiting for callback at {redirect} (five minutes)…"
    );
    let result = tokio::select! {
        result = tokio::time::timeout(FLOW_TIMEOUT, callback) => result.context("MCP OAuth sign-in timed out"),
        result = &mut server => { result?; bail!("OAuth callback listener stopped"); },
    };
    let _ = stop.send(());
    let _ = tokio::time::timeout(Duration::from_secs(1), &mut server).await;
    result??;
    eprintln!("Signed in to MCP server {name}.");
    Ok(())
}

pub(crate) async fn logout(config: &Config, name: &str) -> Result<()> {
    let (_, url) = configured(config, name)?;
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
