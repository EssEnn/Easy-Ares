//! Tuning jobs (`docs/auto-tune.md` section 12, Phase 3): load candidate
//! settings of one configuration on a real Ares, measure what each takes and
//! how fast it runs, and put Ares back as it was.
//!
//! A job stops the supervised Ares, answers public requests with 503 while
//! it runs, and starts its own Ares per candidate on a free port with a
//! one-model preset in `<state>/tuning/<job>/`. The applied preset is never
//! touched, so putting Ares back is starting it again. Jobs are kept in
//! `<state>/tuning/<job>.json`; a job that Easy-Ares did not see finish
//! (it was stopped or crashed) is marked `interrupted` at the next start.
//!
//! The candidates come from the caller. Searching for them and ranking the
//! results is Phase 4.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::ares::AresClient;
use crate::memory::{LoadRecorder, MeasuredLoad};
use crate::state::AppState;
use crate::store::Config;
use crate::util::now_secs;

pub const MAX_CANDIDATES: usize = 16;
pub const DEFAULT_LOAD_TIMEOUT: u64 = 900;
const LOG_TAIL: usize = 40;
/// The fixed benchmark: a short reply, so speed is measured, not stamina.
const BENCH_TOKENS: u32 = 128;
/// The cold question ends the test text; the warm one is the next turn of
/// the same conversation. They differ, so the warm reply is not the cold
/// one again (the drafters would guess all of it), and neither asks to copy
/// from the text, so the writing speed is not a copying speed.
pub(crate) const COLD_QUESTION: &str =
    "\n\nSet the notes aside. Write a short story about a lighthouse keeper.";
pub(crate) const WARM_QUESTION: &str = "Thank you. Now explain how a bicycle gear works.";
/// The share of a candidate's context the benchmark prompt fills by default.
pub const DEFAULT_FILL: f64 = 0.25;
/// The smallest share of its target a test prompt may come out at.
const PROMPT_LOW_SHARE: f64 = 0.97;

#[derive(Debug, Clone, Deserialize)]
pub struct JobRequest {
    pub base_config_id: String,
    /// Option overrides per candidate; `null` removes an option. None: the
    /// base configuration as it is.
    #[serde(default)]
    pub candidates: Vec<BTreeMap<String, Value>>,
    #[serde(default = "yes")]
    pub benchmark: bool,
    /// Tuning stops Ares; the caller must say that is fine.
    #[serde(default)]
    pub allow_downtime: bool,
    #[serde(default)]
    pub load_timeout_seconds: Option<u64>,
    /// The share of each candidate's context the benchmark prompt fills.
    #[serde(default)]
    pub fill: Option<f64>,
    /// `cold`, or `cold_warm` (the default): the same prompt again, read from
    /// the prompt cache.
    #[serde(default)]
    pub runs: Option<Runs>,
    /// Let Easy-Ares choose the candidates (Phase 4) instead of `candidates`.
    #[serde(default)]
    pub search: bool,
    /// What the ranking (and a search) optimises; balanced by default.
    #[serde(default)]
    pub objective: Option<crate::search::Objective>,
    /// Most loads of a search (default 8, at most 12).
    #[serde(default)]
    pub max_loads: Option<usize>,
    /// Timed repeats per candidate, medians kept (default 3 for a search,
    /// 1 otherwise; 1 to 5).
    #[serde(default)]
    pub repeats: Option<u32>,
    /// A search stops starting loads after this long (default 1800 s).
    #[serde(default)]
    pub time_budget_seconds: Option<u64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runs {
    Cold,
    #[default]
    ColdWarm,
}

/// One timed reply of the benchmark.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BenchRun {
    /// `cold`: nothing from the prompt cache; `warm`: the same prompt again.
    pub kind: String,
    pub prompt_tokens: Option<u64>,
    /// Prompt tokens the prompt cache gave (`timings.cache_n`).
    pub cached_tokens: Option<u64>,
    /// Cached tokens Ares had to compute again to rebuild the model's running
    /// state from an earlier checkpoint.
    #[serde(default)]
    pub replayed_tokens: Option<u64>,
    /// From the request reaching the engine to the first token.
    pub prompt_seconds: Option<f64>,
    /// Prompt tokens computed per second (cached ones excluded).
    pub prompt_tps: Option<f64>,
    pub decode_tps: Option<f64>,
    pub generated: Option<u64>,
    pub drafts_accepted: Option<f64>,
}

fn yes() -> bool {
    true
}

/// Several requests sent at once, as many as the configuration's
/// `parallel`: what one request's timing cannot show. Only test runs
/// (`testbench`) measure it; tuning leaves `parallel` as the user set it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Concurrent {
    pub requests: u64,
    pub completed: u64,
    pub failed: u64,
    /// The writing speeds of the requests added up: tokens per second the
    /// server delivers to all of them together.
    pub delivered_tps: Option<f64>,
    /// The slowest request's time to its first token.
    pub slowest_first_token: Option<f64>,
    /// From sending the requests to the last reply.
    pub wall_seconds: f64,
    pub generated: u64,
    #[serde(default)]
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Candidate {
    pub n: usize,
    pub options: BTreeMap<String, Value>,
    /// pending, starting, loading, benchmarking, done, failed, skipped
    pub status: String,
    pub load_seconds: Option<f64>,
    /// What Ares logged about its plan and memory while loading.
    pub measured: Option<MeasuredLoad>,
    pub decode_tps: Option<f64>,
    pub prompt_tps: Option<f64>,
    pub drafts_accepted: Option<f64>,
    /// Ares ran it without the drafter it asked for, which had no room
    /// beside the context. Ares reports no error then.
    #[serde(default)]
    pub drafter_dropped: bool,
    /// The timed replies: cold, then warm when asked for.
    #[serde(default)]
    pub runs: Vec<BenchRun>,
    /// The median of each kind over the repeats.
    #[serde(default)]
    pub median: Vec<BenchRun>,
    /// Why a search tried it.
    #[serde(default)]
    pub purpose: String,
    pub error: Option<String>,
    pub log_tail: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    /// running, done, failed, cancelled, interrupted
    pub status: String,
    /// What the job is doing now, in words.
    pub stage: String,
    pub base_config_id: String,
    pub build: Option<String>,
    pub benchmark: bool,
    /// The share of the context the benchmark prompt fills.
    #[serde(default)]
    pub fill: f64,
    #[serde(default)]
    pub runs: Runs,
    #[serde(default)]
    pub search: bool,
    #[serde(default, deserialize_with = "crate::search::stored_objective")]
    pub objective: crate::search::Objective,
    #[serde(default = "one")]
    pub repeats: u32,
    /// The base configuration as it was when the job started; a tuned
    /// configuration is made from it.
    #[serde(default)]
    pub base: Option<Config>,
    /// The machine, for the measured profile.
    #[serde(default)]
    pub hardware: String,
    /// The candidates that loaded, best first for the objective.
    #[serde(default)]
    pub ranking: Vec<crate::search::Rank>,
    #[serde(default)]
    pub winner: Option<usize>,
    /// Why the winner won.
    #[serde(default)]
    pub verdict: String,
    /// Configurations made from this job's candidates.
    #[serde(default)]
    pub created: Vec<String>,
    pub created_at: u64,
    pub ended_at: Option<u64>,
    pub ares_was_running: bool,
    pub candidates: Vec<Candidate>,
    /// How Ares was put back.
    pub restore: Option<String>,
    /// What the user could choose that the job does not, such as fewer K/V
    /// bits for a context that did not fit.
    #[serde(default)]
    pub suggestions: Vec<String>,
    pub error: Option<String>,
}

impl Job {
    fn finished(&self) -> bool {
        !matches!(self.status.as_str(), "running")
    }
}

pub struct Tuning {
    dir: PathBuf,
    /// Set while a job or a test run has Ares; shared with the supervisor,
    /// which then starts no Ares of its own.
    maintenance: std::sync::Arc<AtomicBool>,
    jobs: Mutex<BTreeMap<String, Job>>,
    cancel: Mutex<Option<(String, watch::Sender<bool>)>>,
    /// Where the heat safeguard reads GPU temperatures; replaceable in tests.
    temperatures: Mutex<TemperatureReader>,
}

/// GPU names and temperatures in °C.
pub type TemperatureReader = std::sync::Arc<dyn Fn() -> Vec<(String, f64)> + Send + Sync>;

fn read_gpu_temperatures() -> Vec<(String, f64)> {
    crate::stats::sample_gpus()
        .0
        .into_iter()
        .filter_map(|g| Some((format!("GPU {} ({})", g.index, g.name), g.temperature?)))
        .collect()
}

impl Tuning {
    pub fn open(state_dir: &Path) -> Self {
        let dir = state_dir.join("tuning");
        remove_left_keys(&dir);
        let mut jobs = BTreeMap::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Some(mut job) = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Job>(&t).ok())
                else {
                    continue;
                };
                if !job.finished() {
                    job.status = "interrupted".into();
                    job.stage = "Easy-Ares stopped while this job ran".into();
                    job.ended_at.get_or_insert(now_secs());
                    let _ = save_job(&dir, &job);
                }
                jobs.insert(job.id.clone(), job);
            }
        }
        Self {
            dir,
            maintenance: std::sync::Arc::new(AtomicBool::new(false)),
            jobs: Mutex::new(jobs),
            cancel: Mutex::new(None),
            temperatures: Mutex::new(std::sync::Arc::new(read_gpu_temperatures)),
        }
    }

    /// True while a job has Ares; the gateway answers 503 and the admin
    /// routes that start or restart Ares refuse.
    pub fn busy(&self) -> bool {
        self.maintenance.load(Ordering::SeqCst)
    }

    /// The flag `claim` sets, for the supervisor.
    pub fn claim_flag(&self) -> std::sync::Arc<AtomicBool> {
        self.maintenance.clone()
    }

    /// Takes Ares for a tuning job or a test run; false when one has it.
    pub(crate) fn claim(&self) -> bool {
        self.maintenance
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Gives Ares back after `claim`.
    pub(crate) fn release(&self) {
        self.maintenance.store(false, Ordering::SeqCst);
    }

    pub fn running(&self) -> Option<Job> {
        let id = self
            .cancel
            .lock()
            .unwrap()
            .as_ref()
            .map(|(id, _)| id.clone())?;
        self.job(&id)
    }

    pub fn job(&self, id: &str) -> Option<Job> {
        self.jobs.lock().unwrap().get(id).cloned()
    }

    /// Jobs, newest first.
    pub fn jobs(&self) -> Vec<Job> {
        let mut list: Vec<Job> = self.jobs.lock().unwrap().values().cloned().collect();
        list.sort_by_key(|j| std::cmp::Reverse((j.created_at, j.id.clone())));
        list
    }

    /// Replaces where GPU temperatures come from (tests).
    pub fn set_temperature_reader(&self, reader: TemperatureReader) {
        *self.temperatures.lock().unwrap() = reader;
    }

    pub fn cancel(&self, id: &str) -> bool {
        match self.cancel.lock().unwrap().as_ref() {
            Some((running, tx)) if running == id => tx.send(true).is_ok(),
            _ => false,
        }
    }

    fn put(&self, state: &AppState, job: &Job) {
        self.jobs
            .lock()
            .unwrap()
            .insert(job.id.clone(), job.clone());
        if let Err(error) = save_job(&self.dir, job) {
            tracing::warn!("saving tuning job {}: {error:#}", job.id);
        }
        state
            .events
            .send("tuning", serde_json::to_value(job).unwrap_or_default());
    }
}

fn save_job(dir: &Path, job: &Job) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    crate::util::atomic_write(
        &dir.join(format!("{}.json", job.id)),
        serde_json::to_string_pretty(job)?.as_bytes(),
    )?;
    Ok(())
}

/// The base configuration with a candidate's overrides.
fn candidate_config(base: &Config, overrides: &BTreeMap<String, Value>) -> Config {
    let mut config = base.clone();
    for (key, value) in overrides {
        if value.is_null() {
            config.options.remove(key);
        } else {
            config.options.insert(key.clone(), value.clone());
        }
    }
    config.load_on_startup = true;
    config
}

/// Checks a request and starts the job; everything that can be refused is
/// refused here, before Ares is stopped.
pub async fn start(state: &AppState, request: JobRequest) -> Result<String> {
    if !request.allow_downtime {
        anyhow::bail!("tuning stops Ares while it runs; send allow_downtime: true to confirm");
    }
    if let Some(fill) = request.fill
        && !(0.01..=0.9).contains(&fill)
    {
        anyhow::bail!("fill is the share of the context the test prompt fills, from 0.01 to 0.9");
    }
    if state.tuning.busy() || state.tuning.running().is_some() {
        anyhow::bail!("a tuning job or test run is already running");
    }
    let data = state.store.snapshot();
    let base = data
        .config(&request.base_config_id)
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("config '{}' does not exist", request.base_config_id))?;
    if request.candidates.len() > MAX_CANDIDATES {
        anyhow::bail!("at most {MAX_CANDIDATES} candidates per job");
    }
    if request.search && !request.candidates.is_empty() {
        anyhow::bail!("a search chooses its own candidates; send either search or candidates");
    }
    if let Some(repeats) = request.repeats
        && !(1..=5).contains(&repeats)
    {
        anyhow::bail!("repeats is how often each candidate is timed, from 1 to 5");
    }
    if let Some(loads) = request.max_loads
        && !(2..=MAX_CANDIDATES).contains(&loads)
    {
        anyhow::bail!("max_loads is how many loads a search may make, from 2 to {MAX_CANDIDATES}");
    }
    let candidates = if request.search {
        Vec::new()
    } else if request.candidates.is_empty() {
        vec![BTreeMap::new()]
    } else {
        request.candidates.clone()
    };
    // Candidates run on the base configuration's build.
    let binary = match base.build_on(state.builds.active_id().as_deref()) {
        Some(id) if state.builds.binary_path(&id).is_file() => {
            state.builds.binary_path(&id).to_string_lossy().into_owned()
        }
        _ => state
            .builds
            .current_binary()
            .ok_or_else(|| anyhow::anyhow!(crate::builds::NO_BUILD))?,
    };
    let build = crate::capabilities::probe(
        &binary,
        &data.ares.working_dir,
        &state.store.paths.state_dir,
    )
    .await
    .ok();
    for (n, overrides) in candidates.iter().enumerate() {
        for key in overrides.keys() {
            // Tuning changes how a model runs, never what it says. The K/V
            // format and the indexer keys' format change the answers too:
            // they are the user's to set.
            if key == "kv" {
                anyhow::bail!(
                    "candidate {}: tuning never changes the K/V format (kv), because it changes how the model answers; set Context precision on the configuration instead",
                    n + 1
                );
            }
            if key == "keys" {
                anyhow::bail!(
                    "candidate {}: tuning never changes the indexer keys' format (keys), because it changes how the model answers; set Indexer key precision on the configuration instead",
                    n + 1
                );
            }
            if !crate::recommend::RUNTIME_KEYS.contains(&key.as_str()) {
                anyhow::bail!(
                    "candidate {}: '{key}' is not a runtime setting tuning may change",
                    n + 1
                );
            }
        }
        let config = candidate_config(&base, overrides);
        config
            .validate(&data, true)
            .with_context(|| format!("candidate {}", n + 1))?;
        if let Some(build) = &build {
            crate::capabilities::check_config(&config, build)
                .with_context(|| format!("candidate {}", n + 1))?;
        }
    }

    let id = format!(
        "tune-{}",
        crate::util::operation_id().trim_start_matches("op-")
    );
    let process = state.supervisor.state();
    let job = Job {
        id: id.clone(),
        status: "running".into(),
        stage: "starting".into(),
        base_config_id: base.id.clone(),
        build: build.as_ref().map(|b| b.identity.label()),
        benchmark: request.benchmark,
        fill: request.fill.unwrap_or(DEFAULT_FILL),
        runs: request.runs.unwrap_or_default(),
        search: request.search,
        objective: request.objective.unwrap_or_default(),
        repeats: request
            .repeats
            .unwrap_or(if request.search { 3 } else { 1 }),
        base: Some(base.clone()),
        hardware: crate::admin::read_hardware(state).await.fingerprint,
        created_at: now_secs(),
        ares_was_running: process.desired || process.pid.is_some(),
        candidates: candidates
            .iter()
            .enumerate()
            .map(|(n, options)| Candidate {
                n: n + 1,
                options: options.clone(),
                status: "pending".into(),
                ..Candidate::default()
            })
            .collect(),
        ..Job::default()
    };
    let (tx, rx) = watch::channel(false);
    if !state.tuning.claim() {
        anyhow::bail!("a tuning job or test run is already running");
    }
    *state.tuning.cancel.lock().unwrap() = Some((id.clone(), tx));
    state.tuning.put(state, &job);

    let state = state.clone();
    let timeout = request
        .load_timeout_seconds
        .unwrap_or(DEFAULT_LOAD_TIMEOUT)
        .clamp(30, 3600);
    let search = request.search.then(|| {
        (
            request.max_loads.unwrap_or(12),
            request.time_budget_seconds.unwrap_or(1800).clamp(120, 7200),
        )
    });
    tokio::spawn(async move {
        run(&state, job, base, candidates, search, rx, timeout).await;
    });
    Ok(id)
}

async fn run(
    state: &AppState,
    mut job: Job,
    base: Config,
    candidates: Vec<BTreeMap<String, Value>>,
    search: Option<(usize, u64)>,
    mut cancel: watch::Receiver<bool>,
    load_timeout: u64,
) {
    job.stage = "stopping Ares".into();
    state.tuning.put(state, &job);
    let mut failure: Option<String> = None;
    if let Err(error) = stop_supervised(state).await {
        failure = Some(error);
    }

    // The heat safeguard: stop the job when a GPU reaches the limit.
    let limits = state.store.snapshot().tuning;
    let too_hot: std::sync::Arc<Mutex<Option<String>>> = std::sync::Arc::default();
    let watching = std::sync::Arc::new(AtomicBool::new(true));
    if limits.heat_guard {
        let too_hot = too_hot.clone();
        let watching = watching.clone();
        let tuning = state.tuning.clone();
        let id = job.id.clone();
        let limit = f64::from(limits.max_gpu_temp);
        let read = state.tuning.temperatures.lock().unwrap().clone();
        tokio::spawn(async move {
            while watching.load(Ordering::SeqCst) {
                let read = read.clone();
                let readings = tokio::task::spawn_blocking(move || read())
                    .await
                    .unwrap_or_default();
                if let Some((gpu, celsius)) = readings.into_iter().find(|(_, t)| *t >= limit) {
                    *too_hot.lock().unwrap() = Some(format!(
                        "stopped by the heat safeguard: {gpu} reached {celsius:.0} °C, the limit in Settings → Tuning is {limit:.0} °C"
                    ));
                    tuning.cancel(&id);
                    break;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }

    // A search plans each next candidate from the results so far.
    let mut planner = match search {
        Some((max_loads, budget)) if failure.is_none() => {
            job.stage = "reading the estimate".into();
            state.tuning.put(state, &job);
            Some(crate::search::Search::new(
                job.objective,
                base.clone(),
                search_start(state, &base).await,
                max_loads,
                Instant::now() + Duration::from_secs(budget),
            ))
        }
        _ => None,
    };
    let planned = candidates.len();
    let (has_mtp, moe) = match &planner {
        Some(planner) => planner.drafts_with(),
        None if failure.is_none() => drafts_with(state, &base).await,
        None => (false, false),
    };
    if failure.is_none() {
        let mut index = 0;
        loop {
            if *cancel.borrow() {
                break;
            }
            if index >= job.candidates.len() {
                let Some(planner) = planner.as_mut() else {
                    break;
                };
                let Some((options, purpose)) = planner.next(&job.candidates) else {
                    break;
                };
                job.candidates.push(Candidate {
                    n: index + 1,
                    options,
                    purpose,
                    status: "pending".into(),
                    ..Candidate::default()
                });
            }
            job.stage = match &planner {
                Some(p) => format!("candidate {} of at most {}", index + 1, p.max_loads),
                None => format!("candidate {} of {}", index + 1, planned),
            };
            job.candidates[index].status = "starting".into();
            state.tuning.put(state, &job);
            let overrides = job.candidates[index].options.clone();
            let config = candidate_config(&base, &overrides);
            let result = probe(state, &mut job, index, &config, &mut cancel, load_timeout).await;
            let candidate = &mut job.candidates[index];
            candidate.drafter_dropped = crate::search::left_drafter_out(
                crate::search::asks_for_drafter(&config.options, has_mtp, moe),
                candidate,
            );
            match result {
                Ok(()) => candidate.status = "done".into(),
                Err(error) if *cancel.borrow() => {
                    candidate.status = "cancelled".into();
                    candidate.error = Some(format!("{error:#}"));
                }
                Err(error) => {
                    candidate.status = "failed".into();
                    candidate.error = Some(format!("{error:#}"));
                }
            }
            state.tuning.put(state, &job);
            index += 1;
        }
    }
    let base_kv = base
        .options
        .get("kv")
        .and_then(Value::as_str)
        .unwrap_or("q8")
        .to_owned();
    for candidate in &job.candidates {
        if let Some(text) = candidate
            .error
            .as_deref()
            .and_then(|e| fewer_bits_suggestion(e, &base_kv))
            && !job.suggestions.contains(&text)
        {
            job.suggestions.push(text);
        }
    }
    // Rank what loaded, and keep what was measured for recommendations.
    if job.benchmark || job.search {
        let (ranking, verdict) = crate::search::rank(&base, &job.candidates, job.objective);
        job.winner = ranking.first().map(|r| r.n);
        job.ranking = ranking;
        job.verdict = verdict;
        if job.winner.is_none()
            && let Some(error) = planner.as_ref().and_then(|p| p.hopeless.as_deref())
        {
            job.verdict = hopeless_verdict(error);
        }
    }
    save_profile(state, &job, &base);
    watching.store(false, Ordering::SeqCst);
    let too_hot = too_hot.lock().unwrap().clone();
    let cancelled = *cancel.borrow();
    if too_hot.is_some() {
        for candidate in &mut job.candidates {
            if candidate.status == "cancelled" {
                candidate.status = "stopped".into();
                candidate.error = too_hot.clone();
            }
        }
    }
    for candidate in &mut job.candidates {
        if candidate.status == "pending" {
            candidate.status = "skipped".into();
        }
    }

    // Put Ares back as it was: the applied preset was never touched.
    job.stage = "putting Ares back".into();
    state.tuning.put(state, &job);
    state.tuning.maintenance.store(false, Ordering::SeqCst);
    job.restore = Some(if job.ares_was_running {
        match state.supervisor.start().await {
            Ok(()) => "Ares runs the applied configurations again".into(),
            Err(error) => {
                let message = format!("Ares did not start again: {error:#}");
                failure.get_or_insert(message.clone());
                message
            }
        }
    } else {
        "Ares was stopped before the job and stays stopped".into()
    });
    job.status = if failure.is_some() {
        "failed"
    } else if too_hot.is_some() {
        "stopped"
    } else if cancelled {
        "cancelled"
    } else {
        "done"
    }
    .into();
    job.error = failure.or(too_hot);
    job.stage = match job.status.as_str() {
        "done" => "finished",
        "cancelled" => "cancelled",
        "stopped" => "stopped: the GPU was too hot",
        _ => "failed",
    }
    .into();
    job.ended_at = Some(now_secs());
    *state.tuning.cancel.lock().unwrap() = None;
    // The temporary presets go before the job reads as ended, so whoever
    // sees it ended finds them gone.
    let _ = std::fs::remove_dir_all(state.tuning.dir.join(&job.id));
    state.tuning.put(state, &job);
}

/// Starts Ares with one candidate, waits for the model to load, measures
/// it, and stops Ares again.
async fn probe(
    state: &AppState,
    job: &mut Job,
    index: usize,
    config: &Config,
    cancel: &mut watch::Receiver<bool>,
    load_timeout: u64,
) -> Result<()> {
    let dir = state.tuning.dir.join(&job.id);
    // One prompt cache per candidate: every candidate reads the same test
    // texts, and each must start with nothing of them cached.
    let cache = dir.join(format!("cache-{}", index + 1));
    let mut ares = TestAres::start(state, config, &dir, &cache).await?;
    job.candidates[index].status = "loading".into();
    state.tuning.put(state, job);

    let outcome = ares.wait_loaded(state, cancel, load_timeout).await;
    if let Ok(seconds) = &outcome {
        job.candidates[index].load_seconds = Some(*seconds);
    }
    ares.copy_log(&mut job.candidates[index]);
    state.tuning.put(state, job);
    let outcome = match outcome {
        Ok(_) if job.benchmark && !*cancel.borrow() => {
            job.candidates[index].status = "benchmarking".into();
            state.tuning.put(state, job);
            let plan = BenchPlan {
                context: config_number(config, "context"),
                parallel: config_number(config, "parallel").unwrap_or(1).max(1),
                fill: job.fill,
                prompt_tokens: None,
                reply_tokens: BENCH_TOKENS,
                sampling: greedy(),
                runs: job.runs,
                repeats: job.repeats,
                // The same texts for every candidate, so they compare fairly.
                tag: job.id.clone(),
                warm_up: true,
            };
            benchmark(&ares.client, &config.id, &plan, &mut job.candidates[index]).await
        }
        Ok(_) => Ok(()),
        Err(error) => Err(error),
    };
    ares.stop(state).await;
    ares.copy_log(&mut job.candidates[index]);
    outcome
}

/// An Ares of its own for one configuration, on a free port with a
/// one-model preset in `dir`: what tuning jobs and test runs load models
/// on. The applied preset and the supervised Ares are not touched.
pub(crate) struct TestAres {
    child: tokio::process::Child,
    pid: u32,
    exited: Option<String>,
    lines: tokio::sync::mpsc::UnboundedReceiver<String>,
    recorder: LoadRecorder,
    grace: u64,
    id: String,
    pub client: AresClient,
    /// What Ares logged about its plan and memory while loading.
    pub measured: Option<MeasuredLoad>,
    pub log_tail: Vec<String>,
    /// The preset and the Ares command line it was started with.
    pub preset: String,
    pub args: Vec<String>,
    pub build: std::sync::Arc<crate::capabilities::Build>,
    started: Instant,
    /// Where the preset is, and the key file beside it.
    preset_path: PathBuf,
}

/// Removes the key files left in the job or run folders under `dir`, by a
/// test Ares that did not stop cleanly or an earlier Easy-Ares that kept
/// them. Called while Easy-Ares opens, when no test Ares runs.
pub(crate) fn remove_left_keys(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|kind| kind.is_dir())
            && let Err(error) = crate::preset::remove_api_key_file(&entry.path().join("preset.ini"))
        {
            tracing::warn!("{error:#}");
        }
    }
}

/// A test Ares dropped without `stop` (a job ended early) leaves no keys.
impl Drop for TestAres {
    fn drop(&mut self) {
        let _ = crate::preset::remove_api_key_file(&self.preset_path);
    }
}

impl TestAres {
    /// Writes the preset and starts Ares on the configuration's build; test
    /// prompts go to `cache`, a prompt cache of the caller's, not the user's.
    pub async fn start(
        state: &AppState,
        config: &Config,
        dir: &Path,
        cache: &Path,
    ) -> Result<Self> {
        let mut data = state.store.snapshot();
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|l| l.local_addr())
            .context("finding a free port for the test Ares")?
            .port();
        let address = format!("127.0.0.1:{port}");
        data.ares.internal_listen = address.clone();
        data.ares.log.file = String::new();
        data.ares.log.text = false;
        let mut config = config.clone();
        config.load_on_startup = true;
        config
            .options
            .insert("cache".into(), json!(cache.to_string_lossy()));
        data.configs = vec![config.clone()];
        data.active = Some(config.id.clone());
        std::fs::create_dir_all(dir)?;
        let preset_path = dir.join("preset.ini");
        let preset = crate::preset::write_preset(&preset_path, &data)?;
        let args =
            crate::preset::build_args(&data, &preset_path, crate::preset::active_vram(&data))?;
        // A configuration runs on its own build.
        let wanted = config.build_on(state.builds.active_id().as_deref());
        let (binary, _) = state.builds.run_binary(wanted.as_deref()).await?;
        let build = crate::capabilities::probe(
            &binary.to_string_lossy(),
            &data.ares.working_dir,
            &state.store.paths.state_dir,
        )
        .await?;
        crate::capabilities::check_args(&args, &build)?;

        // The keys stay on disk only while this Ares runs: the folder is
        // kept with the run, and a key changed since must not be left in it.
        crate::preset::write_api_key_file(&data, &preset_path)?;
        let started = Instant::now();
        let spawned = crate::supervisor::ares_command(&binary, &args, &data)
            .spawn()
            .context("starting the test Ares")
            .and_then(|child| {
                let pid = child.id().context("the test Ares has no pid")?;
                Ok((child, pid))
            });
        let (mut child, pid) = match spawned {
            Ok(spawned) => spawned,
            Err(error) => {
                let _ = crate::preset::remove_api_key_file(&preset_path);
                return Err(error);
            }
        };
        let (line_tx, lines) = tokio::sync::mpsc::unbounded_channel::<String>();
        let requests = std::sync::Arc::new(crate::requests::Requests::default());
        for stream in [
            child
                .stdout
                .take()
                .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
            child
                .stderr
                .take()
                .map(|s| Box::new(s) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let tx = line_tx.clone();
            let requests = requests.clone();
            tokio::spawn(async move {
                // Read to the end even when nobody waits for the lines any
                // more: a pipe left unread would make the test Ares hang.
                crate::supervisor::each_line(stream, |line| {
                    requests.observe(&line, crate::util::now_secs());
                    let _ = tx.send(line);
                })
                .await;
            });
        }
        let client = AresClient::from_settings(&data)
            .at(&address)
            .with_requests(requests.clone());
        let purpose = if state.tests.running().is_some() {
            "test run"
        } else {
            "tuning job"
        };
        state.stats.set_side(crate::stats::SideAres {
            client: client.clone(),
            pid,
            purpose: purpose.into(),
            requests,
        });
        Ok(Self {
            child,
            pid,
            exited: None,
            lines,
            recorder: LoadRecorder::default(),
            grace: data.ares.graceful_stop_seconds,
            id: config.id.clone(),
            client,
            measured: None,
            log_tail: Vec::new(),
            preset,
            args,
            build,
            started,
            preset_path,
        })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// Reads what Ares printed so far.
    pub fn drain(&mut self, state: &AppState) {
        while let Ok(line) = self.lines.try_recv() {
            if let Some(load) = self.recorder.observe(&line) {
                state.memory.record(load.clone());
                self.measured = Some(load);
            }
            self.log_tail.push(line);
            let excess = self.log_tail.len().saturating_sub(LOG_TAIL);
            self.log_tail.drain(..excess);
        }
    }

    /// Waits for the model to load; the seconds from the start of Ares.
    pub async fn wait_loaded(
        &mut self,
        state: &AppState,
        cancel: &mut watch::Receiver<bool>,
        load_timeout: u64,
    ) -> Result<f64> {
        let deadline = self.started + Duration::from_secs(load_timeout);
        loop {
            self.drain(state);
            if *cancel.borrow() {
                anyhow::bail!("cancelled");
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                self.exited = Some(format!("Ares exited with {status}"));
                anyhow::bail!("Ares exited with {status} before the model loaded");
            }
            if Instant::now() >= deadline {
                anyhow::bail!("the model did not load within {load_timeout} s");
            }
            match model_status(&self.client, &self.id).await {
                Some((status, _)) if status == "loaded" => break,
                Some((status, reason)) if status == "failed" => {
                    anyhow::bail!(
                        "the model failed to load{}",
                        reason.map(|r| format!(": {r}")).unwrap_or_default()
                    );
                }
                Some((status, _)) if status == "unloaded" => {
                    let _ = self.client.load(&self.id).await;
                }
                _ => {}
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(500)) => {}
                _ = cancel.changed() => {}
            }
        }
        let seconds = self.started.elapsed().as_secs_f64();
        // The plan lines come just before Ares reports the model loaded.
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.drain(state);
        Ok(seconds)
    }

    fn copy_log(&self, candidate: &mut Candidate) {
        if self.measured.is_some() {
            candidate.measured = self.measured.clone();
        }
        candidate.log_tail = self.log_tail.clone();
    }

    /// Stops Ares and waits until it holds no GPU memory: the next load,
    /// or the supervised Ares started after the last one, must find the
    /// card free.
    pub async fn stop(&mut self, state: &AppState) {
        if self.exited.is_none() {
            stop_child(&mut self.child, self.pid, self.grace).await;
        }
        if let Err(error) = crate::preset::remove_api_key_file(&self.preset_path) {
            tracing::warn!("{error:#}");
        }
        state.stats.clear_side(self.pid);
        let what = format!("the test Ares (pid {})", self.pid);
        if let Err(message) = wait_off_gpu(&[self.pid], &what, GPU_RELEASE_WAIT).await {
            // Still there: make sure it is gone, then give it one more try.
            let _ = crate::supervisor::signal(self.pid, libc::SIGKILL);
            if let Err(message) = wait_off_gpu(&[self.pid], &what, GPU_RELEASE_WAIT).await {
                tracing::warn!("{message}");
                self.log_tail.push(format!("easy-ares: {message}"));
            } else {
                tracing::warn!("{message}; it was killed");
            }
        }
        self.drain(state);
    }
}

async fn model_status(client: &AresClient, id: &str) -> Option<(String, Option<String>)> {
    let models = client.models().await.ok()?;
    let model = models
        .get("data")?
        .as_array()?
        .iter()
        .find(|m| m.get("id").and_then(Value::as_str) == Some(id))?;
    let status = model.get("status")?;
    Some((
        status.get("value")?.as_str()?.to_owned(),
        status
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned),
    ))
}

/// What the benchmark of one candidate is asked to do.
pub(crate) struct BenchPlan {
    pub context: Option<u64>,
    pub parallel: u64,
    pub fill: f64,
    /// Prompt tokens to aim for instead of `fill` of the context.
    pub prompt_tokens: Option<u64>,
    /// Tokens each timed reply writes.
    pub reply_tokens: u32,
    /// Sampling fields sent with each timed request (`{}`: the
    /// configuration's own).
    pub sampling: Value,
    pub runs: Runs,
    pub repeats: u32,
    /// Unique per candidate, so a cold prompt never starts from the cache.
    pub tag: String,
    /// A short untimed reply first, so one-time setup is not timed.
    pub warm_up: bool,
}

/// Tuning's sampling: greedy, so the replies are the same every time.
pub(crate) fn greedy() -> Value {
    json!({ "temperature": 0 })
}

pub(crate) fn config_number(config: &Config, key: &str) -> Option<u64> {
    let value = config.options.get(key)?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

/// How many prompt tokens the benchmark aims for: `fill` of the context,
/// within what one request may hold (the context is shared by the parallel
/// requests) and leaving room for the reply.
fn prompt_target(context: u64, parallel: u64, fill: f64) -> u64 {
    let per_request = context / parallel.max(1);
    let room = per_request.saturating_sub(u64::from(BENCH_TOKENS) + 512);
    ((context as f64 * fill) as u64).min(room).max(64)
}

/// Text that reads like prose but does not repeat, so neither the prompt
/// cache nor the drafters get it for free. The same `seed` and `words` give
/// the same text.
fn filler_text(seed: u64, words: usize) -> String {
    const WORDS: &[&str] = &[
        "river",
        "engine",
        "quiet",
        "harbor",
        "signal",
        "garden",
        "copper",
        "winter",
        "market",
        "lantern",
        "bridge",
        "orbit",
        "meadow",
        "circuit",
        "valley",
        "thunder",
        "canvas",
        "pilot",
        "marble",
        "forest",
        "beacon",
        "anchor",
        "silver",
        "planet",
        "harvest",
        "crystal",
        "ladder",
        "compass",
        "village",
        "glacier",
        "festival",
        "library",
        "window",
        "mountain",
        "rocket",
        "shadow",
        "ocean",
        "theory",
        "kitchen",
        "journey",
        "machine",
        "season",
        "railway",
        "island",
        "pattern",
        "measure",
        "station",
        "letter",
        "canyon",
        "weather",
        "gentle",
        "bright",
        "narrow",
        "ancient",
        "rapid",
        "hollow",
        "golden",
        "distant",
        "steady",
        "careful",
        "sudden",
        "patient",
        "humble",
        "curious",
        "silent",
        "eager",
        "brave",
        "carries",
        "follows",
        "gathers",
        "measures",
        "repairs",
        "watches",
        "explains",
        "builds",
        "crosses",
        "shelters",
        "records",
        "balances",
        "travels",
        "borrows",
        "remembers",
        "the",
        "a",
        "of",
        "near",
        "beyond",
        "under",
        "with",
        "through",
        "after",
        "before",
        "and",
    ];
    let mut state = seed | 1;
    let mut next = || {
        // xorshift64: deterministic and cheap.
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    let mut out = String::with_capacity(words * 8);
    let mut sentence = 0;
    for i in 0..words {
        let word = WORDS[(next() % WORDS.len() as u64) as usize];
        if sentence == 0 {
            let mut chars = word.chars();
            if let Some(first) = chars.next() {
                out.extend(first.to_uppercase());
                out.push_str(chars.as_str());
            }
        } else {
            out.push_str(word);
        }
        sentence += 1;
        if sentence >= 8 + (next() % 10) as usize || i + 1 == words {
            out.push_str(if next() % 5 == 0 { ".\n" } else { ". " });
            sentence = 0;
        } else {
            out.push(' ');
        }
    }
    out
}

fn tag_seed(tag: &str) -> u64 {
    tag.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// A prompt of 97 to 100 % of `target` tokens for `model`, counted by Ares
/// itself with its chat template. Never more than `target`: a size near the
/// whole context must still fit.
pub(crate) async fn build_prompt(
    client: &AresClient,
    model: &str,
    tag: &str,
    target: u64,
) -> Result<(String, u64)> {
    // Counted with the cold question, which is about as long as the warm one.
    let ask = |text: String| format!("{text}{COLD_QUESTION}");
    let head = format!("Test {tag}. Notes for later:\n\n");
    let seed = tag_seed(tag);
    let base = client
        .count_prompt_tokens(model, &ask(head.clone()))
        .await?;
    let sample = 2000usize;
    let per_word = (client
        .count_prompt_tokens(model, &ask(format!("{head}{}", filler_text(seed, sample))))
        .await?
        .saturating_sub(base) as f64
        / sample as f64)
        .max(0.1);
    let mut words = ((target.saturating_sub(base)) as f64 / per_word) as usize;
    let mut text = String::new();
    let mut tokens = 0;
    for _ in 0..6 {
        text = format!("{head}{}", filler_text(seed, words.max(1)));
        tokens = client
            .count_prompt_tokens(model, &ask(text.clone()))
            .await?;
        let off = tokens as f64 / target as f64;
        if (PROMPT_LOW_SHARE..=1.0).contains(&off) {
            break;
        }
        // Aim a little under the target, so the next count lands inside.
        words = ((words as f64) / off * 0.99) as usize;
    }
    if tokens > target {
        anyhow::bail!(
            "the test prompt came out at {tokens} tokens, over the {target} asked for (the context must hold it)"
        );
    }
    Ok((text, tokens))
}

pub(crate) fn bench_run(kind: &str, reply: &Value) -> BenchRun {
    let timings = reply.get("timings").cloned().unwrap_or(json!({}));
    let number = |key: &str| timings.get(key).and_then(Value::as_f64);
    let drafts = match (number("draft_n"), number("draft_n_accepted")) {
        (Some(proposed), Some(accepted)) if proposed > 0.0 => Some(accepted / proposed),
        _ => None,
    };
    let cached = number("cache_n").map(|n| n as u64);
    let total = reply
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_u64);
    // Ares counts replayed rows in prompt_n: computed = new + replayed.
    let replayed = match (number("prompt_n"), total, cached) {
        (Some(computed), Some(total), Some(cached)) => {
            Some((computed as u64).saturating_sub(total.saturating_sub(cached)))
        }
        _ => None,
    };
    BenchRun {
        kind: kind.into(),
        prompt_tokens: reply
            .pointer("/usage/prompt_tokens")
            .and_then(Value::as_u64)
            .or_else(|| number("prompt_n").map(|n| n as u64 + cached.unwrap_or(0))),
        cached_tokens: cached,
        replayed_tokens: replayed,
        prompt_seconds: number("prompt_ms").map(|ms| ms / 1000.0),
        prompt_tps: number("prompt_per_second"),
        decode_tps: number("predicted_per_second"),
        generated: number("predicted_n").map(|n| n as u64),
        drafts_accepted: drafts,
    }
}

/// A short warm-up reply (one-time setup is not timed), then a reply to a
/// prompt that fills `plan.fill` of the context, read from nothing in the
/// prompt cache (cold), then, when asked, the same prompt again (warm).
pub(crate) async fn benchmark(
    client: &AresClient,
    id: &str,
    plan: &BenchPlan,
    candidate: &mut Candidate,
) -> Result<()> {
    if plan.warm_up {
        client
            .benchmark(id, &user_turn("Say hello."), 16, false, &plan.sampling)
            .await
            .context("warm-up reply")?;
    }
    let context = plan
        .context
        .or_else(|| candidate.measured.as_ref().and_then(|m| m.context))
        .unwrap_or(8192);
    let target = plan
        .prompt_tokens
        .unwrap_or_else(|| prompt_target(context, plan.parallel, plan.fill));
    let warm = plan.runs == Runs::ColdWarm;
    for repeat in 1..=plan.repeats.max(1) {
        // A text of its own per repeat, so every cold run reads all of it.
        let tag = if plan.repeats > 1 {
            format!("{}-{repeat}", plan.tag)
        } else {
            plan.tag.clone()
        };
        // The same text before both questions: the warm run reads it from
        // the prompt cache and only its question is new.
        let (text, _) = build_prompt(client, id, &tag, target)
            .await
            .context("building the test prompt")?;
        let prompt = format!("{text}{COLD_QUESTION}");
        let cold_reply = client
            .benchmark(
                id,
                &user_turn(&prompt),
                plan.reply_tokens,
                warm,
                &plan.sampling,
            )
            .await
            .context("cold reply")?;
        candidate.runs.push(bench_run("cold", &cold_reply));
        if warm {
            let reply = client
                .benchmark(
                    id,
                    &next_turn(&prompt, &cold_reply, WARM_QUESTION),
                    plan.reply_tokens,
                    true,
                    &plan.sampling,
                )
                .await
                .context("warm reply")?;
            candidate.runs.push(bench_run("warm", &reply));
        }
    }
    candidate.median = ["cold", "warm"]
        .into_iter()
        .filter_map(|kind| crate::search::median_run(kind, &candidate.runs))
        .collect();
    if let Some(cold) = candidate.median.first() {
        candidate.decode_tps = cold.decode_tps;
        candidate.prompt_tps = cold.prompt_tps;
        candidate.drafts_accepted = cold.drafts_accepted;
    }
    Ok(())
}

/// `plan.parallel` cold requests at once, each with a text of its own of
/// `target` tokens: their writing speeds added up and the slowest first
/// token. A request that fails is counted, not fatal.
pub(crate) async fn concurrent(
    client: &AresClient,
    id: &str,
    plan: &BenchPlan,
    target: u64,
) -> Result<Concurrent> {
    let mut prompts = Vec::new();
    for n in 1..=plan.parallel {
        let (text, _) =
            build_prompt(client, id, &format!("{}-at-once-{n}", plan.tag), target).await?;
        prompts.push(user_turn(&format!("{text}{COLD_QUESTION}")));
    }
    let started = std::time::Instant::now();
    let replies =
        futures_util::future::join_all(prompts.iter().map(|messages| {
            client.benchmark(id, messages, plan.reply_tokens, false, &plan.sampling)
        }))
        .await;
    let wall_seconds = started.elapsed().as_secs_f64();
    let mut result = Concurrent {
        requests: plan.parallel,
        wall_seconds,
        ..Concurrent::default()
    };
    let mut delivered = 0.0;
    for reply in replies {
        match reply {
            Ok(reply) => {
                let run = bench_run("concurrent", &reply);
                result.completed += 1;
                result.generated += run.generated.unwrap_or(0);
                delivered += run.decode_tps.unwrap_or(0.0);
                result.slowest_first_token = match (result.slowest_first_token, run.prompt_seconds)
                {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
            }
            Err(error) => {
                result.failed += 1;
                result.errors.push(format!("{error:#}"));
            }
        }
    }
    result.delivered_tps = (result.completed > 0).then_some(delivered);
    Ok(result)
}

async fn stop_child(child: &mut tokio::process::Child, pid: u32, grace: u64) {
    let _ = crate::supervisor::signal(pid, libc::SIGTERM);
    let waited = tokio::time::timeout(Duration::from_secs(grace.max(2)), child.wait()).await;
    if waited.is_err() {
        let _ = crate::supervisor::signal(pid, libc::SIGKILL);
        let _ = tokio::time::timeout(Duration::from_secs(10), child.wait()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compute_apps_are_read_by_pid() {
        let apps = parse_compute_apps("3219, 163\n669361, 14120\n20625, [N/A]\nnoise\n");
        assert_eq!(
            apps,
            vec![
                (3219, 163 * 1024 * 1024),
                (669361, 14120 * 1024 * 1024),
                (20625, 1)
            ]
        );
    }

    /// A stopped Ares that keeps its memory a while: the wait ends once it
    /// is gone, ignores other processes, and gives up with who holds what.
    #[tokio::test]
    async fn the_wait_for_the_gpu_follows_the_pid() {
        let reads = std::sync::atomic::AtomicU32::new(0);
        let read = || {
            let n = reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async move {
                let mut apps = vec![(3219, 163 << 20)];
                if n < 3 {
                    apps.push((42, 14000 << 20));
                }
                Some(apps)
            }
        };
        let poll = Duration::from_millis(1);
        let wait = wait_until_off_gpu(&[42], "Ares", Duration::from_secs(5), poll, read).await;
        assert_eq!(wait, Ok(()));
        assert_eq!(reads.load(std::sync::atomic::Ordering::SeqCst), 4);

        let stuck = || async { Some(vec![(42, 14000 << 20), (3219, 163 << 20)]) };
        let wait = wait_until_off_gpu(&[42], "Ares (pid 42)", Duration::ZERO, poll, stuck).await;
        assert_eq!(
            wait,
            Err("Ares (pid 42) still holds 14000 MiB of GPU memory after 0 s".into())
        );

        // No nvidia-smi: nothing to wait for.
        let none = || async { None };
        assert_eq!(
            wait_until_off_gpu(&[42], "Ares", Duration::ZERO, poll, none).await,
            Ok(())
        );
    }

    #[test]
    fn a_candidate_overrides_and_removes_options_of_the_base() {
        let mut base = Config {
            id: "chat".into(),
            ..Config::default()
        };
        base.options.insert("context".into(), json!(32768));
        base.options.insert("kv".into(), json!("q8"));
        base.options.insert("temperature".into(), json!(0.7));
        let overrides: BTreeMap<String, Value> = [
            ("context".to_string(), json!(65536)),
            ("kv".to_string(), Value::Null),
        ]
        .into_iter()
        .collect();
        let config = candidate_config(&base, &overrides);
        assert_eq!(config.options["context"], 65536);
        assert!(!config.options.contains_key("kv"));
        assert_eq!(
            config.options["temperature"], 0.7,
            "sampling stays as it was"
        );
        assert!(config.load_on_startup);
    }

    #[test]
    fn unfinished_jobs_are_interrupted_at_the_next_start() {
        let dir = tempfile::tempdir().unwrap();
        let job = Job {
            id: "tune-1".into(),
            status: "running".into(),
            created_at: 1,
            ..Job::default()
        };
        save_job(&dir.path().join("tuning"), &job).unwrap();
        let tuning = Tuning::open(dir.path());
        let job = tuning.job("tune-1").unwrap();
        assert_eq!(job.status, "interrupted");
        assert!(job.ended_at.is_some());
        assert!(!tuning.busy());
    }
}

#[cfg(test)]
mod bench_tests {
    use super::*;

    #[test]
    fn the_prompt_target_fills_the_context_within_one_request() {
        assert_eq!(prompt_target(90112, 1, 0.25), 22528);
        // Two parallel requests share the context: one may hold half.
        assert_eq!(prompt_target(8192, 2, 0.9), 4096 - 128 - 512);
        assert_eq!(prompt_target(1000, 1, 0.01), 64);
    }

    #[test]
    fn filler_text_is_fixed_by_its_seed_and_does_not_repeat() {
        let a = filler_text(7, 500);
        assert_eq!(a, filler_text(7, 500));
        assert_ne!(a, filler_text(8, 500));
        assert_eq!(a.split_whitespace().count(), 500);
        let lines: Vec<&str> = a.split(". ").collect();
        let unique: std::collections::BTreeSet<&str> = lines.iter().copied().collect();
        assert!(unique.len() * 10 >= lines.len() * 9, "sentences repeat");
    }

    #[test]
    fn only_a_lack_of_room_is_blamed_on_the_card() {
        let room = "the model takes 15.20 GiB and a plan may take 13.98 GiB";
        assert!(hopeless_verdict(room).contains("needs more VRAM"));
        // Seen with Qwen4-35B-A3B and its MTP drafter on Ares e67c0cd.
        let other = "the model could not be loaded onto the devices: measuring the price of a step: device 0: NVIDIA GeForce RTX 4080 (CUDA 0): no outcome for the window of slot 0";
        let verdict = hopeless_verdict(other);
        assert!(!verdict.contains("VRAM"), "{verdict}");
        assert!(verdict.contains("no outcome for the window of slot 0"));
    }
}

/// The verdict when nothing loaded and no context could help. Only an error
/// about room means the card is too small; any other is Ares' own refusal
/// or failure, quoted.
fn hopeless_verdict(error: &str) -> String {
    let about_room = (error.contains("the model takes ") && error.contains("a plan may take "))
        || (error.contains("MiB of weights") && error.contains("MiB to give"));
    if about_room {
        "Nothing loads, and a shorter context would not help: the model itself needs more VRAM than this card gives. A smaller quantization or a larger card is needed.".into()
    } else {
        format!(
            "Nothing loads, and a shorter context would not help: Ares failed for another reason than room. Its error: {error}"
        )
    }
}

/// When Ares says a context does not fit and how much does ("the devices
/// hold about N tokens"), what fewer K/V bits would hold instead. Only a
/// suggestion: the K/V format changes how the model answers.
pub fn fewer_bits_suggestion(error: &str, kv: &str) -> Option<String> {
    let (_, rest) = error.split_once("hold about ")?;
    let held: u64 = rest
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()?;
    let now = crate::memory::kv_element_bytes(kv);
    let options: Vec<String> = ["q6", "q4"]
        .into_iter()
        .filter(|f| crate::memory::kv_element_bytes(f) < now)
        .map(|f| {
            let n = (held as f64 * now / crate::memory::kv_element_bytes(f)) as u64 / 1024 * 1024;
            format!("{f} about {} tokens", crate::recommend::tokens(n))
        })
        .collect();
    (!options.is_empty()).then(|| {
        format!(
            "Ares holds about {} tokens of context in {kv} here. With K and V in fewer bits: {} (roughly).",
            crate::recommend::tokens(held),
            options.join(", ")
        )
    })
}

#[cfg(test)]
mod suggestion_tests {
    #[test]
    fn a_context_that_does_not_fit_suggests_fewer_bits_from_ares_own_figure() {
        let error = "the model failed to load: --context 262144: the devices hold about 96128 tokens of context for 1 sequence with this plan";
        let text = super::fewer_bits_suggestion(error, "q8").unwrap();
        assert!(text.contains("about 96,128 tokens"), "{text}");
        assert!(
            text.contains("q6 about 121,856") && text.contains("q4 about 171,008"),
            "{text}"
        );
        assert!(super::fewer_bits_suggestion(error, "q4").is_none());
        assert!(super::fewer_bits_suggestion("Ares exited", "q8").is_none());
    }
}

pub(crate) fn user_turn(text: &str) -> Value {
    json!([{ "role": "user", "content": text }])
}

/// The conversation after the cold run: its prompt, the model's reply and a
/// new question. Ares keeps a checkpoint where the cold prompt ended, so this
/// resumes there as a chat's next turn does, instead of replaying from an
/// earlier checkpoint as a prompt changed in the middle of a message would.
pub(crate) fn next_turn(prompt: &str, reply: &Value, question: &str) -> Value {
    let message = reply
        .pointer("/choices/0/message")
        .cloned()
        .unwrap_or(json!({}));
    let text = |key: &str| {
        message
            .get(key)
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned()
    };
    json!([
        { "role": "user", "content": prompt },
        { "role": "assistant", "content": text("content"), "reasoning_content": text("reasoning_content") },
        { "role": "user", "content": question },
    ])
}

fn one() -> u32 {
    1
}

/// What a search starts from: the estimate's longest context for the base
/// settings (Ares is stopped by now, so the GPU reading is the free card),
/// and the model's facts.
async fn search_start(state: &AppState, base: &Config) -> crate::search::Start {
    let estimate = crate::admin::memory_estimate(
        state,
        crate::admin::EstimateRequest {
            model: base.model.clone(),
            options: base.options.clone(),
            exclusive_vram: base.exclusive_vram.clone(),
        },
    )
    .await;
    let data = state.store.snapshot();
    let dir =
        (!data.ares.working_dir.trim().is_empty()).then(|| PathBuf::from(&data.ares.working_dir));
    let model = crate::util::expand_path(&base.model, dir.as_deref());
    let (has_mtp, facts) = tokio::task::spawn_blocking(move || {
        let facts = crate::memory::model_facts(&model).ok();
        (has_mtp_block(&model), facts)
    })
    .await
    .unwrap_or_default();
    let host = tokio::task::spawn_blocking(|| crate::memory::read_host(None))
        .await
        .unwrap_or_default();
    const GIB: u64 = 1 << 30;
    let context = estimate.context.as_ref();
    crate::search::Start {
        estimate_context: context.and_then(|c| c.max_fit),
        trained: context
            .map(|c| c.trained)
            .or(facts.as_ref().map(|f| f.trained_context))
            .unwrap_or(0),
        moe: facts.as_ref().is_some_and(|f| f.is_moe()),
        has_mtp,
        // Every expert, the K and V of the base's context (in RAM since Ares
        // e67c0cd) and what the engine needs, as the recommendation counts.
        moe_ram_need: facts.as_ref().filter(|f| f.is_moe()).map(|f| {
            let kv = base
                .options
                .get("kv")
                .and_then(Value::as_str)
                .unwrap_or("q8");
            let tokens = crate::search::context_of(base, &BTreeMap::new())
                .unwrap_or(f.trained_context.min(131_072));
            let kv_bytes = (tokens as f64 * crate::recommend::moe_kv_per_token(f, kv)) as u64;
            (f.expert_bytes + kv_bytes + 3 * GIB).div_ceil(GIB) * GIB
        }),
        // What the machine can spare now that Ares is stopped, less the
        // sixteenth Ares keeps for other programs: the recommender's rule.
        // The total alone would offer RAM that other programs hold.
        moe_ram_cap: (host.ram_total > 0)
            .then(|| host.ram_available.saturating_sub(host.ram_total / 16) / GIB * GIB),
    }
}

/// Whether the base's model has an MTP block, and is a mixture.
async fn drafts_with(state: &AppState, base: &Config) -> (bool, bool) {
    let data = state.store.snapshot();
    let dir =
        (!data.ares.working_dir.trim().is_empty()).then(|| PathBuf::from(&data.ares.working_dir));
    let model = crate::util::expand_path(&base.model, dir.as_deref());
    tokio::task::spawn_blocking(move || {
        let moe = crate::memory::model_facts(&model).is_ok_and(|f| f.is_moe());
        (has_mtp_block(&model), moe)
    })
    .await
    .unwrap_or_default()
}

/// Whether the model file has an MTP block of a form Ares drafts with: its
/// last block, or Flash-Next's `mtp.*` tensors.
fn has_mtp_block(model: &Path) -> bool {
    crate::gguf::read_layout(model).is_ok_and(|l| {
        crate::companions::ModelShape::from_layout(&l)
            .mtp_block
            .is_some()
    })
}

/// The measured-profile key for a configuration on this machine: model,
/// K/V format, parallel requests and VRAM limit.
pub fn profile_key_for(state: &AppState, hardware: &str, config: &Config) -> String {
    let data = state.store.snapshot();
    let dir =
        (!data.ares.working_dir.trim().is_empty()).then(|| PathBuf::from(&data.ares.working_dir));
    let model = crate::util::expand_path(&config.model, dir.as_deref());
    let kv = config
        .options
        .get("kv")
        .and_then(Value::as_str)
        .unwrap_or("q8");
    let parallel = config_number(config, "parallel").unwrap_or(1).max(1);
    let cap = if config.exclusive_vram.trim().is_empty() {
        crate::preset::server_vram(&data)
            .map(|(vram, _)| vram)
            .unwrap_or_default()
    } else {
        config.exclusive_vram.clone()
    };
    crate::search::profile_key(hardware, &model.to_string_lossy(), kv, parallel, &cap)
}

/// Keeps the longest context that loaded and Ares' own figure of the room,
/// from the candidates that changed only the context, so a later
/// recommendation for this model on this machine uses what was measured.
fn save_profile(state: &AppState, job: &Job, base: &Config) {
    if job.hardware.is_empty() {
        return;
    }
    let context_only = |c: &&Candidate| c.options.keys().all(|k| k == "context");
    let loaded = job
        .candidates
        .iter()
        .filter(|c| c.status == "done")
        .filter(context_only)
        .filter_map(|c| crate::search::context_of(base, &c.options))
        .max();
    let held = job
        .candidates
        .iter()
        .filter(|c| c.status == "failed")
        .filter(context_only)
        .filter_map(|c| c.error.as_deref().and_then(crate::search::held_tokens))
        .min();
    if loaded.is_none() && held.is_none() {
        return;
    }
    let key = profile_key_for(state, &job.hardware, base);
    let mut profile = state.profiles.get(&key).unwrap_or_default();
    if let Some(loaded) = loaded {
        profile.loaded = Some(profile.loaded.map_or(loaded, |l| l.max(loaded)));
    }
    // Where the drafter still had room, which Ares' own figure does not say:
    // that is for the model without it.
    let of_drafter = |dropped: bool| {
        job.candidates
            .iter()
            .filter(move |c| c.status == "done" && c.drafter_dropped == dropped)
            .filter(move |c| {
                let model_drafts = |m: &MeasuredLoad| m.mtp == Some(true) || m.dflash;
                dropped
                    || c.drafts_accepted.is_some()
                    || c.measured.as_ref().is_some_and(model_drafts)
            })
            .filter(context_only)
            .filter_map(|c| crate::search::context_of(base, &c.options))
    };
    let (kept, dropped) = (of_drafter(false).max(), of_drafter(true).min());
    if kept.is_some() || dropped.is_some() {
        profile.note_drafter(crate::search::drafter_key(&base.options), kept, dropped);
    }
    if held.is_some() {
        // Ares' newest figure replaces an older one.
        profile.held = held;
    }
    let winner = job
        .winner
        .and_then(|n| job.candidates.iter().find(|c| c.n == n));
    if let Some(decode) = winner.and_then(|c| c.decode_tps) {
        profile.decode_tps = Some(decode);
    }
    profile.at = now_secs();
    profile.job = job.id.clone();
    state.profiles.put(key, profile);
}

impl Tuning {
    /// Notes a configuration made from one of a job's candidates.
    pub fn note_created(&self, state: &AppState, job_id: &str, config_id: &str) {
        let Some(mut job) = self.job(job_id) else {
            return;
        };
        if !job.created.iter().any(|c| c == config_id) {
            job.created.push(config_id.to_owned());
        }
        self.put(state, &job);
    }
}

/// VRAM in use on all GPUs, when `nvidia-smi` answers.
/// How long a stopped Ares may take to give its GPU memory back.
const GPU_RELEASE_WAIT: Duration = Duration::from_secs(120);

/// Stops the supervised Ares for a tuning job or test run and waits until
/// it holds no GPU memory, so the job's own Ares finds the card free.
pub(crate) async fn stop_supervised(state: &AppState) -> Result<(), String> {
    let pid = state.supervisor.state().pid;
    state
        .supervisor
        .stop()
        .await
        .map_err(|error| format!("could not stop Ares: {error:#}"))?;
    match pid {
        Some(pid) => wait_off_gpu(&[pid], &format!("Ares (pid {pid})"), GPU_RELEASE_WAIT).await,
        None => Ok(()),
    }
}

/// Waits until none of `pids` holds GPU memory, by nvidia-smi's list of
/// processes on the GPUs. A process can keep its memory for a while after
/// it was told to stop, or after it exited. Without nvidia-smi there is
/// nothing to wait for. An error says who still holds how much.
pub(crate) async fn wait_off_gpu(pids: &[u32], what: &str, limit: Duration) -> Result<(), String> {
    let read = || async {
        tokio::task::spawn_blocking(gpu_processes)
            .await
            .ok()
            .flatten()
    };
    wait_until_off_gpu(pids, what, limit, Duration::from_secs(1), read).await
}

async fn wait_until_off_gpu<F, Fut>(
    pids: &[u32],
    what: &str,
    limit: Duration,
    poll: Duration,
    read: F,
) -> Result<(), String>
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = Option<Vec<(u32, u64)>>>,
{
    if pids.is_empty() {
        return Ok(());
    }
    let started = Instant::now();
    loop {
        let Some(processes) = read().await else {
            return Ok(());
        };
        let ours: Vec<u64> = processes
            .into_iter()
            .filter_map(|(pid, bytes)| pids.contains(&pid).then_some(bytes))
            .collect();
        if ours.is_empty() {
            return Ok(());
        }
        let held: u64 = ours.iter().sum();
        if started.elapsed() >= limit {
            return Err(format!(
                "{what} still holds {} MiB of GPU memory after {} s",
                held / (1024 * 1024),
                limit.as_secs()
            ));
        }
        tokio::time::sleep(poll).await;
    }
}

/// The processes holding GPU memory, as (pid, bytes). Blocking; None
/// when nvidia-smi is missing or fails.
fn gpu_processes() -> Option<Vec<(u32, u64)>> {
    let output = std::process::Command::new("nvidia-smi")
        .args([
            "--query-compute-apps=pid,used_memory",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| parse_compute_apps(&String::from_utf8_lossy(&output.stdout)))
}

/// Reads `pid, MiB` lines; a process whose memory nvidia-smi cannot tell
/// ("[N/A]") counts as holding some.
fn parse_compute_apps(text: &str) -> Vec<(u32, u64)> {
    text.lines()
        .filter_map(|line| {
            let (pid, used) = line.split_once(',')?;
            let pid = pid.trim().parse().ok()?;
            let used = used
                .trim()
                .parse::<u64>()
                .map_or(1, |mib| mib * 1024 * 1024);
            Some((pid, used))
        })
        .collect()
}
