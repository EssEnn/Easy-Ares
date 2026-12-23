//! MCP server over stdio (`easy-ares mcp`).
//!
//! It is a client of the admin API of a running Easy-Ares and never opens the
//! store itself, so validation, the apply order and rollback stay in one
//! place and the server remains the only writer. Messages are newline-
//! delimited JSON-RPC 2.0 on stdin/stdout; logs go to stderr.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result};
use reqwest::Method;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use crate::store::{Paths, Store, parse_listen};

/// Newest first; an unknown client version gets the newest.
const PROTOCOL_VERSIONS: &[&str] = &["2025-06-18", "2025-03-26", "2024-11-05"];
const API: &str = "/_easy/api/v1";
const DEFAULT_APPLY_WAIT_SECONDS: u64 = 600;

const INSTRUCTIONS: &str = "Controls a local Easy-Ares, which supervises the Ares \
inference server. A configuration is one model with its options; favorited, applied \
configurations are the public /v1/models list. Creating or editing a configuration \
only saves a draft: call `apply` to make Ares use it, which stops and restarts Ares \
and rolls back on failure. Use `list_options` for valid option keys before setting \
`options`. Sampling options are the model's defaults; most runtime options are best \
left unset.";

/// Where the admin API is and how to authenticate to it.
#[derive(Debug, Clone)]
pub struct Target {
    pub base: String,
    pub token: Option<String>,
}

/// Finds the running Easy-Ares. Without `url` it uses the listen address in
/// the settings file. The token comes from `EASY_ARES_ADMIN_TOKEN`, or from
/// the settings file when the address is this machine; it is never sent to an
/// explicit remote URL unless given through the environment.
pub fn resolve_target(paths: &Paths, url: Option<String>) -> Result<Target> {
    let file = if paths.config_file.exists() {
        Some(Store::read_unlocked(paths)?)
    } else {
        None
    };
    let file_token = file
        .as_ref()
        .map(|data| data.server.admin_token.trim().to_owned())
        .filter(|token| !token.is_empty());
    let env_token = std::env::var("EASY_ARES_ADMIN_TOKEN")
        .ok()
        .map(|token| token.trim().to_owned())
        .filter(|token| !token.is_empty());

    if let Some(url) = url {
        let base = url.trim().trim_end_matches('/').to_owned();
        let parsed =
            reqwest::Url::parse(&base).with_context(|| format!("'{base}' is not a URL"))?;
        let token = env_token.or_else(|| url_is_loopback(&parsed).then_some(file_token).flatten());
        return Ok(Target { base, token });
    }

    let listen = file
        .as_ref()
        .map(|data| data.server.listen.clone())
        .filter(|listen| !listen.trim().is_empty())
        .unwrap_or_else(|| "127.0.0.1:8080".into());
    let address = parse_listen(&listen)?;
    let ip = match address.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(ip) if ip.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    Ok(Target {
        base: format!("http://{}", SocketAddr::new(ip, address.port())),
        token: env_token.or(file_token),
    })
}

fn url_is_loopback(url: &reqwest::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let host = host.trim_start_matches('[').trim_end_matches(']');
    host.eq_ignore_ascii_case("localhost")
        || host.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

// ---------------------------------------------------------------------------
// Admin API client

pub(crate) struct AdminClient {
    target: Target,
    http: reqwest::Client,
}

impl AdminClient {
    pub(crate) fn new(target: Target) -> Self {
        crate::util::install_tls_provider();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .expect("building the HTTP client");
        Self { target, http }
    }

    async fn request(&self, method: Method, path: &str, body: Option<Value>) -> ToolResult {
        let url = format!("{}{API}{path}", self.target.base);
        let mut request = self.http.request(method.clone(), &url);
        if method != Method::GET {
            request = request.header("X-Easy-Ares-Request", "1");
        }
        if let Some(token) = &self.target.token {
            request = request.bearer_auth(token);
        }
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().await.map_err(|error| {
            format!(
                "Easy-Ares is not reachable at {}: {error}. Is `easy-ares serve` running?",
                self.target.base
            )
        })?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|error| format!("{method} {path}: reading the response: {error}"))?;
        let value = serde_json::from_str(&text).unwrap_or(Value::String(text));
        if status.is_success() {
            return Ok(value);
        }
        let message = match value.get("error") {
            Some(Value::String(message)) => message.clone(),
            Some(error) => error
                .get("message")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| error.to_string()),
            None => value.to_string(),
        };
        Err(format!("{method} {path} failed ({status}): {message}"))
    }

    pub(crate) async fn get(&self, path: &str) -> ToolResult {
        self.request(Method::GET, path, None).await
    }

    pub(crate) async fn post(&self, path: &str, body: Value) -> ToolResult {
        self.request(Method::POST, path, Some(body)).await
    }

    async fn put(&self, path: &str, body: Value) -> ToolResult {
        self.request(Method::PUT, path, Some(body)).await
    }

    async fn delete(&self, path: &str) -> ToolResult {
        self.request(Method::DELETE, path, None).await
    }
}

/// A tool's JSON result, or a message reported to the agent with `isError`.
type ToolResult = std::result::Result<Value, String>;

// ---------------------------------------------------------------------------
// Tools

#[derive(Clone, Copy, PartialEq)]
enum Effect {
    /// Reads only.
    Read,
    /// Changes saved state but does not stop Ares or lose data.
    Write,
    /// Stops or restarts Ares, or deletes a configuration.
    Destructive,
}

struct ToolSpec {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    effect: Effect,
    input: fn() -> Value,
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn no_input() -> Value {
    object(json!({}), &[])
}

fn id_input() -> Value {
    object(
        json!({ "id": { "type": "string", "description": "Configuration id." } }),
        &["id"],
    )
}

fn config_fields(include_id: bool) -> Value {
    let mut fields = json!({
        "name": { "type": "string", "description": "Display name." },
        "model": { "type": "string", "description": "Path to the main GGUF file (see scan_models)." },
        "favorite": { "type": "boolean", "description": "List it in the public /v1/models once applied." },
        "aliases": { "type": "array", "items": { "type": "string" }, "description": "Extra model names clients may request." },
        "load_on_startup": { "type": "boolean" },
        "idle_unload": { "type": "string", "description": "How long the model stays loaded without a request, for example 10m, 2h or never. Default 10m." },
        "exclusive_vram": { "type": "string", "description": "VRAM cap such as 20G; activation then restarts Ares with this cap. Empty for none." },
        "ares_build": { "type": "string", "description": "Stored Ares build id it runs on (see list_builds); empty to follow the build chosen in Settings. Left out, a new configuration takes the build Ares runs now. Activating a configuration on another build restarts Ares on it." },
        "options": {
            "type": "object",
            "description": "Ares options by key (see list_options), for example {\"context\": 32768, \"kv\": \"q8\"}.",
        },
    });
    if include_id {
        fields["id"] = json!({
            "type": "string",
            "description": "Stable id: letters, digits, '.', '_' and '-'.",
        });
    }
    fields
}

fn tools() -> &'static [ToolSpec] {
    use Effect::*;
    &[
        ToolSpec {
            name: "status",
            title: "Status",
            description: "Ares process state, active configuration, pending changes and counts.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "stats",
            title: "Live statistics",
            description: "Latest live snapshot: tokens/s, time to first token, cache, KV pages, GPUs and host memory.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "logs",
            title: "Ares logs",
            description: "Recent Ares log lines, oldest first.",
            effect: Read,
            input: || {
                object(
                    json!({ "limit": { "type": "integer", "minimum": 1, "maximum": 2000, "default": 200 } }),
                    &[],
                )
            },
        },
        ToolSpec {
            name: "doctor",
            title: "Doctor",
            description: "Environment checks: the stored Ares build, GPUs, model directories, configuration validity and process state.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "list_configs",
            title: "List configurations",
            description: "Every configuration with its options and whether it is applied, active, pending or a favorite.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "get_config",
            title: "Get configuration",
            description: "One configuration by id.",
            effect: Read,
            input: id_input,
        },
        ToolSpec {
            name: "get_effective_config",
            title: "Effective configuration",
            description: "The preset section Ares will receive for a configuration, with warnings.",
            effect: Read,
            input: id_input,
        },
        ToolSpec {
            name: "list_options",
            title: "List options",
            description: "The Ares option catalog. By default the options a configuration may set, without long help; pass `key` for one option in full.",
            effect: Read,
            input: || {
                object(
                    json!({
                        "scope": {
                            "type": "string",
                            "enum": ["config", "settings", "all"],
                            "default": "config",
                            "description": "config: options a configuration may set; settings: server-wide options set in Settings.",
                        },
                        "include_advanced": { "type": "boolean", "default": true },
                        "group": { "type": "string", "description": "Only this group, for example Sampling." },
                        "key": { "type": "string", "description": "Return this one option with its full help." },
                    }),
                    &[],
                )
            },
        },
        ToolSpec {
            name: "estimate_memory",
            title: "Estimate memory",
            description: "How much VRAM and RAM a configuration needs on this machine, what the memory is for, whether it fits, and the largest context that fits. Give `id` for a saved configuration, optionally with `options` to try changes (merged like update_config, null removes), or `model` and `options` for an unsaved one. Calibrated by what Ares measured when it last loaded the model file.",
            effect: Read,
            input: || {
                object(
                    json!({
                        "id": { "type": "string", "description": "A saved configuration to start from." },
                        "model": { "type": "string", "description": "Model file, when not starting from a saved configuration." },
                        "options": { "type": "object", "description": "Options to estimate with, such as {\"context\": 131072, \"kv\": \"q6\"}." },
                        "exclusive_vram": { "type": "string" },
                    }),
                    &[],
                )
            },
        },
        ToolSpec {
            name: "hardware",
            title: "This machine",
            description: "The GPUs (VRAM, compute capability, driver, whether Ares runs on them), CPU features, RAM, free space where the prompt cache goes, and the installed Ares build. Read again with refresh: true.",
            effect: Read,
            input: || {
                object(
                    json!({ "refresh": { "type": "boolean", "description": "Read the machine again instead of the reading of the last 30 s." } }),
                    &[],
                )
            },
        },
        ToolSpec {
            name: "recommend_config",
            title: "Recommend settings",
            description: "Safe runtime settings for a model on this machine (K/V format, context, drafters, images, prompt cache, RAM, queue, reply length), each with the reason it was chosen, the memory estimate they give, and options left out with why. Never sampling or chat settings. Reads only: nothing is saved and Ares is not touched; put the options into create_config or update_config to use them.",
            effect: Read,
            input: || {
                object(
                    json!({ "model": { "type": "string", "description": "The model file (any part of a split model)." } }),
                    &["model"],
                )
            },
        },
        ToolSpec {
            name: "check_options",
            title: "Check options against Ares",
            description: "Compare the option catalog with `ares --help` of the installed build.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "scan_models",
            title: "Scan models",
            description: "GGUF files in the configured model directories, with architecture, context length, quantization and kind (model, projector, drafter).",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "preview_preset",
            title: "Preview preset",
            description: "The preset and Ares command line that `apply` would install, without changing anything.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "get_operation",
            title: "Get operation",
            description: "Progress of an apply operation.",
            effect: Read,
            input: || {
                object(
                    json!({ "id": { "type": "string", "description": "Operation id from apply." } }),
                    &["id"],
                )
            },
        },
        ToolSpec {
            name: "get_settings",
            title: "Get settings",
            description: "Server-wide settings. Secrets are masked.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "create_config",
            title: "Create configuration",
            description: "Save a new configuration as a draft. It is not used until `apply`.",
            effect: Write,
            input: || object(config_fields(true), &["id", "name", "model"]),
        },
        ToolSpec {
            name: "update_config",
            title: "Update configuration",
            description: "Change fields of a configuration; omitted fields keep their value. `options` are merged key by key and a null value removes that option (back to the default). Saves a draft; call `apply` to use it.",
            effect: Write,
            input: || object(config_fields(true), &["id"]),
        },
        ToolSpec {
            name: "duplicate_config",
            title: "Duplicate configuration",
            description: "Copy a configuration under a new id, as a starting point for a variant.",
            effect: Write,
            input: || {
                object(
                    json!({
                        "id": { "type": "string", "description": "Configuration to copy." },
                        "new_id": { "type": "string" },
                        "name": { "type": "string", "description": "Name of the copy; defaults to the source name plus (copy)." },
                    }),
                    &["id", "new_id"],
                )
            },
        },
        ToolSpec {
            name: "set_favorite",
            title: "Set favorite",
            description: "Add a configuration to, or remove it from, the public model list. Does not restart Ares.",
            effect: Write,
            input: || {
                object(
                    json!({
                        "id": { "type": "string" },
                        "favorite": { "type": "boolean" },
                    }),
                    &["id", "favorite"],
                )
            },
        },
        ToolSpec {
            name: "activate_config",
            title: "Activate configuration",
            description: "Make an applied configuration the active one and preload it. With exclusive VRAM this restarts Ares.",
            effect: Write,
            input: || {
                object(
                    json!({
                        "id": { "type": "string" },
                        "unload_others": { "type": "boolean", "default": false },
                    }),
                    &["id"],
                )
            },
        },
        ToolSpec {
            name: "load_config",
            title: "Load model",
            description: "Ask Ares to load an applied configuration's model.",
            effect: Write,
            input: id_input,
        },
        ToolSpec {
            name: "unload_config",
            title: "Unload model",
            description: "Ask Ares to unload a configuration's model and free its memory.",
            effect: Write,
            input: id_input,
        },
        ToolSpec {
            name: "update_settings",
            title: "Update settings",
            description: "Change server-wide settings in the ui, ares, models and tuning sections; nested objects are merged. tuning.max_gpu_temp (50 to 100 °C) is the GPU temperature that stops a tuning job; turning the heat safeguard (tuning.heat_guard) off is dashboard-only. Access, security and executable settings (the server section, where Ares releases come from, working directory, extra arguments, environment, listen address, allowed hosts, CORS and prompt logging) are refused here and must be changed in the dashboard.",
            effect: Write,
            input: || {
                object(
                    json!({
                        "ui": { "type": "object" },
                        "ares": { "type": "object" },
                        "models": { "type": "object" },
                    }),
                    &[],
                )
            },
        },
        ToolSpec {
            name: "apply",
            title: "Apply configurations",
            description: "Install the saved configurations: validate, stop Ares, write the preset, start Ares and wait for health. On failure the previous preset is restored. Ares is unavailable while this runs. Waits for the result by default.",
            effect: Destructive,
            input: || {
                object(
                    json!({
                        "config_id": { "type": "string", "description": "Make this configuration active." },
                        "force": { "type": "boolean", "default": false, "description": "Restart even if the preset is unchanged." },
                        "wait": { "type": "boolean", "default": true },
                        "timeout_seconds": { "type": "integer", "minimum": 10, "maximum": 3600, "default": DEFAULT_APPLY_WAIT_SECONDS },
                    }),
                    &[],
                )
            },
        },
        ToolSpec {
            name: "delete_config",
            title: "Delete configuration",
            description: "Move a saved configuration to the trash. Ares keeps serving it until the next apply; restore_from_trash brings it back for 30 days.",
            effect: Destructive,
            input: id_input,
        },
        ToolSpec {
            name: "config_history",
            title: "Configuration history",
            description: "Every saved version of a configuration, newest first, with what saved it (create, edit, favorite, copy, restore, undo) and the configuration as it was. The last 20 are kept.",
            effect: Read,
            input: id_input,
        },
        ToolSpec {
            name: "undo_config",
            title: "Undo the last save",
            description: "Put back the saved version of a configuration from before its latest save. Optionally `revision` restores that version instead. Saves only; Ares uses it after apply.",
            effect: Write,
            input: || {
                object(
                    json!({ "id": { "type": "string" }, "revision": { "type": "integer", "description": "A version from config_history to restore." } }),
                    &["id"],
                )
            },
        },
        ToolSpec {
            name: "list_trash",
            title: "Trash",
            description: "Deleted configurations, kept 30 days.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "restore_from_trash",
            title: "Restore from trash",
            description: "Bring a deleted configuration back, with its favorite flag; it becomes active again if it was and nothing else is.",
            effect: Write,
            input: id_input,
        },
        ToolSpec {
            name: "applied_history",
            title: "Earlier applies",
            description: "The last 5 presets Ares ran before an apply replaced them, newest first.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "undo_apply",
            title: "Undo an apply",
            description: "Restart Ares with the preset it ran before the last apply, or before the apply `id` from applied_history, through the safe apply flow with rollback. Saved configurations are not changed. Waits for the restart and returns the operation.",
            effect: Destructive,
            input: || {
                object(
                    json!({ "id": { "type": "integer", "description": "An entry of applied_history; the newest when left out." } }),
                    &[],
                )
            },
        },
        ToolSpec {
            name: "list_builds",
            title: "Ares builds",
            description: "The stored Ares builds, newest first: which one Ares runs, which was before, whether each is proven (a configuration ran on it without a crash), crashes, and the configurations whose last good build it is. Easy-Ares runs only builds it made itself (Settings → Ares updates).",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "switch_build",
            title: "Switch Ares build",
            description: "Restart Ares on another stored build. A build that lacks an option the configurations moving to it use is refused before Ares is stopped, unless those configurations are listed in `keep`: they are set to stay on the build they run on now (a revision each). Call build_compat first to see which they are. A build that then fails to start is not rolled back: it stays selected and the error says how to switch back. Waits for the restart and returns the operation.",
            effect: Destructive,
            input: || {
                object(
                    json!({
                        "id": { "type": "string", "description": "A build id from list_builds." },
                        "keep": { "type": "array", "items": { "type": "string" }, "description": "Configuration ids to keep on the build they run on now." }
                    }),
                    &["id"],
                )
            },
        },
        ToolSpec {
            name: "measured_profiles",
            title: "Measured profiles",
            description: "What test loads measured per model, machine and Ares build, K/V format, parallel requests and VRAM limit: the longest context that loaded (room), Ares' own figure from a load that did not (held), writing speed, when and which job. `this_machine` marks the ones recommendations here use instead of the estimate.",
            effect: Read,
            input: no_input,
        },
        ToolSpec {
            name: "build_compat",
            title: "Build compatibility",
            description: "Whether a build can run each configuration: verified (it loaded there), compatible (the build takes every option it uses), needs-migration (options it uses were renamed or removed; migrate_config fixes it), incompatible (an option the build lacks with no known fix), or failed (it failed to load there, with Ares' reason). `moves` marks the configurations a switch to the build would move; `blocked` counts those it cannot run.",
            effect: Read,
            input: || {
                object(
                    json!({ "id": { "type": "string", "description": "A build id from list_builds." } }),
                    &["id"],
                )
            },
        },
        ToolSpec {
            name: "migrate_config",
            title: "Migrate a configuration",
            description: "Apply the proposed changes for a build to a configuration: a renamed option moves to its new name, a removed one is dropped. `accept` lists the option keys to change (from build_compat or get_config's compat); nothing else changes. Saved as a revision that undo_config reverses. Does not restart Ares.",
            effect: Write,
            input: || {
                object(
                    json!({
                        "id": { "type": "string", "description": "The configuration id." },
                        "build": { "type": "string", "description": "A build id; default the build the configuration runs on." },
                        "accept": { "type": "array", "items": { "type": "string" }, "description": "Option keys whose change to apply." }
                    }),
                    &["id", "accept"],
                )
            },
        },
        ToolSpec {
            name: "sampling_templates",
            title: "Sampling templates",
            description: "The built-in sampling templates for a model file: the settings its makers recommend per mode (for the Qwen3.8 27B, Thinking and Instruct), each a set of sampling and thinking options to put in a configuration with update_config. The first is the default for a new configuration. Empty when none is known for the model.",
            effect: Read,
            input: || {
                object(
                    json!({ "model": { "type": "string", "description": "The model file path, as in a configuration." } }),
                    &["model"],
                )
            },
        },
        ToolSpec {
            name: "start_tuning",
            title: "Start a tuning job",
            description: "Load candidate runtime settings of a configuration on a real Ares, one after another, and measure each: load time, what Ares planned and took, the time to the first token reading a prompt that fills part of the context (cold, and warm from the prompt cache), and the writing speed. Stops Ares while it runs (clients get 503) and puts it back afterwards; set allow_downtime to true to confirm. Candidates are option overrides (null removes one) and may only change runtime settings such as context, parallel, drafters, ram or cache-size, never the K/V format (kv), which changes how the model answers. A candidate that does not fit gets a suggestion of what fewer K/V bits would hold, for the user to decide. Returns the job id at once; follow it with tuning_job.",
            effect: Destructive,
            input: || {
                object(
                    json!({
                        "base_config_id": { "type": "string", "description": "The configuration to tune." },
                        "candidates": { "type": "array", "items": { "type": "object" }, "description": "Up to 12 option overrides, e.g. [{\"context\": 65536}, {\"context\": 98304, \"parallel\": 2}]. Never kv: the K/V format changes how the model answers and stays as the configuration sets it. Empty: the configuration as it is." },
                        "benchmark": { "type": "boolean", "description": "Time replies on each candidate (default true): a prompt filling part of the context, then a 128-token reply." },
                        "fill": { "type": "number", "description": "Share of each candidate's context the test prompt fills, 0.01 to 0.9 (default 0.25)." },
                        "runs": { "type": "string", "enum": ["cold", "cold_warm"], "description": "cold: the prompt read in full; cold_warm (default): then the same prompt again from the prompt cache." },
                        "search": { "type": "boolean", "description": "Let Easy-Ares choose the candidates instead of candidates: the longest context that loads (from the estimate, narrowed with the room Ares reports), then the drafter on and off; for Flash-Next the RAM budget. Never the K/V format or sampling." },
                        "objective": { "type": "string", "enum": ["balanced", "context", "speed", "throughput"], "description": "What the ranking (and a search) optimises: balanced (default; writing speed most, then reading, context, steadiness), context (longest), speed (fastest writing), throughput (several users: tries 2 and 4 parallel requests, sends that many at once and ranks by their writing speeds added up)." },
                        "max_loads": { "type": "integer", "description": "Most loads of a search, 2 to 16 (default 12)." },
                        "repeats": { "type": "integer", "description": "Times each candidate is timed, 1 to 5; medians are kept (default 3 for a search, else 1)." },
                        "allow_downtime": { "type": "boolean", "description": "Must be true: Ares is stopped while the job runs." },
                        "load_timeout_seconds": { "type": "integer", "description": "Longest wait for one load (default 900)." }
                    }),
                    &["base_config_id", "allow_downtime"],
                )
            },
        },
        ToolSpec {
            name: "tuning_job",
            title: "Tuning job",
            description: "One tuning job with each candidate's status, load time, measured memory, speed and error, or with no id the list of jobs and the one running.",
            effect: Read,
            input: || {
                object(
                    json!({ "id": { "type": "string", "description": "A job id from start_tuning; leave out for the list." } }),
                    &[],
                )
            },
        },
        ToolSpec {
            name: "create_tuned_config",
            title: "New configuration from a tuning result",
            description: "Make a new configuration from a candidate of a finished tuning job (its winner when candidate is left out): a copy of the job's base with only that candidate's runtime settings changed. Sampling and chat stay the base's; it is not a favorite and not applied, and the base is not changed. Apply it with apply once you want Ares to serve it.",
            effect: Write,
            input: || {
                object(
                    json!({
                        "job": { "type": "string", "description": "The tuning job id." },
                        "candidate": { "type": "integer", "description": "The candidate number; the job's winner when left out." },
                        "id": { "type": "string", "description": "The new configuration's id; <base>-tuned by default." },
                        "name": { "type": "string", "description": "Its display name." },
                        "context_margin": { "type": "number", "description": "Per cent of the context to leave free (0 to 50), so a result that loaded with no VRAM to spare still loads when other programs take more. 5 suits a longest-context result." }
                    }),
                    &["job"],
                )
            },
        },
        ToolSpec {
            name: "cancel_tuning",
            title: "Cancel a tuning job",
            description: "Stop a running tuning job after its current step; Ares is put back as it was.",
            effect: Write,
            input: || {
                object(
                    json!({ "id": { "type": "string", "description": "The running job's id." } }),
                    &["id"],
                )
            },
        },
        ToolSpec {
            name: "start_test_run",
            title: "Start a test run",
            description: "Load configurations (any models, settings and Ares builds) one after another on an Ares of their own and run the tests chosen on each, keeping everything in a test run that can be compared later. Tests: speed (per prompt size, from 256 tokens to 1,048,576: reading speed and first token cold, the warm next turn, writing speed and drafts accepted, repeated with median and range), concurrent (parallel requests at once), recall (a fact hidden at depths 0 to 100 % of a long prompt, then asked for) and answers (fixed questions, replies kept); challenge, off by default, asks for a Rube Goldberg machine as one HTML file, which the user plays and scores on the dashboard. Load time, memory and GPU peaks are always recorded. kind standard (default) follows the fixed, versioned plan with temperature 0.6, top-p 0.95, top-k 20, seed 42; kind custom takes the plan fields. Prompt sizes a configuration's context cannot hold are left out for it, with a note. Stops Ares while it runs (clients get 503) and puts it back; set allow_downtime to true to confirm. Returns the run id at once; follow it with test_run.",
            effect: Destructive,
            input: || {
                object(
                    json!({
                        "config_ids": { "type": "array", "items": { "type": "string" }, "description": "The configurations to test, in order (up to 16)." },
                        "name": { "type": "string", "description": "A name for the run." },
                        "notes": { "type": "string", "description": "Notes kept with the run." },
                        "kind": { "type": "string", "enum": ["standard", "custom"], "description": "standard (default): the fixed plan, comparable across runs; custom: the fields below." },
                        "tests": { "type": "object", "properties": { "speed": { "type": "boolean" }, "concurrent": { "type": "boolean" }, "recall": { "type": "boolean" }, "answers": { "type": "boolean" }, "challenge": { "type": "boolean" } }, "description": "Which tests to run; all but challenge by default. A test left out of the object is not run." },
                        "challenge_attempts": { "type": "integer", "description": "Custom: coding-challenge attempts per configuration, 1 to 3 (default 1)." },
                        "challenge_tokens": { "type": "integer", "description": "Custom: token room for one challenge reply (default the larger of 32768 and a quarter of the context)." },
                        "challenge_thinking_tokens": { "type": "integer", "description": "Custom: thinking tokens the challenge may spend before it writes the file, 1024 to 262144, or 0 for no budget (default 16384; cut to leave 8192 tokens for the file)." },
                        "prompt_sizes": { "type": "array", "items": { "type": "integer" }, "description": "Custom: prompt tokens for the speed test, 256 to 1048576 (default 4096, 16384)." },
                        "reply_tokens": { "type": "integer", "description": "Custom: tokens each timed reply writes (default 256)." },
                        "repeats": { "type": "integer", "description": "Custom: replies timed per size, 1 to 10 (default 3); the prompt is read once." },
                        "long_repeats": { "type": "integer", "description": "Custom: replies for sizes over 131072 tokens (default: repeats)." },
                        "warm": { "type": "boolean", "description": "Custom: also time the next turn from the prompt cache (default true)." },
                        "grow": { "type": "boolean", "description": "Custom: read each prompt size on top of the one before, from the prompt cache (default true); false reads each size from nothing." },
                        "recall_sizes": { "type": "array", "items": { "type": "integer" }, "description": "Custom: prompt tokens for the recall test (default 16384); a size the context does not hold is tested once at the longest prompt it holds." },
                        "recall_depths": { "type": "array", "items": { "type": "integer" }, "description": "Custom: per cent of the prompt before each hidden fact (default 0, 25, 50, 75, 100); all of them in one prompt." },
                        "questions": { "type": "array", "items": { "type": "string" }, "description": "Custom: the answer test's questions." },
                        "sampling": { "type": "object", "description": "Custom: {\"mode\": \"fixed\", \"temperature\": 0.6, \"top_p\": 0.95, \"top_k\": 20, \"seed\": 42}, {\"mode\": \"config\"} for each configuration's own, or {\"mode\": \"greedy\"}." },
                        "allow_downtime": { "type": "boolean", "description": "Must be true: Ares is stopped while the run goes." },
                        "load_timeout_seconds": { "type": "integer", "description": "Longest wait for one load (default 900)." }
                    }),
                    &["config_ids", "allow_downtime"],
                )
            },
        },
        ToolSpec {
            name: "test_run",
            title: "Test run",
            description: "One test run in full: its plan, the machine, and per configuration its settings as they were, preset, Ares build, load, memory, GPU peaks and every measurement, recall result and answer. With no id, the list of runs and the one running.",
            effect: Read,
            input: || {
                object(
                    json!({ "id": { "type": "string", "description": "A run id from start_test_run; leave out for the list." } }),
                    &[],
                )
            },
        },
        ToolSpec {
            name: "compare_test_runs",
            title: "Compare test runs",
            description: "Rows of one or more test runs side by side (a configuration at one prompt size per row: reading and writing speed with their range, first token cold and warm, drafts accepted, load time, VRAM, RAM, recall found), the settings and environments that differ between them, and warnings when the runs followed different plans, sampling or machines.",
            effect: Read,
            input: || {
                object(
                    json!({ "runs": { "type": "array", "items": { "type": "string" }, "description": "Run ids." } }),
                    &["runs"],
                )
            },
        },
        ToolSpec {
            name: "cancel_test_run",
            title: "Cancel a test run",
            description: "Stop a running test run after its current step; what was measured is kept and Ares is put back.",
            effect: Write,
            input: || {
                object(
                    json!({ "id": { "type": "string", "description": "The running run's id." } }),
                    &["id"],
                )
            },
        },
        ToolSpec {
            name: "start_ares",
            title: "Start Ares",
            description: "Start Ares with the applied preset.",
            effect: Write,
            input: no_input,
        },
        ToolSpec {
            name: "stop_ares",
            title: "Stop Ares",
            description: "Stop Ares gracefully. Requests fail until it is started again.",
            effect: Destructive,
            input: no_input,
        },
        ToolSpec {
            name: "restart_ares",
            title: "Restart Ares",
            description: "Stop and start Ares with the current settings and applied preset.",
            effect: Destructive,
            input: no_input,
        },
    ]
}

fn tool_list() -> Value {
    let tools: Vec<Value> = tools()
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "title": tool.title,
                "description": tool.description,
                "inputSchema": (tool.input)(),
                "annotations": {
                    "title": tool.title,
                    "readOnlyHint": tool.effect == Effect::Read,
                    "destructiveHint": tool.effect == Effect::Destructive,
                    "idempotentHint": tool.effect == Effect::Read,
                    "openWorldHint": false,
                },
            })
        })
        .collect();
    json!({ "tools": tools })
}

// Argument helpers. Ids go into URL paths, so they are checked against the
// configuration id rules before use.

fn id_arg(args: &Map<String, Value>, key: &str) -> std::result::Result<String, String> {
    let id = args
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("'{key}' is required"))?;
    optional_id(Some(id), key).map(|id| id.unwrap_or_default())
}

fn optional_id(value: Option<&str>, key: &str) -> std::result::Result<Option<String>, String> {
    let Some(id) = value else { return Ok(None) };
    let valid = !id.is_empty()
        && id != "."
        && id != ".."
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if valid {
        Ok(Some(id.to_owned()))
    } else {
        Err(format!(
            "'{key}' must use only letters, digits, '.', '_' and '-'"
        ))
    }
}

fn bool_arg(args: &Map<String, Value>, key: &str) -> std::result::Result<Option<bool>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(format!("'{key}' must be true or false")),
    }
}

fn int_arg(args: &Map<String, Value>, key: &str) -> std::result::Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("'{key}' must be a non-negative integer")),
    }
}

/// Merges `patch` into `target`: objects recursively, anything else replaces.
/// A null in the patch leaves the target value alone.
fn merge(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (_, Value::Null) => {}
        (Value::Object(target), Value::Object(patch)) => {
            for (key, value) in patch {
                match target.get_mut(key) {
                    Some(slot) => merge(slot, value),
                    None if value.is_null() => {}
                    None => {
                        target.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        (target, patch) => *target = patch.clone(),
    }
}

/// Settings an agent may not change through MCP: they control who can reach
/// Easy-Ares or Ares, what gets executed, and whether prompts are logged.
const PROTECTED_SETTINGS: &[&str] = &[
    // Where Easy-Ares gets the Ares it runs: changed in the dashboard only.
    "/ares/releases",
    // A safety limit on the hardware: switched in the dashboard only.
    "/tuning/heat_guard",
    "/ares/working_dir",
    "/ares/extra_args",
    "/ares/env",
    "/ares/internal_listen",
    "/ares/server/allowed_hosts",
    "/ares/server/cors_origins",
    "/ares/log/text",
    "/ares/log/file",
];

const CONFIG_FIELDS: &[&str] = &[
    "name",
    "model",
    "favorite",
    "aliases",
    "load_on_startup",
    "idle_unload",
    "exclusive_vram",
    "ares_build",
];

// ---------------------------------------------------------------------------
// Server

pub struct McpServer {
    client: AdminClient,
}

impl McpServer {
    pub fn new(target: Target) -> Self {
        Self {
            client: AdminClient::new(target),
        }
    }

    /// Handles one JSON-RPC message. Returns the reply, or `None` for
    /// notifications and for responses from the client.
    pub async fn handle(&self, message: Value) -> Option<Value> {
        let id = message.get("id").cloned();
        let Some(method) = message.get("method").and_then(Value::as_str) else {
            // A response to a request we never send, or garbage with an id.
            return match (&id, message.get("result").or(message.get("error"))) {
                (Some(id), None) => Some(rpc_error(id.clone(), -32600, "invalid request")),
                _ => None,
            };
        };
        // Notifications (initialized, cancelled, ...) need no reply, and
        // nothing that acts may run without an id to answer.
        let id = id?;
        let params = message.get("params").cloned().unwrap_or_else(|| json!({}));
        let result = match method {
            "initialize" => Ok(initialize(&params)),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(tool_list()),
            "tools/call" => self.tools_call(&params).await,
            _ => Err((-32601, format!("method not found: {method}"))),
        };
        Some(match result {
            Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
            Err((code, message)) => rpc_error(id, code, &message),
        })
    }

    async fn tools_call(&self, params: &Value) -> std::result::Result<Value, (i64, String)> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or((-32602, "tools/call needs a tool name".to_owned()))?;
        if !tools().iter().any(|tool| tool.name == name) {
            return Err((-32602, format!("unknown tool: {name}")));
        }
        let empty = Map::new();
        let args = match params.get("arguments") {
            None | Some(Value::Null) => &empty,
            Some(Value::Object(args)) => args,
            Some(_) => return Ok(tool_error("arguments must be an object")),
        };
        Ok(match self.call_tool(name, args).await {
            Ok(value) => {
                let text = serde_json::to_string_pretty(&value).unwrap_or_default();
                json!({ "content": [{ "type": "text", "text": text }], "isError": false })
            }
            Err(message) => tool_error(&message),
        })
    }

    async fn call_tool(&self, name: &str, args: &Map<String, Value>) -> ToolResult {
        let client = &self.client;
        match name {
            "status" => client.get("/status").await,
            "stats" => client.get("/stats").await,
            "logs" => {
                let limit = int_arg(args, "limit")?.unwrap_or(200).clamp(1, 2000);
                client.get(&format!("/logs?limit={limit}")).await
            }
            "doctor" => client.get("/doctor").await,
            "list_configs" => client.get("/configs").await,
            "get_config" => {
                client
                    .get(&format!("/configs/{}", id_arg(args, "id")?))
                    .await
            }
            "get_effective_config" => {
                let id = id_arg(args, "id")?;
                client.get(&format!("/configs/{id}/effective")).await
            }
            "list_options" => self.list_options(args).await,
            "estimate_memory" => self.estimate_memory(args).await,
            "hardware" => {
                if bool_arg(args, "refresh")?.unwrap_or(false) {
                    client.post("/hardware/refresh", json!({})).await
                } else {
                    client.get("/hardware").await
                }
            }
            "recommend_config" => {
                let model = args
                    .get("model")
                    .and_then(Value::as_str)
                    .filter(|m| !m.trim().is_empty())
                    .ok_or("'model' is required")?;
                client
                    .post("/configs/recommend", json!({ "model": model }))
                    .await
            }
            "check_options" => client.get("/options/check").await,
            "scan_models" => client.get("/models/scan").await,
            "preview_preset" => client.get("/preset/preview").await,
            "get_operation" => {
                let id = id_arg(args, "id")?;
                client.get(&format!("/operations/{id}")).await
            }
            "get_settings" => client.get("/settings").await,
            "create_config" => {
                id_arg(args, "id")?;
                client.post("/configs", Value::Object(args.clone())).await
            }
            "update_config" => self.update_config(args).await,
            "duplicate_config" => self.duplicate_config(args).await,
            "set_favorite" => {
                let id = id_arg(args, "id")?;
                let favorite = bool_arg(args, "favorite")?.ok_or("'favorite' is required")?;
                client
                    .put(
                        &format!("/configs/{id}/favorite"),
                        json!({ "favorite": favorite }),
                    )
                    .await
            }
            "activate_config" => {
                let id = id_arg(args, "id")?;
                let unload_others = bool_arg(args, "unload_others")?.unwrap_or(false);
                client
                    .post(
                        &format!("/configs/{id}/activate"),
                        json!({ "unload_others": unload_others }),
                    )
                    .await
            }
            "load_config" => {
                let id = id_arg(args, "id")?;
                client.post(&format!("/configs/{id}/load"), json!({})).await
            }
            "unload_config" => {
                let id = id_arg(args, "id")?;
                client
                    .post(&format!("/configs/{id}/unload"), json!({}))
                    .await
            }
            "update_settings" => self.update_settings(args).await,
            "apply" => self.apply(args).await,
            "delete_config" => {
                client
                    .delete(&format!("/configs/{}", id_arg(args, "id")?))
                    .await
            }
            "config_history" => {
                client
                    .get(&format!("/configs/{}/history", id_arg(args, "id")?))
                    .await
            }
            "undo_config" => {
                let id = id_arg(args, "id")?;
                match args.get("revision").and_then(Value::as_u64) {
                    Some(revision) => {
                        client
                            .post(
                                &format!("/configs/{id}/revisions/{revision}/restore"),
                                json!({}),
                            )
                            .await
                    }
                    None => client.post(&format!("/configs/{id}/undo"), json!({})).await,
                }
            }
            "list_trash" => client.get("/trash").await,
            "restore_from_trash" => {
                client
                    .post(
                        &format!("/trash/{}/restore", id_arg(args, "id")?),
                        json!({}),
                    )
                    .await
            }
            "applied_history" => client.get("/applied/history").await,
            "undo_apply" => self.undo_apply(args).await,
            "list_builds" => client.get("/ares/builds").await,
            "measured_profiles" => client.get("/profiles").await,
            "sampling_templates" => match args.get("model").and_then(Value::as_str) {
                Some(model) if !model.trim().is_empty() => {
                    client
                        .get(&format!(
                            "/sampling/templates?model={}",
                            crate::ares::url_encode(model)
                        ))
                        .await
                }
                _ => Err("model must be a model file path".into()),
            },
            "start_tuning" => {
                client
                    .post("/tuning/jobs", Value::Object(args.clone()))
                    .await
            }
            "tuning_job" => match args.get("id").and_then(Value::as_str) {
                Some(id) if crate::util::valid_id(id) => {
                    client.get(&format!("/tuning/jobs/{id}")).await
                }
                Some(_) => Err("id must be a job id from start_tuning".into()),
                None => client.get("/tuning/jobs").await,
            },
            "create_tuned_config" => match args.get("job").and_then(Value::as_str) {
                Some(job) if crate::util::valid_id(job) => {
                    let mut body = args.clone();
                    body.remove("job");
                    client
                        .post(&format!("/tuning/jobs/{job}/configs"), Value::Object(body))
                        .await
                }
                _ => Err("job must be a tuning job id".into()),
            },
            "start_test_run" => client.post("/tests", Value::Object(args.clone())).await,
            "test_run" => match args.get("id").and_then(Value::as_str) {
                Some(id) if crate::util::valid_id(id) => client.get(&format!("/tests/{id}")).await,
                Some(_) => Err("id must be a run id from start_test_run".into()),
                None => client.get("/tests").await,
            },
            "compare_test_runs" => {
                let ids: Vec<&str> = args
                    .get("runs")
                    .and_then(Value::as_array)
                    .map(|a| a.iter().filter_map(Value::as_str).collect())
                    .unwrap_or_default();
                if ids.is_empty() || !ids.iter().all(|id| crate::util::valid_id(id)) {
                    Err("runs must be run ids from start_test_run".into())
                } else {
                    client
                        .get(&format!("/tests/compare?runs={}", ids.join(",")))
                        .await
                }
            }
            "cancel_test_run" => match args.get("id").and_then(Value::as_str) {
                Some(id) if crate::util::valid_id(id) => {
                    client.post(&format!("/tests/{id}/cancel"), json!({})).await
                }
                _ => Err("id must be the running run's id".into()),
            },
            "cancel_tuning" => match args.get("id").and_then(Value::as_str) {
                Some(id) if crate::util::valid_id(id) => {
                    client
                        .post(&format!("/tuning/jobs/{id}/cancel"), json!({}))
                        .await
                }
                _ => Err("id must be the running job's id".into()),
            },
            "switch_build" => self.switch_build(args).await,
            "build_compat" => match args.get("id").and_then(Value::as_str) {
                Some(id) if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()) => {
                    client.get(&format!("/ares/builds/{id}/compat")).await
                }
                _ => Err("id must be a build id from list_builds".into()),
            },
            "migrate_config" => {
                let id = id_arg(args, "id")?;
                let accept = args
                    .get("accept")
                    .and_then(Value::as_array)
                    .ok_or("'accept' must be a list of option keys")?;
                let mut body = json!({ "accept": accept });
                if let Some(build) = args.get("build").and_then(Value::as_str) {
                    body["build"] = json!(build);
                }
                client.post(&format!("/configs/{id}/migrate"), body).await
            }
            "start_ares" => client.post("/ares/start", json!({})).await,
            "stop_ares" => client.post("/ares/stop", json!({})).await,
            "restart_ares" => client.post("/ares/restart", json!({})).await,
            other => Err(format!("unknown tool: {other}")),
        }
    }

    async fn list_options(&self, args: &Map<String, Value>) -> ToolResult {
        let catalog = self.client.get("/options").await?;
        let options = catalog
            .get("options")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if let Some(key) = args.get("key").and_then(Value::as_str) {
            return options
                .into_iter()
                .find(|option| option.get("key").and_then(Value::as_str) == Some(key))
                .ok_or_else(|| format!("no option '{key}'; call list_options without key"));
        }
        let scope = args
            .get("scope")
            .and_then(Value::as_str)
            .unwrap_or("config");
        if !matches!(scope, "config" | "settings" | "all") {
            return Err("'scope' must be config, settings or all".into());
        }
        let include_advanced = bool_arg(args, "include_advanced")?.unwrap_or(true);
        let group = args.get("group").and_then(Value::as_str);
        let selected: Vec<Value> = options
            .into_iter()
            .filter(|option| {
                let server = option.get("scope").and_then(Value::as_str) == Some("server");
                match scope {
                    "config" => !server,
                    "settings" => server,
                    _ => true,
                }
            })
            .filter(|option| {
                include_advanced || option.get("advanced").and_then(Value::as_bool) != Some(true)
            })
            .filter(|option| {
                group.is_none_or(|group| {
                    option
                        .get("group")
                        .and_then(Value::as_str)
                        .is_some_and(|g| g.eq_ignore_ascii_case(group))
                })
            })
            .map(|mut option| {
                if let Some(option) = option.as_object_mut() {
                    option.remove("help");
                }
                option
            })
            .collect();
        Ok(json!({
            "count": selected.len(),
            "groups": catalog.get("groups").cloned().unwrap_or(Value::Null),
            "options": selected,
        }))
    }

    async fn update_config(&self, args: &Map<String, Value>) -> ToolResult {
        let id = id_arg(args, "id")?;
        let current = self.client.get(&format!("/configs/{id}")).await?;
        let mut body = Map::new();
        body.insert("id".into(), json!(id));
        for field in CONFIG_FIELDS.iter().chain(["options"].iter()) {
            if let Some(value) = current.get(*field) {
                body.insert((*field).into(), value.clone());
            }
        }
        for field in CONFIG_FIELDS {
            match args.get(*field) {
                None | Some(Value::Null) => {}
                Some(value) => {
                    body.insert((*field).into(), value.clone());
                }
            }
        }
        match args.get("options") {
            None | Some(Value::Null) => {}
            Some(Value::Object(changes)) => {
                let options = body
                    .entry("options")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("the stored options are not an object")?;
                for (key, value) in changes {
                    if value.is_null() {
                        options.remove(key);
                    } else {
                        options.insert(key.clone(), value.clone());
                    }
                }
            }
            Some(_) => return Err("'options' must be an object".into()),
        }
        self.client
            .put(&format!("/configs/{id}"), Value::Object(body))
            .await
    }

    async fn estimate_memory(&self, args: &Map<String, Value>) -> ToolResult {
        let mut body = Map::new();
        if let Some(id) = optional_id(args.get("id").and_then(Value::as_str), "id")? {
            let current = self.client.get(&format!("/configs/{id}")).await?;
            for field in ["model", "options", "exclusive_vram"] {
                if let Some(value) = current.get(field) {
                    body.insert(field.into(), value.clone());
                }
            }
        }
        if let Some(model) = args.get("model").and_then(Value::as_str) {
            body.insert("model".into(), json!(model));
        }
        if let Some(cap) = args.get("exclusive_vram").and_then(Value::as_str) {
            body.insert("exclusive_vram".into(), json!(cap));
        }
        match args.get("options") {
            None | Some(Value::Null) => {}
            Some(Value::Object(changes)) => {
                let options = body
                    .entry("options")
                    .or_insert_with(|| json!({}))
                    .as_object_mut()
                    .ok_or("the stored options are not an object")?;
                for (key, value) in changes {
                    if value.is_null() {
                        options.remove(key);
                    } else {
                        options.insert(key.clone(), value.clone());
                    }
                }
            }
            Some(_) => return Err("'options' must be an object".into()),
        }
        if !body.contains_key("model") {
            return Err("give 'id' or 'model'".into());
        }
        self.client
            .post("/configs/estimate", Value::Object(body))
            .await
    }

    async fn duplicate_config(&self, args: &Map<String, Value>) -> ToolResult {
        let id = id_arg(args, "id")?;
        let new_id = id_arg(args, "new_id")?;
        let name = match args.get("name").and_then(Value::as_str) {
            Some(name) => name.to_owned(),
            None => {
                let source = self.client.get(&format!("/configs/{id}")).await?;
                let source_name = source.get("name").and_then(Value::as_str).unwrap_or(&id);
                format!("{source_name} (copy)")
            }
        };
        self.client
            .post(
                &format!("/configs/{id}/duplicate"),
                json!({ "id": new_id, "name": name }),
            )
            .await
    }

    async fn update_settings(&self, args: &Map<String, Value>) -> ToolResult {
        if args.contains_key("server") {
            return Err(
                "the server section (listen address, admin access, tokens, API key) \
                 can only be changed in the dashboard"
                    .into(),
            );
        }
        let before = self.client.get("/settings").await?;
        let mut after = before.clone();
        for section in ["ui", "ares", "models", "tuning"] {
            match args.get(section) {
                None | Some(Value::Null) => {}
                Some(patch @ Value::Object(_)) => merge(&mut after[section], patch),
                Some(_) => return Err(format!("'{section}' must be an object")),
            }
        }
        let refused: Vec<&str> = PROTECTED_SETTINGS
            .iter()
            .copied()
            .filter(|pointer| before.pointer(pointer) != after.pointer(pointer))
            .collect();
        if !refused.is_empty() {
            return Err(format!(
                "these settings can only be changed in the dashboard: {}",
                refused.join(", ")
            ));
        }
        if before == after {
            return Ok(json!({ "success": true, "changed": false }));
        }
        // admin_token and api_key are null in the view, which keeps them.
        let body = json!({
            "server": after["server"],
            "ui": after["ui"],
            "ares": after["ares"],
            "models": after["models"],
            "tuning": after["tuning"],
        });
        self.client.put("/settings", body).await
    }

    /// Restarts Ares with an earlier preset and waits for the operation.
    async fn undo_apply(&self, args: &Map<String, Value>) -> ToolResult {
        let id = match args.get("id").and_then(Value::as_u64) {
            Some(id) => id,
            None => {
                let list = self.client.get("/applied/history").await?;
                list.get("applied")
                    .and_then(|a| a.get(0))
                    .and_then(|a| a.get("id"))
                    .and_then(Value::as_u64)
                    .ok_or("there is no earlier apply to go back to")?
            }
        };
        let started = self
            .client
            .post(&format!("/applied/{id}/restore"), json!({}))
            .await?;
        let operation = started
            .get("operation_id")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("undo apply did not return an operation id: {started}"))?
            .to_owned();
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(DEFAULT_APPLY_WAIT_SECONDS);
        loop {
            let state = self.client.get(&format!("/operations/{operation}")).await?;
            match state.get("status").and_then(Value::as_str) {
                Some("done") => return Ok(state),
                Some("failed") => {
                    return Err(format!(
                        "undo apply failed: {}",
                        serde_json::to_string_pretty(&state).unwrap_or_default()
                    ));
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    return Ok(
                        json!({ "operation": state, "note": "still running; call get_operation" }),
                    );
                }
                _ => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
    }

    async fn switch_build(&self, args: &Map<String, Value>) -> ToolResult {
        let id = args
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric()))
            .ok_or("id must be a build id from list_builds")?;
        let started = self
            .client
            .post(
                &format!("/ares/builds/{id}/activate"),
                json!({ "keep": args.get("keep").cloned().unwrap_or_else(|| json!([])) }),
            )
            .await?;
        let operation = started
            .get("operation_id")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("switching did not return an operation id: {started}"))?
            .to_owned();
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(DEFAULT_APPLY_WAIT_SECONDS);
        loop {
            let state = self.client.get(&format!("/operations/{operation}")).await?;
            match state.get("status").and_then(Value::as_str) {
                Some("done") => return Ok(state),
                Some("failed") => {
                    return Err(format!(
                        "switching builds failed: {}",
                        state
                            .get("error")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown error")
                    ));
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    return Ok(
                        json!({ "operation": state, "note": "still running; call get_operation" }),
                    );
                }
                _ => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
    }

    async fn apply(&self, args: &Map<String, Value>) -> ToolResult {
        let mut body = json!({ "force": bool_arg(args, "force")?.unwrap_or(false) });
        if let Some(config_id) =
            optional_id(args.get("config_id").and_then(Value::as_str), "config_id")?
        {
            body["config_id"] = json!(config_id);
        }
        let started = self.client.post("/apply", body).await?;
        let operation = started
            .get("operation_id")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("apply did not return an operation id: {started}"))?
            .to_owned();
        if bool_arg(args, "wait")? == Some(false) {
            return Ok(json!({
                "operation_id": operation,
                "note": "apply is running; call get_operation to follow it",
            }));
        }
        let timeout = int_arg(args, "timeout_seconds")?
            .unwrap_or(DEFAULT_APPLY_WAIT_SECONDS)
            .clamp(10, 3600);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout);
        loop {
            let state = self.client.get(&format!("/operations/{operation}")).await?;
            match state.get("status").and_then(Value::as_str) {
                Some("done") => return Ok(state),
                Some("failed") => {
                    return Err(format!(
                        "apply failed: {}",
                        serde_json::to_string_pretty(&state).unwrap_or_default()
                    ));
                }
                _ if tokio::time::Instant::now() >= deadline => {
                    return Ok(json!({
                        "operation": state,
                        "note": format!(
                            "still running after {timeout} s; call get_operation with id {operation}"
                        ),
                    }));
                }
                _ => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
    }
}

fn initialize(params: &Value) -> Value {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    let version = requested
        .filter(|version| PROTOCOL_VERSIONS.contains(version))
        .unwrap_or(PROTOCOL_VERSIONS[0]);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": {
            "name": "easy-ares",
            "title": "Easy-Ares",
            "version": env!("CARGO_PKG_VERSION"),
        },
        "instructions": INSTRUCTIONS,
    })
}

fn tool_error(message: &str) -> Value {
    json!({ "content": [{ "type": "text", "text": message }], "isError": true })
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

/// Serves MCP on stdin/stdout until stdin closes. Requests run concurrently,
/// so a long `apply` does not block `ping` or status calls.
pub async fn serve_stdio(server: McpServer) -> Result<()> {
    let server = Arc::new(server);
    let (replies, mut outgoing) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let writer = tokio::spawn(async move {
        let mut stdout = tokio::io::stdout();
        while let Some(reply) = outgoing.recv().await {
            let mut line = serde_json::to_string(&reply)?;
            line.push('\n');
            stdout.write_all(line.as_bytes()).await?;
            stdout.flush().await?;
        }
        anyhow::Ok(())
    });

    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut tasks = tokio::task::JoinSet::new();
    while let Some(line) = lines.next_line().await.context("reading stdin")? {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let message = match serde_json::from_str::<Value>(line) {
            Ok(message) => message,
            Err(error) => {
                let _ = replies.send(rpc_error(
                    Value::Null,
                    -32700,
                    &format!("parse error: {error}"),
                ));
                continue;
            }
        };
        let server = server.clone();
        let replies = replies.clone();
        tasks.spawn(async move {
            if let Some(reply) = server.handle(message).await {
                let _ = replies.send(reply);
            }
        });
    }
    // stdin closed: let running requests answer, then stop.
    while tasks.join_next().await.is_some() {}
    drop(replies);
    writer.await.context("MCP writer task")??;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> McpServer {
        // Nothing listens here; only protocol paths that never call it are tested.
        McpServer::new(Target {
            base: "http://127.0.0.1:9".into(),
            token: None,
        })
    }

    #[tokio::test]
    async fn initialize_negotiates_a_supported_version() {
        let reply = server()
            .handle(json!({
                "jsonrpc": "2.0", "id": 1, "method": "initialize",
                "params": { "protocolVersion": "2025-03-26", "capabilities": {},
                            "clientInfo": { "name": "t", "version": "0" } }
            }))
            .await
            .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(reply["result"]["serverInfo"]["name"], "easy-ares");

        let reply = server()
            .handle(json!({
                "jsonrpc": "2.0", "id": 2, "method": "initialize",
                "params": { "protocolVersion": "1999-01-01" }
            }))
            .await
            .unwrap();
        assert_eq!(reply["result"]["protocolVersion"], PROTOCOL_VERSIONS[0]);
    }

    #[tokio::test]
    async fn notifications_and_unknown_methods() {
        let server = server();
        assert!(
            server
                .handle(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
                .await
                .is_none()
        );
        // A tools/call without an id is a notification and must not act.
        assert!(
            server
                .handle(json!({ "jsonrpc": "2.0", "method": "tools/call",
                                "params": { "name": "stop_ares" } }))
                .await
                .is_none()
        );
        let reply = server
            .handle(json!({ "jsonrpc": "2.0", "id": "x", "method": "resources/list" }))
            .await
            .unwrap();
        assert_eq!(reply["error"]["code"], -32601);
        let reply = server
            .handle(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/call",
                            "params": { "name": "no_such_tool" } }))
            .await
            .unwrap();
        assert_eq!(reply["error"]["code"], -32602);
    }

    #[test]
    fn every_tool_has_a_valid_object_schema_and_hints() {
        let list = tool_list();
        let tools = list["tools"].as_array().unwrap();
        let mut names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        let count = names.len();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), count, "duplicate tool names");
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{}", tool["name"]);
            for required in tool["inputSchema"]["required"].as_array().unwrap() {
                let key = required.as_str().unwrap();
                assert!(
                    tool["inputSchema"]["properties"].get(key).is_some(),
                    "{} requires undeclared '{key}'",
                    tool["name"]
                );
            }
        }
        let hint = |name: &str, key: &str| {
            tools.iter().find(|t| t["name"] == name).unwrap()["annotations"][key].clone()
        };
        assert_eq!(hint("status", "readOnlyHint"), true);
        assert_eq!(hint("apply", "destructiveHint"), true);
        assert_eq!(hint("delete_config", "destructiveHint"), true);
        assert_eq!(hint("set_favorite", "destructiveHint"), false);
    }

    #[tokio::test]
    async fn ids_are_checked_before_they_reach_a_url() {
        let reply = server()
            .handle(json!({ "jsonrpc": "2.0", "id": 4, "method": "tools/call",
                            "params": { "name": "get_config",
                                        "arguments": { "id": "../settings" } } }))
            .await
            .unwrap();
        assert_eq!(reply["result"]["isError"], true);
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("'id' must use only"), "{text}");
    }

    #[tokio::test]
    async fn an_unreachable_server_is_a_tool_error_not_a_crash() {
        let reply = server()
            .handle(json!({ "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                            "params": { "name": "status" } }))
            .await
            .unwrap();
        assert_eq!(reply["result"]["isError"], true);
        let text = reply["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("not reachable"), "{text}");
    }

    #[test]
    fn merge_recurses_and_ignores_null() {
        let mut target = json!({ "a": { "b": 1, "c": 2 }, "d": [1] });
        merge(
            &mut target,
            &json!({ "a": { "b": 5, "x": null }, "d": [2, 3], "e": true }),
        );
        assert_eq!(
            target,
            json!({ "a": { "b": 5, "c": 2 }, "d": [2, 3], "e": true })
        );
    }

    #[test]
    fn token_stays_off_explicit_remote_urls() {
        let local = reqwest::Url::parse("http://localhost:8080").unwrap();
        let v6 = reqwest::Url::parse("http://[::1]:8080").unwrap();
        let remote = reqwest::Url::parse("http://192.168.1.20:8080").unwrap();
        assert!(url_is_loopback(&local));
        assert!(url_is_loopback(&v6));
        assert!(!url_is_loopback(&remote));
    }
}
