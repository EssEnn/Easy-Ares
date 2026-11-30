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

use crate::ares::AresClient;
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
    let ares = AresClient::from_settings(&data);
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
    let Some(config) = data.configs.iter().find(|c| c.favorite && c.id == id) else {
        return openai_error(
            StatusCode::NOT_FOUND,
            "model_not_found",
            &format!("unknown model '{id}'"),
        );
    };
    let ares = AresClient::from_settings(&data);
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
    let context_length = config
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
        "aliases": config.aliases,
        "status": status,
        "easy_ares": {
            "favorite": config.favorite,
            "config_name": config.name,
            "model_file": config.model,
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
    if let Some(limit) = config.options.get("max-tokens-limit") {
        out["max_tokens_limit"] = limit.clone();
    }
    if let Some(vision) = upstream.and_then(|m| m.get("modalities")) {
        out["modalities"] = vision.clone();
    }
    out
}

pub async fn health(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    let client = AresClient::from_settings(&data);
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
    let path = request.uri().path().to_owned();
    if path.starts_with("/_easy") {
        return openai_error(StatusCode::NOT_FOUND, "not_found", "unknown route");
    }
    let headers = request.headers().clone();
    if let Some(error) = api_key_error(&state, &headers) {
        return error;
    }
    if state.tuning.busy() {
        let mut response = openai_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "tuning",
            "Easy-Ares is tuning a model configuration; Ares is back when the job finishes",
        );
        response.headers_mut().insert(
            axum::http::header::RETRY_AFTER,
            axum::http::HeaderValue::from_static("60"),
        );
        return response;
    }
    let data = state.store.snapshot();
    let client = AresClient::from_settings(&data);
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
    let path_and_query = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let url = format!("{upstream_base}{path_and_query}");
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
    let response = match client
        .http
        .request(method, &url)
        .headers(upstream_headers)
        .body(bytes)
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

fn api_key_error(state: &AppState, headers: &HeaderMap) -> Option<Response> {
    let data = state.store.snapshot();
    let key = data.server.api_key.trim();
    if key.is_empty() {
        return None;
    }
    let bearer = headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::trim);
    let x_api = headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::trim);
    let valid = |candidate: Option<&str>| {
        candidate.is_some_and(|candidate| {
            key.split(',')
                .map(str::trim)
                .any(|allowed| !allowed.is_empty() && allowed == candidate)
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

#[allow(dead_code)]
fn _method_is_used(_: Method) {}
