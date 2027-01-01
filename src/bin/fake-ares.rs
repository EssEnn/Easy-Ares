//! A tiny Ares-compatible HTTP server for tests and local demos.
//!
//! It is not part of the normal build. Enable it with:
//!
//! ```sh
//! cargo run --features test-fixture --bin fake-ares -- \
//!   --models-preset ./state/preset.ini --port 18000
//! ```
//!
//! It reads model sections from a preset file, serves `/health`,
//! `/v1/models`, `/metrics`, `/props`, `/models/load`, `/models/unload` and a
//! minimal chat completion endpoint. It is intentionally small and is never a
//! substitute for Ares.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde_json::{Value, json};
use tokio::sync::RwLock;

#[derive(Debug, Clone)]
struct Model {
    id: String,
    aliases: Vec<String>,
    context_length: u64,
    options: BTreeMap<String, String>,
    loaded: bool,
    /// When a load was last asked for.
    asked_at: Option<std::time::Instant>,
    model_path: Option<String>,
}

#[derive(Clone)]
struct App {
    unhealthy: bool,
    /// Told at each healthy answer of `/health`.
    healthy: Arc<tokio::sync::Notify>,
    models: Arc<RwLock<Vec<Model>>>,
    requests: Arc<AtomicU64>,
    prompt_tokens: Arc<AtomicU64>,
    generated_tokens: Arc<AtomicU64>,
    /// Prompts kept in the prompt cache, by their text.
    cached: Arc<std::sync::Mutex<std::collections::HashSet<String>>>,
}

/// The help of Ares `0a8ffef`, so the capability parser and the option checks
/// see the real format and the real options.
const HELP: &str = include_str!("../../tests/fixtures/ares-help/0a8ffef.txt");

/// A copy of this binary with `FAKE-ARES-VARIANT:<name>` appended (an ELF file
/// tolerates trailing bytes) is another build, with its own hash. `checks`
/// answers --help-json and --check-preset, like Ares 9ff45848 and later. `no-vram`
/// answers --help without `--vram`, like Ares before it had the option;
/// `no-vram,kv` drops both. `reworded` words its log lines otherwise.
fn variant() -> Option<String> {
    let exe = std::fs::read(std::env::current_exe().ok()?).ok()?;
    let tail = &exe[exe.len().saturating_sub(256)..];
    let text = String::from_utf8_lossy(tail);
    let (_, rest) = text.rsplit_once("FAKE-ARES-VARIANT:")?;
    Some(rest.trim().to_owned())
}

fn help() -> String {
    // `no-a,b` drops the options --a and --b.
    let Some(dropped) = variant().and_then(|v| v.strip_prefix("no-").map(str::to_owned)) else {
        return HELP.to_owned();
    };
    let dropped: Vec<String> = dropped.split(',').map(|n| format!("--{n} ")).collect();
    let mut out = String::new();
    let mut skipping = false;
    for line in HELP.lines() {
        let indent = line.len() - line.trim_start().len();
        if dropped
            .iter()
            .any(|d| line.trim_start().starts_with(d.as_str()))
        {
            skipping = true;
            continue;
        }
        if skipping && indent > 8 {
            continue;
        }
        skipping = false;
        out.push_str(line);
        out.push('\n');
    }
    out
}

/// `--help-json` in the shape of Ares 9ff45848, made from the help: each
/// option's scope from the Easy-Ares catalog (a model's key is `model`, the
/// meta options `command`, the rest `server`).
fn help_json() -> String {
    use easy_ares::options::Scope;
    let caps = easy_ares::capabilities::parse_help(&help());
    let mut options: Vec<Value> = caps
        .flags
        .values()
        .map(|f| {
            let scope = match easy_ares::options::find(&f.name).map(|o| o.scope) {
                Some(Scope::Model) => "model",
                _ if ["help", "version", "config"].contains(&f.name.as_str()) => "command",
                _ => "server",
            };
            json!({
                "flag": format!("--{}", f.name),
                "short": f.short.as_ref().map(|s| format!("-{s}")),
                "off": f.negation.as_ref().map(|s| format!("--{s}")),
                "key": (scope != "command").then(|| f.name.clone()),
                "kind": f.value,
                "value": f.placeholder.as_ref().map(|p| format!("<{p}>")),
                "choices": f.choices,
                "default": f.default,
                "scope": scope,
                "repeats": false,
                "group": f.group,
                "help": f.description,
            })
        })
        .collect();
    for (flag, kind, help) in [
        (
            "--help-json",
            "switch",
            "Print every option as JSON and exit",
        ),
        ("--check-preset", "path", "Check a preset file and exit"),
    ] {
        options.push(json!({ "flag": flag, "kind": kind, "scope": "command", "help": help }));
    }
    let keys = ["aliases", "load-on-startup", "idle-unload"].map(|k| json!({ "key": k }));
    serde_json::to_string_pretty(&json!({
        "ares": "ares 0.0.1-fake (easy-ares test fixture, 2026-01-01)",
        "options": options,
        "preset_keys": keys,
    }))
    .unwrap()
}

/// `--check-preset <FILE>` as Ares 9ff45848 answers it: a line per problem
/// on standard error and 1, or `<file>: ok, N model(s)` and 0. It finds a
/// model file that does not exist (`<file>:<line>: …`) and
/// `fake-check-refuses = <why>` in a section (`<file>: [<id>]: <why>`, as
/// Ares says what a model's own file is wrong in).
fn check_preset(file: &str) -> i32 {
    let Ok(text) = std::fs::read_to_string(file) else {
        eprintln!("{file}: cannot read the preset file");
        return 1;
    };
    let mut problems = Vec::new();
    let mut section = String::new();
    let mut models = 0;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if let Some(id) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            section = id.to_owned();
            models += 1;
        } else if let Some((key, value)) = line.split_once('=') {
            let value = value.trim();
            match key.trim() {
                "model" if !std::path::Path::new(value).exists() => problems.push(format!(
                    "{file}:{}: the model file '{value}' does not exist",
                    index + 1
                )),
                "fake-check-refuses" => problems.push(format!("{file}: [{section}]: {value}")),
                _ => {}
            }
        }
    }
    if problems.is_empty() {
        let s = if models == 1 { "" } else { "s" };
        println!("{file}: ok, {models} model{s}");
        return 0;
    }
    for problem in problems {
        eprintln!("{problem}");
    }
    1
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("ares 0.0.1-fake (easy-ares test fixture, 2026-01-01)");
        return;
    }
    // Answer --help and exit, in the layout real Ares uses, instead of
    // starting a server.
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print!("{}", help());
        return;
    }
    // --help-json and --check-preset came with Ares 9ff45848; the fake plays
    // 0a8ffef, which refuses them as an unknown option, unless it is the
    // variant `checks`.
    for flag in ["--help-json", "--check-preset"] {
        if args.iter().any(|a| a == flag) && variant().as_deref() != Some("checks") {
            eprintln!("error: unknown option '{flag}'\nrun 'ares --help' for the options");
            std::process::exit(2);
        }
    }
    if args.iter().any(|a| a == "--help-json") {
        println!("{}", help_json());
        return;
    }
    if let Some(at) = args.iter().position(|a| a == "--check-preset") {
        let Some(file) = args.get(at + 1) else {
            eprintln!("error: option '--check-preset' needs a value");
            std::process::exit(2);
        };
        std::process::exit(check_preset(file));
    }
    // The variant `broken` answers --version and --help but cannot serve,
    // like a build that fails at startup.
    if variant().as_deref() == Some("broken") {
        eprintln!("fake-ares: this build is broken on purpose");
        std::process::exit(3);
    }
    let mut port = 18000u16;
    let mut host = "127.0.0.1".to_owned();
    let mut preset = None;
    // Read once at the start, like Ares.
    let mut keys: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" if i + 1 < args.len() => {
                port = args[i + 1].parse().unwrap_or(port);
                i += 2;
            }
            "--host" if i + 1 < args.len() => {
                host = args[i + 1].clone();
                i += 2;
            }
            "--models-preset" if i + 1 < args.len() => {
                preset = Some(args[i + 1].clone());
                i += 2;
            }
            "--api-key-file" if i + 1 < args.len() => {
                let text = std::fs::read_to_string(&args[i + 1]).expect("the key file");
                keys = text.lines().map(str::to_owned).collect();
                i += 2;
            }
            _ => i += 1,
        }
    }
    let mut models = preset.as_deref().map(read_preset).unwrap_or_default();
    // Like Ares, refuse to start when a section names a model file that does
    // not exist. Tests use this to exercise the apply rollback path.
    for model in &models {
        if let Some(path) = &model.model_path
            && !std::path::Path::new(path).exists()
        {
            eprintln!("error: model file for [{}] not found: {path}", model.id);
            std::process::exit(2);
        }
    }
    // `fake-fail-once = <file>` fails one start: the file is removed and the
    // process exits before it is healthy.
    if let Some(file) = models.iter().find_map(|m| m.options.get("fake-fail-once"))
        && std::fs::remove_file(file).is_ok()
    {
        eprintln!("fake-ares: this start fails on purpose");
        std::process::exit(1);
    }
    // `fake-unhealthy = true` in any section keeps /health failing, which
    // exercises the startup-timeout path.
    let unhealthy = models
        .iter()
        .any(|m| m.options.get("fake-unhealthy").is_some_and(|v| v == "true"));
    let healthy = Arc::new(tokio::sync::Notify::new());
    // `fake-crash-after = <ms>` makes the process exit with code 1 that long
    // after it first says it is healthy (counted from the start, a slow
    // machine could see it crash before it was up), which exercises the crash-restart path.
    if let Some(ms) = models
        .iter()
        .find_map(|m| m.options.get("fake-crash-after")?.parse::<u64>().ok())
    {
        let healthy = healthy.clone();
        tokio::spawn(async move {
            healthy.notified().await;
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            eprintln!("fake-ares: crashing on purpose");
            std::process::exit(1);
        });
    }
    if models.is_empty() {
        models.push(Model {
            id: "fake".into(),
            aliases: Vec::new(),
            context_length: 32768,
            options: BTreeMap::new(),
            loaded: true,
            asked_at: None,
            model_path: None,
        });
    } else if let Some(first) = models.first_mut() {
        // The model that takes Ares down waits to be asked for.
        first.loaded = first.options.get("parallel").is_none_or(|n| n != "31");
    }
    if models.iter().any(never_ends) {
        // Like Ares, which finishes its answers before it stops.
        tokio::spawn(async {
            use tokio::signal::unix::{SignalKind, signal};
            let mut stop = signal(SignalKind::terminate()).expect("SIGTERM handler");
            while stop.recv().await.is_some() {}
        });
    }
    if let Some(folder) = models.iter().find_map(slow_cache) {
        // Like Ares, which writes its prompt cache after the last answer.
        tokio::spawn(async move {
            use tokio::signal::unix::{SignalKind, signal};
            let mut stop = signal(SignalKind::terminate()).expect("SIGTERM handler");
            stop.recv().await;
            tokio::time::sleep(std::time::Duration::from_secs(14)).await;
            std::fs::write(std::path::Path::new(&folder).join("written"), "")
                .expect("write the prompt cache");
            std::process::exit(0);
        });
    }
    for model in &models {
        eprintln!(
            "fake-ares: model {} ({} tokens)",
            model.id, model.context_length
        );
        if let Some(path) = &model.model_path {
            print_load_log(path, model.context_length, drafts(model));
        }
    }
    let app = App {
        unhealthy,
        healthy,
        models: Arc::new(RwLock::new(models)),
        requests: Arc::new(AtomicU64::new(42)),
        prompt_tokens: Arc::new(AtomicU64::new(12_345)),
        generated_tokens: Arc::new(AtomicU64::new(6_789)),
        cached: Arc::default(),
    };
    let router = Router::new()
        .route("/health", get(health))
        .route("/v1/models", get(list_models))
        .route("/metrics", get(metrics))
        .route("/props", get(props))
        .route("/models/load", post(load))
        .route("/models/unload", post(unload))
        .route("/v1/chat/completions", post(chat))
        .route("/tokenize", post(tokenize))
        .with_state(app)
        .layer(axum::middleware::from_fn_with_state(
            Arc::new(keys),
            want_key,
        ));
    let address: SocketAddr = format!("{host}:{port}")
        .parse()
        .expect("valid listen address");
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .expect("bind fake-ares");
    eprintln!("fake-ares listening on http://{address}");
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown())
        .await
        .expect("serve fake-ares");
}

/// Like Ares: with keys, every route but `/health` wants one of them.
async fn want_key(
    State(keys): State<Arc<Vec<String>>>,
    request: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let given = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok()?.strip_prefix("Bearer "));
    let known = given.is_some_and(|given| keys.iter().any(|key| key == given));
    if keys.is_empty() || known || request.uri().path() == "/health" {
        return next.run(request).await;
    }
    (
        StatusCode::UNAUTHORIZED,
        Json(json!({ "error": { "message": "this server wants an API key", "code": "invalid_api_key" } })),
    )
        .into_response()
}

/// `parallel = 30`: an answer that never ends, which holds SIGTERM up.
fn never_ends(model: &Model) -> bool {
    model.options.get("parallel").is_some_and(|n| n == "30")
}

/// `parallel = 32` with a `cache` folder: a prompt cache that takes longer to
/// write at the end than a stop without one is given.
fn slow_cache(model: &Model) -> Option<String> {
    let slow = model.options.get("parallel").is_some_and(|n| n == "32");
    model.options.get("cache").filter(|_| slow).cloned()
}

/// The longest context the fake keeps a model drafter beside; like Ares it
/// loads a longer one without the drafter, without an error, and writes
/// slower.
const DRAFTER_ROOM: u64 = 50_000;

/// Whether the drafter `drafters = mtp` asks for has room; None: not asked.
fn drafts(model: &Model) -> Option<bool> {
    model
        .options
        .get("drafters")
        .filter(|d| d.contains("mtp"))
        .map(|_| model.context_length <= DRAFTER_ROOM)
}

/// A json log line like Ares'. The variant `reworded` says some of them in
/// other words, like a later Ares.
fn log_line(message: &str, path: Option<&str>) {
    static REWORDED: std::sync::LazyLock<bool> =
        std::sync::LazyLock::new(|| variant().as_deref() == Some("reworded"));
    let message = if *REWORDED {
        message
            .replace("; taken ", "; in use ")
            .replace(" finished (", " completed (")
    } else {
        message.to_owned()
    };
    let mut fields = json!({ "message": message });
    if let Some(path) = path {
        fields["path"] = json!(path);
    }
    eprintln!("{}", json!({ "level": "INFO", "fields": fields }));
}

/// The lines real Ares logs for a request it answered, in its order.
fn print_request_log(id: u64, model: &str, prompt: u64, cached: u64) {
    let computed = prompt - cached;
    for what in [
        format!("taken: chat, model {model}"),
        format!(
            "started after 122 us: prompt of {prompt} tokens, {cached} from the cache, {computed} to compute"
        ),
        format!(
            "finished (stop): prompt of {prompt} tokens ({cached} from the cache), 40 generated"
        ),
        format!(
            "prompt eval time = {computed}.00 ms / {computed} tokens ( 1.00 ms per token, 1000.00 tokens per second)"
        ),
        "       eval time = 1000.00 ms / 40 tokens ( 25.00 ms per token, 40.00 tokens per second)"
            .to_owned(),
    ] {
        log_line(&format!("request {id:016x} {what}"), None);
    }
}

/// The memory lines real Ares logs while it loads a model (json format,
/// trimmed), so Easy-Ares' load recorder can be tested end to end.
fn print_load_log(path: &str, context: u64, drafts: Option<bool>) {
    let line = |message: String| log_line(&message, Some(path));
    line("opened the model file".into());
    line("device 0: Fake GPU, compute capability 8.9, 14.30 GiB of 15.62 GiB free; a cap of 14.80 GiB (--vram), of which the engine holds 238.0 MiB there already: a plan may take 14.30 GiB".into());
    line(format!(
        "plan: context of {context} tokens for all sequences together (as asked); 1 sequence at once (as asked)"
    ));
    line(format!(
        "plan: K in q8, V in q8; {}",
        match drafts {
            Some(true) =>
                "drafts from the model's MTP block on device 0 (a vocabulary of 57903 tokens) and from earlier text, windows of up to 8 rows",
            Some(false) =>
                "no speculation: the model has no MTP block on a device of this placement",
            None => "drafts from earlier text",
        }
    ));
    line("plan: RAM, at most 16.00 GiB for the engine (as asked): 10.8 MiB for its step buffers, 398.7 MiB for the token embedding table and the rows of a step (locked at load)".into());
    line("device 0 (Fake GPU): weights 9.88 GiB in 3.7 s, recurrent state 149.6 MiB (149.6 MiB per sequence), K and V 1.07 GiB (34.3 MiB per 1000 tokens), step scratch 244.5 MiB; taken 11.43 GiB, free 2.87 GiB".into());
}

async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}

fn read_preset(path: &str) -> Vec<Model> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let mut models = Vec::new();
    let mut current: Option<Model> = None;
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            if let Some(model) = current.take() {
                models.push(model);
            }
            current = Some(Model {
                id: line[1..line.len() - 1].to_owned(),
                aliases: Vec::new(),
                context_length: 32768,
                options: BTreeMap::new(),
                loaded: false,
                asked_at: None,
                model_path: None,
            });
        } else if let Some((key, value)) = line.split_once('=') {
            let Some(model) = current.as_mut() else {
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            match key {
                "aliases" => {
                    model.aliases = value
                        .split(',')
                        .map(str::trim)
                        .filter(|v| !v.is_empty())
                        .map(str::to_owned)
                        .collect();
                }
                "context" => {
                    model.context_length = value.parse().unwrap_or(32768);
                    model.options.insert(key.to_owned(), value.to_owned());
                }
                "model" => model.model_path = Some(value.to_owned()),
                _ => {
                    model.options.insert(key.to_owned(), value.to_owned());
                }
            }
        }
    }
    if let Some(model) = current {
        models.push(model);
    }
    models
}

async fn health(State(app): State<App>) -> Response {
    if app.unhealthy {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({ "status": "loading" })),
        )
            .into_response();
    }
    app.healthy.notify_one();
    Json(json!({ "status": "ok" })).into_response()
}

async fn list_models(State(app): State<App>) -> Json<Value> {
    let models = app.models.read().await;
    let data: Vec<Value> = models
        .iter()
        .map(|model| {
            json!({
                "id": model.id,
                "object": "model",
                "owned_by": "ares",
                "created": 1_760_000_000u64,
                "context_length": model.context_length,
                "aliases": model.aliases,
                // A context over 1M tokens fails to load, like a real model that
                // does not fit; the setup and test-run tests use it.
                // A model of 32 requests at a time is too large in any context.
                "status": if model.options.get("parallel").is_some_and(|n| n == "32") {
                    json!({ "value": "failed", "reason": "the model failed to load: the devices have no room for sequence state next to the model (by estimate: a plan may take 3.40 GiB of device 0 and the model takes 6.91 GiB); name fewer sequences" })
                } else if model.options.get("parallel").is_some_and(|n| n == "28") {
                    // One of 28 has no room for any context, and no figure.
                    json!({ "value": "failed", "reason": format!("--context {}: no room for this much context", model.context_length) })
                } else if model.options.get("parallel").is_some_and(|n| n == "29") && model.loaded {
                    // One of 29 never gets done loading.
                    json!({ "value": "loading" })
                } else if model.context_length > 1_048_576 {
                    json!({ "value": "failed", "reason": format!("--context {}: the devices hold about 1048576 tokens of context for 1 sequence with this plan", model.context_length) })
                } else {
                    json!({ "value": if model.loaded { "loaded" } else { "unloaded" } })
                },
                "defaults": {
                    "temperature": model.options.get("temperature").and_then(|v| v.parse::<f64>().ok()),
                },
            })
        })
        .collect();
    Json(json!({ "object": "list", "data": data }))
}

async fn metrics(State(app): State<App>) -> Response {
    let requests = app.requests.load(Ordering::Relaxed);
    let prompt = app.prompt_tokens.load(Ordering::Relaxed);
    let generated = app.generated_tokens.load(Ordering::Relaxed);
    let text = format!(
        "# HELP ares_model_loaded Whether the model is loaded\n\
         # TYPE ares_model_loaded gauge\n\
         ares_model_loaded 1\n\
         ares_prompt_tokens_total {prompt}\n\
         ares_generated_tokens_total {generated}\n\
         ares_requests_finished_total {requests}\n\
         ares_requests_refused_total 3\n\
         ares_requests_cancelled_total 2\n\
         ares_sequences 1\n\
         ares_pages 100\n\
         ares_pages_free 40\n\
         ares_cached_cells_total 8000\n\
         ares_drafts_proposed_total 1000\n\
         ares_drafts_accepted_total 800\n\
         ares_time_to_first_token_seconds_bucket{{le=\"0.1\"}} 2\n\
         ares_time_to_first_token_seconds_bucket{{le=\"0.5\"}} 30\n\
         ares_time_to_first_token_seconds_bucket{{le=\"+Inf\"}} 42\n\
         ares_time_to_first_token_seconds_sum 7.2\n\
         ares_time_to_first_token_seconds_count 42\n\
         ares_time_per_output_token_seconds_sum 4.2\n\
         ares_time_per_output_token_seconds_count 40\n\
         ares_request_queue_seconds_sum 0.1\n\
         ares_request_queue_seconds_count 42\n"
    );
    ([(header::CONTENT_TYPE, "text/plain; version=0.0.4")], text).into_response()
}

async fn props(State(app): State<App>) -> Json<Value> {
    let models = app.models.read().await;
    Json(json!({
        "model": models.first().map(|m| m.id.clone()).unwrap_or_default(),
        "build_info": "fake-ares",
        "loaded": models.first().is_some_and(|m| m.loaded),
    }))
}

async fn load(State(app): State<App>, Json(body): Json<Value>) -> Json<Value> {
    let id = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let mut models = app.models.write().await;
    for model in models.iter_mut() {
        if model.id == id || model.aliases.iter().any(|a| a == id) {
            // A model of 31 requests at a time takes Ares down with it.
            if model.options.get("parallel").is_some_and(|n| n == "31") {
                std::process::exit(9);
            }
            model.loaded = true;
            model.asked_at = Some(std::time::Instant::now());
        }
    }
    Json(json!({ "success": true }))
}

async fn unload(State(app): State<App>, Json(body): Json<Value>) -> Json<Value> {
    let id = body
        .get("model")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    let mut models = app.models.write().await;
    for model in models.iter_mut() {
        if model.id == id || model.aliases.iter().any(|a| a == id) {
            // Like Ares b85c4346, which answers an unload that comes within
            // moments of the load, and forgets it.
            if model
                .asked_at
                .is_some_and(|at| at.elapsed() < std::time::Duration::from_millis(100))
            {
                continue;
            }
            model.loaded = false;
        }
    }
    Json(json!({ "success": true }))
}

async fn chat(State(app): State<App>, Json(body): Json<Value>) -> Response {
    if app.models.read().await.iter().any(never_ends) {
        std::future::pending::<()>().await;
    }
    // A prompt seen before with cache_prompt comes from the prompt cache.
    let text = prompt_text(&body);
    let prompt_n = token_count(&text);
    let use_cache = body.get("cache_prompt").and_then(Value::as_bool) != Some(false);
    // Like a prompt cache, the longest start shared with an earlier prompt.
    let shared = if use_cache {
        app.cached
            .lock()
            .unwrap()
            .iter()
            .map(|seen| {
                seen.bytes()
                    .zip(text.bytes())
                    .take_while(|(a, b)| a == b)
                    .count()
            })
            .max()
            .unwrap_or(0)
    } else {
        0
    };
    let cache_n = ((shared / 4) as u64).min(prompt_n - 1);
    if use_cache {
        app.cached.lock().unwrap().insert(text.clone());
    }
    let id = app.requests.fetch_add(1, Ordering::Relaxed);
    app.prompt_tokens.fetch_add(5, Ordering::Relaxed);
    app.generated_tokens.fetch_add(4, Ordering::Relaxed);
    let model = body.get("model").and_then(|v| v.as_str()).unwrap_or("fake");
    print_request_log(id, model, prompt_n, cache_n);
    // The test bench hides vault codes in long prompts and asks for one by
    // the vault's name.
    let asked = text
        .rsplit("What is the ")
        .next()
        .and_then(|rest| rest.split(" vault code").next())
        .filter(|vault| !vault.is_empty() && !vault.contains(' '));
    let wanted = asked.map_or_else(
        || "vault code is ".to_owned(),
        |vault| format!("the {vault} vault code is "),
    );
    let reply = text
        .split(wanted.as_str())
        .nth(1)
        .and_then(|rest| rest.split('.').next())
        .map_or_else(|| "hello from fake ares".to_owned(), str::to_owned);
    // And sets it a coding challenge: a small, complete HTML file.
    let reply = if text.contains("Rube Goldberg") {
        "Here it is:\n\n```html\n<!DOCTYPE html>\n<html><body><canvas id=\"c\"></canvas><script>c.getContext(\"2d\")</script></body></html>\n```\n".to_owned()
    } else {
        reply
    };
    if body.get("stream").and_then(|v| v.as_bool()) == Some(true) {
        let events = "data: {\"id\":\"chatcmpl-fake\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"hello \"}}]}\n\n\
                      data: {\"id\":\"chatcmpl-fake\",\"object\":\"chat.completion.chunk\",\"choices\":[{\"index\":0,\"delta\":{\"content\":\"from fake ares\"}}]}\n\n\
                      data: [DONE]\n\n";
        return (
            [
                (header::CONTENT_TYPE, "text/event-stream"),
                (header::CACHE_CONTROL, "no-cache"),
            ],
            events,
        )
            .into_response();
    }
    let drafter = {
        let models = app.models.read().await;
        models.iter().find(|m| m.id == model).and_then(drafts)
    };
    let mut timings = json!({ "prompt_n": prompt_n - cache_n, "cache_n": cache_n,
                     "prompt_ms": (prompt_n - cache_n) as f64, "prompt_per_second": 1000.0,
                     "predicted_n": 4, "predicted_ms": 100.0,
                     "predicted_per_second": if drafter == Some(true) { 90.0 } else { 40.0 } });
    if drafter == Some(true) {
        timings["draft_n"] = json!(4);
        timings["draft_n_accepted"] = json!(3);
    }
    Json(json!({
        "id": "chatcmpl-fake",
        "object": "chat.completion",
        "model": model,
        "choices": [{
            "index": 0,
            "message": { "role": "assistant", "content": reply },
            "finish_reason": "stop"
        }],
        "usage": { "prompt_tokens": prompt_n, "completion_tokens": 4, "total_tokens": prompt_n + 4 },
        "timings": timings
    }))
    .into_response()
}

/// The text of a chat request's messages.
fn prompt_text(body: &Value) -> String {
    body.get("messages")
        .and_then(Value::as_array)
        .map(|messages| {
            messages
                .iter()
                .filter_map(|m| m.get("content").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .or_else(|| {
            body.get("content")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

/// About four characters a token, plus a chat template of 10.
fn token_count(text: &str) -> u64 {
    text.len().div_ceil(4) as u64 + 10
}

async fn tokenize(Json(body): Json<Value>) -> Json<Value> {
    let n = token_count(&prompt_text(&body));
    Json(json!({ "tokens": (0..n).collect::<Vec<u64>>() }))
}
