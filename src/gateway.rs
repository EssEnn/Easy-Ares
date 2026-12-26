use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::header::{HeaderMap, HeaderName, HeaderValue};
use axum::http::{Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::state::AppState;
use crate::store::FileData;

const BODY_LIMIT: usize = 64 * 1024 * 1024;

const HOP_BY_HOP: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "host",
    "content-length",
];

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/v1/models", get(list_models))
        .route("/v1/models/{id}", get(get_model))
        .route("/health", get(health))
        .fallback(proxy)
}

pub async fn list_models(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(error) = api_key_error(&state, &headers) {
        return error;
    }
    let data = state.store.snapshot();
    let ares = state.supervisor.client();
    let upstream = ares.models().await.ok();
    let upstream_data = upstream
        .as_ref()
        .and_then(|v| v.get("data"))
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let mut by_id = std::collections::HashMap::new();
    for model in upstream_data {
        if let Some(id) = model.get("id").and_then(|v| v.as_str()) {
            by_id.insert(id.to_owned(), model);
        }
    }
    let mut data_out = Vec::new();
    for config in data.favorite_configs() {
        data_out.push(favorite_json(
            &data,
            config,
            by_id.get(&config.id),
            upstream.is_some(),
            other_build(&state, &data, config),
        ));
    }
    data_out.sort_by(|a, b| {
        a.get("id")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .cmp(b.get("id").and_then(|v| v.as_str()).unwrap_or(""))
    });
    Json(json!({ "object": "list", "data": data_out })).into_response()
}

pub async fn get_model(
    State(state): State<AppState>,
    axum::extract::Path(id): axum::extract::Path<String>,
    headers: HeaderMap,
) -> Response {
    if let Some(error) = api_key_error(&state, &headers) {
        return error;
    }
    let data = state.store.snapshot();
    // By its id or an alias it is served under, as Ares finds a model.
    let Some(config) = data.favorite_configs().find(|c| {
        let served = served_as(&data, c);
        c.id == id || served.aliases.iter().any(|alias| alias.trim() == id)
    }) else {
        return openai_error(
            StatusCode::NOT_FOUND,
            "model_not_found",
            &format!("unknown model '{id}'"),
        );
    };
    let ares = state.supervisor.client();
    let upstream = ares.models().await.ok();
    let mut by_id = std::collections::HashMap::new();
    for model in upstream
        .as_ref()
        .and_then(|v| v.get("data"))
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
    {
        if let Some(id) = model.get("id").and_then(|v| v.as_str()) {
            by_id.insert(id.to_owned(), model.clone());
        }
    }
    Json(favorite_json(
        &data,
        config,
        by_id.get(&config.id),
        upstream.is_some(),
        other_build(&state, &data, config),
    ))
    .into_response()
}

/// The build a configuration runs on, when Ares runs another: it serves the
/// active configuration's build only.
fn other_build(state: &AppState, data: &FileData, config: &crate::store::Config) -> Option<String> {
    let follow = state.builds.active_id();
    let applied = data.applied_configs().iter().find(|c| c.id == config.id)?;
    let wanted = applied.build_on(follow.as_deref());
    let running = crate::store::running_build(
        data.applied_configs(),
        data.active.as_deref(),
        follow.as_deref(),
    );
    (wanted != running).then(|| wanted.unwrap_or_default())
}

/// The configuration as Ares has it: the applied copy, or the saved one
/// before its first apply.
fn served_as<'a>(data: &'a FileData, config: &'a crate::store::Config) -> &'a crate::store::Config {
    data.applied_configs()
        .iter()
        .find(|c| c.id == config.id)
        .unwrap_or(config)
}

fn favorite_json(
    data: &FileData,
    config: &crate::store::Config,
    upstream: Option<&Value>,
    ares_up: bool,
    other_build: Option<String>,
) -> Value {
    let applied = data.applied_contains(&config.id);
    let status = if !applied {
        json!({ "value": "pending_apply", "reason": "not in the running preset yet" })
    } else if let Some(build) = &other_build {
        json!({
            "value": "needs_restart",
            "reason": format!("runs on Ares build {build}; activating it restarts Ares on that build"),
        })
    } else if !ares_up {
        json!({ "value": "unavailable", "reason": "Ares is not reachable" })
    } else {
        upstream
            .and_then(|m| m.get("status"))
            .cloned()
            .unwrap_or_else(|| json!({ "value": "unloaded" }))
    };
    // What a request gets now: later edits wait for an apply.
    let served = served_as(data, config);
    let context_length = served
        .options
        .get("context")
        .and_then(|v| v.as_u64())
        .or_else(|| {
            upstream
                .and_then(|m| m.get("context_length"))
                .and_then(|v| v.as_u64())
        });
    let mut out = json!({
        "id": config.id,
        "object": "model",
        "created": config.created_at,
        "owned_by": "easy-ares",
        "aliases": served.aliases,
        "status": status,
        "easy_ares": {
            "favorite": config.favorite,
            "config_name": config.name,
            "model_file": served.model,
            "applied": applied,
            "active": data.active.as_deref() == Some(config.id.as_str()),
            "exclusive_vram": config.exclusive_vram,
            "ares_build": config.ares_build,
        }
    });
    if let Some(context_length) = context_length {
        out["context_length"] = context_length.into();
    }
    if let Some(defaults) = upstream.and_then(|m| m.get("defaults")) {
        out["defaults"] = defaults.clone();
    }
    if let Some(limit) = served.options.get("max-tokens-limit") {
        out["max_tokens_limit"] = limit.clone();
    }
    if let Some(vision) = upstream.and_then(|m| m.get("modalities")) {
        out["modalities"] = vision.clone();
    }
    out
}

pub async fn health(State(state): State<AppState>) -> Response {
    let client = state.supervisor.client();
    let healthy = client.health().await;
    Json(json!({
        "status": "ok",
        "easy_ares": true,
        "ares": if healthy { "up" } else { "down" },
        "pid": state.supervisor.state().pid,
    }))
    .into_response()
}

async fn proxy(State(state): State<AppState>, request: Request) -> Response {
    let Some(target) = forwarded_target(request.method(), request.uri()) else {
        return openai_error(StatusCode::NOT_FOUND, "not_found", "unknown route");
    };
    let headers = request.headers().clone();
    // A browser sends a CORS preflight without credentials, whatever the
    // request it asks about carries; Ares answers it and runs nothing.
    if !is_preflight(request.method(), &headers)
        && let Some(error) = api_key_error(&state, &headers)
    {
        return error;
    }
    if state.maintenance.busy() {
        let mut response = openai_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "testing",
            "Easy-Ares is testing a model configuration; Ares is back when it finishes",
        );
        response.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("60"),
        );
        return response;
    }
    let client = state.supervisor.client();
    let upstream_base = client.base().to_owned();
    let (parts, body) = request.into_parts();
    let bytes = match axum::body::to_bytes(body, BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => {
            return openai_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "request body is larger than 64 MiB",
            );
        }
    };
    let url = format!("{upstream_base}{target}");
    let method = match reqwest::Method::from_bytes(parts.method.as_str().as_bytes()) {
        Ok(method) => method,
        Err(_) => return openai_error(StatusCode::BAD_REQUEST, "bad_method", "invalid method"),
    };
    let mut upstream_headers = reqwest::header::HeaderMap::new();
    for (name, value) in parts.headers.iter() {
        let name_text = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP.contains(&name_text.as_str())
            || name_text == "authorization"
            || name_text == "x-api-key"
            || name_text == "accept-encoding"
        {
            continue;
        }
        if let Ok(name) = reqwest::header::HeaderName::from_bytes(name.as_str().as_bytes())
            && let Ok(value) = reqwest::header::HeaderValue::from_bytes(value.as_bytes())
        {
            upstream_headers.append(name, value);
        }
    }
    if let Some(key) = &client.api_key
        && let Ok(value) = reqwest::header::HeaderValue::from_str(&format!("Bearer {key}"))
        && let Ok(name) = reqwest::header::HeaderName::from_bytes(b"authorization")
    {
        upstream_headers.insert(name, value);
    }
    upstream_headers.insert(
        reqwest::header::ACCEPT_ENCODING,
        reqwest::header::HeaderValue::from_static("identity"),
    );

    let guard = ActiveGuard::new(state.active_requests.clone());
    let counts = counts_only(target.split('?').next().unwrap_or_default(), &bytes);
    let mut waits = ROOM_RETRY_WAITS.iter();
    let response = loop {
        let _count = counts.then(|| state.stats.requests.count_call());
        let response = match client
            .http
            .request(method.clone(), &url)
            .headers(upstream_headers.clone())
            .body(bytes.clone())
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                state.proxy_error();
                return openai_error(
                    StatusCode::BAD_GATEWAY,
                    "upstream_unavailable",
                    &format!("Ares is not reachable: {error}"),
                );
            }
        };
        // A model Ares refused for want of room may load a moment later,
        // when the one before it has given its VRAM back.
        if response.status() != reqwest::StatusCode::SERVICE_UNAVAILABLE
            || method != reqwest::Method::POST
        {
            break response;
        }
        let status = response.status();
        let headers = response.headers().clone();
        let text = response.text().await.unwrap_or_default();
        match waits.next() {
            Some(wait) if is_room_refusal(&text) => {
                state.supervisor.append_log(
                    "easy-ares",
                    format!(
                        "Ares refused a request for want of room ({}); trying again in {wait} s",
                        refusal_reason(&text)
                    ),
                );
                tokio::time::sleep(std::time::Duration::from_secs(*wait)).await;
            }
            _ => {
                let mut out = HeaderMap::new();
                for (name, value) in headers.iter() {
                    if HOP_BY_HOP.contains(&name.as_str().to_ascii_lowercase().as_str()) {
                        continue;
                    }
                    if let (Ok(name), Ok(value)) = (
                        HeaderName::from_bytes(name.as_str().as_bytes()),
                        HeaderValue::from_bytes(value.as_bytes()),
                    ) {
                        out.append(name, value);
                    }
                }
                drop(guard);
                let status = StatusCode::from_u16(status.as_u16())
                    .unwrap_or(StatusCode::SERVICE_UNAVAILABLE);
                return (status, out, text).into_response();
            }
        }
    };

    let status = response.status();
    let mut headers = HeaderMap::new();
    for (name, value) in response.headers().iter() {
        let name_text = name.as_str().to_ascii_lowercase();
        if HOP_BY_HOP.contains(&name_text.as_str()) {
            continue;
        }
        if let Ok(name) = HeaderName::from_bytes(name.as_str().as_bytes())
            && let Ok(value) = HeaderValue::from_bytes(value.as_bytes())
        {
            headers.append(name, value);
        }
    }
    let stream = response.bytes_stream().map(move |chunk| {
        let _ = &guard;
        chunk
    });
    (status, headers, Body::from_stream(stream)).into_response()
}

/// Whether a request may pass to Ares: its API, and the token counting
/// and model properties clients read. Ares' control routes (loading and
/// unloading models, downloading and deleting model files, running tools,
/// its metrics and slots) stay for Easy-Ares alone: a client with an API
/// key must not change what Easy-Ares runs behind its back.
fn public_route(method: &Method, path: &str) -> bool {
    // Ares never answers a path with a dot segment; refusing it here keeps
    // the check below from being walked around.
    if path
        .split('/')
        .any(|segment| segment == ".." || segment == ".")
    {
        return false;
    }
    path.starts_with("/v1/")
        || matches!(path, "/tokenize" | "/detokenize")
        // OPTIONS is a browser's preflight for a request with a key.
        || (path == "/props" && matches!(*method, Method::GET | Method::HEAD | Method::OPTIONS))
}

/// Whether a request only counts tokens. Ares logs these as taken and
/// answers without starting them, so the request log is told
/// (`Requests::count_call`). `/tokenize` is prepared as a chat request, and
/// logged, only with messages.
fn counts_only(path: &str, body: &[u8]) -> bool {
    match path {
        "/v1/messages/count_tokens"
        | "/v1/chat/completions/input_tokens"
        | "/v1/responses/input_tokens" => true,
        "/tokenize" => serde_json::from_slice::<serde_json::Value>(body)
            .is_ok_and(|v| v.get("messages").is_some()),
        _ => false,
    }
}

/// Whether a request is a browser's CORS preflight.
fn is_preflight(method: &Method, headers: &HeaderMap) -> bool {
    *method == Method::OPTIONS
        && headers.contains_key(axum::http::header::ORIGIN)
        && headers.contains_key(axum::http::header::ACCESS_CONTROL_REQUEST_METHOD)
}

/// The path and query Ares is sent for a request on a public route, or
/// `None`. The URL parser that sends the request resolves dot segments,
/// percent-encoded ones (`%2e%2e`) too, and reads `\` as `/`: the route is
/// checked on its result, which is what Ares receives, and on the path as
/// written, and the request goes to Ares in the parsed form.
fn forwarded_target(method: &Method, uri: &axum::http::Uri) -> Option<String> {
    if !public_route(method, uri.path()) {
        return None;
    }
    let path_and_query = uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let parsed = reqwest::Url::parse(&format!("http://ares{path_and_query}")).ok()?;
    if !public_route(method, parsed.path()) {
        return None;
    }
    Some(match parsed.query() {
        Some(query) => format!("{}?{query}", parsed.path()),
        None => parsed.path().to_owned(),
    })
}

/// Seconds to wait before each retry of a request Ares refused for want of
/// room: Ares gives VRAM back from an unloaded model with a delay
/// (8 GiB came back after about a minute on 192928b, 2026-12-03).
const ROOM_RETRY_WAITS: &[u64] = &[10, 20];

/// Whether a 503 says the model could not load for want of room, which a
/// later try may find (not a model Ares cannot load at all).
fn is_room_refusal(body: &str) -> bool {
    body.contains("model_load_failed")
        && ["hold about", "no room", "do not fit", "does not fit"]
            .iter()
            .any(|words| body.contains(words))
}

/// The start of Ares' message, for the log.
fn refusal_reason(body: &str) -> String {
    let message = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.to_owned());
    message.chars().take(160).collect()
}

fn api_key_error(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let data = state.store.snapshot();
    let key = data.server.api_key.trim();
    if key.is_empty() {
        return None;
    }
    let bearer = crate::util::bearer_token(headers);
    let x_api = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    let keys = crate::preset::api_keys(&data);
    let valid = |candidate: Option<&str>| {
        candidate.is_some_and(|candidate| {
            // Every key is compared, so the time taken does not say which
            // one came close.
            keys.iter().fold(false, |found, allowed| {
                crate::util::same_secret(candidate, allowed) | found
            })
        })
    };
    if valid(bearer) || valid(x_api) {
        None
    } else {
        Some(openai_error(
            StatusCode::UNAUTHORIZED,
            "invalid_api_key",
            "missing or invalid API key",
        ))
    }
}

pub fn openai_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({
            "error": {
                "message": message,
                "type": "invalid_request_error",
                "param": null,
                "code": code,
            }
        })),
    )
        .into_response()
}

pub fn json_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

struct ActiveGuard(Arc<AtomicU64>);

impl ActiveGuard {
    fn new(counter: Arc<AtomicU64>) -> Self {
        counter.fetch_add(1, Ordering::Relaxed);
        Self(counter)
    }
}

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;

    #[test]
    fn token_counts_are_told_apart() {
        assert!(counts_only("/v1/messages/count_tokens", b"{}"));
        assert!(counts_only("/v1/chat/completions/input_tokens", b"{}"));
        assert!(counts_only("/v1/responses/input_tokens", b"{}"));
        assert!(counts_only("/tokenize", br#"{"messages":[]}"#));
        // A text is tokenized without a chat request's preparation: no line.
        assert!(!counts_only("/tokenize", br#"{"content":"hi"}"#));
        assert!(!counts_only("/v1/chat/completions", b"{}"));
        assert!(!counts_only("/v1/messages", b"{}"));
    }

    #[test]
    fn only_the_api_passes_to_ares() {
        for (method, path) in [
            (Method::POST, "/v1/chat/completions"),
            (Method::POST, "/v1/messages"),
            (Method::POST, "/v1/responses"),
            (Method::POST, "/tokenize"),
            (Method::POST, "/detokenize"),
            (Method::GET, "/props"),
        ] {
            assert!(public_route(&method, path), "{method} {path}");
        }
        // Ares' control routes are Easy-Ares' alone.
        for (method, path) in [
            (Method::POST, "/models/load"),
            (Method::POST, "/models/unload"),
            (Method::POST, "/models"),
            (Method::DELETE, "/models"),
            (Method::GET, "/models/sse"),
            (Method::POST, "/tools"),
            (Method::GET, "/slots"),
            (Method::GET, "/metrics"),
            (Method::POST, "/props"),
            (Method::GET, "/_easy/api/v1/status"),
            (Method::POST, "/v1/../models/unload"),
            (Method::GET, "/"),
        ] {
            assert!(!public_route(&method, path), "{method} {path}");
        }
        assert!(public_route(&Method::OPTIONS, "/props"));
    }

    #[test]
    fn a_route_is_checked_as_ares_receives_it() {
        let target = |method: Method, uri: &str| {
            let uri: axum::http::Uri = uri.parse().unwrap();
            forwarded_target(&method, &uri)
        };
        // Encoded dot segments and backslashes, which the URL parser
        // resolves on the way to Ares.
        for uri in [
            "/v1/%2e%2e/models/unload",
            "/v1/%2E%2E/models/unload",
            "/v1/.%2e/models/unload",
            "/v1/%2e./models/load",
            "/v1/chat/%2e%2e/%2e%2e/metrics",
            "/v1/%2e/%2e%2e/tools",
        ] {
            assert_eq!(target(Method::POST, uri), None, "{uri}");
        }
        assert_eq!(
            target(Method::POST, "/v1/chat/completions?stream=1"),
            Some("/v1/chat/completions?stream=1".to_owned())
        );
        // A dot segment that stays inside the API reaches Ares resolved.
        assert_eq!(
            target(Method::POST, "/v1/models/%2e%2e/chat/completions"),
            Some("/v1/chat/completions".to_owned())
        );
        let mut preflight = HeaderMap::new();
        preflight.insert("origin", HeaderValue::from_static("http://ui.test"));
        assert!(!is_preflight(&Method::OPTIONS, &preflight));
        preflight.insert(
            "access-control-request-method",
            HeaderValue::from_static("GET"),
        );
        assert!(is_preflight(&Method::OPTIONS, &preflight));
        assert!(!is_preflight(&Method::GET, &preflight));
    }

    #[test]
    fn only_a_refusal_for_want_of_room_is_tried_again() {
        // Ares 192928b's bodies (2026-12-03).
        let room = r#"{"error":{"message":"the model 'qwen38-27b' could not be loaded: --context 90112: the devices hold about 0 tokens of context for 1 sequence with this plan","type":"server_error","code":"model_load_failed"}}"#;
        let never = r#"{"error":{"message":"the model 'qwen3.8-27b-omnimerge-v6' could not be loaded: the model cannot be set up: metadata key 'qwen35.attention.recurrent_layers' is not a key of the qwen35 architecture that this implementation knows","code":"model_load_failed"}}"#;
        let busy = r#"{"error":{"message":"Easy-Ares is testing","code":"testing"}}"#;
        assert!(is_room_refusal(room));
        assert!(!is_room_refusal(never));
        assert!(!is_room_refusal(busy));
        assert!(refusal_reason(room).starts_with("the model 'qwen38-27b' could not be loaded"));
        assert_eq!(ROOM_RETRY_WAITS.iter().sum::<u64>(), 30);
    }
}
