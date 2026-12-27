use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use serde::Serialize;
use serde_json::Value;

use crate::ares::AresClient;
use crate::events::EventBus;
use crate::store::Store;
use crate::supervisor::{ProcessState, Supervisor};
use crate::util::now_secs;

#[derive(Debug, Clone, Default, Serialize)]
pub struct ModelStats {
    pub id: String,
    pub status: String,
    pub reason: Option<String>,
    pub loaded: bool,
    pub context_length: Option<u64>,
    pub prompt_tokens_total: u64,
    pub generated_tokens_total: u64,
    pub requests_finished_total: u64,
    /// Requests Ares refused for lack of room, since the model loaded; none
    /// when this Ares does not report it.
    pub requests_refused_total: Option<u64>,
    /// Requests that were cancelled, since the model loaded.
    pub requests_cancelled_total: Option<u64>,
    pub prompt_tokens_per_s: f64,
    pub generated_tokens_per_s: f64,
    pub requests_per_min: f64,
    pub ttft_ms: Option<f64>,
    pub ttft_p50_ms: Option<f64>,
    pub ttft_p90_ms: Option<f64>,
    pub prompt_ms: Option<f64>,
    pub queue_ms: Option<f64>,
    pub per_token_ms: Option<f64>,
    pub cache_hit_ratio: Option<f64>,
    pub draft_acceptance: Option<f64>,
    pub sequences: u64,
    pub pages_used: u64,
    pub pages_total: u64,
    /// Tokens the running requests hold: their prompts, from Ares' log, and
    /// what they wrote so far, Ares' written tokens shared among them.
    pub context_used: Option<u64>,
    /// Tokens all the pages can hold: the context times `parallel`.
    pub context_room: Option<u64>,
    pub expert: Option<Value>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct GpuStats {
    pub index: u32,
    pub name: String,
    pub utilization: Option<f64>,
    pub memory_used: Option<u64>,
    pub memory_total: Option<u64>,
    pub temperature: Option<f64>,
    pub power_w: Option<f64>,
    pub fan: Option<f64>,
    pub clock_mhz: Option<f64>,
    /// What the running Ares process holds on this GPU.
    pub ares_memory: Option<u64>,
    /// What the driver reserves; not available to any program.
    pub reserved_memory: Option<u64>,
    /// PCIe traffic to the GPU, bytes a second (the driver's short sample,
    /// from `nvidia-smi dmon`).
    pub pcie_rx: Option<u64>,
    /// PCIe traffic from the GPU, bytes a second.
    pub pcie_tx: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct HostStats {
    pub ram_used: u64,
    pub ram_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub cpu_usage: f64,
    pub load1: f64,
    /// RAM the running Ares process holds.
    pub ares_ram: Option<u64>,
    /// Bytes a second read from the physical disks, all of them together.
    pub disk_read: Option<u64>,
    /// Bytes a second written to the physical disks.
    pub disk_write: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AresStatus {
    pub healthy: bool,
    pub base: String,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Snapshot {
    pub at: u64,
    pub ares: AresStatus,
    pub process: ProcessState,
    pub active_config: Option<String>,
    pub pending: bool,
    pub models: Vec<ModelStats>,
    pub gpus: Vec<GpuStats>,
    pub gpu_error: Option<String>,
    pub host: HostStats,
    pub warnings: Vec<String>,
    /// The newest requests and how many wait or run, from Ares' log.
    pub requests: crate::requests::Summary,
    /// Set while a test run holds Ares: the figures are its
    /// test Ares'.
    pub testing: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HistoryPoint {
    pub at: u64,
    pub generated_tokens_per_s: f64,
    pub prompt_tokens_per_s: f64,
    pub gpu_utilization: f64,
    pub vram_used: u64,
    pub active_requests: u64,
    pub pcie_rx: u64,
    pub pcie_tx: u64,
    pub disk_read: u64,
    pub disk_write: u64,
}

/// Requests the Overview lists.
const RECENT_REQUESTS: usize = 12;

#[derive(Clone)]
pub struct Stats {
    latest: Arc<RwLock<Option<Snapshot>>>,
    history: Arc<RwLock<VecDeque<HistoryPoint>>>,
    side: Arc<RwLock<Option<SideAres>>>,
    /// The requests of the Ares Easy-Ares supervises, from its log.
    pub requests: Arc<crate::requests::Requests>,
}

/// An Ares started for a test run, on a port of its own. While
/// one runs, the overview's live stats come from it instead.
#[derive(Clone)]
pub struct SideAres {
    pub client: AresClient,
    pub pid: u32,
    /// What it is for, shown on the overview: "test run".
    pub purpose: String,
    /// Its requests, from its own log: the stats show these while it runs
    /// (Ares answers `/metrics` only between steps, so a long prompt read is
    /// followed by its log lines).
    pub requests: Arc<crate::requests::Requests>,
}

impl Stats {
    pub fn spawn(
        store: Arc<Store>,
        supervisor: Supervisor,
        events: EventBus,
        memory: Arc<crate::memory::Profiles>,
    ) -> Self {
        let stats = Self {
            latest: Arc::new(RwLock::new(None)),
            history: Arc::new(RwLock::new(VecDeque::new())),
            side: Arc::new(RwLock::new(None)),
            requests: crate::requests::Requests::spawn(supervisor.subscribe_logs()),
        };
        let latest = stats.latest.clone();
        let history = stats.history.clone();
        let side_ares = stats.side.clone();
        let requests = stats.requests.clone();
        tokio::spawn(async move {
            let mut previous: HashMap<String, Prev> = HashMap::new();
            // Per model, the tokens each running request wrote so far.
            let mut written: HashMap<String, HashMap<String, f64>> = HashMap::new();
            // Finished requests whose tokens were already taken out of a
            // model's written count.
            let mut accounted: std::collections::HashSet<String> = Default::default();
            let mut idle = crate::idle::IdleWatch::default();
            let mut log_watch = crate::logwatch::LogWatch::default();
            let mut log_pid = None;
            let mut log_warnings: Vec<String> = Vec::new();
            let mut sys = sysinfo::System::new().ok();
            let mut tick = 0u64;
            let mut gpu_cache: Option<(u64, Vec<GpuStats>, Option<String>)> = None;
            let mut disks: Option<(std::time::Instant, (u64, u64))> = None;
            let mut disk_rates: Option<(u64, u64)> = None;
            loop {
                let data = store.snapshot();
                let process = supervisor.state();
                let side = side_ares
                    .read()
                    .unwrap()
                    .clone()
                    .filter(|s| process_alive(s.pid));
                let client = side
                    .as_ref()
                    .map(|s| s.client.clone())
                    .unwrap_or_else(|| supervisor.client());
                // GPU and RAM figures follow the Ares that is running.
                let ares_pid = side.as_ref().map(|s| s.pid).or(process.pid);
                let ares_requests = side.as_ref().map_or(&requests, |s| &s.requests);
                // A request an earlier Ares was running when it stopped never
                // finishes: count only those the running Ares took.
                let since = if side.is_some() {
                    0
                } else if process.pid.is_none() {
                    u64::MAX
                } else {
                    process.started_at.unwrap_or(0)
                };
                let running = ares_requests.running(now_secs(), since);
                let finished = ares_requests.finished();
                let names = served_names(&data.configs);
                let mut snapshot = Snapshot {
                    at: now_secs(),
                    ares: AresStatus {
                        healthy: false,
                        base: client.base().to_owned(),
                        error: None,
                    },
                    process,
                    active_config: data.active.clone(),
                    pending: data.pending(),
                    models: Vec::new(),
                    gpus: Vec::new(),
                    gpu_error: None,
                    host: HostStats::default(),
                    warnings: crate::preset::warnings(&data),
                    requests: ares_requests.summary(RECENT_REQUESTS, now_secs(), since),
                    testing: side.as_ref().map(|s| s.purpose.clone()),
                };

                match client.models().await {
                    Ok(models) => {
                        snapshot.ares.healthy = true;
                        let listed = models
                            .get("data")
                            .and_then(|v| v.as_array())
                            .cloned()
                            .unwrap_or_default();
                        // A request that names no model is the only loaded one's.
                        let loaded = listed
                            .iter()
                            .filter(|m| {
                                m.pointer("/status/value").and_then(|v| v.as_str())
                                    == Some("loaded")
                            })
                            .count();
                        for model in listed {
                            let id = model
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_owned();
                            if id.is_empty() {
                                continue;
                            }
                            let status = model
                                .get("status")
                                .and_then(|s| s.get("value"))
                                .and_then(|v| v.as_str())
                                .unwrap_or("unknown")
                                .to_owned();
                            let reason = model
                                .get("status")
                                .and_then(|s| s.get("reason"))
                                .and_then(|v| v.as_str())
                                .map(str::to_owned);
                            let context_length =
                                model.get("context_length").and_then(|v| v.as_u64());
                            let mut stat = ModelStats {
                                id: id.clone(),
                                loaded: status == "loaded",
                                status,
                                reason,
                                context_length,
                                ..ModelStats::default()
                            };
                            if stat.loaded {
                                match client.metrics(Some(&id)).await {
                                    Ok(text) => {
                                        let metrics = parse_metrics(&text);
                                        let at = now_secs();
                                        let prev = previous.get(&id).copied();
                                        fill_model_stats(&mut stat, &metrics, prev, at);
                                        let generated =
                                            counter(&metrics, "ares_generated_tokens_total");
                                        // A counter that went back started again at a load.
                                        let new_tokens = match prev {
                                            Some(p) if generated >= p.generated => {
                                                generated - p.generated
                                            }
                                            Some(_) => generated,
                                            None => 0.0,
                                        };
                                        let serves = |r: &&crate::requests::Request| {
                                            serves(r, &id, &names, loaded == 1)
                                        };
                                        let mine: Vec<_> = running.iter().filter(serves).collect();
                                        let done: Vec<_> = finished
                                            .iter()
                                            .filter(|r| !accounted.contains(&r.id))
                                            .filter(serves)
                                            .collect();
                                        let used = context_in_use(
                                            written.entry(id.clone()).or_default(),
                                            &mine,
                                            &done,
                                            new_tokens,
                                        );
                                        stat.context_used = Some(
                                            stat.context_room.map_or(used, |room| used.min(room)),
                                        );
                                        previous.insert(
                                            id.clone(),
                                            Prev {
                                                at,
                                                prompt: counter(
                                                    &metrics,
                                                    "ares_prompt_tokens_total",
                                                ),
                                                generated: counter(
                                                    &metrics,
                                                    "ares_generated_tokens_total",
                                                ),
                                                finished: counter(
                                                    &metrics,
                                                    "ares_requests_finished_total",
                                                ),
                                            },
                                        );
                                    }
                                    Err(error) => stat.error = Some(error.to_string()),
                                }
                            }
                            snapshot.models.push(stat);
                        }
                        snapshot.models.sort_by(|a, b| a.id.cmp(&b.id));
                        accounted = finished.iter().map(|r| r.id.clone()).collect();
                    }
                    Err(error) => {
                        snapshot.ares.error = Some(error.to_string());
                        for config in data.configs.iter().filter(|c| c.favorite) {
                            snapshot.models.push(ModelStats {
                                id: config.id.clone(),
                                status: if data.applied_contains(&config.id) {
                                    "unavailable".into()
                                } else {
                                    "pending_apply".into()
                                },
                                reason: Some("Ares is not reachable".into()),
                                ..ModelStats::default()
                            });
                        }
                    }
                }

                // Log lines Ares may have reworded. A test Ares has its own log,
                // and meanwhile the supervised one does not run.
                if side.is_none() {
                    let pid = snapshot.process.pid;
                    if log_pid != pid {
                        log_pid = pid;
                        requests.ares_changed();
                    }
                    let (finished, refused, request_lines) = requests.reading(now_secs());
                    let (loads, load_lines) = memory.reading();
                    let read = crate::logwatch::Read {
                        finished,
                        refused,
                        request_lines,
                        loads,
                        load_lines,
                    };
                    let models = snapshot.ares.healthy.then_some(snapshot.models.as_slice());
                    // Without the lines in the log there is nothing to compare.
                    let pid = pid.filter(|_| supervisor.logs_figures());
                    let warnings = log_watch.observe(now_secs(), pid, models, read);
                    for warning in warnings.iter().filter(|w| !log_warnings.contains(w)) {
                        tracing::warn!("{warning}");
                        supervisor.append_log("easy-ares", warning.clone());
                    }
                    snapshot.warnings.extend(warnings.iter().cloned());
                    log_warnings = warnings;
                }

                // Unload models that went their idle time without a request.
                if snapshot.ares.healthy && side.is_none() {
                    let limits = crate::idle::limits(&data.configs);
                    for (id, idle) in idle.observe(now_secs(), &snapshot.models, &limits) {
                        let message = format!(
                            "unloading '{id}': no request for {} min (its idle unload)",
                            idle / 60
                        );
                        tracing::info!("{message}");
                        supervisor.append_log("easy-ares", message);
                        let client = client.clone();
                        let supervisor = supervisor.clone();
                        tokio::spawn(async move {
                            if let Err(error) = client.unload(&id).await {
                                supervisor.append_log(
                                    "easy-ares",
                                    format!("unloading idle '{id}' failed: {error:#}"),
                                );
                            }
                        });
                    }
                }

                // A build is proven once a model has run on it without a crash.
                if snapshot.process.pid.is_some() && side.is_none() {
                    let loaded: Vec<String> = snapshot
                        .models
                        .iter()
                        .filter(|m| m.loaded)
                        .map(|m| m.id.clone())
                        .collect();
                    let failed: Vec<(String, String)> = snapshot
                        .models
                        .iter()
                        .filter(|m| m.status == "failed")
                        .map(|m| {
                            let reason = m.reason.clone().or_else(|| m.error.clone());
                            (
                                m.id.clone(),
                                reason.unwrap_or_else(|| "failed to load".into()),
                            )
                        })
                        .collect();
                    if supervisor.builds().observe_failed(&failed) {
                        events.send("builds", serde_json::json!({ "changed": true }));
                    }
                    if supervisor.builds().observe_loaded(&loaded) {
                        let saved = crate::builds::saved(&data.configs);
                        supervisor.builds().prune(&saved);
                        events.send("builds", serde_json::json!({ "changed": true }));
                    }
                }

                // GPU sampling is a blocking driver call; do it at most
                // every two seconds, and not on the async worker.
                let now = now_secs();
                if gpu_cache
                    .as_ref()
                    .is_none_or(|(at, _, _)| now.saturating_sub(*at) >= 2)
                {
                    let pid = ares_pid;
                    let (gpus, error) =
                        tokio::task::spawn_blocking(move || sample_gpus_with_ares(pid))
                            .await
                            .unwrap_or((Vec::new(), Some("GPU sampling task failed".into())));
                    gpu_cache = Some((now, gpus, error));
                }
                if let Some((_, gpus, error)) = &gpu_cache {
                    snapshot.gpus = gpus.clone();
                    snapshot.gpu_error = error.clone();
                }

                if let Some(sys) = sys.as_mut() {
                    if tick.is_multiple_of(2) {
                        sys.refresh_memory();
                        sys.refresh_cpu_usage();
                        if let Some(pid) = ares_pid {
                            let pid = sysinfo::Pid::from_u32(pid);
                            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
                        }
                    }
                    snapshot.host = HostStats {
                        ram_used: sys.used_memory(),
                        ram_total: sys.total_memory(),
                        swap_used: sys.used_swap(),
                        swap_total: sys.total_swap(),
                        cpu_usage: f64::from(sys.global_cpu_usage()),
                        load1: sysinfo::System::load_average()
                            .map(|l| l.one)
                            .unwrap_or(0.0),
                        ares_ram: ares_pid
                            .and_then(|pid| sys.process(sysinfo::Pid::from_u32(pid)))
                            .map(|p| p.memory()),
                        ..HostStats::default()
                    };
                }

                // Disk traffic: a procfs read, cheap enough for every tick.
                if let Some(sectors) = disk_sectors() {
                    let now = std::time::Instant::now();
                    if let Some((at, before)) = disks {
                        disk_rates =
                            disk_rate(before, sectors, now.duration_since(at).as_secs_f64());
                    }
                    disks = Some((now, sectors));
                }
                if let Some((read, write)) = disk_rates {
                    snapshot.host.disk_read = Some(read);
                    snapshot.host.disk_write = Some(write);
                }

                let point = HistoryPoint {
                    at: snapshot.at,
                    generated_tokens_per_s: snapshot
                        .models
                        .iter()
                        .map(|m| m.generated_tokens_per_s)
                        .sum(),
                    prompt_tokens_per_s: snapshot
                        .models
                        .iter()
                        .map(|m| m.prompt_tokens_per_s)
                        .sum(),
                    gpu_utilization: snapshot
                        .gpus
                        .iter()
                        .filter_map(|g| g.utilization)
                        .fold(0.0, f64::max),
                    vram_used: snapshot.gpus.iter().filter_map(|g| g.memory_used).sum(),
                    active_requests: snapshot.models.iter().map(|m| m.sequences).sum(),
                    pcie_rx: snapshot.gpus.iter().filter_map(|g| g.pcie_rx).sum(),
                    pcie_tx: snapshot.gpus.iter().filter_map(|g| g.pcie_tx).sum(),
                    disk_read: snapshot.host.disk_read.unwrap_or(0),
                    disk_write: snapshot.host.disk_write.unwrap_or(0),
                };
                {
                    let mut history = history.write().unwrap();
                    history.push_back(point);
                    while history.len() > 900 {
                        history.pop_front();
                    }
                }
                {
                    let mut latest = latest.write().unwrap();
                    *latest = Some(snapshot.clone());
                }
                events.send("stats", serde_json::to_value(&snapshot).unwrap_or_default());
                tick += 1;
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
        stats
    }

    /// Points the live stats at a test Ares until `clear_side`.
    pub fn set_side(&self, side: SideAres) {
        *self.side.write().unwrap() = Some(side);
    }

    /// The process of the test Ares, while one runs.
    pub fn side_pid(&self) -> Option<u32> {
        self.side.read().unwrap().as_ref().map(|s| s.pid)
    }

    pub fn clear_side(&self, pid: u32) {
        let mut side = self.side.write().unwrap();
        if side.as_ref().is_some_and(|s| s.pid == pid) {
            *side = None;
        }
    }

    pub fn latest(&self) -> Option<Snapshot> {
        self.latest.read().unwrap().clone()
    }

    pub fn history(&self, window: usize) -> Vec<HistoryPoint> {
        let history = self.history.read().unwrap();
        history.iter().rev().take(window).rev().cloned().collect()
    }
}

#[derive(Debug, Clone, Copy)]
struct Prev {
    at: u64,
    prompt: f64,
    generated: f64,
    finished: f64,
}

/// Tokens in one page of Ares' sequence state (its attention entries hold
/// 128 cells each, on CUDA and Vulkan).
const ARES_PAGE_TOKENS: u64 = 128;

/// Tokens the running requests hold: each one's prompt and what it wrote so
/// far. The pages cannot say it: Ares puts every page a request fills into
/// its prefix cache at once, so the pages in use minus the cached ones are
/// only the last, unfilled page of each request. Ares counts written tokens
/// for all requests together (and logs a request's own count only when it
/// ends), so `generated`, the tokens written since the last call, is shared
/// among the requests running now; `written` keeps each one's share. The
/// requests that ended since the last call (`finished`) wrote part of
/// `generated`: what their own count says beyond their share is not shared.
fn context_in_use(
    written: &mut HashMap<String, f64>,
    running: &[&crate::requests::Request],
    finished: &[&crate::requests::Request],
    generated: f64,
) -> u64 {
    let theirs: f64 = finished
        .iter()
        .map(|r| {
            let share = written.get(&r.id).copied().unwrap_or(0.0);
            (r.generated.unwrap_or(0) as f64 - share).max(0.0)
        })
        .sum();
    let generated = (generated - theirs).max(0.0);
    written.retain(|id, _| running.iter().any(|r| &r.id == id));
    if !running.is_empty() && generated > 0.0 {
        let share = generated / running.len() as f64;
        for request in running {
            *written.entry(request.id.clone()).or_default() += share;
        }
    }
    running
        .iter()
        .map(|r| {
            let wrote = written.get(&r.id).copied().unwrap_or(0.0).round() as u64;
            r.prompt_tokens.unwrap_or(0) + wrote
        })
        .sum()
}

/// Each name a request may give, its configuration's id or an alias, and the
/// id it reaches: Ares logs the name the client sent.
fn served_names(configs: &[crate::store::Config]) -> HashMap<String, String> {
    let mut names = HashMap::new();
    for config in configs {
        names.insert(config.id.clone(), config.id.clone());
        for alias in &config.aliases {
            names.insert(alias.trim().to_owned(), config.id.clone());
        }
    }
    names
}

/// Whether `request` runs on the model `id`. One that names no model is the
/// model's only when it is the only one loaded.
fn serves(
    request: &crate::requests::Request,
    id: &str,
    names: &HashMap<String, String>,
    only_loaded: bool,
) -> bool {
    if request.model.is_empty() {
        return only_loaded;
    }
    names
        .get(&request.model)
        .map_or(request.model.as_str(), String::as_str)
        == id
}

/// Whether a process still runs (a test Ares dropped without `stop` must
/// not keep the stats pointed at a dead port).
fn process_alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
}

fn fill_model_stats(stat: &mut ModelStats, metrics: &Metrics, prev: Option<Prev>, at: u64) {
    stat.prompt_tokens_total = counter(metrics, "ares_prompt_tokens_total") as u64;
    stat.generated_tokens_total = counter(metrics, "ares_generated_tokens_total") as u64;
    stat.requests_finished_total = counter(metrics, "ares_requests_finished_total") as u64;
    stat.requests_refused_total = reported_total(metrics, "ares_requests_refused_total");
    stat.requests_cancelled_total = reported_total(metrics, "ares_requests_cancelled_total");
    stat.prompt_tokens_per_s = rate(
        stat.prompt_tokens_total as f64,
        prev.map(|p| p.prompt),
        prev.map(|p| p.at),
        at,
    );
    stat.generated_tokens_per_s = rate(
        stat.generated_tokens_total as f64,
        prev.map(|p| p.generated),
        prev.map(|p| p.at),
        at,
    );
    stat.requests_per_min = rate(
        stat.requests_finished_total as f64,
        prev.map(|p| p.finished),
        prev.map(|p| p.at),
        at,
    ) * 60.0;
    stat.ttft_ms = mean_ms(metrics, "ares_time_to_first_token_seconds");
    stat.prompt_ms = mean_ms(metrics, "ares_request_prompt_seconds");
    stat.queue_ms = mean_ms(metrics, "ares_request_queue_seconds");
    stat.per_token_ms = mean_ms(metrics, "ares_time_per_output_token_seconds");
    stat.ttft_p50_ms = percentile_ms(metrics, "ares_time_to_first_token_seconds", 0.50);
    stat.ttft_p90_ms = percentile_ms(metrics, "ares_time_to_first_token_seconds", 0.90);
    stat.sequences = gauge(metrics, "ares_sequences") as u64;
    stat.pages_total = gauge(metrics, "ares_pages") as u64;
    let free = gauge(metrics, "ares_pages_free") as u64;
    stat.pages_used = stat.pages_total.saturating_sub(free);
    if stat.pages_total > 0 {
        stat.context_room = Some(stat.pages_total * ARES_PAGE_TOKENS);
    }
    let cached = counter(metrics, "ares_cached_cells_total");
    let prompt = stat.prompt_tokens_total as f64;
    stat.cache_hit_ratio = (prompt > 0.0).then_some((cached / prompt).clamp(0.0, 1.0));
    let proposed = counter(metrics, "ares_drafts_proposed_total");
    let accepted = counter(metrics, "ares_drafts_accepted_total");
    stat.draft_acceptance = (proposed > 0.0).then_some((accepted / proposed).clamp(0.0, 1.0));
    let picks = counter(metrics, "ares_expert_picks_total");
    if picks > 0.0 {
        stat.expert = Some(serde_json::json!({
            "picks": picks,
            "hits": counter(metrics, "ares_expert_hits_total"),
            "misses_ram": counter(metrics, "ares_expert_misses_ram_total"),
            "misses_disk": counter(metrics, "ares_expert_misses_disk_total"),
            "vram_experts": gauge(metrics, "ares_expert_vram_experts"),
            "ram_experts": gauge(metrics, "ares_expert_ram_experts"),
            "wait_ms": counter(metrics, "ares_expert_wait_microseconds_total") / 1000.0,
        }));
    }
}

fn rate(current: f64, previous: Option<f64>, previous_at: Option<u64>, at: u64) -> f64 {
    let (Some(previous), Some(previous_at)) = (previous, previous_at) else {
        return 0.0;
    };
    if current < previous || at <= previous_at {
        return 0.0;
    }
    (current - previous) / (at - previous_at) as f64
}

#[derive(Debug, Clone, Default)]
pub struct Metrics {
    samples: HashMap<String, Vec<Sample>>,
}

#[derive(Debug, Clone, Default)]
pub struct Sample {
    labels: BTreeMap<String, String>,
    value: f64,
}

fn parse_metrics(text: &str) -> Metrics {
    let mut metrics = Metrics::default();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((name, labels, value)) = parse_line(line) {
            metrics
                .samples
                .entry(name)
                .or_default()
                .push(Sample { labels, value });
        }
    }
    metrics
}

fn parse_line(line: &str) -> Option<(String, BTreeMap<String, String>, f64)> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i] != b'{' && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i == 0 {
        return None;
    }
    let name = line[..i].to_owned();
    let mut labels = BTreeMap::new();
    if i < bytes.len() && bytes[i] == b'{' {
        i += 1;
        loop {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                return None;
            }
            if bytes[i] == b'}' {
                i += 1;
                break;
            }
            let start = i;
            while i < bytes.len() && bytes[i] != b'=' && bytes[i] != b',' && bytes[i] != b'}' {
                i += 1;
            }
            let key = line[start..i].trim().to_owned();
            if i >= bytes.len() || bytes[i] != b'=' {
                return None;
            }
            i += 1;
            if i >= bytes.len() || bytes[i] != b'"' {
                return None;
            }
            i += 1;
            let value_start = i;
            while i < bytes.len() && bytes[i] != b'"' {
                i += 1;
            }
            if i >= bytes.len() {
                return None;
            }
            let value = line[value_start..i].to_owned();
            i += 1;
            labels.insert(key, value);
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i < bytes.len() && bytes[i] == b',' {
                i += 1;
            }
        }
    }
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let value = line[i..].split_whitespace().next()?.parse::<f64>().ok()?;
    Some((name, labels, value))
}

fn sample<'a>(metrics: &'a Metrics, name: &str) -> Option<&'a Sample> {
    metrics.samples.get(name).and_then(|s| s.first())
}

fn counter(metrics: &Metrics, name: &str) -> f64 {
    sample(metrics, name).map(|s| s.value).unwrap_or(0.0)
}

/// A counter that stays unknown, not zero, when Ares does not report it.
fn reported_total(metrics: &Metrics, name: &str) -> Option<u64> {
    let value = sample(metrics, name)?.value;
    (value.is_finite() && value >= 0.0).then_some(value as u64)
}

fn gauge(metrics: &Metrics, name: &str) -> f64 {
    counter(metrics, name)
}

fn mean_ms(metrics: &Metrics, name: &str) -> Option<f64> {
    let sum = sample(metrics, &format!("{name}_sum"))?.value;
    let count = sample(metrics, &format!("{name}_count"))?.value;
    (count > 0.0).then_some(sum / count * 1000.0)
}

fn percentile_ms(metrics: &Metrics, name: &str, p: f64) -> Option<f64> {
    let samples = metrics.samples.get(&format!("{name}_bucket"))?;
    let mut buckets: Vec<(f64, f64)> = samples
        .iter()
        .filter_map(|s| {
            let le = s.labels.get("le")?;
            let bound = if le == "+Inf" {
                f64::INFINITY
            } else {
                le.parse().ok()?
            };
            Some((bound, s.value))
        })
        .collect();
    buckets.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let total = buckets.last()?.1;
    if total <= 0.0 {
        return None;
    }
    let target = total * p.clamp(0.0, 1.0);
    let mut previous = 0.0;
    for (bound, cumulative) in buckets {
        if cumulative >= target {
            if bound.is_infinite() {
                return Some(previous * 1000.0);
            }
            return Some(bound * 1000.0);
        }
        previous = bound;
    }
    None
}

/// GPU readings plus, from the memory module's per-process query, what the
/// running Ares and the driver hold on each GPU. Blocking.
fn sample_gpus_with_ares(ares_pid: Option<u32>) -> (Vec<GpuStats>, Option<String>) {
    let (mut gpus, error) = sample_gpus();
    if let Ok(readings) = crate::memory::read_gpus(ares_pid) {
        for gpu in &mut gpus {
            if let Some(r) = readings.iter().find(|r| r.index == gpu.index) {
                gpu.ares_memory = Some(r.ares_used);
                gpu.reserved_memory = Some(r.reserved);
            }
        }
    }
    if !gpus.is_empty() {
        let pcie = sample_pcie();
        for gpu in &mut gpus {
            if let Some((_, rx, tx)) = pcie.iter().find(|(index, _, _)| *index == gpu.index) {
                gpu.pcie_rx = Some(*rx);
                gpu.pcie_tx = Some(*tx);
            }
        }
    }
    (gpus, error)
}

/// PCIe traffic per GPU as (index, rx, tx) in bytes a second. Blocking;
/// empty when `nvidia-smi dmon` is missing or says nothing.
fn sample_pcie() -> Vec<(u32, u64, u64)> {
    let output = std::process::Command::new("nvidia-smi")
        .args(["dmon", "-s", "t", "-c", "1"])
        .output();
    match output {
        Ok(output) if output.status.success() => {
            parse_dmon_pcie(&String::from_utf8_lossy(&output.stdout))
        }
        _ => Vec::new(),
    }
}

/// Reads `nvidia-smi dmon -s t`: a `# gpu rxpci txpci` header, a units line
/// (MB/s), then one row per GPU. Columns are found by name.
fn parse_dmon_pcie(text: &str) -> Vec<(u32, u64, u64)> {
    let mut columns: Option<(usize, usize, usize)> = None;
    let mut rows = Vec::new();
    for line in text.lines() {
        let fields: Vec<&str> = line.trim_start_matches('#').split_whitespace().collect();
        if line.starts_with('#') {
            let find = |name: &str| fields.iter().position(|f| f.eq_ignore_ascii_case(name));
            if let (Some(gpu), Some(rx), Some(tx)) = (find("gpu"), find("rxpci"), find("txpci")) {
                columns = Some((gpu, rx, tx));
            }
            continue;
        }
        let Some((gpu, rx, tx)) = columns else {
            continue;
        };
        let number = |i: usize| fields.get(i).and_then(|v| v.parse::<f64>().ok());
        if let (Some(index), Some(rx), Some(tx)) = (number(gpu), number(rx), number(tx)) {
            rows.push((index as u32, (rx * 1e6) as u64, (tx * 1e6) as u64));
        }
    }
    rows
}

/// Sectors read and written so far, summed over the physical disks
/// (whole disks only: no partitions, no zram, loop or device-mapper).
fn disk_sectors() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/diskstats").ok()?;
    let physical = |name: &str| {
        std::fs::canonicalize(format!("/sys/block/{name}"))
            .is_ok_and(|path| !path.to_string_lossy().contains("/virtual/"))
    };
    Some(parse_diskstats(&text, physical))
}

/// (sectors read, sectors written) over the disks `keep` accepts. Sectors
/// in /proc/diskstats are 512 bytes whatever the disk's own sector size.
fn parse_diskstats(text: &str, keep: impl Fn(&str) -> bool) -> (u64, u64) {
    let mut read = 0;
    let mut written = 0;
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        if fields.len() < 10 || !keep(fields[2]) {
            continue;
        }
        read += fields[5].parse::<u64>().unwrap_or(0);
        written += fields[9].parse::<u64>().unwrap_or(0);
    }
    (read, written)
}

/// Bytes a second from two sector readings `seconds` apart; none across a
/// reset (a disk removed).
fn disk_rate(before: (u64, u64), after: (u64, u64), seconds: f64) -> Option<(u64, u64)> {
    if seconds <= 0.0 {
        return None;
    }
    let rate = |a: u64, b: u64| {
        b.checked_sub(a)
            .map(|d| (d as f64 * 512.0 / seconds) as u64)
    };
    Some((rate(before.0, after.0)?, rate(before.1, after.1)?))
}

pub(crate) fn sample_gpus() -> (Vec<GpuStats>, Option<String>) {
    let output = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,fan.speed,clocks.sm",
            "--format=csv,noheader,nounits",
        ])
        .output();
    let output = match output {
        Ok(output) if output.status.success() => output,
        Ok(output) => {
            return (
                Vec::new(),
                Some(String::from_utf8_lossy(&output.stderr).trim().to_owned()),
            );
        }
        Err(error) => return (Vec::new(), Some(format!("nvidia-smi: {error}"))),
    };
    let mut gpus = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let fields: Vec<&str> = line.split(',').map(str::trim).collect();
        if fields.len() < 9 {
            continue;
        }
        let number = |value: &str| value.parse::<f64>().ok();
        gpus.push(GpuStats {
            index: fields[0].parse().unwrap_or(0),
            name: fields[1].to_owned(),
            utilization: number(fields[2]),
            memory_used: number(fields[3]).map(|v| (v * 1024.0 * 1024.0) as u64),
            memory_total: number(fields[4]).map(|v| (v * 1024.0 * 1024.0) as u64),
            temperature: number(fields[5]),
            power_w: number(fields[6]),
            fan: number(fields[7]),
            clock_mhz: number(fields[8]),
            ares_memory: None,
            reserved_memory: None,
            pcie_rx: None,
            pcie_tx: None,
        });
    }
    (gpus, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_histograms_and_counters() {
        let text = r#"
# HELP ares_prompt_tokens_total prompt
# TYPE ares_prompt_tokens_total counter
ares_prompt_tokens_total 100
ares_time_to_first_token_seconds_bucket{le="0.1"} 0
ares_time_to_first_token_seconds_bucket{le="0.25"} 1
ares_time_to_first_token_seconds_bucket{le="+Inf"} 2
ares_time_to_first_token_seconds_sum 0.35
ares_time_to_first_token_seconds_count 2
"#;
        let metrics = parse_metrics(text);
        assert_eq!(counter(&metrics, "ares_prompt_tokens_total"), 100.0);
        let mut stat = ModelStats::default();
        fill_model_stats(
            &mut stat,
            &parse_metrics("ares_pages 705\nares_pages_free 464\nares_cached_pages 1\n"),
            None,
            0,
        );
        assert_eq!(stat.context_room, Some(705 * 128));
        assert_eq!(
            mean_ms(&metrics, "ares_time_to_first_token_seconds"),
            Some(175.0)
        );
        assert_eq!(
            percentile_ms(&metrics, "ares_time_to_first_token_seconds", 0.5),
            Some(250.0)
        );
    }

    #[test]
    fn a_total_ares_does_not_report_is_unknown_not_zero() {
        let filled = |text: &str| {
            let mut stat = ModelStats::default();
            fill_model_stats(&mut stat, &parse_metrics(text), None, 0);
            (stat.requests_refused_total, stat.requests_cancelled_total)
        };
        assert_eq!(
            filled("ares_requests_refused_total 3\nares_requests_cancelled_total 2\n"),
            (Some(3), Some(2))
        );
        assert_eq!(filled("ares_requests_refused_total 0\n"), (Some(0), None));
        assert_eq!(filled("ares_requests_cancelled_total NaN\n"), (None, None));
        assert_eq!(filled("ares_requests_finished_total 7\n"), (None, None));
    }

    #[test]
    fn context_in_use_counts_prompts_and_shares_written_tokens() {
        let request = |id: &str, prompt: u64| {
            let mut r = crate::requests::Request::default();
            r.id = id.into();
            r.prompt_tokens = Some(prompt);
            r
        };
        let (a, b) = (request("a", 30_000), request("b", 10_000));
        let mut written = HashMap::new();
        // One stream: its prompt, then what it writes.
        assert_eq!(context_in_use(&mut written, &[&a], &[], 0.0), 30_000);
        assert_eq!(context_in_use(&mut written, &[&a], &[], 100.0), 30_100);
        // A second one starts: the tokens written since are shared.
        assert_eq!(context_in_use(&mut written, &[&a, &b], &[], 0.0), 40_100);
        assert_eq!(context_in_use(&mut written, &[&a, &b], &[], 200.0), 40_300);
        assert_eq!(written["b"], 100.0);
        // The first ends having written 600 (200 credited): of the 450
        // written since, 400 were its own, 50 the second's.
        let mut a_done = a.clone();
        a_done.generated = Some(600);
        assert_eq!(
            context_in_use(&mut written, &[&b], &[&a_done], 450.0),
            10_150
        );
        assert!(!written.contains_key("a"));
        // A request that came and went between two calls takes its tokens.
        let mut c = request("c", 500);
        c.generated = Some(80);
        assert_eq!(context_in_use(&mut written, &[&b], &[&c], 100.0), 10_170);
        assert_eq!(context_in_use(&mut written, &[], &[], 50.0), 0);
    }

    #[test]
    fn a_request_by_alias_or_without_a_model_reaches_its_model() {
        let config = crate::store::Config {
            id: "qwen38-27b".into(),
            aliases: vec!["default".into()],
            ..Default::default()
        };
        let names = served_names(&[config]);
        let mut request = crate::requests::Request::default();
        request.model = "default".into();
        assert!(serves(&request, "qwen38-27b", &names, false));
        request.model = "qwen38-27b".into();
        assert!(serves(&request, "qwen38-27b", &names, false));
        assert!(!serves(&request, "other", &names, false));
        // No model: only the one loaded model's.
        request.model.clear();
        assert!(serves(&request, "qwen38-27b", &names, true));
        assert!(!serves(&request, "qwen38-27b", &names, false));
    }

    #[test]
    fn rate_handles_a_counter_reset() {
        assert_eq!(rate(10.0, Some(20.0), Some(100), 110), 0.0);
        assert_eq!(rate(20.0, Some(10.0), Some(100), 110), 1.0);
    }

    #[test]
    fn parses_pcie_from_dmon() {
        let text = "# gpu  rxpci  txpci \n# Idx   MB/s   MB/s \n    0   1200     40 \n    1      -      3 \n";
        assert_eq!(parse_dmon_pcie(text), vec![(0, 1_200_000_000, 40_000_000)]);
        assert!(parse_dmon_pcie("no header\n0 1 2\n").is_empty());
    }

    #[test]
    fn disk_traffic_counts_whole_disks_only() {
        let text = "\
   8       0 sda 73 0 100 18 0 0 50 0 0 12 18
   8       1 sda1 37 0 90 163 0 0 40 0 0 117 163
 259       0 nvme0n1 225 0 200 109 0 0 10 0 0 32 109
 252       0 zram0 1 0 999 0 0 0 999 0 0 0 0";
        let disks = parse_diskstats(text, |name| matches!(name, "sda" | "nvme0n1"));
        assert_eq!(disks, (300, 60));
        assert_eq!(disk_rate((0, 0), (300, 60), 2.0), Some((76_800, 15_360)));
        assert_eq!(disk_rate((300, 60), (100, 60), 1.0), None);
    }
}
