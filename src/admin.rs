use std::net::SocketAddr;

use axum::extract::{ConnectInfo, Path, Query, Request, State};
use axum::http::{Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::sse::{Event as SseEvent, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Json, Router};
use futures_util::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::wrappers::BroadcastStream;

use crate::ares::AresClient;
use crate::gateway::json_error;
use crate::options;
use crate::preset;
use crate::state::AppState;
use crate::store::{AresSettings, Config, ModelSettings, ServerSettings, UiSettings, parse_listen};
use crate::util::{expand_path, now_secs, random_token, valid_id};

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/status", get(status))
        .route("/stats", get(stats))
        .route("/stats/history", get(stats_history))
        .route("/events", get(events))
        .route("/logs", get(logs))
        .route("/logs/stream", get(logs_stream))
        .route("/configs", get(list_configs).post(create_config))
        .route(
            "/configs/{id}",
            get(get_config).put(update_config).delete(delete_config),
        )
        .route("/configs/estimate", post(estimate_draft))
        .route("/configs/moved", get(moved_files).post(update_moved_files))
        .route("/configs/recommend", post(recommend_config))
        .route("/sampling/templates", get(sampling_templates))
        .route("/configs/{id}/history", get(config_history))
        .route("/configs/{id}/history/{revision}", get(config_revision))
        .route("/configs/{id}/undo", post(undo_config))
        .route(
            "/configs/{id}/revisions/{revision}/restore",
            post(restore_revision),
        )
        .route("/trash", get(list_trash))
        .route("/trash/{id}/restore", post(restore_trash))
        .route("/trash/{id}", delete(delete_trash))
        .route("/applied/history", get(applied_history))
        .route("/applied/{id}/restore", post(restore_applied))
        .route("/hardware", get(get_hardware))
        .route("/profiles", get(list_profiles).delete(forget_profile))
        .route("/hardware/refresh", post(refresh_hardware))
        .route("/configs/{id}/estimate", get(estimate_saved))
        .route("/memory/measured", get(measured_loads))
        .route("/configs/{id}/favorite", put(favorite_config))
        .route("/configs/{id}/duplicate", post(duplicate_config))
        .route("/configs/{id}/activate", post(activate_config))
        .route("/configs/{id}/load", post(load_config))
        .route("/configs/{id}/unload", post(unload_config))
        .route("/configs/{id}/effective", get(effective_config))
        .route("/preset/preview", get(preset_preview))
        .route("/preset/applied", get(preset_applied))
        .route("/apply", post(apply))
        .route("/operations", get(list_operations))
        .route("/operations/{id}", get(get_operation))
        .route("/settings", get(get_settings).put(put_settings))
        .route("/settings/rotate-token", post(rotate_token))
        .route("/settings/mode", put(put_mode))
        .route("/options", get(get_options))
        .route("/options/check", get(check_options))
        .route("/models/scan", get(scan_models))
        .route("/models/directories", put(put_model_directories))
        .route("/models/companions", get(model_companions))
        .route("/fs/browse", get(browse))
        .route("/ares/start", post(start_ares))
        .route("/ares/stop", post(stop_ares))
        .route("/ares/restart", post(restart_ares))
        .route("/ares/builds", get(list_builds))
        .route("/ares/releases", get(get_releases))
        .route("/ares/releases/settings", put(put_release_settings))
        .route("/ares/releases/check", post(check_releases))
        .route("/ares/releases/download", post(download_release))
        .route("/ares/releases/cancel", post(cancel_release))
        .route("/tuning/jobs", get(list_tuning_jobs).post(start_tuning_job))
        .route("/tuning/jobs/{id}", get(get_tuning_job))
        .route("/tuning/jobs/{id}/cancel", post(cancel_tuning_job))
        .route("/tuning/jobs/{id}/configs", post(create_tuned_config))
        .route("/tuning/jobs/{id}/use", post(use_tuned_settings))
        .route("/tests", get(list_test_runs).post(start_test_run))
        .route("/tests/compare", get(compare_test_runs))
        .route(
            "/tests/{id}",
            get(get_test_run)
                .patch(edit_test_run)
                .delete(delete_test_run),
        )
        .route("/tests/{id}/cancel", post(cancel_test_run))
        .route(
            "/tests/{id}/challenge/{config}/{attempt}",
            put(judge_challenge),
        )
        .route("/ares/builds/{id}", put(edit_build).delete(delete_build))
        .route("/ares/builds/{id}/activate", post(activate_build))
        .route("/ares/builds/{id}/compat", get(build_compat))
        .route("/configs/{id}/compat", get(config_compat))
        .route("/configs/{id}/migrate", post(migrate_config))
        .route("/doctor", get(doctor))
        .route("/version", get(version))
}

// ---------------------------------------------------------------------------
// Authentication

/// The fewest characters of an admin token someone sets by hand.
const MIN_ADMIN_TOKEN: usize = 16;

pub async fn auth(
    State(state): State<AppState>,
    peer: ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    let data = state.store.snapshot();
    let loopback = peer.0.ip().is_loopback();
    let token_required = data.server.admin_auth == "token" || !loopback;
    let headers = request.headers();

    // Host checking matters most when a local request is trusted without a
    // token: it makes DNS rebinding against 127.0.0.1 ineffective.
    if loopback
        && !token_required
        && let Some(host) = headers.get(header::HOST).and_then(|v| v.to_str().ok())
        && !host_allowed(host, &data.server.listen)
    {
        return json_error(StatusCode::FORBIDDEN, "host not allowed");
    }

    if token_required {
        let bearer = crate::util::bearer_token(headers);
        let direct = headers
            .get("x-easy-ares-admin")
            .and_then(|v| v.to_str().ok())
            .map(str::trim);
        let expected = data.server.admin_token.trim();
        // An empty token never opens the admin API, whatever the settings say.
        let matches = |given: Option<&str>| {
            !expected.is_empty()
                && given.is_some_and(|given| crate::util::same_secret(given, expected))
        };
        if !matches(bearer) && !matches(direct) {
            return json_error(StatusCode::UNAUTHORIZED, "admin token required");
        }
    }

    if !matches!(
        request.method(),
        &Method::GET | &Method::HEAD | &Method::OPTIONS
    ) {
        if headers
            .get("x-easy-ares-request")
            .and_then(|v| v.to_str().ok())
            != Some("1")
        {
            return json_error(
                StatusCode::FORBIDDEN,
                "missing X-Easy-Ares-Request: 1 (cross-site request protection)",
            );
        }
        if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
            let host = headers
                .get(header::HOST)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("");
            if origin_host(origin) != Some(host.to_owned()) {
                return json_error(StatusCode::FORBIDDEN, "origin not allowed");
            }
        }
    }

    next.run(request).await
}

fn host_allowed(host: &str, listen: &str) -> bool {
    let hostname = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or(rest)
    } else {
        host.split(':').next().unwrap_or(host)
    };
    if matches!(hostname, "localhost" | "127.0.0.1" | "::1") {
        return true;
    }
    if let Ok(addr) = parse_listen(listen)
        && !addr.ip().is_unspecified()
        && hostname == addr.ip().to_string()
    {
        return true;
    }
    false
}

fn origin_host(origin: &str) -> Option<String> {
    let rest = origin.split("://").nth(1)?;
    Some(rest.split('/').next()?.to_owned())
}

// ---------------------------------------------------------------------------
// Bootstrap and status

pub async fn bootstrap(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    // Ares runs only from a build Easy-Ares made: none yet is a setup step.
    let build = state.builds.current_binary().is_some();
    let setup = !build || data.configs.is_empty() || data.applied.is_none();
    Json(json!({
        "name": "Easy-Ares",
        "version": env!("CARGO_PKG_VERSION"),
        "default_theme": data.server.default_theme,
        "theme": data.server.default_theme,
        "setup_required": setup,
        "build_stored": build,
        "has_configs": !data.configs.is_empty(),
        "has_applied": data.applied.is_some(),
        "listen": data.server.listen,
        "mode": data.ui.mode,
    }))
    .into_response()
}

async fn version() -> Response {
    Json(json!({
        "name": "easy-ares",
        "version": env!("CARGO_PKG_VERSION"),
        "ares_test_commit": crate::ares::TESTED_ARES_COMMIT,
    }))
    .into_response()
}

async fn status(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    let settings = settings_view(&data);
    Json(json!({
        "version": env!("CARGO_PKG_VERSION"),
        "uptime_seconds": now_secs().saturating_sub(state.started_at),
        "process": state.supervisor.state(),
        "active": data.active,
        "pending": data.pending(),
        "tuning": state.tuning.running().map(|j| json!({ "id": j.id, "stage": j.stage, "base_config_id": j.base_config_id })),
        "testing": state.tests.running().map(|r| json!({ "id": r.id, "name": r.name, "stage": r.stage })),
        "configs": data.configs.len(),
        "favorites": data.configs.iter().filter(|c| c.favorite).count(),
        "applied_at": data.applied.as_ref().map(|a| a.at),
        "applied_hash": data.applied.as_ref().map(|a| a.preset_hash.clone()),
        "build": state.builds.active().map(|b| json!({ "id": b.id, "name": b.name() })),
        "active_requests": state.active_requests(),
        "proxy_errors": state.proxy_errors.load(std::sync::atomic::Ordering::Relaxed),
        "settings": settings,
    }))
    .into_response()
}

async fn stats(State(state): State<AppState>) -> Response {
    match state.stats.latest() {
        Some(snapshot) => Json(serde_json::to_value(snapshot).unwrap_or_default()).into_response(),
        None => Json(json!({ "waiting": true })).into_response(),
    }
}

async fn stats_history(
    State(state): State<AppState>,
    Query(query): Query<HistoryQuery>,
) -> Response {
    let window = query.window.unwrap_or(300).min(900);
    Json(json!({ "points": state.stats.history(window) })).into_response()
}

#[derive(Debug, Deserialize)]
struct HistoryQuery {
    window: Option<usize>,
}

async fn events(State(state): State<AppState>) -> Response {
    let rx = state.events.subscribe();
    let mut shutdown = state.shutdown_receiver();
    let stream = BroadcastStream::new(rx)
        .filter_map(|item| async move {
            match item {
                Ok(event) => SseEvent::default()
                    .json_data(event)
                    .ok()
                    .map(Ok::<_, std::convert::Infallible>),
                Err(_) => None,
            }
        })
        .take_until(async move {
            while !*shutdown.borrow_and_update() {
                if shutdown.changed().await.is_err() {
                    break;
                }
            }
        });
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

async fn logs(State(state): State<AppState>, Query(query): Query<LogQuery>) -> Response {
    Json(json!({ "lines": state.supervisor.logs(query.limit.unwrap_or(300).min(5000)) }))
        .into_response()
}

#[derive(Debug, Deserialize)]
struct LogQuery {
    limit: Option<usize>,
}

async fn logs_stream(State(state): State<AppState>) -> Response {
    let rx = state.supervisor.subscribe_logs();
    let mut shutdown = state.shutdown_receiver();
    let stream = BroadcastStream::new(rx)
        .filter_map(|item| async move {
            match item {
                Ok(line) => SseEvent::default()
                    .json_data(line)
                    .ok()
                    .map(Ok::<_, std::convert::Infallible>),
                Err(_) => None,
            }
        })
        .take_until(async move {
            while !*shutdown.borrow_and_update() {
                if shutdown.changed().await.is_err() {
                    break;
                }
            }
        });
    Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response()
}

// ---------------------------------------------------------------------------
// Configs

async fn list_configs(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    let configs: Vec<Value> = data
        .configs
        .iter()
        .map(|config| config_json(&data, config))
        .collect();
    Json(json!({
        "configs": configs,
        "pending": data.pending(),
        "applied_at": data.applied.as_ref().map(|a| a.at),
        "active": data.active,
    }))
    .into_response()
}

fn config_json(data: &crate::store::FileData, config: &Config) -> Value {
    let model = expand_path(
        &config.model,
        Some(std::path::Path::new(&data.ares.working_dir)),
    );
    json!({
        "id": config.id,
        "name": config.name,
        "model": config.model,
        "model_exists": model.is_file(),
        "favorite": config.favorite,
        "aliases": config.aliases,
        "load_on_startup": config.load_on_startup,
        "idle_unload": config.idle_unload,
        "exclusive_vram": config.exclusive_vram,
        "ares_build": config.ares_build,
        "options": config.options,
        "recommended": config.recommended,
        "tuned": config.tuned,
        "created_at": config.created_at,
        "updated_at": config.updated_at,
        "applied": data.applied_contains(&config.id),
        "active": data.active.as_deref() == Some(config.id.as_str()),
        "pending": match &data.applied {
            None => true,
            Some(applied) => !applied
                .configs
                .iter()
                .any(|a| a.id == config.id && a.updated_at == config.updated_at),
        },
    })
}

#[derive(Debug, Deserialize)]
struct ConfigInput {
    id: String,
    name: String,
    model: String,
    #[serde(default)]
    favorite: bool,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(default)]
    load_on_startup: bool,
    /// Empty: ten minutes for a new configuration, the saved value for an
    /// update.
    #[serde(default)]
    idle_unload: String,
    #[serde(default)]
    exclusive_vram: String,
    /// Left out: a new configuration takes the build Ares runs now, an edit
    /// keeps its build. Empty: follow the build chosen in Settings.
    #[serde(default)]
    ares_build: Option<String>,
    #[serde(default)]
    options: std::collections::BTreeMap<String, Value>,
    #[serde(default)]
    recommended: Option<crate::recommend::Recommended>,
    #[serde(default)]
    tuned: Option<crate::store::TunedFrom>,
    /// How the history labels this save: edit (default), reset, recommended.
    #[serde(default)]
    action: Option<String>,
}

impl ConfigInput {
    fn into_config(self, created_at: Option<u64>, default_build: String) -> Config {
        let now = now_secs();
        Config {
            id: self.id,
            name: self.name,
            model: self.model,
            favorite: self.favorite,
            aliases: self.aliases,
            load_on_startup: self.load_on_startup,
            idle_unload: if self.idle_unload.trim().is_empty() {
                crate::store::DEFAULT_IDLE_UNLOAD.into()
            } else {
                self.idle_unload
            },
            exclusive_vram: self.exclusive_vram,
            ares_build: self.ares_build.unwrap_or(default_build),
            options: self.options,
            recommended: self.recommended,
            tuned: self.tuned,
            created_at: created_at.unwrap_or(now),
            updated_at: now,
        }
    }
}

async fn create_config(State(state): State<AppState>, Json(input): Json<ConfigInput>) -> Response {
    // A new configuration stays on the build it was made on.
    let config = input.into_config(None, state.builds.active_id().unwrap_or_default());
    let data = state.store.snapshot();
    if data.configs.iter().any(|c| c.id == config.id) {
        return json_error(StatusCode::CONFLICT, "config id already exists");
    }
    if let Err(error) = config.validate(&data, true) {
        return json_error(StatusCode::BAD_REQUEST, &error.to_string());
    }
    if let Err(error) = check_build_choice(&state, &config, None) {
        return json_error(StatusCode::BAD_REQUEST, &error);
    }
    if let Some(build) = config_build(&state, &config).await
        && let Err(error) = crate::capabilities::check_config(&config, &build)
    {
        return json_error(StatusCode::BAD_REQUEST, &format!("{error:#}"));
    }
    let action = "create";
    match state.store.update(|data| {
        data.configs.push(config.clone());
        data.configs.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(())
    }) {
        Ok(()) => {
            remember(&state, action, &config);
            state
                .events
                .send("configs", json!({ "changed": config.id }));
            (
                StatusCode::CREATED,
                Json(config_json(&state.store.snapshot(), &config)),
            )
                .into_response()
        }
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

async fn get_config(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let data = state.store.snapshot();
    match data.config(&id) {
        Some(config) => Json(config_json(&data, config)).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "config not found"),
    }
}

async fn update_config(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<ConfigInput>,
) -> Response {
    if input.id != id {
        return json_error(StatusCode::BAD_REQUEST, "config id cannot be changed");
    }
    let data = state.store.snapshot();
    let Some(existing) = data.config(&id) else {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    };
    let action = input.action.clone().unwrap_or_else(|| "edit".into());
    // An update that leaves the idle time out keeps it; only a new
    // configuration gets the default.
    let keep_idle = input.idle_unload.trim().is_empty();
    let mut config = input.into_config(Some(existing.created_at), existing.ares_build.clone());
    if keep_idle {
        config.idle_unload = existing.idle_unload.clone();
    }
    // A configuration saved before history existed gets its current state as
    // the first revision, so this save can be undone.
    if state.history.revisions(&id).is_empty() {
        remember(&state, "saved", existing);
    }
    if let Err(error) = config.validate(&data, true) {
        return json_error(StatusCode::BAD_REQUEST, &error.to_string());
    }
    if let Err(error) = check_build_choice(&state, &config, Some(existing.ares_build.trim())) {
        return json_error(StatusCode::BAD_REQUEST, &error);
    }
    if let Some(build) = config_build(&state, &config).await
        && let Err(error) = crate::capabilities::check_config(&config, &build)
    {
        return json_error(StatusCode::BAD_REQUEST, &format!("{error:#}"));
    }
    config.updated_at = data.saved_at(&config);
    match state.store.update(|data| {
        if let Some(slot) = data.configs.iter_mut().find(|c| c.id == id) {
            *slot = config.clone();
        }
        Ok(())
    }) {
        Ok(()) => {
            remember(&state, &action, &config);
            state.events.send("configs", json!({ "changed": id }));
            Json(config_json(&state.store.snapshot(), &config)).into_response()
        }
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Compatibility of configurations with Ares builds (docs/ares-builds.md §8)

/// A stored build by id. Returns its id and what it accepts.
async fn probe_build(
    state: &AppState,
    id: &str,
) -> Result<(String, std::sync::Arc<crate::capabilities::Build>), String> {
    let data = state.store.snapshot();
    let path = state.builds.binary_path(id);
    if state.builds.get(id).is_none() || !path.is_file() {
        return Err(format!("build '{id}' is not stored"));
    }
    let binary = path.to_string_lossy().into_owned();
    let build = crate::capabilities::probe(
        &binary,
        &data.ares.working_dir,
        &state.store.paths.state_dir,
    )
    .await
    .map_err(|error| format!("{error:#}"))?;
    Ok((build.identity.id.clone(), build))
}

fn compat_of(
    state: &AppState,
    config: &Config,
    id: &str,
    build: &crate::capabilities::Build,
) -> crate::compat::Compat {
    let failure = state
        .builds
        .failure(&config.id)
        .filter(|f| f.build == id)
        .map(|f| f.reason);
    crate::compat::check(
        config,
        id,
        build,
        state.builds.verified_on(&config.id, id),
        failure,
        options::OPTION_CHANGES,
    )
}

#[derive(Debug, Deserialize)]
struct CompatQuery {
    build: Option<String>,
}

/// The configuration's compatibility with a build: `?build=` or the build it
/// runs on.
async fn config_compat(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<CompatQuery>,
) -> Response {
    let data = state.store.snapshot();
    let Some(config) = data.config(&id).cloned() else {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    };
    let follow = state.builds.active_id();
    let Some(target) = query
        .build
        .filter(|b| !b.trim().is_empty())
        .or_else(|| config.build_on(follow.as_deref()))
    else {
        return json_error(StatusCode::CONFLICT, "no Ares build is stored yet");
    };
    match probe_build(&state, &target).await {
        Ok((build_id, build)) => {
            Json(compat_of(&state, &config, &build_id, &build)).into_response()
        }
        Err(error) => json_error(StatusCode::NOT_FOUND, &error),
    }
}

#[derive(Debug, Deserialize)]
struct MigrateRequest {
    build: Option<String>,
    #[serde(default)]
    accept: Vec<String>,
}

/// Applies the accepted lines of the migration to a build, saved as a
/// revision that can be undone.
async fn migrate_config(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<MigrateRequest>,
) -> Response {
    let data = state.store.snapshot();
    let Some(existing) = data.config(&id).cloned() else {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    };
    let follow = state.builds.active_id();
    let Some(target) = request
        .build
        .filter(|b| !b.trim().is_empty())
        .or_else(|| existing.build_on(follow.as_deref()))
    else {
        return json_error(StatusCode::CONFLICT, "no Ares build is stored yet");
    };
    let (build_id, build) = match probe_build(&state, &target).await {
        Ok(found) => found,
        Err(error) => return json_error(StatusCode::NOT_FOUND, &error),
    };
    let compat = compat_of(&state, &existing, &build_id, &build);
    let mut config = existing.clone();
    let done = crate::compat::migrate(&mut config, &compat.migrations, &request.accept);
    if done.is_empty() {
        return json_error(
            StatusCode::BAD_REQUEST,
            "nothing to migrate: accept one of the proposed changes",
        );
    }
    if let Err(error) = config.validate(&data, false) {
        return json_error(StatusCode::BAD_REQUEST, &error.to_string());
    }
    if state.history.revisions(&id).is_empty() {
        remember(&state, "saved", &existing);
    }
    config.updated_at = data.saved_at(&config);
    let saved = state.store.update(|data| {
        if let Some(slot) = data.configs.iter_mut().find(|c| c.id == id) {
            *slot = config.clone();
        }
        Ok(())
    });
    if let Err(error) = saved {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
    }
    remember(&state, "migrated", &config);
    state.events.send("configs", json!({ "changed": id }));
    Json(json!({
        "migrated": done,
        "config": config_json(&state.store.snapshot(), &config),
        "compat": compat_of(&state, &config, &build_id, &build),
    }))
    .into_response()
}

/// Every configuration's compatibility with a stored build. `moves` marks the configurations a
/// switch to it would move there: those that follow Settings and those set
/// to it.
async fn build_compat(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let (build_id, build) = match probe_build(&state, &id).await {
        Ok(found) => found,
        Err(error) => return json_error(StatusCode::NOT_FOUND, &error),
    };
    let data = state.store.snapshot();
    let configs: Vec<Value> = data
        .configs
        .iter()
        .map(|config| {
            let own = config.ares_build.trim();
            let mut row = serde_json::to_value(compat_of(&state, config, &build_id, &build))
                .unwrap_or_default();
            row["moves"] = json!(own.is_empty() || own == build_id);
            row["name"] = json!(config.name);
            row
        })
        .collect();
    let blocked = configs
        .iter()
        .filter(|row| {
            row["moves"] == true
                && !matches!(
                    row["status"].as_str(),
                    Some("verified" | "compatible" | "failed")
                )
        })
        .count();
    Json(json!({
        "build": build_id,
        "build_name": build.identity.label(),
        "configs": configs,
        "blocked": blocked,
    }))
    .into_response()
}

/// Files configurations name that no longer exist, and where each one is now.
async fn moved_files(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    match tokio::task::spawn_blocking(move || crate::relocate::find(&data)).await {
        Ok(moved) => Json(json!({ "moved": moved })).into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Points every configuration whose files moved at their new place, when
/// exactly one file of that name is in the model folders. Each changed
/// configuration is saved as a revision that can be undone.
async fn update_moved_files(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    let moved = match tokio::task::spawn_blocking(move || crate::relocate::find(&data)).await {
        Ok(moved) => moved,
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    };
    let data = state.store.snapshot();
    let mut updated = Vec::new();
    for existing in &data.configs {
        let mut config = existing.clone();
        if !crate::relocate::apply(&mut config, &moved) {
            continue;
        }
        if state.history.revisions(&config.id).is_empty() {
            remember(&state, "saved", existing);
        }
        updated.push(config);
    }
    if !updated.is_empty() {
        let result = state.store.update(|data| {
            for config in &updated {
                if let Some(slot) = data.configs.iter_mut().find(|c| c.id == config.id) {
                    *slot = config.clone();
                }
            }
            Ok(())
        });
        if let Err(error) = result {
            return json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
        }
        for config in &updated {
            remember(&state, "files moved", config);
        }
        state
            .events
            .send("configs", json!({ "moved": updated.len() }));
    }
    let data = state.store.snapshot();
    let left = tokio::task::spawn_blocking(move || crate::relocate::find(&data))
        .await
        .unwrap_or_default();
    Json(json!({
        "updated": updated.iter().map(|c| c.id.clone()).collect::<Vec<_>>(),
        "moved": left,
    }))
    .into_response()
}

async fn delete_config(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let data = state.store.snapshot();
    if !data.configs.iter().any(|c| c.id == id) {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    }
    // A delete moves the configuration to the trash; Ares keeps serving it
    // until the next apply.
    let config = data.config(&id).unwrap().clone();
    let was_active = data.active.as_deref() == Some(id.as_str());
    if let Err(error) = state.history.trash(&config, was_active) {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}"));
    }
    match state.store.update(|data| {
        data.configs.retain(|c| c.id != id);
        if data.active.as_deref() == Some(id.as_str()) {
            data.active = None;
        }
        Ok(())
    }) {
        Ok(()) => {
            state.events.send("configs", json!({ "deleted": id }));
            Json(json!({ "success": true, "trashed": true })).into_response()
        }
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct FavoriteRequest {
    favorite: Option<bool>,
}

async fn favorite_config(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<FavoriteRequest>,
) -> Response {
    let data = state.store.snapshot();
    let Some(config) = data.config(&id) else {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    };
    let favorite = request.favorite.unwrap_or(!config.favorite);
    match state.store.update(|data| {
        if let Some(config) = data.configs.iter_mut().find(|c| c.id == id) {
            config.favorite = favorite;
        }
        Ok(())
    }) {
        Ok(()) => {
            let data = state.store.snapshot();
            let config = data.config(&id).unwrap();
            remember(&state, "favorite", config);
            state.events.send("configs", json!({ "changed": id }));
            Json(config_json(&data, config)).into_response()
        }
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct DuplicateRequest {
    id: String,
    name: String,
}

async fn duplicate_config(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<DuplicateRequest>,
) -> Response {
    let data = state.store.snapshot();
    let Some(source) = data.config(&id) else {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    };
    if !valid_id(&request.id) {
        return json_error(StatusCode::BAD_REQUEST, "invalid config id");
    }
    if data.configs.iter().any(|c| c.id == request.id) {
        return json_error(StatusCode::CONFLICT, "config id already exists");
    }
    let mut config = source.clone();
    config.id = request.id;
    config.name = request.name;
    config.favorite = false;
    config.created_at = now_secs();
    config.updated_at = now_secs();
    if let Err(error) = config.validate(&data, true) {
        return json_error(StatusCode::BAD_REQUEST, &error.to_string());
    }
    let action = "copy";
    match state.store.update(|data| {
        data.configs.push(config.clone());
        data.configs.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(())
    }) {
        Ok(()) => {
            remember(&state, action, &config);
            state
                .events
                .send("configs", json!({ "changed": config.id }));
            (
                StatusCode::CREATED,
                Json(config_json(&state.store.snapshot(), &config)),
            )
                .into_response()
        }
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

#[derive(Debug, Deserialize, Default)]
struct ActivateRequest {
    #[serde(default)]
    unload_others: bool,
}

async fn activate_config(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<ActivateRequest>,
) -> Response {
    if let Some(busy) = tuning_busy(&state) {
        return busy;
    }
    let data = state.store.snapshot();
    let Some(config) = data.config(&id) else {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    };
    if !data.applied_contains(&id) {
        return json_error(
            StatusCode::CONFLICT,
            "this config is not in the running preset; press Apply & restart first",
        );
    }
    let old_active = data.active.clone();
    let exclusive = !config.exclusive_vram.trim().is_empty();
    if let Err(error) = state.store.update(|data| {
        data.active = Some(id.clone());
        Ok(())
    }) {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string());
    }
    // A configuration on another build restarts Ares on that build.
    let restarted = match follow_active_build(&state).await {
        Ok(restarted) => restarted,
        Err(error) => {
            let _ = state.store.update(|data| {
                data.active = old_active;
                Ok(())
            });
            return json_error(StatusCode::BAD_GATEWAY, &format!("{error:#}"));
        }
    };
    if request.unload_others && !restarted {
        let client = AresClient::from_settings(&data);
        for other in data.configs.iter().filter(|c| c.id != id) {
            let _ = client.unload(&other.id).await;
        }
    }
    if exclusive && !restarted {
        match state.supervisor.restart().await {
            Ok(()) => Json(json!({ "success": true, "restarted": true })).into_response(),
            Err(error) => {
                let _ = state.store.update(|data| {
                    data.active = old_active;
                    Ok(())
                });
                json_error(StatusCode::BAD_GATEWAY, &error.to_string())
            }
        }
    } else {
        let client = AresClient::from_settings(&state.store.snapshot());
        if state.supervisor.state().pid.is_none()
            && let Err(error) = state.supervisor.start().await
        {
            let _ = state.store.update(|data| {
                data.active = old_active;
                Ok(())
            });
            return json_error(StatusCode::BAD_GATEWAY, &error.to_string());
        }
        match client.load(&id).await {
            Ok(()) => Json(json!({ "success": true, "loading": true, "restarted": restarted }))
                .into_response(),
            Err(error) => {
                let _ = state.store.update(|data| {
                    data.active = old_active;
                    Ok(())
                });
                json_error(StatusCode::BAD_GATEWAY, &error.to_string())
            }
        }
    }
}

async fn load_config(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if let Some(busy) = tuning_busy(&state) {
        return busy;
    }
    let data = state.store.snapshot();
    if !data.applied_contains(&id) {
        return json_error(StatusCode::CONFLICT, "apply the configuration first");
    }
    if let Some(other) = on_other_build(&state, &data, &id) {
        return json_error(StatusCode::CONFLICT, &other);
    }
    if state.supervisor.state().pid.is_none()
        && let Err(error) = state.supervisor.start().await
    {
        return json_error(StatusCode::BAD_GATEWAY, &error.to_string());
    }
    let client = AresClient::from_settings(&state.store.snapshot());
    match client.load(&id).await {
        Ok(()) => {
            // With nothing active, the model just loaded is what Ares serves.
            let _ = state.store.update(|data| {
                if data.active.is_none() {
                    data.active = Some(id.clone());
                }
                Ok(())
            });
            Json(json!({ "success": true })).into_response()
        }
        Err(error) => json_error(StatusCode::BAD_GATEWAY, &error.to_string()),
    }
}

/// Unloading frees memory but keeps the active configuration: active is the
/// one chosen to serve first, and it loads again at its next request.
async fn unload_config(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if let Some(response) = tuning_busy(&state) {
        return response;
    }
    let client = AresClient::from_settings(&state.store.snapshot());
    match client.unload(&id).await {
        Ok(()) => Json(json!({ "success": true })).into_response(),
        Err(error) => json_error(StatusCode::BAD_GATEWAY, &error.to_string()),
    }
}

async fn effective_config(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let data = state.store.snapshot();
    let Some(config) = data.config(&id) else {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    };
    match preset::render_section(config, &data) {
        Ok(section) => {
            let mut warnings = Vec::new();
            if let Err(error) = config.validate(&data, true) {
                warnings.push(error.to_string());
            }
            Json(json!({
                "section": section,
                "warnings": warnings,
                "exclusive_vram": config.exclusive_vram,
                "server_options": {
                    "vram": data.ares.server.vram,
                    "ram_limit": data.ares.server.ram_limit,
                    "timeout": data.ares.server.timeout,
                }
            }))
            .into_response()
        }
        Err(error) => json_error(StatusCode::BAD_REQUEST, &error.to_string()),
    }
}

async fn preset_preview(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    let (build, view) = data.for_build(&data.configs, state.builds.active_id().as_deref());
    match preset::render_preset_for_ares(&view) {
        Ok(text) => Json(json!({ "preset": text, "build": build, "arguments": preset::build_args(&view, &state.store.paths.preset, preset::active_vram(&view)).unwrap_or_default() })).into_response(),
        Err(error) => json_error(StatusCode::BAD_REQUEST, &error.to_string()),
    }
}

async fn preset_applied(State(state): State<AppState>) -> Response {
    match state.store.read_applied_preset() {
        Some(text) => Json(json!({ "preset": text })).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "no applied preset"),
    }
}

#[derive(Debug, Deserialize, Default)]
struct ApplyRequest {
    #[serde(default)]
    config_id: Option<String>,
    #[serde(default)]
    force: bool,
}

async fn apply(State(state): State<AppState>, Json(request): Json<ApplyRequest>) -> Response {
    if let Some(busy) = tuning_busy(&state) {
        return busy;
    }
    let operation = state.start_operation("apply", request.config_id.clone());
    let state2 = state.clone();
    let operation2 = operation.clone();
    tokio::spawn(async move {
        let result = do_apply(&state2, request).await;
        match result {
            Ok(message) => state2.update_operation(&operation2, "done", &message, None),
            Err(error) => state2.update_operation(
                &operation2,
                "failed",
                "apply failed",
                Some(format!("{error:#}")),
            ),
        }
    });
    (
        StatusCode::ACCEPTED,
        Json(json!({ "operation_id": operation })),
    )
        .into_response()
}

async fn do_apply(state: &AppState, request: ApplyRequest) -> anyhow::Result<String> {
    let mut data = state.store.snapshot();
    if data.configs.is_empty() {
        anyhow::bail!("no configurations saved");
    }
    for config in &data.configs {
        config.validate(&data, true).map_err(|error| {
            let hint = if error.to_string().contains("does not exist") {
                ". If the file moved, Configurations → Update paths finds it in the model folders"
            } else {
                ""
            };
            anyhow::anyhow!("configuration '{}': {error}{hint}", config.id)
        })?;
    }
    let old_active = data.active.clone();
    if let Some(id) = &request.config_id {
        if data.config(id).is_none() {
            anyhow::bail!("config '{id}' does not exist");
        }
        state.store.update(|data| {
            data.active = Some(id.clone());
            Ok(())
        })?;
        data.active = Some(id.clone());
    }
    // Ares runs the active configuration's build, with the configurations on it.
    let follow = state.builds.active_id();
    let (build, view) = data.for_build(&data.configs, follow.as_deref());
    // Refuse what a build does not take before Ares is stopped: each
    // configuration against its own build, the server flags against the
    // build Ares is started from.
    for config in &data.configs {
        let own = config.ares_build.trim();
        if !own.is_empty() && state.builds.get(own).is_none() {
            anyhow::bail!(
                "configuration '{}' runs on Ares build {own}, which is not stored any more; \
                 choose another build for it",
                config.id
            );
        }
        let checked = build_for(state, config.build_on(follow.as_deref()).as_deref()).await;
        if let Some(checked) = checked {
            crate::capabilities::check_config(config, &checked)?;
        }
    }
    if let Some(checked) = build_for(state, build.as_deref()).await {
        let args =
            preset::build_args(&view, &state.store.paths.preset, preset::active_vram(&view))?;
        crate::capabilities::check_args(&args, &checked)?;
    }
    let preset_text = preset::render_preset_for_ares(&view)?;
    let hash = preset::preset_hash(&preset_text);
    // Skipping the restart is only safe when Ares' preset file on disk is this
    // preset too. Without it (settings copied to a new data directory, or the
    // file removed) Ares cannot start, so take the full apply.
    let installed = std::fs::read_to_string(&state.store.paths.preset)
        .is_ok_and(|text| preset::preset_hash(&text) == hash);
    let on_build = state.supervisor.state().pid.is_none() || state.builds.running_id() == build;
    let already =
        installed && on_build && data.applied.as_ref().is_some_and(|a| a.preset_hash == hash);
    if already && !request.force {
        state.store.update(|data| {
            data.applied = Some(crate::store::Applied {
                at: now_secs(),
                preset_hash: hash.clone(),
                configs: data.configs.clone(),
            });
            Ok(())
        })?;
        if state.supervisor.state().pid.is_none() {
            state.supervisor.start().await?;
        }
        let note = preload_active(state, data.active.as_deref()).await;
        return Ok(format!(
            "preset unchanged; applied metadata refreshed{note}"
        ));
    }

    // What Ares runs now, so this apply can be undone.
    let previous_preset = std::fs::read_to_string(&state.store.paths.preset).ok();
    let previous_applied = data.applied.clone();
    let previous_build = state
        .builds
        .running_id()
        .or_else(|| state.builds.active_id());
    let result = state.supervisor.apply(&preset_text, build).await;
    match result {
        Ok(()) => {
            state.store.update(|data| {
                data.applied = Some(crate::store::Applied {
                    at: now_secs(),
                    preset_hash: hash,
                    configs: data.configs.clone(),
                });
                Ok(())
            })?;
            if let Some(preset) = previous_preset
                && let Err(error) = state.history.record_apply(
                    preset,
                    previous_applied,
                    old_active.clone(),
                    previous_build,
                )
            {
                tracing::warn!("keeping the previous apply for undo: {error:#}");
            }
            let note = preload_active(state, data.active.as_deref()).await;
            Ok(format!("configuration applied; Ares restarted{note}"))
        }
        Err(error) => {
            let _ = state.store.update(|data| {
                data.active = old_active;
                Ok(())
            });
            Err(error)
        }
    }
}

/// Load the active configuration after an apply. The apply itself already
/// succeeded, so a load failure does not fail the operation, but it is
/// reported in the operation message instead of being dropped.
async fn preload_active(state: &AppState, active: Option<&str>) -> String {
    let Some(active) = active else {
        return String::new();
    };
    let client = AresClient::from_settings(&state.store.snapshot());
    match client.load(active).await {
        Ok(()) => String::new(),
        Err(error) => {
            tracing::warn!(
                config = active,
                "preloading the active config failed: {error:#}"
            );
            format!("; preloading '{active}' failed: {error:#}")
        }
    }
}

async fn list_operations(State(state): State<AppState>) -> Response {
    Json(json!({ "operations": state.operations() })).into_response()
}

async fn get_operation(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.operation(&id) {
        Some(operation) => Json(operation).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "operation not found"),
    }
}

// ---------------------------------------------------------------------------
// Settings

#[derive(Debug, Deserialize)]
struct SettingsPayload {
    server: ServerPayload,
    ui: UiPayload,
    ares: AresSettings,
    models: ModelSettings,
    /// Left out: kept as it is.
    #[serde(default)]
    tuning: Option<crate::store::TuningSettings>,
}

/// The `ui` section of `PUT /settings`. The mode may be left out: it has its
/// own route, and a client that does not know it must not reset it to auto.
#[derive(Debug, Deserialize)]
struct UiPayload {
    #[serde(default)]
    mode: Option<String>,
    #[serde(flatten)]
    rest: UiSettings,
}

#[derive(Debug, Deserialize)]
struct ServerPayload {
    listen: String,
    admin_auth: String,
    #[serde(default)]
    admin_token: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    allow_fs_browse: bool,
    default_theme: String,
}

async fn get_settings(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    Json(settings_view(&data)).into_response()
}

fn settings_view(data: &crate::store::FileData) -> Value {
    json!({
        "server": {
            "listen": data.server.listen,
            "admin_auth": data.server.admin_auth,
            "admin_token": Value::Null,
            "admin_token_set": !data.server.admin_token.trim().is_empty(),
            "api_key": Value::Null,
            "api_key_set": !data.server.api_key.trim().is_empty(),
            "allow_fs_browse": data.server.allow_fs_browse,
            "default_theme": data.server.default_theme,
        },
        "ui": data.ui,
        "ares": data.ares,
        "models": data.models,
        "tuning": data.tuning,
        "pending": data.pending(),
        "applied_at": data.applied.as_ref().map(|a| a.at),
    })
}

async fn put_settings(
    State(state): State<AppState>,
    Json(payload): Json<SettingsPayload>,
) -> Response {
    if let Err(error) = parse_listen(&payload.server.listen) {
        return json_error(StatusCode::BAD_REQUEST, &error.to_string());
    }
    if let Err(error) = parse_listen(&payload.ares.internal_listen) {
        return json_error(StatusCode::BAD_REQUEST, &error.to_string());
    }
    if payload.server.admin_auth != "localhost" && payload.server.admin_auth != "token" {
        return json_error(
            StatusCode::BAD_REQUEST,
            "admin_auth must be localhost or token",
        );
    }
    if !matches!(
        payload.server.default_theme.as_str(),
        "system" | "light" | "dark"
    ) {
        return json_error(
            StatusCode::BAD_REQUEST,
            "default_theme must be system, light or dark",
        );
    }
    if let Some(mode) = &payload.ui.mode
        && !crate::store::UI_MODES.contains(&mode.as_str())
    {
        return json_error(StatusCode::BAD_REQUEST, MODE_ERROR);
    }
    if !matches!(payload.ui.rest.density.as_str(), "comfortable" | "compact") {
        return json_error(
            StatusCode::BAD_REQUEST,
            "density must be comfortable or compact",
        );
    }
    for arg in &payload.ares.extra_args {
        let flag = arg.split('=').next().unwrap_or(arg).trim();
        if preset::MANAGED_FLAGS.contains(&flag) {
            return json_error(
                StatusCode::BAD_REQUEST,
                &format!("extra_args may not contain managed flag '{flag}'"),
            );
        }
    }
    if !payload.ares.server.ram_limit.trim().is_empty()
        && !options::valid_size(&payload.ares.server.ram_limit)
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "ram_limit must be a size such as 40G",
        );
    }
    if !payload.ares.server.vram.trim().is_empty()
        && !options::valid_size(&payload.ares.server.vram)
    {
        return json_error(StatusCode::BAD_REQUEST, "vram must be a size such as 10G");
    }
    match payload.ares.server.backend.trim() {
        "" | "cuda" => {}
        "vulkan" if !payload.ares.server.vram.trim().is_empty() => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "vram is for CUDA devices: Ares refuses a load on the Vulkan backend with a VRAM limit; clear it or choose CUDA",
            );
        }
        "vulkan" => {}
        other => {
            return json_error(
                StatusCode::BAD_REQUEST,
                &format!(
                    "backend '{other}' is not one Ares has: cuda, vulkan, or empty for Ares to choose"
                ),
            );
        }
    }
    if let Some(tuning) = &payload.tuning
        && !(50..=100).contains(&tuning.max_gpu_temp)
    {
        return json_error(
            StatusCode::BAD_REQUEST,
            "max_gpu_temp is the GPU temperature that stops a tuning job, from 50 to 100 °C",
        );
    }
    let old = state.store.snapshot();
    // A blank token (spaces too) keeps the one there is: saving it empty
    // would only have it replaced by a random one nobody was shown.
    let new_admin_token = match payload.server.admin_token.as_deref().map(str::trim) {
        Some("") | Some("••••••••") | None => old.server.admin_token.clone(),
        Some(value) if value.chars().count() < MIN_ADMIN_TOKEN => {
            return json_error(
                StatusCode::BAD_REQUEST,
                &format!(
                    "admin_token must be at least {MIN_ADMIN_TOKEN} characters; leave it empty to keep the current one, or rotate it for a random one"
                ),
            );
        }
        Some(value) if value.contains(char::is_whitespace) => {
            return json_error(
                StatusCode::BAD_REQUEST,
                "admin_token must not contain spaces",
            );
        }
        Some(value) => value.to_owned(),
    };
    let new_key = match payload.server.api_key.as_deref() {
        Some("••••••••") | None => old.server.api_key.clone(),
        // Ares refuses a key with a space. Only a key given now is checked:
        // one saved earlier must not block saving other settings, and Ares'
        // start says what to do about it.
        Some(value)
            if value
                .split(',')
                .any(|key| key.trim().contains(char::is_whitespace)) =>
        {
            return json_error(
                StatusCode::BAD_REQUEST,
                "api_key must not contain spaces; separate several keys with commas",
            );
        }
        Some(value) => value.trim().to_owned(),
    };
    let server = ServerSettings {
        listen: payload.server.listen.trim().to_owned(),
        admin_auth: payload.server.admin_auth,
        admin_token: new_admin_token.clone(),
        api_key: new_key,
        allow_fs_browse: payload.server.allow_fs_browse,
        default_theme: payload.server.default_theme,
    };
    let ares_restart = old.ares.internal_listen != payload.ares.internal_listen
        || old.ares.working_dir != payload.ares.working_dir
        || old.ares.extra_args != payload.ares.extra_args
        || old.ares.env != payload.ares.env
        || old.ares.server.ram_limit != payload.ares.server.ram_limit
        || old.ares.server.vram != payload.ares.server.vram
        || old.ares.server.backend != payload.ares.server.backend
        || old.ares.server.timeout != payload.ares.server.timeout
        || old.server.api_key != server.api_key;
    let listen_changed = old.server.listen != server.listen;
    match state.store.update(|data| {
        data.server = server.clone();
        let mode = payload
            .ui
            .mode
            .clone()
            .unwrap_or_else(|| data.ui.mode.clone());
        data.ui = payload.ui.rest.clone();
        data.ui.mode = mode;
        // The release settings have their own route: they stay as the store
        // has them now, which a save there may have changed since `old`.
        let releases = data.ares.releases.clone();
        data.ares = payload.ares.clone();
        data.ares.releases = releases;
        data.models = payload.models.clone();
        if let Some(tuning) = &payload.tuning {
            data.tuning = tuning.clone();
        }
        Ok(())
    }) {
        Ok(()) => Json(json!({
            "success": true,
            "ares_restart_required": ares_restart,
            "easy_ares_restart_required": listen_changed,
            "admin_token": (new_admin_token != old.server.admin_token).then_some(new_admin_token),
        }))
        .into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

const MODE_ERROR: &str = "ui.mode must be auto, basic or advanced";

#[derive(Debug, Deserialize)]
struct ModePayload {
    mode: String,
}

/// The dashboard mode alone, so switching it does not save the rest of the
/// Settings form. It only changes what the dashboard shows: Ares is not
/// restarted.
async fn put_mode(State(state): State<AppState>, Json(payload): Json<ModePayload>) -> Response {
    let mode = payload.mode.trim().to_owned();
    if !crate::store::UI_MODES.contains(&mode.as_str()) {
        return json_error(StatusCode::BAD_REQUEST, MODE_ERROR);
    }
    match state.store.update(|data| {
        data.ui.mode = mode.clone();
        Ok(())
    }) {
        Ok(()) => Json(json!({ "mode": mode })).into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

async fn rotate_token(State(state): State<AppState>) -> Response {
    let token = random_token();
    match state.store.update(|data| {
        data.server.admin_token = token.clone();
        Ok(())
    }) {
        Ok(()) => Json(json!({ "admin_token": token })).into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Options and models

/// The installed Ares build and what it accepts, or `None` when it cannot be
/// probed (no binary yet, or it does not answer); checks are then skipped
/// and Ares' own start reports the problem.
async fn current_build(state: &AppState) -> Option<std::sync::Arc<crate::capabilities::Build>> {
    build_for(state, None).await
}

/// Stored build `id` and what it accepts; the installed build for `None` or
/// a build that is not stored.
async fn build_for(
    state: &AppState,
    id: Option<&str>,
) -> Option<std::sync::Arc<crate::capabilities::Build>> {
    let data = state.store.snapshot();
    let binary = match id {
        Some(id) if state.builds.binary_path(id).is_file() => {
            state.builds.binary_path(id).to_string_lossy().into_owned()
        }
        _ => state.builds.current_binary()?,
    };
    match crate::capabilities::probe(
        &binary,
        &data.ares.working_dir,
        &state.store.paths.state_dir,
    )
    .await
    {
        Ok(build) => Some(build),
        Err(error) => {
            tracing::debug!("no Ares build to check against: {error:#}");
            None
        }
    }
}

/// The option catalog merged with the installed build: each option says
/// whether this build takes it (`available`) and the build's default, and
/// options the build has but the catalog does not describe are added as
/// advanced options of their own group.
async fn get_options(State(state): State<AppState>) -> Response {
    let build = current_build(&state).await;
    let mut groups = options::group_order();
    let mut notes = options::group_notes();
    let mut list: Vec<Value> = options::OPTIONS
        .iter()
        .map(|spec| {
            let mut value = serde_json::to_value(spec).unwrap_or_default();
            let name = spec.flag.trim_start_matches('-');
            let ares_option = spec.flag.starts_with("--")
                && !matches!(spec.scope, options::Scope::Easy | options::Scope::Preset);
            let flag = build.as_ref().and_then(|b| b.capabilities.flags.get(name));
            value["available"] = json!(match &build {
                Some(b) if ares_option => b.capabilities.accepts(name),
                _ => true,
            });
            value["build_default"] = json!(flag.and_then(|f| f.default.clone()));
            value["source"] = json!(if flag.is_some() { "both" } else { "catalog" });
            value
        })
        .collect();
    if let Some(build) = &build {
        let known: std::collections::BTreeSet<&str> = options::OPTIONS
            .iter()
            .map(|o| o.flag.trim_start_matches('-'))
            .collect();
        let extra: Vec<Value> = build
            .capabilities
            .flags
            .values()
            .filter(|f| {
                !known.contains(f.name.as_str())
                    && !options::NOT_OPTIONS.contains(&format!("--{}", f.name).as_str())
                    && !preset::MANAGED_FLAGS.contains(&format!("--{}", f.name).as_str())
            })
            .map(build_only_option)
            .collect();
        if !extra.is_empty() {
            groups.push(BUILD_ONLY_GROUP);
            notes.insert(
                BUILD_ONLY_GROUP,
                "Options this Ares build takes that Easy-Ares has no description of yet. They are shown as Ares' own help describes them.",
            );
            list.extend(extra);
        }
    }
    Json(json!({
        "options": list,
        "groups": groups,
        "group_notes": notes,
        "build": build.as_ref().map(|b| &b.identity),
    }))
    .into_response()
}

const BUILD_ONLY_GROUP: &str = "Other Ares options";

/// An option known only from the build's `--help`, in the catalog's shape.
fn build_only_option(flag: &crate::capabilities::Flag) -> Value {
    let control = match flag.value.as_str() {
        "switch" => "toggle",
        "choice" => "select",
        "number" => "number",
        "float" => "float",
        "list" => "list",
        "json" => "json",
        _ => "text",
    };
    let summary = flag
        .description
        .split(". ")
        .next()
        .unwrap_or("")
        .trim_end_matches('.');
    let mut choices: Vec<&str> = vec![""];
    choices.extend(flag.choices.iter().map(String::as_str));
    json!({
        "key": flag.name,
        "flag": format!("--{}", flag.name),
        "label": flag.name,
        "group": BUILD_ONLY_GROUP,
        "scope": "model",
        "control": control,
        "default": flag.default.clone().unwrap_or_default(),
        "summary": if summary.is_empty() { String::new() } else { format!("{summary}.") },
        "help": flag.description,
        "choices": if flag.choices.is_empty() { Vec::new() } else { choices },
        "secret": false,
        "advanced": true,
        "restart": "model load",
        "available": true,
        "build_default": flag.default,
        "source": "build",
    })
}

/// The catalog against the installed build's options, from the stored
/// capability record. The response keeps the fields of the earlier check.
async fn check_options(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    let Some(program) = state.builds.current_binary() else {
        return Json(json!({ "error": crate::builds::NO_BUILD })).into_response();
    };
    let build = match crate::capabilities::probe(
        &program,
        &data.ares.working_dir,
        &state.store.paths.state_dir,
    )
    .await
    {
        Ok(build) => build,
        Err(error) => return Json(json!({ "error": format!("{error:#}") })).into_response(),
    };
    let help = build
        .capabilities
        .flags
        .values()
        .map(|f| {
            let mut line = format!("--{}", f.name);
            if let Some(n) = &f.negation {
                line.push_str(&format!(" --{n}"));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut result = options::flag_coverage(&help, preset::MANAGED_FLAGS);
    result["build"] = json!(build.identity);
    result["parse_warnings"] = json!(build.capabilities.parse_warnings);
    result["unknown_env"] = json!(crate::capabilities::unknown_env(&data.ares.env, &build));
    let configs: Vec<Value> = data
        .configs
        .iter()
        .filter_map(|c| {
            let missing = crate::capabilities::unsupported_options(c, &build);
            (!missing.is_empty()).then(|| json!({ "id": c.id, "unsupported": missing }))
        })
        .collect();
    result["configs_with_unsupported_options"] = json!(configs);
    Json(result).into_response()
}

async fn scan_models(State(state): State<AppState>) -> Response {
    let settings = state.store.snapshot().models;
    match tokio::task::spawn_blocking(move || crate::gguf::scan(&settings)).await {
        Ok(models) => Json(json!({ "models": models })).into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct ModelDirectories {
    directories: Vec<String>,
}

/// Saves the model folders alone (the setup wizard's step; Settings saves
/// them with everything else) and scans them. Each folder is reported with
/// whether it exists and how many models Ares runs from it. A folder that
/// does not exist is kept: it may be a disk that is not mounted yet.
async fn put_model_directories(
    State(state): State<AppState>,
    Json(input): Json<ModelDirectories>,
) -> Response {
    let mut directories: Vec<String> = Vec::new();
    for dir in input.directories.iter().map(|d| d.trim()) {
        if !dir.is_empty() && !directories.iter().any(|d| d == dir) {
            directories.push(dir.to_owned());
        }
    }
    if directories.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "name at least one model folder");
    }
    if let Some(dir) = directories.iter().find(|d| d.contains('\0')) {
        return json_error(
            StatusCode::BAD_REQUEST,
            &format!("model folder '{}' is not a valid path", dir.escape_debug()),
        );
    }
    let saved = directories.clone();
    if let Err(error) = state.store.update(|data| {
        data.models.directories = saved;
        Ok(())
    }) {
        return json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}"));
    }
    state
        .events
        .send("settings", json!({ "changed": "models.directories" }));
    let settings = state.store.snapshot().models;
    let scanned = tokio::task::spawn_blocking(move || {
        let models = crate::gguf::scan(&settings);
        let folders: Vec<Value> = settings
            .directories
            .iter()
            .map(|dir| {
                let path = expand_path(dir, None);
                let runs = models
                    .iter()
                    .filter(|m| m.ares_runs && std::path::Path::new(&m.path).starts_with(&path))
                    .count();
                json!({
                    "path": dir,
                    "absolute": path.to_string_lossy(),
                    "exists": path.is_dir(),
                    "models": runs,
                })
            })
            .collect();
        (models, folders)
    })
    .await;
    match scanned {
        Ok((models, folders)) => {
            Json(json!({ "folders": folders, "models": models })).into_response()
        }
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct CompanionsQuery {
    model: String,
}

/// The drafters and image projectors a model can use: its built-in MTP block
/// and the files in the model folders, each marked whether Ares would take it.
async fn model_companions(
    State(state): State<AppState>,
    Query(query): Query<CompanionsQuery>,
) -> Response {
    let data = state.store.snapshot();
    let model = expand_path(
        &query.model,
        Some(std::path::Path::new(&data.ares.working_dir)),
    );
    let settings = data.models.clone();
    match tokio::task::spawn_blocking(move || {
        crate::companions::for_model(&model, &crate::gguf::scan(&settings))
    })
    .await
    {
        Ok(companions) => Json(companions).into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

#[derive(Debug, Deserialize)]
struct BrowseQuery {
    path: Option<String>,
    hidden: Option<bool>,
}

async fn browse(State(state): State<AppState>, Query(query): Query<BrowseQuery>) -> Response {
    let data = state.store.snapshot();
    if !data.server.allow_fs_browse {
        return json_error(StatusCode::FORBIDDEN, "filesystem browsing is disabled");
    }
    let path = query
        .path
        .filter(|p| !p.trim().is_empty())
        .map(|p| expand_path(&p, None))
        .unwrap_or_else(crate::util::home_dir);
    let path = match path.canonicalize() {
        Ok(path) => path,
        Err(error) => return json_error(StatusCode::BAD_REQUEST, &error.to_string()),
    };
    if !path.is_dir() {
        return json_error(StatusCode::BAD_REQUEST, "not a directory");
    }
    let hidden = query.hidden.unwrap_or(false);
    let folder = path.clone();
    let listed = tokio::task::spawn_blocking(move || list_folder(&folder, hidden)).await;
    let (entries, truncated) = match listed {
        Ok(Ok(listed)) => listed,
        Ok(Err(error)) => return json_error(StatusCode::BAD_REQUEST, &error.to_string()),
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    };
    Json(json!({
        "path": path.to_string_lossy(),
        "parent": path.parent().map(|p| p.to_string_lossy()),
        "entries": entries,
        "truncated": truncated,
    }))
    .into_response()
}

/// The most entries a folder listing returns.
const MOST_ENTRIES: usize = 4000;

/// The most entries read from one folder; a folder with more is listed from
/// those, without reading the rest.
const MOST_READ: usize = 100_000;

/// A folder's entries, folders first, then by name; and whether there were
/// more than `MOST_ENTRIES`. A link is shown as what it points to, so a
/// linked model folder can be opened. The kinds come with the folder's own
/// listing (only links are followed) and sizes are read for the entries
/// returned alone, so a large folder costs little more than its names.
fn list_folder(path: &std::path::Path, hidden: bool) -> std::io::Result<(Vec<Value>, bool)> {
    let mut entries: Vec<(bool, String, String, std::path::PathBuf)> = Vec::new();
    let mut truncated = false;
    for (read, entry) in std::fs::read_dir(path)?
        .filter_map(std::result::Result::ok)
        .enumerate()
    {
        if read == MOST_READ {
            truncated = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !hidden && name.starts_with('.') {
            continue;
        }
        let entry_path = entry.path();
        // `is_dir` follows links; a broken one is not a folder.
        let is_dir = match entry.file_type() {
            Ok(kind) if !kind.is_symlink() => kind.is_dir(),
            _ => entry_path.is_dir(),
        };
        entries.push((is_dir, name.to_lowercase(), name, entry_path));
    }
    entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    truncated |= entries.len() > MOST_ENTRIES;
    entries.truncate(MOST_ENTRIES);
    let listed = entries
        .into_iter()
        .map(|(is_dir, _, name, entry_path)| {
            let size = if is_dir {
                0
            } else {
                std::fs::metadata(&entry_path)
                    .ok()
                    .filter(|m| m.is_file())
                    .map_or(0, |m| m.len())
            };
            json!({
                "name": name,
                "path": entry_path.to_string_lossy(),
                "is_dir": is_dir,
                "size": size,
            })
        })
        .collect();
    Ok((listed, truncated))
}

// ---------------------------------------------------------------------------
// Ares lifecycle

async fn start_ares(State(state): State<AppState>) -> Response {
    if let Some(busy) = tuning_busy(&state) {
        return busy;
    }
    match state.supervisor.start().await {
        Ok(()) => {
            Json(json!({ "success": true, "process": state.supervisor.state() })).into_response()
        }
        Err(error) => json_error(StatusCode::BAD_GATEWAY, &error.to_string()),
    }
}

async fn stop_ares(State(state): State<AppState>) -> Response {
    if let Some(busy) = tuning_busy(&state) {
        return busy;
    }
    match state.supervisor.stop().await {
        Ok(()) => {
            Json(json!({ "success": true, "process": state.supervisor.state() })).into_response()
        }
        Err(error) => json_error(StatusCode::BAD_GATEWAY, &error.to_string()),
    }
}

async fn restart_ares(State(state): State<AppState>) -> Response {
    if let Some(busy) = tuning_busy(&state) {
        return busy;
    }
    match state.supervisor.restart().await {
        Ok(()) => {
            Json(json!({ "success": true, "process": state.supervisor.state() })).into_response()
        }
        Err(error) => json_error(StatusCode::BAD_GATEWAY, &error.to_string()),
    }
}

// ---------------------------------------------------------------------------
// Doctor

async fn doctor(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    let mut checks = Vec::new();
    // Ares runs only from a build Easy-Ares made and stored.
    let program = state.builds.current_binary();
    checks.push(json!({
        "name": "Ares build",
        "ok": program.is_some(),
        "detail": match (state.builds.active(), &program) {
            (Some(build), Some(_)) => format!("stored build {}", build.name()),
            _ => crate::builds::NO_BUILD.to_owned(),
        },
    }));
    if let Some(program) = &program {
        match crate::ares::validate_binary(program, &data.ares.working_dir).await {
            Ok(info) => checks.push(json!({"name":"ares --version","ok":true,"detail":info.raw})),
            Err(error) => {
                checks.push(json!({"name":"ares --version","ok":false,"detail":error.to_string()}))
            }
        }
    }
    let gpu = tokio::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,memory.total",
            "--format=csv,noheader",
        ])
        .output()
        .await;
    match gpu {
        Ok(output) if output.status.success() => checks.push(json!({
            "name": "NVIDIA GPUs",
            "ok": true,
            "detail": String::from_utf8_lossy(&output.stdout).trim(),
        })),
        Ok(output) => checks.push(json!({
            "name": "NVIDIA GPUs",
            "ok": false,
            "detail": String::from_utf8_lossy(&output.stderr).trim(),
        })),
        Err(error) => {
            checks.push(json!({"name":"NVIDIA GPUs","ok":false,"detail":error.to_string()}))
        }
    }
    for dir in &data.models.directories {
        let path = expand_path(dir, None);
        checks.push(json!({
            "name": format!("model directory {dir}"),
            "ok": path.is_dir(),
            "detail": if path.is_dir() { path.to_string_lossy().into_owned() } else { "missing".into() },
        }));
    }
    let invalid: Vec<_> = data
        .configs
        .iter()
        .filter_map(|c| {
            c.validate(&data, true)
                .err()
                .map(|e| format!("{}: {e}", c.id))
        })
        .collect();
    checks.push(json!({
        "name": "configurations",
        "ok": invalid.is_empty(),
        "detail": if invalid.is_empty() { format!("{} valid", data.configs.len()) } else { invalid.join("; ") },
    }));
    checks.push(json!({
        "name": "applied preset",
        "ok": data.applied.is_some() && state.store.paths.preset.exists(),
        "detail": if state.store.paths.preset.exists() { state.store.paths.preset.to_string_lossy().into_owned() } else { "not applied".into() },
    }));
    checks.push(json!({
        "name": "internal address",
        "ok": parse_listen(&data.ares.internal_listen).is_ok(),
        "detail": data.ares.internal_listen,
    }));
    checks.push(json!({
        "name": "Ares process",
        "ok": state.supervisor.state().status == "running",
        "detail": serde_json::to_value(state.supervisor.state()).unwrap_or_default(),
    }));
    Json(json!({ "checks": checks })).into_response()
}

// ---------------------------------------------------------------------------
// Memory estimate

/// The parts of a configuration that decide its memory use. The editor sends
/// its unsaved draft; fields left out take Ares' defaults.
#[derive(Debug, Default, Deserialize)]
pub struct EstimateRequest {
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub options: std::collections::BTreeMap<String, Value>,
    #[serde(default)]
    pub exclusive_vram: String,
}

async fn estimate_draft(
    State(state): State<AppState>,
    Json(request): Json<EstimateRequest>,
) -> Response {
    Json(memory_estimate(&state, request).await).into_response()
}

async fn estimate_saved(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let data = state.store.snapshot();
    let Some(config) = data.config(&id) else {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    };
    let request = EstimateRequest {
        model: config.model.clone(),
        options: config.options.clone(),
        exclusive_vram: config.exclusive_vram.clone(),
    };
    Json(memory_estimate(&state, request).await).into_response()
}

async fn measured_loads(State(state): State<AppState>) -> Response {
    Json(json!({ "loads": state.memory.all() })).into_response()
}

// ---------------------------------------------------------------------------
// History, undo and trash (docs/auto-tune.md section 11)

/// Records a saved configuration in its history. A failure to keep history
/// never fails the save itself.
fn remember(state: &AppState, action: &str, config: &Config) {
    if let Err(error) = state.history.record(action, config) {
        tracing::warn!("keeping a revision of '{}': {error:#}", config.id);
    }
}

/// Saves `config` as the configuration with its id, adding it when it does
/// not exist, and records it with `action`.
fn put_config(state: &AppState, mut config: Config, action: &str) -> Response {
    let data = state.store.snapshot();
    if let Err(error) = config.validate(&data, false) {
        return json_error(StatusCode::BAD_REQUEST, &error.to_string());
    }
    config.updated_at = data.saved_at(&config);
    let saved = config.clone();
    match state.store.update(|data| {
        match data.configs.iter_mut().find(|c| c.id == saved.id) {
            Some(slot) => *slot = saved.clone(),
            None => {
                data.configs.push(saved.clone());
                data.configs.sort_by(|a, b| a.id.cmp(&b.id));
            }
        }
        Ok(())
    }) {
        Ok(()) => {
            remember(state, action, &config);
            state
                .events
                .send("configs", json!({ "changed": config.id }));
            Json(config_json(&state.store.snapshot(), &config)).into_response()
        }
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

async fn config_history(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let revisions: Vec<Value> = state
        .history
        .revisions(&id)
        .iter()
        .map(|r| {
            json!({
                "revision": r.revision,
                "at": r.at,
                "action": r.action,
                "config": r.config,
            })
        })
        .collect();
    Json(json!({ "config_id": id, "revisions": revisions })).into_response()
}

async fn config_revision(
    State(state): State<AppState>,
    Path((id, revision)): Path<(String, u64)>,
) -> Response {
    match state.history.revision(&id, revision) {
        Some(r) => Json(r).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "no such revision"),
    }
}

/// Puts back the saved configuration before the latest save: the newest
/// revision that differs from what is saved now.
async fn undo_config(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    let data = state.store.snapshot();
    let Some(current) = data.config(&id) else {
        return json_error(StatusCode::NOT_FOUND, "config not found");
    };
    let current = serde_json::to_value(Config {
        created_at: 0,
        updated_at: 0,
        ..current.clone()
    })
    .unwrap_or_default();
    let previous = state.history.revisions(&id).into_iter().find(|r| {
        serde_json::to_value(Config {
            created_at: 0,
            updated_at: 0,
            ..r.config.clone()
        })
        .unwrap_or_default()
            != current
    });
    match previous {
        Some(r) => put_config(&state, r.config, "undo"),
        None => json_error(
            StatusCode::CONFLICT,
            "nothing to undo: no earlier saved version",
        ),
    }
}

async fn restore_revision(
    State(state): State<AppState>,
    Path((id, revision)): Path<(String, u64)>,
) -> Response {
    match state.history.revision(&id, revision) {
        Some(r) => put_config(&state, r.config, "restore"),
        None => json_error(StatusCode::NOT_FOUND, "no such revision"),
    }
}

async fn list_trash(State(state): State<AppState>) -> Response {
    state.history.purge_trash();
    Json(json!({ "trash": state.history.trashed(), "days_kept": crate::history::TRASH_DAYS }))
        .into_response()
}

async fn restore_trash(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.store.snapshot().config(&id).is_some() {
        return json_error(
            StatusCode::CONFLICT,
            "a configuration with this id exists; rename or delete it first",
        );
    }
    let entry = match state.history.untrash(&id) {
        Ok(Some(entry)) => entry,
        Ok(None) => return json_error(StatusCode::NOT_FOUND, "not in the trash"),
        Err(error) => return json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")),
    };
    let response = put_config(&state, entry.config.clone(), "restore");
    if response.status().is_success() && entry.was_active {
        let _ = state.store.update(|data| {
            if data.active.is_none() {
                data.active = Some(id.clone());
            }
            Ok(())
        });
    }
    if !response.status().is_success() {
        // Put it back in the trash rather than lose it.
        let _ = state.history.trash(&entry.config, entry.was_active);
    }
    response
}

async fn delete_trash(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.history.untrash(&id) {
        Ok(Some(_)) => Json(json!({ "deleted": id })).into_response(),
        Ok(None) => json_error(StatusCode::NOT_FOUND, "not in the trash"),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")),
    }
}

async fn applied_history(State(state): State<AppState>) -> Response {
    let list: Vec<Value> = state
        .history
        .applies()
        .iter()
        .map(|a| {
            json!({
                "id": a.id,
                "at": a.at,
                "active": a.active,
                "config_ids": a.config_ids,
                "applied_at": a.applied.as_ref().map(|x| x.at),
            })
        })
        .collect();
    Json(json!({ "applied": list })).into_response()
}

/// Starts Ares again with an earlier preset, through the same safe apply
/// (stop, install, start, roll back on failure). The saved configurations
/// are left as they are; they show as not applied when they differ.
async fn restore_applied(State(state): State<AppState>, Path(id): Path<u64>) -> Response {
    if let Some(busy) = tuning_busy(&state) {
        return busy;
    }
    let Some(snapshot) = state.history.apply_snapshot(id) else {
        return json_error(StatusCode::NOT_FOUND, "no such earlier apply");
    };
    let operation = state.start_operation("undo-apply", snapshot.active.clone());
    let state2 = state.clone();
    let operation2 = operation.clone();
    tokio::spawn(async move {
        let before = state2.store.snapshot();
        let current_preset = std::fs::read_to_string(&state2.store.paths.preset).ok();
        // Go back to the build that ran it too, when it is still kept and
        // enabled; the restart of the apply then runs it.
        let build_before = state2.builds.active_id();
        let mut build_note = String::new();
        if let Some(build) = snapshot.build.as_deref()
            && build_before.as_deref() != Some(build)
        {
            match state2.builds.get(build) {
                Some(record) if record.enabled => {
                    if let Err(error) = state2.builds.set_active(build) {
                        tracing::warn!("switching back to build {build}: {error:#}");
                    } else {
                        build_note = format!(" on {}", record.name());
                    }
                }
                Some(record) => {
                    build_note = format!(
                        "; {} that ran it is disabled, so Ares stays on the current build",
                        record.name()
                    );
                }
                None => {
                    build_note = format!(
                        "; build {build} that ran it is no longer kept, so Ares stays on the current build"
                    );
                }
            }
        }
        // The earlier preset runs on the build that ran it, while kept.
        let run_on = snapshot
            .build
            .clone()
            .filter(|b| state2.builds.get(b).is_some_and(|r| r.enabled))
            .or_else(|| state2.builds.running_id());
        let result = state2.supervisor.apply(&snapshot.preset, run_on).await;
        if result.is_err()
            && let Some(build) = &build_before
            && state2.builds.active_id().as_deref() != Some(build.as_str())
        {
            // The apply rolled back; so does the build.
            let _ = state2.builds.set_active(build);
        }
        match result {
            Ok(()) => {
                let _ = state2.store.update(|data| {
                    data.applied = snapshot.applied.clone();
                    data.active = snapshot.active.clone();
                    Ok(())
                });
                // The undone apply can itself be put back.
                if let Some(preset) = current_preset
                    && let Err(error) = state2.history.record_apply(
                        preset,
                        before.applied.clone(),
                        before.active.clone(),
                        build_before.clone(),
                    )
                {
                    tracing::warn!("keeping the undone apply: {error:#}");
                }
                let note = preload_active(&state2, snapshot.active.as_deref()).await;
                state2.update_operation(
                    &operation2,
                    "done",
                    &format!("earlier configuration restored; Ares restarted{build_note}{note}"),
                    None,
                );
                state2
                    .events
                    .send("configs", json!({ "changed": "applied" }));
            }
            Err(error) => state2.update_operation(
                &operation2,
                "failed",
                "undo apply failed",
                Some(format!("{error:#}")),
            ),
        }
    });
    (
        StatusCode::ACCEPTED,
        Json(json!({ "operation_id": operation })),
    )
        .into_response()
}

/// Where recommendations put the prompt cache: the folder another
/// configuration already uses, so all models share one, else a default.
fn shared_cache_dir(data: &crate::store::FileData) -> String {
    data.configs
        .iter()
        .find_map(|c| c.options.get("cache").and_then(Value::as_str))
        .map(str::to_owned)
        .unwrap_or_else(|| "~/.cache/easy-ares/prompts".into())
}

pub(crate) async fn read_hardware(state: &AppState) -> crate::hardware::Hardware {
    let data = state.store.snapshot();
    let cache = expand_path(&shared_cache_dir(&data), None);
    crate::hardware::read(
        state.builds.current_binary().as_deref(),
        &data.ares.working_dir,
        &state.store.paths.state_dir,
        &cache,
    )
    .await
}

/// What test loads measured, per model, machine and Ares build, K/V format,
/// parallel requests and VRAM limit; recommendations read the ones of this
/// machine and build.
async fn list_profiles(State(state): State<AppState>) -> Response {
    let hardware = read_hardware(&state).await;
    let profiles: Vec<Value> = state
        .profiles
        .list()
        .into_iter()
        .map(|(key, profile)| {
            // hardware|model|kv|parallel|vram limit; the model path is the
            // only part that may hold "|", so split from both ends.
            let mut head = key.splitn(2, '|');
            let machine = head.next().unwrap_or_default().to_owned();
            let rest = head.next().unwrap_or_default();
            let mut tail = rest.rsplitn(4, '|');
            let vram = tail.next().unwrap_or_default().to_owned();
            let parallel = tail.next().and_then(|p| p.parse::<u64>().ok());
            let kv = tail.next().unwrap_or_default().to_owned();
            let model = tail.next().unwrap_or_default().to_owned();
            let name = std::path::Path::new(&model)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| model.clone());
            json!({
                "key": key,
                "machine": machine,
                "this_machine": machine == hardware.fingerprint,
                "model": model,
                "model_name": name,
                "kv": kv,
                "parallel": parallel,
                "vram_limit": vram,
                "loaded": profile.loaded,
                "held": profile.held,
                "room": profile.room(),
                "drafter": profile.drafter,
                "drafting": profile.drafting,
                "dropped": profile.dropped,
                "decode_tps": profile.decode_tps,
                "at": profile.at,
                "job": profile.job,
            })
        })
        .collect();
    Json(json!({ "profiles": profiles, "machine": hardware.fingerprint })).into_response()
}

#[derive(Debug, Deserialize)]
struct ProfileQuery {
    key: String,
}

/// Forgets one measured profile, so recommendations go back to the estimate.
async fn forget_profile(
    State(state): State<AppState>,
    Query(query): Query<ProfileQuery>,
) -> Response {
    if state.profiles.remove(&query.key) {
        Json(json!({ "success": true })).into_response()
    } else {
        json_error(StatusCode::NOT_FOUND, "no such profile")
    }
}

async fn get_hardware(State(state): State<AppState>) -> Response {
    Json(read_hardware(&state).await).into_response()
}

async fn refresh_hardware(State(state): State<AppState>) -> Response {
    crate::hardware::forget();
    Json(read_hardware(&state).await).into_response()
}

#[derive(Debug, Deserialize)]
struct RecommendRequest {
    model: String,
    /// The K/V format set on the configuration, kept as the user's choice.
    #[serde(default)]
    kv: Option<String>,
}

/// Ares' draft-vocabulary files, in the release (or source tree) the active
/// build came from: `<release>/bin/ares` → `<release>/docs/user/draft-vocab`.
/// The unpacked release stays in `<data>/releases/<tag>/` for this.
fn draft_vocab_dir(state: &AppState) -> Option<std::path::PathBuf> {
    let beside_program = |path: std::path::PathBuf| {
        let path = path.canonicalize().unwrap_or(path);
        path.ancestors()
            .take(5)
            .map(|dir| dir.join("docs/user/draft-vocab"))
            .find(|dir| dir.is_dir())
    };
    state
        .builds
        .active()
        .and_then(|build| beside_program(std::path::PathBuf::from(build.source_path)))
}

/// Safe runtime settings for a model on this machine, with reasons. It only
/// reads: no configuration changes and Ares is not touched.
async fn recommend_config(
    State(state): State<AppState>,
    Json(request): Json<RecommendRequest>,
) -> Response {
    if request.model.trim().is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "choose a model file first");
    }
    let data = state.store.snapshot();
    let hardware = read_hardware(&state).await;
    let build = current_build(&state).await;
    let base = (!data.ares.working_dir.trim().is_empty())
        .then(|| std::path::PathBuf::from(&data.ares.working_dir));
    let model = expand_path(&request.model, base.as_deref());
    let measured = state.memory.get(&model.to_string_lossy());
    let pid = state.supervisor.state().pid;
    let (cap, cap_source) =
        crate::preset::server_vram(&data).unwrap_or((String::new(), "Settings"));
    let server_ram_limit = crate::memory::parse_size(&data.ares.server.ram_limit);
    let models = data.models.clone();
    let cache_dir = shared_cache_dir(&data);
    // What test loads measured for this model on this machine, with one
    // request at a time and this K/V format, under the VRAM limit.
    let profile = {
        let mut probe = Config {
            model: request.model.clone(),
            ..Config::default()
        };
        probe.options.insert(
            "kv".into(),
            json!(
                request
                    .kv
                    .clone()
                    .filter(|k| !k.trim().is_empty())
                    .unwrap_or_else(|| "q8".into())
            ),
        );
        let key = crate::tuning::profile_key_for(&state, &hardware.fingerprint, &probe);
        state.profiles.get(&key)
    };
    let backend = data.ares.server.backend.clone();
    let vocab = draft_vocab_dir(&state);
    let result = tokio::task::spawn_blocking(move || {
        let scanned = crate::gguf::scan(&models);
        let env = crate::memory::Environment {
            gpus: crate::memory::read_gpus(pid),
            host: crate::memory::read_host(pid),
            measured,
            devices: Vec::new(),
            vram_cap: Some(cap.as_str()),
            cap_source,
            server_ram_limit,
        };
        let inputs = crate::recommend::Inputs {
            hardware: &hardware,
            build: build.as_deref(),
            companions: &crate::companions::for_model(&model, &scanned),
            env: &env,
            base: base.as_deref(),
            cache_dir,
            draft_vocab_dir: vocab,
            kv: request.kv.clone().filter(|k| !k.trim().is_empty()),
            profile: profile.as_ref(),
            backend: &backend,
        };
        let recommendation = crate::recommend::recommend(&model, &inputs);
        let kept = recommendation.keep();
        (recommendation, kept)
    })
    .await;
    match result {
        Ok((recommendation, kept)) => {
            let mut value = serde_json::to_value(&recommendation).unwrap_or_default();
            value["keep"] = serde_json::to_value(kept).unwrap_or_default();
            Json(value).into_response()
        }
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &error.to_string()),
    }
}

/// Estimates a configuration against this machine. Reading the model file and
/// asking nvidia-smi block, so they run off the async workers.
pub async fn memory_estimate(
    state: &AppState,
    request: EstimateRequest,
) -> crate::memory::Estimate {
    use crate::memory;
    let data = state.store.snapshot();
    let base = (!data.ares.working_dir.trim().is_empty())
        .then(|| std::path::PathBuf::from(&data.ares.working_dir));
    let model =
        (!request.model.trim().is_empty()).then(|| expand_path(&request.model, base.as_deref()));
    let measured = model
        .as_ref()
        .and_then(|m| state.memory.get(&m.to_string_lossy()));
    let pid = state.supervisor.state().pid;
    let devices: Vec<u32> = match request.options.get("devices") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|v| {
                v.as_str()
                    .and_then(|s| s.trim().parse().ok())
                    .or(v.as_u64().map(|n| n as u32))
            })
            .collect(),
        Some(Value::String(s)) => s.split(',').filter_map(|p| p.trim().parse().ok()).collect(),
        _ => Vec::new(),
    };
    let (cap, cap_source) = if request.exclusive_vram.trim().is_empty() {
        preset::server_vram(&data).unwrap_or((String::new(), "Settings"))
    } else {
        (
            request.exclusive_vram.clone(),
            "this configuration's exclusive VRAM limit",
        )
    };
    let server_ram_limit = memory::parse_size(&data.ares.server.ram_limit);
    let result = tokio::task::spawn_blocking(move || {
        let env = memory::Environment {
            gpus: memory::read_gpus(pid),
            host: memory::read_host(pid),
            measured,
            devices,
            vram_cap: Some(cap.as_str()),
            cap_source,
            server_ram_limit,
        };
        memory::estimate(model.as_deref(), &request.options, base.as_deref(), &env)
    })
    .await;
    result.unwrap_or_else(|error| crate::memory::Estimate::failed(&error.to_string()))
}

// ---------------------------------------------------------------------------
// Ares builds (docs/ares-builds.md Phase B)

/// Sets the configurations' own build to `build`, saved as a revision each.
fn keep_on_build(state: &AppState, ids: &[String], build: &str) -> anyhow::Result<()> {
    let data = state.store.snapshot();
    let mut kept = Vec::new();
    for id in ids {
        let Some(existing) = data.config(id) else {
            anyhow::bail!("config '{id}' does not exist");
        };
        if existing.ares_build.trim() == build {
            continue;
        }
        if state.history.revisions(id).is_empty() {
            remember(state, "saved", existing);
        }
        let mut config = existing.clone();
        config.ares_build = build.to_owned();
        config.updated_at = now_secs();
        kept.push(config);
    }
    state.store.update(|data| {
        for config in &kept {
            // The applied copy runs on the same build, or the preset would
            // differ from what was applied.
            if let Some(applied) = data.applied.as_mut()
                && let Some(slot) = applied.configs.iter_mut().find(|c| c.id == config.id)
            {
                slot.ares_build = config.ares_build.clone();
            }
            let Some(mut saved) = data.config(&config.id).cloned() else {
                continue;
            };
            saved.ares_build = config.ares_build.clone();
            let at = data.saved_at(&saved);
            if let Some(slot) = data.configs.iter_mut().find(|c| c.id == config.id) {
                slot.ares_build = config.ares_build.clone();
                slot.updated_at = at;
            }
        }
        Ok(())
    })?;
    for config in &kept {
        remember(state, "kept on build", config);
    }
    if !kept.is_empty() {
        state.events.send("configs", json!({ "kept": kept.len() }));
    }
    Ok(())
}

fn saved_ids(data: &crate::store::FileData) -> Vec<crate::builds::Saved> {
    crate::builds::saved(&data.configs)
}

/// The build a configuration runs on and what it accepts.
async fn config_build(
    state: &AppState,
    config: &Config,
) -> Option<std::sync::Arc<crate::capabilities::Build>> {
    let follow = state.builds.active_id();
    build_for(state, config.build_on(follow.as_deref()).as_deref()).await
}

/// A configuration's own build must be stored; a newly chosen one also
/// enabled. `before` is the build it had.
fn check_build_choice(
    state: &AppState,
    config: &Config,
    before: Option<&str>,
) -> Result<(), String> {
    let id = config.ares_build.trim();
    if id.is_empty() {
        return Ok(());
    }
    match state.builds.get(id) {
        None => Err(format!(
            "Ares build {id} is not stored; choose one of Settings → Ares builds, or follow Settings"
        )),
        Some(record) if !record.enabled && before != Some(id) => Err(format!(
            "{} is disabled; enable it in Settings → Ares builds first",
            record.name()
        )),
        Some(_) => Ok(()),
    }
}

/// Why configuration `id` cannot load on the Ares that runs: it is on
/// another build. Activating it switches.
fn on_other_build(state: &AppState, data: &crate::store::FileData, id: &str) -> Option<String> {
    let follow = state.builds.active_id();
    let config = data.applied_configs().iter().find(|c| c.id == id)?;
    let wanted = config.build_on(follow.as_deref());
    let running = crate::store::running_build(
        data.applied_configs(),
        data.active.as_deref(),
        follow.as_deref(),
    );
    (wanted != running).then(|| {
        let name = wanted
            .as_deref()
            .and_then(|b| state.builds.get(b))
            .map(|r| r.name())
            .unwrap_or_else(|| "another Ares build".into());
        format!("'{id}' runs on {name}; activate it to restart Ares on that build")
    })
}

/// Puts Ares on the active configuration's build with the applied
/// configurations that run on it, when it is not there already. Returns
/// whether Ares was restarted.
async fn follow_active_build(state: &AppState) -> anyhow::Result<bool> {
    let data = state.store.snapshot();
    let follow = state.builds.active_id();
    let (build, view) = data.for_build(data.applied_configs(), follow.as_deref());
    let text = preset::render_preset_for_ares(&view)?;
    let installed = std::fs::read_to_string(&state.store.paths.preset).ok();
    let running = state.supervisor.state().pid.is_some();
    if installed.as_deref() == Some(text.as_str())
        && (!running || state.builds.running_id() == build)
    {
        return Ok(false);
    }
    if let Some(checked) = build_for(state, build.as_deref()).await {
        for config in &view.configs {
            crate::capabilities::check_config(config, &checked)?;
        }
        let args =
            preset::build_args(&view, &state.store.paths.preset, preset::active_vram(&view))?;
        crate::capabilities::check_args(&args, &checked)?;
    }
    state.supervisor.apply(&text, build).await?;
    let hash = preset::preset_hash(&text);
    state.store.update(|data| {
        if let Some(applied) = data.applied.as_mut() {
            applied.preset_hash = hash.clone();
        }
        Ok(())
    })?;
    Ok(true)
}

async fn list_builds(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    let saved = saved_ids(&data);
    let active = state.builds.active_id();
    let previous = state.builds.previous_id();
    let builds: Vec<Value> = state
        .builds
        .list()
        .into_iter()
        .map(|record| {
            let mut value = serde_json::to_value(&record).unwrap_or_default();
            value["name"] = json!(record.name());
            value["active"] = json!(active.as_deref() == Some(record.id.as_str()));
            value["previous"] = json!(previous.as_deref() == Some(record.id.as_str()));
            value["needed_by"] = json!(state.builds.needed_by(&record.id, &saved));
            value
        })
        .collect();
    // The newest stored build, when it is newer than the one Ares runs: a
    // build Easy-Ares made that waits for the user to switch.
    let newer = state.builds.list().into_iter().next().filter(|newest| {
        newest.enabled
            && state
                .builds
                .active()
                .is_some_and(|a| a.id != newest.id && a.imported_at < newest.imported_at)
    });
    Json(json!({
        "builds": builds,
        "active": active,
        "previous": previous,
        "dir": state.builds.dir(),
        "keep_recent": crate::builds::KEEP_RECENT,
        "newer": newer.map(|b| json!({ "id": b.id, "name": b.name(), "label": b.label })),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct EditBuild {
    enabled: Option<bool>,
    label: Option<String>,
}

async fn edit_build(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(edit): Json<EditBuild>,
) -> Response {
    if edit.enabled == Some(false) && state.builds.active_id().as_deref() == Some(id.as_str()) {
        return json_error(
            StatusCode::CONFLICT,
            "the build Ares runs cannot be disabled; switch to another build first",
        );
    }
    let mut record = None;
    if let Some(enabled) = edit.enabled {
        match state.builds.set_enabled(&id, enabled) {
            Ok(r) => record = r,
            Err(error) => {
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}"));
            }
        }
    }
    if let Some(label) = &edit.label {
        match state.builds.set_label(&id, label) {
            Ok(r) => record = r,
            Err(error) => {
                return json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}"));
            }
        }
    }
    let Some(record) = record.or_else(|| state.builds.get(&id)) else {
        return json_error(StatusCode::NOT_FOUND, "build not found");
    };
    state.events.send("builds", json!({ "changed": id }));
    Json(json!({ "success": true, "build": record })).into_response()
}

#[derive(Deserialize)]
struct DeleteBuildQuery {
    #[serde(default)]
    force: bool,
}

async fn delete_build(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteBuildQuery>,
) -> Response {
    let saved = saved_ids(&state.store.snapshot());
    match state.builds.delete(&id, &saved, query.force) {
        Ok(Ok(())) => {
            state.events.send("builds", json!({ "deleted": id }));
            Json(json!({ "success": true })).into_response()
        }
        Ok(Err(crate::builds::DeleteRefusal::NotFound)) => {
            json_error(StatusCode::NOT_FOUND, "build not found")
        }
        Ok(Err(crate::builds::DeleteRefusal::Pinned(configs))) => json_error(
            StatusCode::CONFLICT,
            &format!(
                "{} run on this build; choose another build for them first",
                configs.join(", ")
            ),
        ),
        Ok(Err(crate::builds::DeleteRefusal::Active)) => json_error(
            StatusCode::CONFLICT,
            "Ares runs this build; switch to another build before deleting it",
        ),
        Ok(Err(crate::builds::DeleteRefusal::Needed(configs))) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": format!(
                    "{} last ran on this build; delete it anyway with force",
                    configs.join(", ")
                ),
                "needed_by": configs,
            })),
        )
            .into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")),
    }
}

/// Switches Ares to a stored build. An operation like apply. A build that lacks an option
/// the applied configurations or server settings use is refused before Ares
/// is stopped; a build that then fails to start is not rolled back.
#[derive(Debug, Default, Deserialize)]
struct ActivateBuildRequest {
    /// Configurations to keep on the build they run on now, set to it as
    /// their own build, instead of moving to the new one.
    #[serde(default)]
    keep: Vec<String>,
}

async fn activate_build(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Option<Json<ActivateBuildRequest>>,
) -> Response {
    let keep = body.map(|Json(b)| b.keep).unwrap_or_default();
    if let Some(busy) = tuning_busy(&state) {
        return busy;
    }
    let operation = state.start_operation("switch-build", None);
    let state2 = state.clone();
    let operation2 = operation.clone();
    tokio::spawn(async move {
        match do_switch_build(&state2, &id, &keep).await {
            Ok(message) => state2.update_operation(&operation2, "done", &message, None),
            Err(error) => state2.update_operation(
                &operation2,
                "failed",
                "switching builds failed",
                Some(format!("{error:#}")),
            ),
        }
        state2.events.send("builds", json!({ "changed": true }));
    });
    (
        StatusCode::ACCEPTED,
        Json(json!({ "operation_id": operation })),
    )
        .into_response()
}

async fn do_switch_build(
    state: &AppState,
    target: &str,
    keep: &[String],
) -> anyhow::Result<String> {
    let mut data = state.store.snapshot();
    let record = state
        .builds
        .get(target)
        .ok_or_else(|| anyhow::anyhow!("build '{target}' is not stored"))?;
    let name = record.name();
    if !record.enabled {
        anyhow::bail!("{name} is disabled; enable it in Settings → Ares builds first");
    }
    let previous = state.builds.active_id();
    if previous.as_deref() == Some(record.id.as_str()) {
        return Ok(format!("{name} is already the running build"));
    }
    // Refuse what the target build does not take before Ares is stopped.
    let binary = state.builds.binary_path(&record.id);
    let build = crate::capabilities::probe(
        &binary.to_string_lossy(),
        &data.ares.working_dir,
        &state.store.paths.state_dir,
    )
    .await?;
    // Configurations the user keeps on the build they run on now get it as
    // their own build, a revision each, before anything is checked.
    if !keep.is_empty() {
        let Some(current) = previous.clone() else {
            anyhow::bail!("no build runs now to keep configurations on");
        };
        keep_on_build(state, keep, &current)?;
        data = state.store.snapshot();
    }
    // The configurations that would run on it: those that follow Settings,
    // and those of their own on it.
    let blocked: Vec<String> = data
        .applied_configs()
        .iter()
        .filter(|c| {
            let own = c.ares_build.trim();
            own.is_empty() || own == record.id
        })
        .filter_map(|config| crate::capabilities::check_config(config, &build).err())
        .map(|error| error.to_string())
        .collect();
    if !blocked.is_empty() {
        anyhow::bail!(
            "{}. Migrate them (Configurations → Compatibility) or keep them on the build they run on now",
            blocked.join("; ")
        );
    }
    let args = preset::build_args(&data, &state.store.paths.preset, preset::active_vram(&data))?;
    crate::capabilities::check_args(&args, &build)?;

    state.builds.set_active(&record.id)?;
    state.builds.prune(&saved_ids(&data));
    // Start Ares when it runs, or when its last start failed (switching back
    // from a build that did not start); a stopped Ares stays stopped.
    let process = state.supervisor.state();
    if !(process.desired || process.pid.is_some() || process.status == "failed") {
        // Configurations that follow Settings move with it; the next start
        // reads a preset with what runs on its build.
        if data.applied.is_some() && state.store.paths.preset.exists() {
            let (_, view) = data.for_build(data.applied_configs(), Some(&record.id));
            let text = preset::render_preset_for_ares(&view)?;
            crate::util::atomic_write(&state.store.paths.preset, text.as_bytes())?;
            let hash = preset::preset_hash(&text);
            state.store.update(|data| {
                if let Some(applied) = data.applied.as_mut() {
                    applied.preset_hash = hash.clone();
                }
                Ok(())
            })?;
        }
        return Ok(format!(
            "{name} is selected; Ares runs it at its next start"
        ));
    }
    let back = previous
        .and_then(|id| state.builds.get(&id))
        .map(|r| format!(" Switch back to {} in Settings → Ares builds.", r.name()))
        .unwrap_or_default();
    // The active configuration may have a build of its own; Ares then stays
    // on it, and only the preset changes as configurations move builds.
    let (run_on, view) = data.for_build(data.applied_configs(), Some(&record.id));
    let text = preset::render_preset_for_ares(&view)?;
    let installed = std::fs::read_to_string(&state.store.paths.preset).ok();
    let result = if installed.as_deref() == Some(text.as_str()) {
        state.supervisor.restart().await
    } else {
        let started = state.supervisor.apply(&text, run_on.clone()).await;
        if started.is_ok() {
            let hash = preset::preset_hash(&text);
            state.store.update(|data| {
                if let Some(applied) = data.applied.as_mut() {
                    applied.preset_hash = hash.clone();
                }
                Ok(())
            })?;
        }
        started
    };
    result.map_err(|error| {
        anyhow::anyhow!(
            "Ares did not start on {name}: {error:#}. The build stays selected and nothing was rolled back.{back}"
        )
    })?;
    if run_on.as_deref() != Some(record.id.as_str()) {
        let own = run_on
            .as_deref()
            .and_then(|id| state.builds.get(id))
            .map(|r| r.name())
            .unwrap_or_else(|| "its own build".into());
        return Ok(format!(
            "{name} is now the build for configurations that follow Settings; \
             Ares stays on {own}, the active configuration's build"
        ));
    }
    Ok(format!("Switched to {name}"))
}

// ---------------------------------------------------------------------------
// Tuning jobs (docs/auto-tune.md section 12, Phase 3)

/// While a tuning job has Ares, nothing else may start or restart it.
fn tuning_busy(state: &AppState) -> Option<Response> {
    state.tuning.busy().then(|| {
        json_error(
            StatusCode::CONFLICT,
            "a tuning job or test run is using Ares; wait for it or cancel it first",
        )
    })
}

async fn start_tuning_job(
    State(state): State<AppState>,
    Json(request): Json<crate::tuning::JobRequest>,
) -> Response {
    match crate::tuning::start(&state, request).await {
        Ok(id) => (StatusCode::ACCEPTED, Json(json!({ "job_id": id }))).into_response(),
        Err(error) => {
            let message = format!("{error:#}");
            let code = if message.contains("already running") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            json_error(code, &message)
        }
    }
}

async fn list_tuning_jobs(State(state): State<AppState>) -> Response {
    Json(json!({
        "jobs": state.tuning.jobs(),
        "running": state.tuning.running().map(|j| j.id),
    }))
    .into_response()
}

async fn get_tuning_job(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.tuning.job(&id) {
        Some(job) => Json(job).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "tuning job not found"),
    }
}

async fn cancel_tuning_job(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.tuning.cancel(&id) {
        Json(json!({ "success": true, "note": "the job stops after the current step and puts Ares back" }))
            .into_response()
    } else {
        json_error(StatusCode::CONFLICT, "that job is not running")
    }
}

// ---------------------------------------------------------------------------
// Sampling templates

#[derive(Deserialize)]
struct TemplatesQuery {
    model: String,
}

/// The built-in sampling templates for a model file; the first is the
/// default for a new configuration.
async fn sampling_templates(
    State(state): State<AppState>,
    Query(query): Query<TemplatesQuery>,
) -> Response {
    let data = state.store.snapshot();
    let base = (!data.ares.working_dir.trim().is_empty())
        .then(|| std::path::PathBuf::from(&data.ares.working_dir));
    let model = expand_path(&query.model, base.as_deref());
    let templates =
        tokio::task::spawn_blocking(move || crate::sampling::templates_for_path(&model))
            .await
            .unwrap_or_default();
    Json(json!({ "templates": templates })).into_response()
}

#[derive(Deserialize, Default)]
struct TunedConfigRequest {
    /// The candidate to make it from; the job's winner when left out.
    #[serde(default)]
    candidate: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    /// Per cent of the context to leave free (0 to 50), so a result that
    /// loaded with no VRAM to spare still loads when the desktop takes more.
    /// Left out: what the result needs (`search::default_margin`).
    #[serde(default)]
    context_margin: Option<f64>,
}

/// A finished job's candidate that loaded: the one asked for, else the
/// job's winner.
#[allow(clippy::result_large_err)]
fn tuning_result(
    state: &AppState,
    job_id: &str,
    candidate: Option<usize>,
) -> Result<(crate::tuning::Job, usize, crate::tuning::Candidate), Response> {
    let Some(job) = state.tuning.job(job_id) else {
        return Err(json_error(StatusCode::NOT_FOUND, "tuning job not found"));
    };
    if job.status == "running" {
        return Err(json_error(
            StatusCode::CONFLICT,
            "the tuning job is still running; wait for its result",
        ));
    }
    let Some(n) = candidate.or(job.winner) else {
        return Err(json_error(
            StatusCode::CONFLICT,
            "nothing in this job loaded, so there is no result to use",
        ));
    };
    let Some(candidate) = job.candidates.iter().find(|c| c.n == n).cloned() else {
        return Err(json_error(
            StatusCode::NOT_FOUND,
            &format!("candidate {n} is not in this job"),
        ));
    };
    if candidate.status != "done" {
        return Err(json_error(
            StatusCode::CONFLICT,
            &format!("candidate {n} did not load; only a result that loaded can be used"),
        ));
    }
    Ok((job, n, candidate))
}

/// A configuration with a tuning result, what changed and the margin kept.
type Tuned = (
    Config,
    std::collections::BTreeMap<String, Value>,
    Option<f64>,
);

/// `config` with a candidate's runtime settings, and `margin` per cent of
/// its context left free; with what changed against `config` and the margin
/// kept. Nothing else of `config` changes.
#[allow(clippy::result_large_err)]
fn with_tuned_settings(
    mut config: Config,
    candidate: &crate::tuning::Candidate,
    margin: Option<f64>,
) -> Result<Tuned, Response> {
    for (key, value) in &candidate.options {
        if value.is_null() {
            config.options.remove(key);
        } else {
            config.options.insert(key.clone(), value.clone());
        }
    }
    let mut changed = candidate.options.clone();
    let margin = margin.filter(|m| *m > 0.0);
    if let Some(margin) = margin {
        if margin > 50.0 {
            return Err(json_error(
                StatusCode::BAD_REQUEST,
                "context_margin is 0 to 50 per cent",
            ));
        }
        let context = config
            .options
            .get("context")
            .and_then(Value::as_u64)
            .or_else(|| candidate.measured.as_ref().and_then(|m| m.context));
        let Some(context) = context else {
            return Err(json_error(
                StatusCode::BAD_REQUEST,
                "this result has no known context to leave a margin from",
            ));
        };
        let kept = crate::store::context_with_margin(context, margin);
        config.options.insert("context".into(), json!(kept));
        changed.insert("context".into(), json!(kept));
    }
    Ok((config, changed, margin))
}

#[derive(Deserialize, Default)]
struct UseTunedRequest {
    /// The candidate to use; the job's winner when left out.
    #[serde(default)]
    candidate: Option<usize>,
    /// Per cent of the context to leave free (0 to 50); left out, what the
    /// result needs (`search::default_margin`).
    #[serde(default)]
    context_margin: Option<f64>,
}

/// "Use these settings": a tuning result written into the configuration the
/// job tuned, as it is saved now, as a revision the history can undo. Only
/// the candidate's runtime settings change; the user asks for this, tuning
/// never does it by itself. Not applied: Apply & restart does that.
async fn use_tuned_settings(
    State(state): State<AppState>,
    Path(job_id): Path<String>,
    Json(request): Json<UseTunedRequest>,
) -> Response {
    let (job, n, candidate) = match tuning_result(&state, &job_id, request.candidate) {
        Ok(result) => result,
        Err(response) => return response,
    };
    let Some(current) = state.store.snapshot().config(&job.base_config_id).cloned() else {
        return json_error(
            StatusCode::NOT_FOUND,
            &format!(
                "configuration '{}' was deleted; keep the result as a new configuration instead",
                job.base_config_id
            ),
        );
    };
    let margin = request
        .context_margin
        .or_else(|| crate::search::default_margin(&job, &candidate, true));
    let (mut config, changed, margin) = match with_tuned_settings(current, &candidate, margin) {
        Ok(result) => result,
        Err(response) => return response,
    };
    config.tuned = Some(crate::store::TunedFrom {
        job: job.id.clone(),
        candidate: n,
        base_config_id: job.base_config_id.clone(),
        objective: job.objective.label().into(),
        at: now_secs(),
        changed,
        context_margin: margin,
    });
    put_config(&state, config, "tuned")
}

/// A new configuration from a tuning result: the job's base as it was, with
/// only the candidate's runtime settings changed. Sampling, chat and every
/// other setting stay the base's. Never a favorite, never applied; the base
/// is not changed.
async fn create_tuned_config(
    State(state): State<AppState>,
    Path(job_id): Path<String>,
    Json(request): Json<TunedConfigRequest>,
) -> Response {
    let (job, n, candidate) = match tuning_result(&state, &job_id, request.candidate) {
        Ok(result) => result,
        Err(response) => return response,
    };
    let data = state.store.snapshot();
    let Some(base) = job
        .base
        .clone()
        .or_else(|| data.config(&job.base_config_id).cloned())
    else {
        return json_error(
            StatusCode::NOT_FOUND,
            "the job's base configuration is gone",
        );
    };
    let id = match request
        .id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(id) => id.to_owned(),
        None => {
            let stem = format!("{}-tuned", base.id);
            let mut id = stem.clone();
            let mut k = 2;
            while data.config(&id).is_some() {
                id = format!("{stem}-{k}");
                k += 1;
            }
            id
        }
    };
    if data.config(&id).is_some() {
        return json_error(
            StatusCode::CONFLICT,
            &format!("a configuration '{id}' exists already"),
        );
    }
    let margin = request
        .context_margin
        .or_else(|| crate::search::default_margin(&job, &candidate, false));
    let (mut config, changed, margin) = match with_tuned_settings(base.clone(), &candidate, margin)
    {
        Ok(result) => result,
        Err(response) => return response,
    };
    config.id = id.clone();
    config.name = request
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| format!("{} — tuned ({})", base.name, job.objective.label()));
    config.favorite = false;
    config.load_on_startup = false;
    config.aliases = Vec::new();
    config.recommended = None;
    config.tuned = Some(crate::store::TunedFrom {
        job: job.id.clone(),
        candidate: n,
        base_config_id: base.id.clone(),
        objective: job.objective.label().into(),
        at: now_secs(),
        changed,
        context_margin: margin,
    });
    config.created_at = now_secs();
    let response = put_config(&state, config, "tuned");
    if response.status().is_success() {
        state.tuning.note_created(&state, &job.id, &id);
    }
    response
}

// ---------------------------------------------------------------------------
// Test runs (docs/tests.md)

async fn start_test_run(
    State(state): State<AppState>,
    Json(request): Json<crate::testbench::RunRequest>,
) -> Response {
    match crate::testbench::start(&state, request).await {
        Ok(id) => (StatusCode::ACCEPTED, Json(json!({ "run_id": id }))).into_response(),
        Err(error) => {
            let message = format!("{error:#}");
            let code = if message.contains("already running") {
                StatusCode::CONFLICT
            } else {
                StatusCode::BAD_REQUEST
            };
            json_error(code, &message)
        }
    }
}

async fn list_test_runs(State(state): State<AppState>) -> Response {
    Json(json!({
        "runs": state.tests.runs().iter().map(crate::testbench::Run::summary).collect::<Vec<_>>(),
        "running": state.tests.running().map(|r| r.id),
        "standard": crate::testbench::Plan::standard(crate::testbench::Tests::default()),
    }))
    .into_response()
}

async fn get_test_run(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.tests.run(&id) {
        Some(run) => Json(run).into_response(),
        None => json_error(StatusCode::NOT_FOUND, "test run not found"),
    }
}

#[derive(Deserialize)]
struct TestRunEdit {
    name: Option<String>,
    notes: Option<String>,
}

async fn edit_test_run(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(edit): Json<TestRunEdit>,
) -> Response {
    match state.tests.edit(&state, &id, edit.name, edit.notes) {
        Ok(run) => Json(run.summary()).into_response(),
        Err(error) if state.tests.run(&id).is_none() => {
            json_error(StatusCode::NOT_FOUND, &format!("{error:#}"))
        }
        Err(error) => json_error(StatusCode::BAD_REQUEST, &format!("{error:#}")),
    }
}

async fn delete_test_run(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    match state.tests.delete(&id) {
        Ok(()) => Json(json!({ "success": true })).into_response(),
        Err(error) if state.tests.run(&id).is_none() => {
            json_error(StatusCode::NOT_FOUND, &format!("{error:#}"))
        }
        Err(error) => json_error(StatusCode::CONFLICT, &format!("{error:#}")),
    }
}

async fn cancel_test_run(State(state): State<AppState>, Path(id): Path<String>) -> Response {
    if state.tests.cancel(&id) {
        Json(json!({ "success": true, "note": "the run stops after the current step and puts Ares back" }))
            .into_response()
    } else {
        json_error(StatusCode::CONFLICT, "that run is not running")
    }
}

#[derive(Deserialize)]
struct CompareQuery {
    /// Run ids separated by commas.
    runs: String,
    /// `json` (the default) or `csv`.
    #[serde(default)]
    format: Option<String>,
}

async fn compare_test_runs(
    State(state): State<AppState>,
    Query(query): Query<CompareQuery>,
) -> Response {
    let mut runs = Vec::new();
    for id in query
        .runs
        .split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match state.tests.run(id) {
            Some(run) => runs.push(run),
            None => {
                return json_error(
                    StatusCode::NOT_FOUND,
                    &format!("test run '{id}' does not exist"),
                );
            }
        }
    }
    if runs.is_empty() {
        return json_error(StatusCode::BAD_REQUEST, "name at least one run in runs");
    }
    match query.format.as_deref() {
        Some("csv") => (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"easy-ares-tests.csv\"",
                ),
            ],
            crate::testbench::compare_csv(&runs),
        )
            .into_response(),
        None | Some("json") => Json(crate::testbench::compare(&runs)).into_response(),
        Some(other) => json_error(
            StatusCode::BAD_REQUEST,
            &format!("format '{other}' is not known; use json or csv"),
        ),
    }
}

/// The user's score, ticks and note for one coding-challenge attempt.
async fn judge_challenge(
    State(state): State<AppState>,
    Path((id, config, attempt)): Path<(String, String, u32)>,
    Json(verdict): Json<crate::testbench::Verdict>,
) -> Response {
    match state.tests.judge(&state, &id, &config, attempt, verdict) {
        Ok(_) => Json(json!({ "success": true })).into_response(),
        Err(error) => {
            let message = format!("{error:#}");
            let code = if message.contains("does not exist") || message.contains("has no") {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::BAD_REQUEST
            };
            json_error(code, &message)
        }
    }
}

// ---------------------------------------------------------------------------
// Ares from its releases (src/releases.rs)

async fn get_releases(State(state): State<AppState>) -> Response {
    let data = state.store.snapshot();
    let mut saved = state.releases.saved();
    // A release whose build was pruned or deleted is not installed any more.
    saved.keep_stored(|id| state.builds.get(id).is_some());
    // A check made while pre-releases were offered may hold some: with them
    // turned off since, they are not offered (a download would not find them).
    if !data.ares.releases.prereleases {
        saved.releases.retain(|r| !r.prerelease);
    }
    // A check of another repository says nothing about this one.
    let current = saved.repository == data.ares.releases.repository;
    let running = state
        .builds
        .active()
        .and_then(|b| saved.installed.iter().find(|i| i.build_id == b.id).cloned());
    let newer = if current { saved.newer() } else { Vec::new() };
    let builds_stored = !state.builds.list().is_empty();
    Json(json!({
        "settings": {
            "repository": data.ares.releases.repository,
            "prereleases": data.ares.releases.prereleases,
        },
        "checked_at": current.then_some(saved.checked_at).flatten(),
        "releases": if current { saved.releases.clone() } else { Vec::new() },
        "installed": saved.installed,
        "running": running,
        "newer": newer,
        // With a build stored, a newer release is an update, also when Ares
        // runs a build from before releases (none installed yet). With none,
        // the dashboard offers Install instead.
        "update_available": !newer.is_empty() && builds_stored,
        "job": state.releases.job(),
        "builds_stored": builds_stored,
    }))
    .into_response()
}

#[derive(Deserialize)]
struct ReleaseSettingsInput {
    repository: String,
    #[serde(default)]
    prereleases: bool,
}

/// The repository and pre-releases. The API address stays as the settings
/// file has it.
async fn put_release_settings(
    State(state): State<AppState>,
    Json(input): Json<ReleaseSettingsInput>,
) -> Response {
    let mut settings = state.store.snapshot().ares.releases;
    settings.repository = input.repository.trim().to_owned();
    settings.prereleases = input.prereleases;
    if let Err(error) = crate::releases::validate_settings(&settings) {
        return json_error(StatusCode::BAD_REQUEST, &format!("{error:#}"));
    }
    if state.releases.running() {
        return json_error(
            StatusCode::CONFLICT,
            "an Ares release check or download is running; wait for it or cancel it first",
        );
    }
    match state.store.update(|data| {
        data.ares.releases = settings.clone();
        Ok(())
    }) {
        Ok(()) => Json(json!({ "success": true })).into_response(),
        Err(error) => json_error(StatusCode::INTERNAL_SERVER_ERROR, &format!("{error:#}")),
    }
}

async fn check_releases(State(state): State<AppState>) -> Response {
    let settings = state.store.snapshot().ares.releases;
    match state.releases.start_check(settings) {
        Ok(id) => Json(json!({ "job_id": id })).into_response(),
        Err(error) => json_error(StatusCode::CONFLICT, &format!("{error:#}")),
    }
}

#[derive(Deserialize, Default)]
struct DownloadRelease {
    /// A release tag; the newest when left out.
    #[serde(default)]
    tag: Option<String>,
}

async fn download_release(
    State(state): State<AppState>,
    body: Option<Json<DownloadRelease>>,
) -> Response {
    let tag = body
        .and_then(|Json(b)| b.tag)
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty());
    // A bad request, not a conflict: 409 means a job is running.
    if let Some(Err(error)) = tag.as_deref().map(crate::releases::validate_tag) {
        return json_error(StatusCode::BAD_REQUEST, &format!("{error:#}"));
    }
    match state.releases.start_download(state.clone(), tag) {
        Ok(id) => Json(json!({ "job_id": id })).into_response(),
        Err(error) => json_error(StatusCode::CONFLICT, &format!("{error:#}")),
    }
}

async fn cancel_release(State(state): State<AppState>) -> Response {
    if state.releases.cancel() {
        Json(json!({ "success": true })).into_response()
    } else {
        json_error(
            StatusCode::CONFLICT,
            "no Ares release check or download is running",
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_lists_folders_first_with_links_followed() {
        let dir = std::env::temp_dir().join(format!("easy-ares-browse-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("Models")).unwrap();
        std::fs::write(dir.join("b.gguf"), b"12345").unwrap();
        std::fs::write(dir.join("A.gguf"), b"1").unwrap();
        std::fs::write(dir.join(".hidden"), b"").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("Models"), dir.join("linked")).unwrap();
            std::os::unix::fs::symlink(dir.join("gone"), dir.join("broken")).unwrap();
        }
        let (listed, truncated) = list_folder(&dir, false).unwrap();
        assert!(!truncated);
        let shown: Vec<(&str, bool, u64)> = listed
            .iter()
            .map(|v| {
                (
                    v["name"].as_str().unwrap(),
                    v["is_dir"].as_bool().unwrap(),
                    v["size"].as_u64().unwrap(),
                )
            })
            .collect();
        #[cfg(unix)]
        assert_eq!(
            shown,
            [
                ("linked", true, 0),
                ("Models", true, 0),
                ("A.gguf", false, 1),
                ("b.gguf", false, 5),
                ("broken", false, 0),
            ]
        );
        let (listed, _) = list_folder(&dir, true).unwrap();
        assert!(listed.iter().any(|v| v["name"] == ".hidden"));

        // A folder with more than it returns is cut after sorting.
        for n in 0..MOST_ENTRIES + 1 {
            std::fs::write(dir.join(format!("f{n:05}")), b"").unwrap();
        }
        let (listed, truncated) = list_folder(&dir, false).unwrap();
        assert!(truncated);
        assert_eq!(listed.len(), MOST_ENTRIES);
        assert_eq!(listed[0]["name"], "linked");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
