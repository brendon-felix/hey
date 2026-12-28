/* -------------------------------------------------------------------------- */
/*                                 copilot.rs                                 */
/* -------------------------------------------------------------------------- */

//! GitHub Copilot as a vendor. Its API takes a session token that lasts
//! about half an hour, exchanged for a GitHub token, so models are connected
//! with a client that signs every request with the current session.

use std::collections::HashMap;
use std::future::Future;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use http::header::{AUTHORIZATION, HeaderValue};
use http::{Request, Uri};
use rig_core::catalog::{Catalog, ModelFacts, ModelSpec};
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
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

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
    let session = session()?;
    let config = model_config(base_url.as_deref());
    let scope = saved_scope(&config);
    let cache = cache_file().ok().and_then(read_cache);
    let current = match cache.as_ref() {
        Some((Cache::Scoped(cache), fresh)) if Some(&cache.scope) == scope.as_ref() => {
            Some((&cache.models, *fresh))
        }
        _ => None,
    };
    if !current.is_some_and(|(_, fresh)| fresh)
        && let Ok(runtime) = tokio::runtime::Handle::try_current()
    {
        runtime.spawn(async move {
            let _ = tokio::time::timeout(Duration::from_secs(5), refresh_metadata(base_url)).await;
        });
    }
    let metadata = current.and_then(|(models, _)| models.get(id));
    let endpoints = metadata
        .and_then(|model| model.endpoints.as_deref())
        .or_else(|| {
            // The old cache had no endpoint or account scope. Use it only as a
            // routing hint for the default URL until an authenticated refresh.
            if config.base_url == DIALECT.base_url
                && let Some((Cache::Legacy(models), _)) = &cache
            {
                return models.get(id).map(Vec::as_slice);
            }
            None
        });
    let fresh_metadata = current.filter(|(_, fresh)| *fresh).and(metadata);
    Ok(Model::new(model_wire(config, id, endpoints, fresh_metadata), session).into())
}

fn model_config(base_url: Option<&str>) -> OpenAIConfig {
    let config = OpenAIConfig::with_key(&DIALECT, UNSIGNED);
    match base_url {
        Some(url) => config.with_base_url(url),
        None => config,
    }
}

fn model_wire(
    config: OpenAIConfig,
    id: &str,
    endpoints: Option<&[String]>,
    metadata: Option<&ModelMetadata>,
) -> OpenAiWire {
    // Some models list `/chat/completions` yet answer there with
    // `no_available_model_endpoints`, so `/responses` wins when listed.
    let responses = endpoints.map_or_else(
        || guess_responses(id),
        |paths| paths.iter().any(|p| p == "/responses"),
    );
    let wire = OpenAiWire::new(
        config.with_route(if responses {
            Route::Responses
        } else {
            Route::Chat
        }),
        id,
    );
    let Some(metadata) = metadata.filter(|meta| meta.has_limits()) else {
        return wire;
    };
    let Some(provider) = ProviderId::catalog(VENDOR) else {
        return wire;
    };
    let mut spec = Catalog::builtin()
        .get_exact(provider, id)
        .cloned()
        .unwrap_or_else(|| {
            let mut spec = ModelSpec::new(provider, id);
            // Preserve the Copilot chat wire's image handling for unknown IDs.
            spec.input.image = true;
            spec
        });
    spec.max_input_tokens = metadata.input.or(spec.max_input_tokens);
    spec.context_window = metadata.context.or(spec.context_window);
    spec.max_output_tokens = metadata.output.or(spec.max_output_tokens);
    wire.with_facts(ModelFacts::new(spec))
}

#[derive(Default, Deserialize, Serialize)]
struct ModelMetadata {
    endpoints: Option<Vec<String>>,
    input: Option<u32>,
    context: Option<u32>,
    output: Option<u32>,
}

impl ModelMetadata {
    fn has_limits(&self) -> bool {
        self.input.is_some() || self.context.is_some() || self.output.is_some()
    }
}

#[derive(Deserialize, Serialize)]
struct ScopedCache {
    scope: [u8; 32],
    models: HashMap<String, ModelMetadata>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Cache {
    Scoped(ScopedCache),
    Legacy(HashMap<String, Vec<String>>),
}

fn cache_file() -> Result<PathBuf> {
    Ok(config::data_dir()?.join("copilot-endpoints.json"))
}

fn read_cache(path: PathBuf) -> Option<(Cache, bool)> {
    let file = std::fs::File::open(path).ok()?;
    let fresh = file
        .metadata()
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.elapsed().ok())
        .is_some_and(|age| age <= Duration::from_secs(24 * 3600));
    let cache = serde_json::from_reader(std::io::BufReader::new(file)).ok()?;
    Some((cache, fresh))
}

/// Rig's Copilot AuthContext does not expose an account ID. Read only the
/// non-secret session endpoint and sign-in fingerprint from rig 0.46's
/// saved record. If its shape changes, the cache is not trusted.
fn saved_scope(config: &OpenAIConfig) -> Option<[u8; 32]> {
    let file = std::fs::File::open(record().ok()?).ok()?;
    cache_scope(config, std::io::BufReader::new(file))
}

fn cache_scope(config: &OpenAIConfig, record: impl std::io::Read) -> Option<[u8; 32]> {
    #[derive(Deserialize)]
    struct Saved {
        bootstrap_token_fingerprint: String,
        endpoints: Option<Endpoints>,
    }
    #[derive(Deserialize)]
    struct Endpoints {
        api: Option<String>,
    }
    let saved: Saved = serde_json::from_reader(record).ok()?;
    if saved.bootstrap_token_fingerprint.is_empty() {
        return None;
    }
    let uri = models_uri(config, saved.endpoints.and_then(|urls| urls.api).as_deref())?;
    Some(Sha256::digest(format!("{}\n{uri}", saved.bootstrap_token_fingerprint)).into())
}

fn models_uri(config: &OpenAIConfig, session_base: Option<&str>) -> Option<Uri> {
    let uri = format!("{}/models", config.base_url.trim_end_matches('/'))
        .parse()
        .ok()?;
    at_session_base(&uri, session_base).unwrap_or(Ok(uri)).ok()
}

fn parse_metadata(value: &Value) -> HashMap<String, ModelMetadata> {
    let positive = |value: &Value| u32::try_from(value.as_u64()?).ok().filter(|n| *n != 0);
    value["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| {
            let id = model["id"].as_str().filter(|id| !id.is_empty())?;
            let endpoints = model["supported_endpoints"]
                .as_array()
                .map(|paths| {
                    paths
                        .iter()
                        .filter_map(|path| path.as_str().map(str::to_owned))
                        .collect::<Vec<_>>()
                })
                .filter(|paths| !paths.is_empty());
            let limits = &model["capabilities"]["limits"];
            let metadata = ModelMetadata {
                endpoints,
                input: positive(&limits["max_prompt_tokens"]),
                context: positive(&limits["max_context_window_tokens"]),
                output: positive(&limits["max_output_tokens"]),
            };
            (metadata.endpoints.is_some() || metadata.has_limits())
                .then(|| (id.to_owned(), metadata))
        })
        .collect()
}

/// Refreshes the cache from the API the completion session actually uses.
/// A failure leaves the last cache intact and never prevents a connection.
async fn refresh_metadata(base_url: Option<String>) {
    let Ok(session) = session() else { return };
    let config = model_config(base_url.as_deref());
    let scope = saved_scope(&config);
    let Ok(context) = session.auth.auth_context(&session.http).await else {
        return;
    };
    let Some(scope) = scope.filter(|scope| saved_scope(&config).as_ref() == Some(scope)) else {
        return;
    };
    let Some(uri) = models_uri(&config, context.api_base.as_deref()) else {
        return;
    };
    let Ok(request) = Request::get(uri)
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
    if !response.status().is_success() {
        return;
    }
    let Ok(body) = response.into_body().await else {
        return;
    };
    let Ok(value) = serde_json::from_slice(&body) else {
        return;
    };
    let models = parse_metadata(&value);
    if models.is_empty() || saved_scope(&config).as_ref() != Some(&scope) {
        return;
    }
    let Ok(path) = cache_file() else { return };
    let Some(dir) = path.parent() else { return };
    if let Ok(mut file) = tempfile::NamedTempFile::new_in(dir)
        && serde_json::to_writer(&mut file, &ScopedCache { scope, models }).is_ok()
    {
        let _ = file.persist(path);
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
    let config = model_config(base_url.as_deref());
    refresh_metadata(base_url).await;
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
            if let Some(tools) = tools.as_array_mut() {
                for tool in tools.iter_mut().filter(|tool| is_mcp_function(tool)) {
                    if tool["type"] == "function"
                        && let Some(schema) = tool.get_mut("parameters")
                        && allow_untyped_dictionary_values(schema)
                    {
                        tool["strict"] = Value::Bool(false);
                        changed = true;
                    }
                }
            }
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
        set_body(request, bytes);
    }
}

fn set_body(request: &mut Request<Bytes>, bytes: Vec<u8>) {
    request.headers_mut().remove(http::header::CONTENT_LENGTH);
    *request.body_mut() = Bytes::from(bytes);
}

fn is_mcp_function(function: &Value) -> bool {
    function["name"]
        .as_str()
        .is_some_and(|name| name.starts_with(crate::mcp::PREFIX))
}

/// JSON Schema's empty dictionary value schema means `true`, but Responses
/// rejects the object spelling because it has no `type`. Walk schema positions
/// only, not example values or property names.
fn allow_untyped_dictionary_values(schema: &mut Value) -> bool {
    let Some(schema) = schema.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some(values) = schema.get_mut("additionalProperties")
        && values.as_object().is_some_and(|map| map.is_empty())
    {
        *values = Value::Bool(true);
        changed = true;
    }
    for key in [
        "properties",
        "patternProperties",
        "$defs",
        "definitions",
        "dependentSchemas",
    ] {
        if let Some(map) = schema.get_mut(key).and_then(Value::as_object_mut) {
            for child in map.values_mut() {
                changed |= allow_untyped_dictionary_values(child);
            }
        }
    }
    for key in ["allOf", "anyOf", "oneOf", "prefixItems", "items"] {
        if let Some(items) = schema.get_mut(key).and_then(Value::as_array_mut) {
            for child in items {
                changed |= allow_untyped_dictionary_values(child);
            }
        }
    }
    for key in [
        "items",
        "additionalProperties",
        "contains",
        "not",
        "if",
        "then",
        "else",
    ] {
        if let Some(child) = schema.get_mut(key) {
            changed |= allow_untyped_dictionary_values(child);
        }
    }
    changed
}

/// Drop only the named MCP function from an automatically chosen tool set.
/// Keep the transcript and `mcp_call` gateway, including its permission checks.
fn omit_rejected_mcp(request: &mut Request<Bytes>, error: &http_client::Error) -> Option<String> {
    if error.non_success_status()? != http::StatusCode::BAD_REQUEST {
        return None;
    }
    let path = request.uri().path();
    let responses = path.ends_with("/responses");
    if !responses && !path.ends_with("/chat/completions") {
        return None;
    }
    let reply: Value = serde_json::from_str(error.non_success_body()?).ok()?;
    let (name, _) = reply["error"]["message"]
        .as_str()?
        .strip_prefix("Invalid schema for function '")?
        .split_once("':")?;
    let mut body: Value = serde_json::from_slice(request.body()).ok()?;
    if body
        .get("tool_choice")
        .is_some_and(|choice| !choice.is_null() && choice != "auto")
    {
        return None;
    }
    let tools = body["tools"].as_array_mut()?;
    let index = tools.iter().position(|tool| {
        let function = if responses { tool } else { &tool["function"] };
        tool["type"] == "function" && is_mcp_function(function) && function["name"] == name
    })?;
    tools.remove(index);
    for tool in tools.iter_mut().filter(|tool| tool["type"] == "function") {
        let function = if responses {
            tool
        } else if let Some(function) = tool.get_mut("function") {
            function
        } else {
            continue;
        };
        if function["name"] == crate::mcp::deferred::CALL
            && let Some(description) = function["description"].as_str()
        {
            function["description"] = format!(
                "{description}\nThe direct alias `{name}` is unavailable. Use this gateway with the server and tool from its discovery result instead."
            ).into();
        }
    }
    if tools.is_empty() {
        let body = body.as_object_mut()?;
        body.remove("tools");
        body.remove("tool_choice");
        body.remove("parallel_tool_calls");
    }
    set_body(request, serde_json::to_vec(&body).ok()?);
    Some(name.to_owned())
}

/// Retry a rejected request before rig sees a response or can dispatch tools.
#[allow(clippy::result_large_err)] // Keep the transport's original status, headers, and body.
async fn send_completion<T, Send, Sent>(
    mut request: Request<Bytes>,
    mut send: Send,
) -> http_client::Result<T>
where
    Send: FnMut(Request<Bytes>) -> Sent,
    Sent: Future<Output = http_client::Result<T>>,
{
    const MAX_SCHEMA_RETRIES: usize = 4;
    for _ in 0..MAX_SCHEMA_RETRIES {
        match send(request.clone()).await {
            Err(error) => match omit_rejected_mcp(&mut request, &error) {
                Some(tool) => {
                    tracing::warn!(%tool, "Copilot rejected an MCP schema; retrying without its direct definition")
                }
                None => return Err(error),
            },
            ok => return ok,
        }
    }
    send(request).await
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
    at_session_base(uri, context.api_base.as_deref())
}

fn at_session_base(
    uri: &Uri,
    session_base: Option<&str>,
) -> Option<Result<Uri, http::uri::InvalidUri>> {
    let base = session_base?;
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
            send_completion(request, |request| session.http.send(request)).await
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
            send_completion(request, |request| self.http.send_streaming(request)).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn metadata_keeps_distinct_limits_even_without_endpoints() {
        let models = parse_metadata(&json!({"data": [
            {"id": "example", "capabilities": {"limits": {
                "max_prompt_tokens": 175_000,
                "max_context_window_tokens": 200_000,
                "max_output_tokens": 20_000,
            }}},
            {"id": "invalid", "supported_endpoints": ["/responses", 42], "capabilities": {"limits": {
                "max_prompt_tokens": "123",
                "max_context_window_tokens": 4_294_967_296_u64,
                "max_output_tokens": 0,
            }}},
            {"supported_endpoints": ["/responses"]}
        ]}));
        let model = &models["example"];
        assert_eq!(
            (model.input, model.context, model.output),
            (Some(175_000), Some(200_000), Some(20_000))
        );
        assert!(model.endpoints.is_none());
        assert!(!models["invalid"].has_limits());
        assert_eq!(
            models["invalid"].endpoints.as_deref().unwrap(),
            ["/responses"]
        );
        assert_eq!(models.len(), 2);
    }

    #[test]
    fn a_route_that_takes_no_thinking_level_says_so_before_a_request() {
        use crate::config::Thinking;
        let connected = |path: &str| {
            let wire = model_wire(model_config(None), "unknown", Some(&[path.into()]), None);
            let model: DynModel<Completion> = Model::new(wire, rig_reqwest::shared()).into();
            crate::agent::Model::scripted("copilot/unknown", model)
        };
        assert_eq!(
            connected("/chat/completions")
                .refuses(Thinking::High)
                .as_deref(),
            Some("unverified for copilot")
        );
        assert_eq!(connected("/responses").refuses(Thinking::High), None);
    }

    #[test]
    fn metadata_binds_the_exact_connected_spec_on_either_route() {
        let metadata = ModelMetadata {
            input: Some(175_000),
            ..ModelMetadata::default()
        };
        for path in ["/responses", "/chat/completions"] {
            let wire = model_wire(
                model_config(None),
                "unknown",
                Some(&[path.into()]),
                Some(&metadata),
            );
            assert_eq!(
                matches!(wire, OpenAiWire::Responses(_)),
                path == "/responses"
            );
            let model: DynModel<Completion> = Model::new(wire, rig_reqwest::shared()).into();
            let spec = model.spec().unwrap();
            assert_eq!(spec.reference(), "copilot/unknown");
            assert_eq!(spec.input_limit(), Some(175_000));
            assert_eq!(spec.context_window, None);
            assert!(spec.input.image);
        }
        let wire = model_wire(model_config(None), "unknown", None, None);
        let model: DynModel<Completion> = Model::new(wire, rig_reqwest::shared()).into();
        assert!(model.spec().is_none());
    }

    #[test]
    fn legacy_cache_is_routing_only_and_new_cache_retains_scope() {
        let legacy = serde_json::from_value::<Cache>(json!({"example": ["/responses"]})).unwrap();
        assert!(matches!(legacy, Cache::Legacy(models) if models["example"] == ["/responses"]));
        let cache = ScopedCache {
            scope: [7; 32],
            models: parse_metadata(
                &json!({"data": [{"id": "example", "capabilities": {"limits": {"max_prompt_tokens": 175_000}}}]}),
            ),
        };
        let loaded: Cache = serde_json::from_value(serde_json::to_value(cache).unwrap()).unwrap();
        assert!(
            matches!(loaded, Cache::Scoped(cache) if cache.scope == [7; 32] && cache.models["example"].input == Some(175_000))
        );
    }

    #[test]
    fn metadata_uses_the_same_session_endpoint_as_requests() {
        let plan = Some("https://api.individual.githubcopilot.com/");
        assert_eq!(
            models_uri(&model_config(None), plan).unwrap(),
            "https://api.individual.githubcopilot.com/models"
        );
        assert_eq!(
            models_uri(&model_config(Some("https://example.test/api/")), plan).unwrap(),
            "https://example.test/api/models"
        );
    }

    #[test]
    fn metadata_scope_changes_with_sign_in_or_endpoint() {
        let default = model_config(None);
        let custom = model_config(Some("https://example.test/api"));
        let first = br#"{"bootstrap_token_fingerprint":"first"}"#.as_slice();
        let second = br#"{"bootstrap_token_fingerprint":"second"}"#.as_slice();
        let plan = br#"{"bootstrap_token_fingerprint":"first","endpoints":{"api":"https://api.individual.githubcopilot.com"}}"#.as_slice();
        let scope = cache_scope(&default, first).unwrap();
        assert_ne!(Some(scope), cache_scope(&default, second));
        assert_ne!(Some(scope), cache_scope(&default, plan));
        assert_ne!(Some(scope), cache_scope(&custom, first));
        assert_eq!(cache_scope(&default, br#"{}"#.as_slice()), None);
    }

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
    fn responses_accept_unconstrained_mcp_dictionary_values() {
        let body = json!({"tools":[{
            "type":"function", "name":"mcp__workos__query_3d030aeea03577860a20da31",
            "strict":false, "parameters":{
                "type":"object", "properties":{
                    "variables":{"type":"object", "properties":{}, "additionalProperties":{}},
                    "typed":{"type":"object", "properties":{}, "additionalProperties":{"type":"string"}}
                },
                "additionalProperties":false
            }
        }]});
        let sent = adapted("/responses", body.clone());
        let mut expected = body.clone();
        expected["tools"][0]["parameters"]["properties"]["variables"]["additionalProperties"] =
            json!(true);
        assert_eq!(sent, expected);
        assert_eq!(adapted("/chat/completions", body.clone()), body);
    }

    fn invalid_schema(name: &str, status: http::StatusCode) -> http_client::Error {
        http_client::Error::non_success_with_details(
            status,
            http::HeaderMap::new(),
            json!({"error":{
                "message": format!("Invalid schema for function '{name}': At schema path /properties/variables/additionalProperties, schema must specify a type"),
                "code":"invalid_request_body"
            }}).to_string(),
        )
    }

    #[tokio::test]
    async fn rejected_mcp_schemas_retry_the_same_completion_with_the_gateway() {
        let input = json!([{"role":"user","content":"look up the organization"}]);
        let body = json!({"input":input,"tools":[
            {"type":"function","name":"mcp__workos__query"},
            {"type":"function","name":"mcp__other__find"},
            {"type":"function","name":"read"},
            {"type":"function","name":"mcp_call","description":"Call a discovered tool."}
        ]});
        let request = Request::post("/responses")
            .header(http::header::CONTENT_LENGTH, body.to_string().len())
            .body(Bytes::from(body.to_string()))
            .unwrap();
        let mut sent = Vec::new();
        let reply = send_completion(request, |request| {
            let response = match sent.len() {
                0 => Err(invalid_schema(
                    "mcp__workos__query",
                    http::StatusCode::BAD_REQUEST,
                )),
                1 => Err(invalid_schema(
                    "mcp__other__find",
                    http::StatusCode::BAD_REQUEST,
                )),
                _ => Ok("continued"),
            };
            if !sent.is_empty() {
                assert!(!request.headers().contains_key(http::header::CONTENT_LENGTH));
            }
            sent.push(serde_json::from_slice::<Value>(request.body()).unwrap());
            std::future::ready(response)
        })
        .await
        .unwrap();
        assert_eq!(reply, "continued");
        assert_eq!(sent.len(), 3);
        assert!(sent.iter().all(|body| body["input"] == input));
        assert_eq!(sent[1]["tools"][0]["name"], "mcp__other__find");
        assert_eq!(sent[2]["tools"][0], body["tools"][2]);
        let gateway = &sent[2]["tools"][1];
        assert_eq!(gateway["name"], "mcp_call");
        let description = gateway["description"].as_str().unwrap();
        assert!(
            description.contains("mcp__workos__query") && description.contains("mcp__other__find")
        );
        assert_eq!(sent[2]["tools"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn schema_retry_does_not_remove_builtins_or_override_tool_choice() {
        let body = json!({"tools":[
            {"type":"function","function":{"name":"mcp__workos__query"}},
            {"type":"function","function":{"name":"read"}}
        ]});
        let original = Request::post("/chat/completions")
            .body(Bytes::from(body.to_string()))
            .unwrap();
        for (name, status) in [
            ("read", http::StatusCode::BAD_REQUEST),
            ("mcp__missing", http::StatusCode::BAD_REQUEST),
            ("mcp__workos__query", http::StatusCode::TOO_MANY_REQUESTS),
        ] {
            let mut request = original.clone();
            assert!(omit_rejected_mcp(&mut request, &invalid_schema(name, status)).is_none());
            assert_eq!(request.body(), original.body());
        }
        let error = invalid_schema("mcp__workos__query", http::StatusCode::BAD_REQUEST);
        let mut required = body.clone();
        required["tool_choice"] = json!("required");
        let mut request = original.clone().map(|_| Bytes::from(required.to_string()));
        assert!(omit_rejected_mcp(&mut request, &error).is_none());
        let mut request = original;
        assert_eq!(
            omit_rejected_mcp(&mut request, &error).as_deref(),
            Some("mcp__workos__query")
        );
        let sent: Value = serde_json::from_slice(request.body()).unwrap();
        assert_eq!(sent["tools"], json!([body["tools"][1]]));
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
