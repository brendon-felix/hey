/* -------------------------------------------------------------------------- */
/*                                 copilot.rs                                 */
/* -------------------------------------------------------------------------- */

//! GitHub Copilot as a vendor. Its API takes a session token that lasts
//! about half an hour, exchanged for a GitHub token, so models are connected
//! with a client that signs every request with the current session.

use std::future::Future;
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use http::header::{AUTHORIZATION, HeaderValue};
use http::{Request, Uri};
use rig_core::catalog::Catalog;
use rig_core::http_client::{
    self, Bytes, DynHttpClient, HttpClientExt, LazyBody, MultipartForm, Response, StreamingResponse,
};
use rig_core::model::ModelInfo;
use rig_core::operation::Completion;
use rig_core::providers::copilot::DIALECT;
use rig_core::providers::copilot::auth::{
    AuthContext, AuthSource, Authenticator, DeviceCodeHandler, FileTokenStore, TokenStore,
};
use rig_core::providers::copilot::model_listing::Models;
use rig_core::providers::openai::OpenAIConfig;
use rig_core::providers::openai::Route;
use rig_core::providers::openai::wire::OpenAiWire;
use rig_core::providers::registry::ConnectOptions;
use rig_core::providers::registry::ProviderId;
use rig_core::wasm_compat::WasmCompatSend;
use rig_core::{DynModel, Model};

use crate::config;

pub const VENDOR: &str = rig_core::providers::copilot::PROVIDER_NAME;

/// Where the Copilot dialect sends requests when no session names its own
/// endpoint; sessions name one per plan, such as
/// `api.individual.githubcopilot.com`.
const DEFAULT_HOST: &str = "api.githubcopilot.com";

/// Stands in for the session token while a model is connected; every
/// request is signed with the session current when it is sent.
const UNSIGNED: &str = "signed-per-request";

fn store() -> Result<FileTokenStore> {
    Ok(FileTokenStore::new(config::data_dir()?.join("auth")))
}

fn record() -> Result<PathBuf> {
    Ok(store()?.path(VENDOR))
}

pub fn signed_in() -> bool {
    record().is_ok_and(|path| path.exists())
}

/// Signs in to GitHub with a device code, replacing any earlier sign-in.
pub async fn login() -> Result<()> {
    let store = store()?;
    store
        .delete(VENDOR)
        .await
        .map_err(|error| anyhow::anyhow!("cannot remove the earlier sign-in: {error}"))?;
    let prompt = DeviceCodeHandler::new(|prompt| {
        println!(
            "Open {} and enter the code {}",
            prompt.verification_uri, prompt.user_code
        );
    });
    Authenticator::new(AuthSource::OAuth, store, prompt, true)
        .auth_context(&rig_reqwest::shared())
        .await
        .context("cannot sign in to GitHub Copilot")?;
    println!("Signed in to GitHub Copilot.");
    Ok(())
}

/// `options` signing each request with the session of the saved sign-in.
pub fn signed(options: ConnectOptions) -> Result<ConnectOptions> {
    Ok(options.api_key(UNSIGNED).http(session()?))
}

/// A completion model of the signed-in plan. Copilot serves OpenAI's newer
/// models only on `/responses`, which rig's Copilot dialect picks for `codex`
/// models alone, so the endpoints Copilot's `/models` lists for the model
/// decide here, or a guess by its name until they are known.
pub fn connect(id: &str, base_url: Option<String>) -> Result<DynModel<Completion>> {
    let stale = endpoints_file()
        .and_then(|path| Ok(std::fs::metadata(path)?.modified()?.elapsed()?))
        .map_or(true, |age| age > std::time::Duration::from_secs(24 * 3600));
    if stale && let Ok(runtime) = tokio::runtime::Handle::try_current() {
        runtime.spawn(refresh_endpoints(base_url.clone()));
    }
    let responses = match endpoints().and_then(|known| known.get(id).cloned()) {
        // Some models list `/chat/completions` yet answer there with
        // `no_available_model_endpoints`, so `/responses` wins when listed.
        Some(paths) => paths.iter().any(|p| p == "/responses"),
        None => guess_responses(id),
    };
    let mut config = OpenAIConfig::with_key(&DIALECT, UNSIGNED).with_route(match responses {
        true => Route::Responses,
        false => Route::Chat,
    });
    if let Some(url) = base_url {
        config = config.with_base_url(url);
    }
    Ok(Model::new(OpenAiWire::new(config, id), session()?).into())
}

/// Where the endpoints each model takes, as `/models` last listed them, are kept.
fn endpoints_file() -> Result<PathBuf> {
    Ok(config::data_dir()?.join("copilot-endpoints.json"))
}

fn endpoints() -> Option<std::collections::HashMap<String, Vec<String>>> {
    let text = std::fs::read_to_string(endpoints_file().ok()?).ok()?;
    serde_json::from_str(&text).ok()
}

/// Asks Copilot which endpoints each model takes and keeps the answer, so
/// `connect` routes by it. Fails quietly: routing then falls back to a guess.
pub async fn refresh_endpoints(base_url: Option<String>) {
    let Ok(session) = session() else { return };
    let Ok(context) = session.auth.auth_context(&session.http).await else {
        return;
    };
    let base = base_url
        .or(context.api_base.clone())
        .unwrap_or_else(|| format!("https://{DEFAULT_HOST}"));
    let url = format!("{}/models", base.trim_end_matches('/'));
    let Ok(request) = Request::get(url)
        .header(
            AUTHORIZATION,
            format!("Bearer {}", context.api_key.expose()),
        )
        .header("editor-version", "vscode/1.99")
        .header("copilot-integration-id", "vscode-chat")
        .body(Bytes::new())
    else {
        return;
    };
    let Ok(response) = session.http.send::<_, Bytes>(request).await else {
        return;
    };
    let Ok(body) = response.into_body().await else {
        return;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        return;
    };
    let mut known = std::collections::HashMap::new();
    for model in value["data"].as_array().into_iter().flatten() {
        let (Some(id), Some(paths)) = (
            model["id"].as_str(),
            model["supported_endpoints"].as_array(),
        ) else {
            continue;
        };
        let paths: Vec<String> = paths
            .iter()
            .filter_map(|p| p.as_str().map(str::to_owned))
            .collect();
        known.insert(id.to_owned(), paths);
    }
    if !known.is_empty()
        && let (Ok(path), Ok(text)) = (endpoints_file(), serde_json::to_string(&known))
    {
        let _ = std::fs::write(path, text);
    }
}

/// The route for a model `/models` has not described: OpenAI's newer models,
/// xAI's and Microsoft's take only `/responses` on Copilot; Claude, Gemini
/// and the older GPT-4 family take `/chat/completions`.
fn guess_responses(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    let chat = ["claude", "gemini", "gpt-4", "gpt-3"];
    if chat.iter().any(|prefix| lower.starts_with(prefix)) {
        return false;
    }
    lower.contains("codex")
        || ["gpt-5", "gpt-6", "gpt-7", "o1", "o3", "o4", "grok", "mai-"]
            .iter()
            .any(|prefix| lower.starts_with(prefix))
        || ProviderId::catalog(VENDOR)
            .and_then(|provider| Catalog::builtin().get_exact(provider, id))
            .and_then(|spec| spec.details.provider.as_ref())
            .is_some_and(|api| {
                api.shape.as_deref() == Some("responses")
                    || (api.shape.is_none() && api.npm.as_deref() == Some("@ai-sdk/openai"))
            })
}

/// The chat models the signed-in plan offers, at `base_url` when one is
/// configured.
pub async fn models(base_url: Option<String>) -> Result<Vec<ModelInfo>> {
    let config = OpenAIConfig::with_key(&DIALECT, UNSIGNED);
    let config = match base_url.clone() {
        Some(url) => config.with_base_url(url),
        None => config,
    };
    refresh_endpoints(base_url.clone()).await;
    let models = Model::new(Models::new(config), session()?).list().await?;
    Ok(models
        .into_iter()
        .filter(|model| model.r#type.as_deref().is_none_or(|kind| kind == "chat"))
        .collect())
}

fn session() -> Result<Session> {
    if !signed_in() {
        bail!("not signed in to GitHub Copilot: run `hey --login copilot`");
    }
    Ok(Session {
        http: rig_reqwest::shared(),
        auth: Authenticator::new(
            AuthSource::OAuth,
            store()?,
            DeviceCodeHandler::default(),
            false,
        ),
    })
}

/// Sends requests through `http`, each with the current Copilot session.
#[derive(Clone)]
struct Session {
    http: DynHttpClient,
    auth: Authenticator,
}

impl Session {
    // The error is rig's transport error, which every send returns anyway.
    #[allow(clippy::result_large_err)]
    async fn sign<T>(&self, mut request: Request<T>) -> http_client::Result<Request<T>> {
        let context = self.auth.auth_context(&self.http).await.map_err(|error| {
            http_client::Error::instance(std::io::Error::other(format!(
                "GitHub Copilot gave no session ({error}); run `hey --login copilot`"
            )))
        })?;
        let token = HeaderValue::from_str(&format!("Bearer {}", context.api_key.expose()))
            .map_err(http_client::Error::instance)?;
        request.headers_mut().insert(AUTHORIZATION, token);
        if let Some(uri) = rebased(request.uri(), &context) {
            *request.uri_mut() = uri.map_err(http_client::Error::instance)?;
        }
        Ok(request)
    }
}

/// Gives every object schema a `properties` map: Gemini rejects a tool
/// whose parameters are an object without one, as tools taking no
/// arguments have.
fn fill_properties(schema: &mut serde_json::Value) -> bool {
    let mut changed = false;
    match schema {
        serde_json::Value::Object(map) => {
            if map.get("type").and_then(|t| t.as_str()) == Some("object")
                && !map.contains_key("properties")
            {
                map.insert("properties".into(), serde_json::json!({}));
                changed = true;
            }
            for value in map.values_mut() {
                changed |= fill_properties(value);
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                changed |= fill_properties(item);
            }
        }
        _ => {}
    }
    changed
}

/// Adapts completion requests to Copilot: Claude needs plain system strings,
/// Gemini needs `properties` in tool schemas, and GPT on Responses needs an
/// explicit opt-in to return readable reasoning summaries.
fn adapt_completion(request: &mut Request<Bytes>) {
    let path = request.uri().path();
    let responses = path.ends_with("/responses");
    if !path.ends_with("/chat/completions") && !responses {
        return;
    }
    let Ok(mut body) = serde_json::from_slice::<serde_json::Value>(request.body()) else {
        return;
    };
    let mut changed = responses && request_reasoning_summary(&mut body);
    if let Some(tools) = body.get_mut("tools") {
        changed |= fill_properties(tools);
        if responses {
            changed |= object_gateway_arguments(tools);
        }
    }
    if let Some(messages) = body.get_mut("messages").and_then(|m| m.as_array_mut()) {
        for message in messages {
            if message["role"] != "system" {
                continue;
            }
            let Some(parts) = message["content"].as_array() else {
                continue;
            };
            let text: Vec<&str> = parts.iter().filter_map(|p| p["text"].as_str()).collect();
            message["content"] = text.join("\n\n").into();
            changed = true;
        }
    }
    if changed && let Ok(bytes) = serde_json::to_vec(&body) {
        *request.body_mut() = Bytes::from(bytes);
    }
}

/// The Responses strict schema closes all argument objects, so the
/// arbitrary payload of the gateway needs a non-strict function schema.
/// Keep strict validation for every other tool and validate the gateway
/// envelope at dispatch. The executor still accepts legacy JSON strings.
fn object_gateway_arguments(tools: &mut serde_json::Value) -> bool {
    use serde_json::json;

    let Some(gateway) = tools.as_array_mut().and_then(|tools| {
        tools
            .iter_mut()
            .find(|tool| tool["type"] == "function" && tool["name"] == crate::mcp::deferred::CALL)
    }) else {
        return false;
    };
    gateway["strict"] = json!(false);
    gateway["parameters"]["required"] = json!(["server", "tool", "arguments"]);
    gateway["parameters"]["properties"]["arguments"] = json!({
        "type": "object",
        "properties": {},
        "additionalProperties": true,
        "description": "Pass the fields returned by tool_search directly as a JSON object; use {} if none are needed."
    });
    gateway["description"] = json!(
        "Call a tool found by tool_search. Pass its parameters as a JSON object in arguments, not a quoted string. Use server builtin for hey's tools; outer machine selects the route."
    );
    true
}

/// Requests the provider's summary, not raw reasoning. Keep any explicit
/// summary setting and leave non-GPT models and disabled reasoning alone.
fn request_reasoning_summary(body: &mut serde_json::Value) -> bool {
    let supported = body["model"].as_str().is_some_and(|model| {
        ["gpt-5", "gpt-6", "gpt-7"]
            .iter()
            .any(|family| model.starts_with(family))
    });
    if !supported {
        return false;
    }
    let Some(body) = body.as_object_mut() else {
        return false;
    };
    let reasoning = body
        .entry("reasoning")
        .or_insert_with(|| serde_json::json!({}));
    let Some(reasoning) = reasoning.as_object_mut() else {
        return false;
    };
    if reasoning.get("effort").and_then(|value| value.as_str()) == Some("none")
        || reasoning.contains_key("summary")
    {
        return false;
    }
    reasoning.insert("summary".into(), "auto".into());
    true
}

/// `uri` at the session's endpoint, unless it was sent to another host than
/// Copilot's default, such as a configured `base_url`.
fn rebased(uri: &Uri, context: &AuthContext) -> Option<Result<Uri, http::uri::InvalidUri>> {
    let base = context.api_base.as_deref()?;
    (uri.host() == Some(DEFAULT_HOST)).then(|| {
        let path = uri.path_and_query().map_or("", |path| path.as_str());
        format!("{}{path}", base.trim_end_matches('/')).parse()
    })
}

impl HttpClientExt for Session {
    fn send<T, U>(
        &self,
        request: Request<T>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + WasmCompatSend + 'static
    where
        T: Into<Bytes> + WasmCompatSend,
        U: From<Bytes> + WasmCompatSend + 'static,
    {
        let session = self.clone();
        let request = request.map(Into::<Bytes>::into);
        async move {
            let mut request = request;
            adapt_completion(&mut request);
            let request = session.sign(request).await?;
            session.http.send(request).await
        }
    }

    fn send_multipart<U>(
        &self,
        request: Request<MultipartForm>,
    ) -> impl Future<Output = http_client::Result<Response<LazyBody<U>>>> + WasmCompatSend + 'static
    where
        U: From<Bytes> + WasmCompatSend + 'static,
    {
        let session = self.clone();
        async move {
            let request = session.sign(request).await?;
            session.http.send_multipart(request).await
        }
    }

    fn send_streaming<T>(
        &self,
        request: Request<T>,
    ) -> impl Future<Output = http_client::Result<StreamingResponse>> + WasmCompatSend
    where
        T: Into<Bytes> + WasmCompatSend,
    {
        let request = request.map(Into::<Bytes>::into);
        async move {
            let mut request = request;
            adapt_completion(&mut request);
            let request = self.sign(request).await?;
            self.http.send_streaming(request).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn adapted(path: &str, body: Value) -> Value {
        let mut request = Request::post(path)
            .body(Bytes::from(body.to_string()))
            .unwrap();
        adapt_completion(&mut request);
        serde_json::from_slice(request.body()).unwrap()
    }

    #[test]
    fn gpt_responses_request_summaries_without_changing_effort() {
        for reasoning in [None, Some(json!({"effort": "high"}))] {
            let mut body = json!({"model": "gpt-6.2-sol"});
            if let Some(reasoning) = reasoning {
                body["reasoning"] = reasoning;
            }
            let sent = adapted("/responses", body.clone());
            assert_eq!(sent["reasoning"]["summary"], "auto");
            assert_eq!(sent["reasoning"]["effort"], body["reasoning"]["effort"]);
        }
    }

    #[test]
    fn only_the_responses_gateway_relaxes_strict_arguments() {
        let body = json!({"tools":[
            {"type":"function","name":"mcp_call","strict":true,"parameters":{
                "type":"object","properties":{"arguments":{"type":"string"}}
            }},
            {"type":"function","name":"read","strict":true,"parameters":{
                "type":"object","properties":{"path":{"type":"string"}}
            }}
        ]});
        let sent = adapted("/responses", body.clone());
        let gateway = &sent["tools"][0];
        assert_eq!(gateway["strict"], false);
        assert_eq!(
            gateway["parameters"]["properties"]["arguments"]["type"],
            "object"
        );
        assert_eq!(sent["tools"][1], body["tools"][1]);
        assert_eq!(adapted("/chat/completions", body.clone()), body);
    }

    #[test]
    fn reasoning_summary_defaults_do_not_override_other_requests() {
        for (path, body) in [
            ("/chat/completions", json!({"model": "gpt-5-mini"})),
            ("/responses", json!({"model": "grok-test"})),
            (
                "/responses",
                json!({"model": "gpt-6.2-sol", "reasoning": {"effort": "none"}}),
            ),
            (
                "/responses",
                json!({"model": "gpt-6.2-sol", "reasoning": {"summary": null}}),
            ),
        ] {
            assert_eq!(adapted(path, body.clone()), body);
        }
    }
}
