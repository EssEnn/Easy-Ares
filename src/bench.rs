//! An Ares of its own for a measurement, and the timed replies measured on
//! it. Test runs (`testbench`) are the only user.
//!
//! A run holds Ares while it lasts ([`Maintenance`]): the supervised Ares is
//! stopped, public requests get 503, and the configuration under test runs
//! on a second Ares on a free port, with a one-model preset in the run's
//! folder. The applied preset is never touched, so putting Ares back is
//! starting it again.

use std::path::{Path, PathBuf};
use std::sync::Arc;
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

pub const DEFAULT_LOAD_TIMEOUT: u64 = 900;
const LOG_TAIL: usize = 40;
/// The question that ends the test text. It does not ask to copy from the
/// text, so the writing speed is not a copying speed.
const COLD_QUESTION: &str =
    "\n\nSet the notes aside. Write a short story about a lighthouse keeper.";
/// The smallest share of its target a test prompt may come out at.
const PROMPT_LOW_SHARE: f64 = 0.97;

/// Whether a test run holds Ares. Shared with the supervisor, which then
/// starts no Ares of its own.
#[derive(Default)]
pub struct Maintenance(Arc<AtomicBool>);

impl Maintenance {
    /// True while a test run has Ares: the gateway answers 503 and the admin
    /// routes that start or restart Ares refuse.
    pub fn busy(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// The flag `claim` sets, for the supervisor.
    pub fn claim_flag(&self) -> Arc<AtomicBool> {
        self.0.clone()
    }

    /// Takes Ares for a test run; false when one has it.
    pub(crate) fn claim(&self) -> bool {
        self.0
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
    }

    /// Gives Ares back after `claim`.
    pub(crate) fn release(&self) {
        self.0.store(false, Ordering::SeqCst);
    }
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

/// Several requests sent at once, as many as the configuration's
/// `parallel`: what one request's timing cannot show.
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

/// An Ares of its own for one configuration, on a free port with a
/// one-model preset in `dir`: what test runs load models on. The applied preset and the supervised Ares are not touched.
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

/// Removes the key files left in the run folders under `dir`, by a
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

/// A test Ares dropped without `stop` (a run ended early) leaves no keys.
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
        state.stats.set_side(crate::stats::SideAres {
            client: client.clone(),
            pid,
            purpose: "test run".into(),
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
            match self.client.model_status(&self.id).await {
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

/// Several requests at once: how many, and what each writes.
pub(crate) struct Together {
    pub parallel: u64,
    /// Tokens each timed reply writes.
    pub reply_tokens: u32,
    /// Sampling fields sent with each timed request (`{}`: the
    /// configuration's own).
    pub sampling: Value,
    /// Unique per configuration, so a prompt never starts from the cache.
    pub tag: String,
}

pub(crate) fn config_number(config: &Config, key: &str) -> Option<u64> {
    let value = config.options.get(key)?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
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
    // Counted with the question the prompt ends with.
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

/// The middle of the values; None without any.
pub(crate) fn median(mut values: Vec<f64>) -> Option<f64> {
    values.retain(|v| v.is_finite());
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let mid = values.len() / 2;
    Some(if values.len().is_multiple_of(2) {
        (values[mid - 1] + values[mid]) / 2.0
    } else {
        values[mid]
    })
}

/// The median of each field over the runs of one kind.
pub fn median_run(kind: &str, runs: &[BenchRun]) -> Option<BenchRun> {
    let runs: Vec<&BenchRun> = runs.iter().filter(|r| r.kind == kind).collect();
    if runs.is_empty() {
        return None;
    }
    let f = |get: &dyn Fn(&BenchRun) -> Option<f64>| {
        median(runs.iter().filter_map(|r| get(r)).collect())
    };
    let u = |get: &dyn Fn(&BenchRun) -> Option<u64>| {
        median(
            runs.iter()
                .filter_map(|r| get(r).map(|n| n as f64))
                .collect(),
        )
        .map(|n| n as u64)
    };
    Some(BenchRun {
        kind: kind.into(),
        prompt_tokens: u(&|r| r.prompt_tokens),
        cached_tokens: u(&|r| r.cached_tokens),
        replayed_tokens: u(&|r| r.replayed_tokens),
        prompt_seconds: f(&|r| r.prompt_seconds),
        prompt_tps: f(&|r| r.prompt_tps),
        decode_tps: f(&|r| r.decode_tps),
        generated: u(&|r| r.generated),
        drafts_accepted: f(&|r| r.drafts_accepted),
    })
}

/// `plan.parallel` cold requests at once, each with a text of its own of
/// `target` tokens: their writing speeds added up and the slowest first
/// token. A request that fails is counted, not fatal.
pub(crate) async fn concurrent(
    client: &AresClient,
    id: &str,
    plan: &Together,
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

/// How long a stopped Ares may take to give its GPU memory back.
const GPU_RELEASE_WAIT: Duration = Duration::from_secs(120);

/// Stops the supervised Ares for a test run and waits until it holds no GPU
/// memory, so the run's own Ares finds the card free.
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
        // nvidia-smi never answers when the driver hangs.
        let left = limit.saturating_sub(started.elapsed()).max(poll * 5);
        let Ok(answer) = tokio::time::timeout(left, read()).await else {
            return Err(format!(
                "nvidia-smi does not answer, so whether {what} still holds GPU memory is not known"
            ));
        };
        let Some(processes) = answer else {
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
        // A driver that hangs: nvidia-smi never answers.
        let hung = std::future::pending::<Option<Vec<(u32, u64)>>>;
        let wait = wait_until_off_gpu(&[42], "Ares", Duration::ZERO, poll, hung).await;
        assert!(wait.unwrap_err().contains("does not answer"));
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
}
