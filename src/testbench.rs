//! Test runs (`docs/tests.md`): load chosen configurations, of any model and
//! build, one after another on an Ares of their own, run the tests the user
//! picked on each, and keep everything about the run: the plan, the
//! machine, each configuration as it was, the preset and Ares command line,
//! the build, and every measurement. Runs are kept in
//! `<state>/tests/<run>.json`, and any of them can be compared.
//!
//! A run stops the supervised Ares (clients get 503), never touches the
//! applied preset, and puts Ares back afterwards. One run holds Ares at a
//! time (`bench::Maintenance`).
//!
//! The tests:
//! - speed: per prompt size, the prompt read once (cold), the warm next turn,
//!   and replies written on top of the read prompt, with the median and
//!   range of the writing. The sizes grow one text: each is read on top of
//!   the one before, from the prompt cache, and the time to read it whole is
//!   the sum of the steps;
//! - several at once: `parallel` requests together;
//! - recall: facts hidden at chosen depths of one long prompt, which is read
//!   once and then asked for each fact in turn;
//! - answers: fixed questions, with the replies kept to read side by side.
//!
//! Load time and memory are recorded for every configuration.
//!
//! The test prompts are synthetic, so keeping the replies of the recall and
//! answer tests does not log anything a user wrote.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::ares::AresClient;
use crate::bench::{BenchRun, Concurrent, Together};
use crate::memory::MeasuredLoad;
use crate::state::AppState;
use crate::store::Config;
use crate::util::now_secs;

/// The standard test's version. Change it whenever the standard plan, its
/// sampling, its questions or how recall is asked change, so results of
/// different standards are never compared as if they were alike.
pub const STANDARD_VERSION: &str = "standard-v2";
pub const MAX_CONFIGS: usize = 16;
/// The largest prompt size offered: 1,048,576 tokens.
pub const MAX_PROMPT: u64 = 1 << 20;
/// The coding challenge's version. Change it with `CHALLENGE_PROMPT`.
pub const CHALLENGE_VERSION: &str = "rube-goldberg-v2";
/// The coding challenge: one HTML file, judged by the user.
pub const CHALLENGE_PROMPT: &str = "Create a single, self-contained HTML file that shows a 2D side-view animation of a working Rube Goldberg machine. Build it in exactly this order:\n\n1. A ball starts at the top left and rolls down a gentle ramp to the right.\n2. It drops onto a second ramp that slopes back to the left.\n3. It drops onto a third ramp that slopes to the right again.\n4. At the end of the third ramp it lands on one end of a see-saw, which tips.\n5. The see-saw pulls a string that runs over pulleys and releases a second ball held at the top of another ramp.\n6. The second ball rolls down that ramp onto a trap door, which opens under it, and the ball falls through.\n7. The falling ball sets off a big finale of your choice that is clearly the climax (for example fireworks, a bell with confetti, or a flag going up).\n\nEach step must be set off by the one before it through visible contact; nothing starts on a timer by itself. Once set off, the finale may play out on its own.\n\nMotion:\n- Use simple physics computed every frame: gravity, speed, rolling, tipping, swinging and collisions between the moving parts. Do not use a fixed keyframe script.\n- The machine must actually work: every step sets off the next and the finale happens.\n- Use no randomness, so every replay is the same.\n\nRequirements:\n- Everything in one HTML file: inline CSS and JavaScript, no external libraries, images, fonts or network requests.\n- Draw on a canvas, seen from the side, scaled to fit the window.\n- The animation starts by itself when the page opens, and a Replay button starts it again from the beginning.\n- Label each element.\n\nReply with only the complete HTML file in one ```html code block, with no explanation before or after it.";
/// The elements the user ticks as working.
pub const CHALLENGE_ELEMENTS: &[&str] = &["ramps", "seesaw", "string", "trapdoor", "finale"];
const LOG_TAIL_KEPT: usize = 40;
/// The longest a run may take to end when Easy-Ares closes.
const SHUTDOWN_WAIT: Duration = Duration::from_secs(30);
/// Reply text kept per answer or recall reply, in characters.
const REPLY_KEPT: usize = 6000;
/// A challenge attempt's thinking kept, in bytes: all of a 256K-token reply.
const CHALLENGE_THINKING_KEPT: usize = 2 << 20;
/// A prompt size at most this much over the room a configuration has is
/// trimmed to the room ("1M" on a 1,048,576-token context) instead of
/// skipped.
const TRIM_SHARE: f64 = 0.05;

/// What the speed test asks after its prompt, one per reply at a size.
/// Each asks for more than any reply the test writes, so a reply runs to
/// its token limit on its own and writing is timed on ordinary text.
const SPEED_QUESTIONS: &[&str] = &[
    "\n\nSet the notes aside. Write a long story, of at least 1,000 words, about a lighthouse keeper.",
    "\n\nSet the notes aside. Explain in detail, in at least 1,000 words, how a steam engine works.",
    "\n\nSet the notes aside. Describe in detail, in at least 1,000 words, a day in a busy harbour.",
    "\n\nSet the notes aside. Write a long letter, of at least 1,000 words, from a traveller crossing a desert.",
    "\n\nSet the notes aside. Explain in detail, in at least 1,000 words, how bread is made, from the field to the oven.",
];
/// The speed test's next turn, read from the prompt cache.
const SPEED_WARM_QUESTION: &str =
    "Thank you. Now explain in detail, in at least 1,000 words, how a bicycle gear works.";
/// The names of the recall test's vaults, one per depth (at most 11).
const VAULTS: &[&str] = &[
    "north", "river", "maple", "copper", "silver", "harbor", "meadow", "canyon", "lantern",
    "orchard", "beacon",
];
/// Tokens a thinking budget leaves for the recall answer.
const RECALL_ANSWER_ROOM: u32 = 512;
/// Tokens a thinking budget leaves for the coding challenge's file.
const CHALLENGE_FILE_ROOM: u32 = 8192;
/// The standard coding challenge's budget of thinking tokens.
const CHALLENGE_THINKING: u32 = 16_384;

/// The questions of the standard answer test: short, with an answer that
/// can be checked by reading.
pub const STANDARD_QUESTIONS: &[&str] = &[
    "A farmer has 17 sheep. All but 9 run away. How many sheep are left? Give the number and one sentence of reasoning.",
    "Write a Rust function `fn is_prime(n: u64) -> bool` and nothing else.",
    "What is the capital of Australia, and why is it not Sydney? Answer in two sentences.",
    "List exactly three colours of the rainbow, one per line, in lowercase, with no other text.",
];

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    /// The fixed, versioned plan: comparable across models, builds and time.
    #[default]
    Standard,
    /// The user's own plan.
    Custom,
}

/// Which tests a run does. Load and memory are always recorded.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Tests {
    #[serde(default)]
    pub speed: bool,
    #[serde(default)]
    pub concurrent: bool,
    #[serde(default)]
    pub recall: bool,
    #[serde(default)]
    pub answers: bool,
    /// The coding challenge (`CHALLENGE_PROMPT`); off unless asked for, as
    /// one attempt takes minutes.
    #[serde(default)]
    pub challenge: bool,
}

impl Default for Tests {
    fn default() -> Self {
        Self {
            speed: true,
            concurrent: true,
            recall: true,
            answers: true,
            challenge: false,
        }
    }
}

/// How the test replies sample.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Sampling {
    /// The same for every configuration.
    Fixed {
        temperature: f64,
        top_p: f64,
        top_k: u64,
        seed: u64,
    },
    /// Each configuration's own sampling defaults.
    Config,
    /// Temperature 0.
    Greedy,
}

impl Default for Sampling {
    /// What `docs/research` measured with.
    fn default() -> Self {
        Sampling::Fixed {
            temperature: 0.6,
            top_p: 0.95,
            top_k: 20,
            seed: 42,
        }
    }
}

impl Sampling {
    /// The fields sent with each request.
    fn fields(&self) -> Value {
        match self {
            Sampling::Fixed {
                temperature,
                top_p,
                top_k,
                seed,
            } => {
                json!({ "temperature": temperature, "top_p": top_p, "top_k": top_k, "seed": seed })
            }
            Sampling::Config => json!({}),
            Sampling::Greedy => json!({ "temperature": 0 }),
        }
    }

    pub fn label(&self) -> String {
        match self {
            Sampling::Fixed {
                temperature,
                top_p,
                top_k,
                seed,
            } => format!("temperature {temperature}, top-p {top_p}, top-k {top_k}, seed {seed}"),
            Sampling::Config => "each configuration's own".into(),
            Sampling::Greedy => "greedy (temperature 0)".into(),
        }
    }
}

/// What the caller asks for. Everything but `config_ids` and
/// `allow_downtime` is optional; a standard run takes only `tests` of the
/// plan fields.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct RunRequest {
    pub config_ids: Vec<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub notes: Option<String>,
    #[serde(default)]
    pub kind: Kind,
    #[serde(default)]
    pub tests: Option<Tests>,
    #[serde(default)]
    pub prompt_sizes: Option<Vec<u64>>,
    #[serde(default)]
    pub reply_tokens: Option<u32>,
    /// Replies timed per prompt size, the prompt read once.
    #[serde(default)]
    pub repeats: Option<u32>,
    /// Replies per size for prompts over 131,072 tokens.
    #[serde(default)]
    pub long_repeats: Option<u32>,
    #[serde(default)]
    pub warm: Option<bool>,
    /// Read each size on top of the one before (true, the default), or each
    /// from nothing.
    #[serde(default)]
    pub grow: Option<bool>,
    #[serde(default)]
    pub recall_sizes: Option<Vec<u64>>,
    /// Per cent of the prompt before the hidden fact: 0 is its start, 100
    /// its end.
    #[serde(default)]
    pub recall_depths: Option<Vec<u32>>,
    #[serde(default)]
    pub recall_reply_tokens: Option<u32>,
    #[serde(default)]
    pub questions: Option<Vec<String>>,
    #[serde(default)]
    pub answer_tokens: Option<u32>,
    /// Coding challenge attempts per configuration, 1 to 3.
    #[serde(default)]
    pub challenge_attempts: Option<u32>,
    /// Coding challenge reply room in tokens, thinking included.
    #[serde(default)]
    pub challenge_tokens: Option<u32>,
    /// Coding challenge thinking: true on, false off, absent the model's
    /// own (its chat template's `enable_thinking`).
    #[serde(default)]
    pub challenge_thinking: Option<bool>,
    /// Coding challenge budget of thinking tokens, after which the model
    /// writes its answer; 0 for none (default 16,384).
    #[serde(default)]
    pub challenge_thinking_tokens: Option<u32>,
    #[serde(default)]
    pub sampling: Option<Sampling>,
    #[serde(default)]
    pub load_timeout_seconds: Option<u64>,
    /// A run stops Ares; the caller must say that is fine.
    #[serde(default)]
    pub allow_downtime: bool,
}

/// The plan a run followed, as kept with it.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Plan {
    pub kind: Kind,
    /// The standard's version; none for a custom run.
    pub version: Option<String>,
    pub tests: Tests,
    pub prompt_sizes: Vec<u64>,
    pub reply_tokens: u32,
    /// Replies timed per size (`long_repeats` over 131,072 tokens). Since
    /// `standard-v2` the prompt is read once and the replies are written on
    /// top of it; before, every repeat read a text of its own.
    pub repeats: u32,
    pub long_repeats: u32,
    pub warm: bool,
    /// Each size read on top of the one before, from the prompt cache.
    /// None in runs from before `standard-v2`, which measured differently:
    /// see `repeats`.
    #[serde(default)]
    pub grow: Option<bool>,
    pub recall_sizes: Vec<u64>,
    pub recall_depths: Vec<u32>,
    pub recall_reply_tokens: u32,
    pub questions: Vec<String>,
    pub answer_tokens: u32,
    pub sampling: Sampling,
    pub load_timeout_seconds: u64,
    /// The coding challenge's version, attempts, reply room (none: the
    /// larger of 32,768 tokens and a quarter of the context) and sampling.
    #[serde(default)]
    pub challenge_version: String,
    #[serde(default = "one")]
    pub challenge_attempts: u32,
    #[serde(default)]
    pub challenge_tokens: Option<u32>,
    #[serde(default)]
    pub challenge_sampling: Option<Sampling>,
    /// `enable_thinking` sent with the challenge; `None` leaves it to the
    /// model.
    #[serde(default)]
    pub challenge_thinking: Option<bool>,
    /// The challenge's budget of thinking tokens (`reasoning_budget_tokens`),
    /// cut to leave room for the file; none sends no budget.
    #[serde(default)]
    pub challenge_thinking_tokens: Option<u32>,
}

fn one() -> u32 {
    1
}

impl Plan {
    /// The standard plan, with only the tests chosen.
    pub fn standard(tests: Tests) -> Self {
        Plan {
            kind: Kind::Standard,
            version: Some(STANDARD_VERSION.into()),
            tests,
            prompt_sizes: vec![4096, 16384, 65536, 131072, 262144, 524288, MAX_PROMPT],
            reply_tokens: 256,
            repeats: 3,
            long_repeats: 3,
            warm: true,
            grow: Some(true),
            recall_sizes: vec![16384, 131072, MAX_PROMPT],
            recall_depths: vec![0, 25, 50, 75, 100],
            recall_reply_tokens: 2048,
            questions: STANDARD_QUESTIONS.iter().map(|q| (*q).to_owned()).collect(),
            answer_tokens: 1024,
            sampling: Sampling::default(),
            load_timeout_seconds: crate::bench::DEFAULT_LOAD_TIMEOUT,
            challenge_version: CHALLENGE_VERSION.into(),
            challenge_attempts: 1,
            challenge_tokens: None,
            // Code is written with the model's own recommended sampling.
            challenge_sampling: Some(Sampling::Config),
            challenge_thinking: None,
            challenge_thinking_tokens: Some(CHALLENGE_THINKING),
        }
    }

    /// The plan a request asks for, checked.
    pub fn from_request(request: &RunRequest) -> Result<Self> {
        let tests = request.tests.unwrap_or_default();
        let mut plan = Plan::standard(tests);
        if let Some(timeout) = request.load_timeout_seconds {
            plan.load_timeout_seconds = timeout.clamp(30, 3600);
        }
        if request.kind == Kind::Standard {
            return Ok(plan);
        }
        plan.kind = Kind::Custom;
        plan.version = None;
        let sizes = |list: &Option<Vec<u64>>, what: &str, default: &[u64]| -> Result<Vec<u64>> {
            let mut list = list.clone().unwrap_or_else(|| default.to_vec());
            if list.iter().any(|&n| !(256..=MAX_PROMPT).contains(&n)) {
                anyhow::bail!("{what} are prompt tokens from 256 to {MAX_PROMPT}");
            }
            list.sort_unstable();
            list.dedup();
            if list.len() > 12 {
                anyhow::bail!("at most 12 {what}");
            }
            Ok(list)
        };
        plan.prompt_sizes = sizes(&request.prompt_sizes, "prompt sizes", &[4096, 16384])?;
        plan.recall_sizes = sizes(&request.recall_sizes, "recall sizes", &[16384])?;
        if let Some(depths) = &request.recall_depths {
            if depths.is_empty() || depths.iter().any(|&d| d > 100) || depths.len() > 11 {
                anyhow::bail!(
                    "recall depths are per cent of the prompt, 0 to 100, at most 11 of them"
                );
            }
            let mut depths = depths.clone();
            depths.sort_unstable();
            depths.dedup();
            plan.recall_depths = depths;
        }
        let tokens = |value: Option<u32>, what: &str, default: u32, max: u32| -> Result<u32> {
            let value = value.unwrap_or(default);
            if !(16..=max).contains(&value) {
                anyhow::bail!("{what} is from 16 to {max} tokens");
            }
            Ok(value)
        };
        plan.reply_tokens = tokens(request.reply_tokens, "reply_tokens", 256, 4096)?;
        plan.recall_reply_tokens = tokens(
            request.recall_reply_tokens,
            "recall_reply_tokens",
            2048,
            16384,
        )?;
        plan.answer_tokens = tokens(request.answer_tokens, "answer_tokens", 1024, 16384)?;
        if let Some(attempts) = request.challenge_attempts {
            if !(1..=3).contains(&attempts) {
                anyhow::bail!("challenge_attempts is from 1 to 3");
            }
            plan.challenge_attempts = attempts;
        }
        plan.challenge_thinking = request.challenge_thinking;
        if let Some(room) = request.challenge_tokens {
            plan.challenge_tokens = Some(tokens(Some(room), "challenge_tokens", 4096, 262_144)?);
        }
        plan.challenge_thinking_tokens = match request.challenge_thinking_tokens {
            Some(0) => None,
            Some(budget) if !(1024..=262_144).contains(&budget) => {
                anyhow::bail!("challenge_thinking_tokens is 0 (no budget) or 1024 to 262144")
            }
            Some(budget) => Some(budget),
            None => Some(CHALLENGE_THINKING),
        };
        plan.grow = Some(request.grow.unwrap_or(true));
        let repeats = |value: Option<u32>, what: &str, default: u32| -> Result<u32> {
            let value = value.unwrap_or(default);
            if !(1..=10).contains(&value) {
                anyhow::bail!("{what} is from 1 to 10");
            }
            Ok(value)
        };
        plan.repeats = repeats(request.repeats, "repeats", 3)?;
        plan.long_repeats = repeats(request.long_repeats, "long_repeats", plan.repeats)?;
        plan.warm = request.warm.unwrap_or(true);
        if let Some(questions) = &request.questions {
            let questions: Vec<String> = questions
                .iter()
                .map(|q| q.trim().to_owned())
                .filter(|q| !q.is_empty())
                .collect();
            if tests.answers && questions.is_empty() {
                anyhow::bail!("the answer test needs at least one question");
            }
            if questions.len() > 20 || questions.iter().any(|q| q.len() > 4000) {
                anyhow::bail!("at most 20 questions of at most 4000 characters");
            }
            plan.questions = questions;
        }
        if let Some(sampling) = &request.sampling {
            if let Sampling::Fixed {
                temperature, top_p, ..
            } = sampling
                && (!(0.0..=2.0).contains(temperature) || !(0.0..=1.0).contains(top_p))
            {
                anyhow::bail!("temperature is from 0 to 2 and top_p from 0 to 1");
            }
            plan.sampling = sampling.clone();
        }
        // In your own test the challenge samples as the rest of the run.
        plan.challenge_sampling = Some(plan.sampling.clone());
        Ok(plan)
    }
}

/// One prompt size of the speed test.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SizeResult {
    /// The size asked for.
    pub target: u64,
    /// The size used: the room the configuration has, when a little smaller.
    pub tokens: u64,
    /// Every reply: `cold` read the prompt, `warm` is the conversation's next
    /// turn, `again` another reply on top of the read prompt.
    pub runs: Vec<BenchRun>,
    /// Per kind. `cold` holds the reading of the whole prompt (also when it
    /// was read on top of a smaller one) and the median writing of the cold
    /// and `again` replies.
    pub median: Vec<BenchRun>,
    /// The lowest and highest of each kind.
    pub low: Vec<BenchRun>,
    pub high: Vec<BenchRun>,
    /// The size of the prompt this one was read on top of, from the prompt
    /// cache; its reading time is the sum of the steps.
    #[serde(default)]
    pub grown_from: Option<u64>,
    pub error: Option<String>,
}

/// One hidden fact of the recall test. Since `standard-v2` all the depths
/// of a size are in one prompt, each fact with a vault of its own: the first
/// question reads the prompt, the others take it from the prompt cache.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecallResult {
    /// The size asked for.
    pub target: u64,
    /// The target did not fit, and the longest prompt the context holds was
    /// used instead.
    #[serde(default)]
    pub longest: bool,
    pub depth: u32,
    pub prompt_tokens: Option<u64>,
    /// Prompt tokens the prompt cache gave.
    #[serde(default)]
    pub cached_tokens: Option<u64>,
    pub expected: String,
    /// The reply (not its thinking) names the fact.
    pub found: bool,
    /// Only the thinking named it: the reply ran out of tokens or lost it.
    pub found_in_reasoning: bool,
    pub reply: String,
    /// Why the reply ended (`length`: out of tokens) and the tokens written,
    /// thinking included.
    #[serde(default)]
    pub finish_reason: Option<String>,
    #[serde(default)]
    pub generated: Option<u64>,
    pub prompt_seconds: Option<f64>,
    pub prompt_tps: Option<f64>,
    pub error: Option<String>,
}

/// One question of the answer test.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Answer {
    pub question: String,
    pub reply: String,
    pub reasoning: String,
    pub finish_reason: Option<String>,
    pub generated: Option<u64>,
    pub decode_tps: Option<f64>,
    pub prompt_seconds: Option<f64>,
    pub seconds: f64,
    pub error: Option<String>,
}

/// The GPUs while a configuration was tested.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Peaks {
    pub temperature: Option<f64>,
    pub power_w: Option<f64>,
    pub vram_used: Option<u64>,
    pub utilization: Option<f64>,
    /// The most RAM the test Ares held.
    pub ares_ram: Option<u64>,
}

/// Everything about one configuration in a run.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigResult {
    pub config_id: String,
    pub config_name: String,
    pub model: String,
    pub model_size: Option<u64>,
    pub quant: Option<String>,
    pub architecture: Option<String>,
    /// The configuration as it was when the run started.
    pub config: Config,
    /// The preset and the command line the test Ares ran.
    pub preset: String,
    pub args: Vec<String>,
    pub build: Option<crate::capabilities::BuildIdentity>,
    /// pending, loading, testing, done, failed, cancelled, skipped
    pub status: String,
    /// What it is doing now, in words.
    pub stage: String,
    pub error: Option<String>,
    pub load_seconds: Option<f64>,
    /// What Ares logged about its plan and memory while loading.
    pub measured: Option<MeasuredLoad>,
    /// The context the tests used: as set, else as Ares chose.
    pub context: Option<u64>,
    pub parallel: u64,
    /// VRAM in use on each GPU once the model loaded, and the RAM Ares held.
    pub vram_after_load: Option<u64>,
    pub ram_after_load: Option<u64>,
    pub peaks: Peaks,
    pub speed: Vec<SizeResult>,
    pub concurrent: Option<Concurrent>,
    pub concurrent_tokens: Option<u64>,
    pub recall: Vec<RecallResult>,
    pub answers: Vec<Answer>,
    #[serde(default)]
    pub challenge: Vec<ChallengeResult>,
    /// What was left out, and why (a prompt too long for the context).
    pub notes: Vec<String>,
    pub log_tail: Vec<String>,
    pub started_at: Option<u64>,
    pub ended_at: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Run {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub notes: String,
    /// running, done, failed, cancelled, stopped, interrupted
    pub status: String,
    pub stage: String,
    pub plan: Plan,
    /// The machine: GPUs, driver, CPU, RAM, storage.
    pub hardware: Value,
    pub hardware_fingerprint: String,
    pub easy_ares_version: String,
    /// Server settings that change results: the VRAM limit.
    pub vram_limit: Option<String>,
    pub results: Vec<ConfigResult>,
    pub created_at: u64,
    pub ended_at: Option<u64>,
    pub ares_was_running: bool,
    pub restore: Option<String>,
    pub error: Option<String>,
}

impl Run {
    fn finished(&self) -> bool {
        self.status != "running"
    }

    /// The list entry: the run without its results' bulk.
    pub fn summary(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "notes": self.notes,
            "status": self.status,
            "stage": self.stage,
            "kind": self.plan.kind,
            "version": self.plan.version,
            "tests": self.plan.tests,
            "sampling": self.plan.sampling.label(),
            "created_at": self.created_at,
            "ended_at": self.ended_at,
            "hardware_fingerprint": self.hardware_fingerprint,
            "configs": self.results.iter().map(|r| json!({
                "config_id": r.config_id,
                "config_name": r.config_name,
                "model": file_name(&r.model),
                "status": r.status,
                "build": r.build.as_ref().map(|b| b.label()),
                "decode_tps": best_median(r, |m| m.decode_tps),
                "challenge_score": challenge_score(r),
                "error": r.error,
            })).collect::<Vec<_>>(),
            "error": self.error,
        })
    }
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned())
}

/// The best cold median of a field over a result's prompt sizes.
fn best_median(result: &ConfigResult, field: impl Fn(&BenchRun) -> Option<f64>) -> Option<f64> {
    result
        .speed
        .iter()
        .filter_map(|s| s.median.iter().find(|m| m.kind == "cold"))
        .filter_map(&field)
        .fold(None, |best: Option<f64>, v| {
            Some(best.map_or(v, |b| b.max(v)))
        })
}

pub struct TestBench {
    dir: PathBuf,
    runs: Mutex<BTreeMap<String, Run>>,
    cancel: Mutex<Option<(String, watch::Sender<bool>)>>,
}

impl TestBench {
    pub fn open(state_dir: &Path) -> Self {
        let dir = state_dir.join("tests");
        crate::bench::remove_left_keys(&dir);
        // Tuning jobs of earlier versions, which kept theirs the same way.
        crate::bench::remove_left_keys(&state_dir.join("tuning"));
        let mut runs = BTreeMap::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Some(mut run) = std::fs::read_to_string(&path)
                    .ok()
                    .and_then(|t| serde_json::from_str::<Run>(&t).ok())
                else {
                    tracing::warn!("test run {} could not be read", path.display());
                    continue;
                };
                if !run.finished() {
                    run.status = "interrupted".into();
                    run.stage = "Easy-Ares stopped while this run was going".into();
                    run.ended_at.get_or_insert(now_secs());
                    for result in &mut run.results {
                        if !matches!(result.status.as_str(), "done" | "failed" | "skipped") {
                            result.status = "interrupted".into();
                        }
                    }
                    let _ = save_run(&dir, &run);
                }
                runs.insert(run.id.clone(), run);
            }
        }
        Self {
            dir,
            runs: Mutex::new(runs),
            cancel: Mutex::new(None),
        }
    }

    pub fn running(&self) -> Option<Run> {
        let id = self
            .cancel
            .lock()
            .unwrap()
            .as_ref()
            .map(|(id, _)| id.clone())?;
        self.run(&id)
    }

    pub fn run(&self, id: &str) -> Option<Run> {
        self.runs.lock().unwrap().get(id).cloned()
    }

    /// Runs, newest first.
    pub fn runs(&self) -> Vec<Run> {
        let mut list: Vec<Run> = self.runs.lock().unwrap().values().cloned().collect();
        list.sort_by_key(|r| std::cmp::Reverse((r.created_at, r.id.clone())));
        list
    }

    /// Ends the run under way because Easy-Ares closes. Its Ares is killed:
    /// asked to stop, it first finishes the answer it is writing, which can
    /// take minutes, and would outlive Easy-Ares with the GPU in its hands.
    pub async fn shutdown(&self, state: &AppState) {
        let deadline = tokio::time::Instant::now() + SHUTDOWN_WAIT;
        let mut killed = None;
        while let Some(run) = self.running().or_else(|| self.unsaved()) {
            self.cancel(&run.id);
            let pid = state.stats.side_pid();
            if let Some(pid) = pid.filter(|_| pid != killed) {
                let _ = crate::supervisor::signal(pid, libc::SIGKILL);
                killed = Some(pid);
            }
            if tokio::time::Instant::now() >= deadline {
                tracing::warn!("test run {} did not end in time", run.id);
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
    }

    /// The run that has ended but is not saved as ended yet: closing now would
    /// leave it on disk as running.
    fn unsaved(&self) -> Option<Run> {
        let runs = self.runs.lock().unwrap();
        runs.values().find(|run| run.status == "running").cloned()
    }

    pub fn cancel(&self, id: &str) -> bool {
        match self.cancel.lock().unwrap().as_ref() {
            Some((running, tx)) if running == id => tx.send(true).is_ok(),
            _ => false,
        }
    }

    /// Renames a run or changes its notes.
    pub fn edit(
        &self,
        state: &AppState,
        id: &str,
        name: Option<String>,
        notes: Option<String>,
    ) -> Result<Run> {
        let name = name.map(|name| name.trim().to_owned());
        if name.as_ref().is_some_and(|n| n.is_empty() || n.len() > 200) {
            anyhow::bail!("a run's name is 1 to 200 characters");
        }
        if notes.as_ref().is_some_and(|n| n.len() > 20_000) {
            anyhow::bail!("notes are at most 20,000 characters");
        }
        self.change(state, id, |run| {
            if let Some(name) = name {
                run.name = name;
            }
            if let Some(notes) = notes {
                run.notes = notes;
            }
            Ok(())
        })
    }

    /// Changes what the user adds to a run, which may be going on.
    fn change(
        &self,
        state: &AppState,
        id: &str,
        change: impl FnOnce(&mut Run) -> Result<()>,
    ) -> Result<Run> {
        let mut runs = self.runs.lock().unwrap();
        let run = runs
            .get_mut(id)
            .ok_or_else(|| anyhow::anyhow!("test run '{id}' does not exist"))?;
        change(run)?;
        self.keep(state, run);
        Ok(run.clone())
    }

    /// Deletes a finished run and its file.
    pub fn delete(&self, id: &str) -> Result<()> {
        let mut runs = self.runs.lock().unwrap();
        match runs.get(id) {
            None => anyhow::bail!("test run '{id}' does not exist"),
            Some(run) if !run.finished() => {
                anyhow::bail!("test run '{id}' is still running; cancel it first")
            }
            Some(_) => {}
        }
        runs.remove(id);
        match std::fs::remove_file(self.dir.join(format!("{id}.json"))) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).context("deleting the test run's file"),
        }
    }

    /// Keeps the progress of a run, with what the user changed of it since
    /// it began: the run under way has its own copy.
    fn put(&self, state: &AppState, run: &Run) {
        let mut runs = self.runs.lock().unwrap();
        let mut run = run.clone();
        if let Some(kept) = runs.get(&run.id) {
            take_edits(&mut run, kept);
        }
        self.keep(state, &run);
        runs.insert(run.id.clone(), run);
    }

    /// Writes a run to disk and tells the dashboard. Called with `runs`
    /// locked, so the file never goes back to an older state.
    fn keep(&self, state: &AppState, run: &Run) {
        if let Err(error) = save_run(&self.dir, run) {
            tracing::warn!("saving test run {}: {error:#}", run.id);
        }
        state
            .events
            .send("tests", serde_json::to_value(run).unwrap_or_default());
    }
}

/// Takes the name, the notes and the verdicts of `kept` over into `run`.
fn take_edits(run: &mut Run, kept: &Run) {
    run.name.clone_from(&kept.name);
    run.notes.clone_from(&kept.notes);
    for result in &mut run.results {
        let Some(before) = kept
            .results
            .iter()
            .find(|r| r.config_id == result.config_id)
        else {
            continue;
        };
        for attempt in &mut result.challenge {
            let given = before
                .challenge
                .iter()
                .find(|c| c.attempt == attempt.attempt);
            if let Some(verdict) = given.and_then(|c| c.verdict.as_ref()) {
                attempt.verdict = Some(verdict.clone());
            }
        }
    }
}

fn save_run(dir: &Path, run: &Run) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    crate::util::atomic_write(
        &dir.join(format!("{}.json", run.id)),
        serde_json::to_string_pretty(run)?.as_bytes(),
    )?;
    Ok(())
}

/// Checks a request and starts the run; everything that can be refused is
/// refused here, before Ares is stopped.
pub async fn start(state: &AppState, request: RunRequest) -> Result<String> {
    if !request.allow_downtime {
        anyhow::bail!("a test run stops Ares while it runs; send allow_downtime: true to confirm");
    }
    if request.config_ids.is_empty() {
        anyhow::bail!("choose at least one configuration to test");
    }
    if request.config_ids.len() > MAX_CONFIGS {
        anyhow::bail!("at most {MAX_CONFIGS} configurations per run");
    }
    let plan = Plan::from_request(&request)?;
    if state.maintenance.busy() {
        anyhow::bail!("a test run is already running");
    }
    let data = state.store.snapshot();
    let mut seen = BTreeSet::new();
    let mut configs = Vec::new();
    for id in &request.config_ids {
        if !seen.insert(id.clone()) {
            anyhow::bail!("configuration '{id}' is listed twice");
        }
        let config = data
            .config(id)
            .cloned()
            .ok_or_else(|| anyhow::anyhow!("configuration '{id}' does not exist"))?;
        config
            .validate(&data, true)
            .with_context(|| format!("configuration '{id}'"))?;
        // Each configuration runs on its own build; refuse one with an
        // option its build does not take now, not after Ares is stopped.
        let binary = match config.build_on(state.builds.active_id().as_deref()) {
            Some(build) if state.builds.binary_path(&build).is_file() => Some(
                state
                    .builds
                    .binary_path(&build)
                    .to_string_lossy()
                    .into_owned(),
            ),
            _ => state.builds.current_binary(),
        };
        let binary = binary.ok_or_else(|| anyhow::anyhow!(crate::builds::NO_BUILD))?;
        if let Ok(build) = crate::capabilities::probe(
            &binary,
            &data.ares.working_dir,
            &state.store.paths.state_dir,
        )
        .await
        {
            crate::capabilities::check_config(&config, &build)
                .with_context(|| format!("configuration '{id}'"))?;
        }
        configs.push(config);
    }

    let id = format!(
        "test-{}",
        crate::util::operation_id().trim_start_matches("op-")
    );
    let hardware = crate::admin::read_hardware(state).await;
    let process = state.supervisor.state();
    let default_name = if configs.len() == 1 {
        configs[0].name.clone()
    } else {
        format!("{} configurations", configs.len())
    };
    let run = Run {
        id: id.clone(),
        name: request
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty())
            .map(str::to_owned)
            .unwrap_or(default_name),
        notes: request.notes.clone().unwrap_or_default(),
        status: "running".into(),
        stage: "starting".into(),
        plan,
        hardware_fingerprint: hardware.fingerprint.clone(),
        hardware: serde_json::to_value(&hardware).unwrap_or_default(),
        easy_ares_version: env!("CARGO_PKG_VERSION").into(),
        vram_limit: Some(data.ares.server.vram.trim().to_owned()).filter(|v| !v.is_empty()),
        results: configs
            .iter()
            .map(|c| ConfigResult {
                config_id: c.id.clone(),
                config_name: c.name.clone(),
                model: c.model.clone(),
                model_size: model_size(&c.model),
                quant: crate::gguf::quant_from_name(Path::new(&c.model)),
                config: c.clone(),
                status: "pending".into(),
                parallel: crate::bench::config_number(c, "parallel")
                    .unwrap_or(1)
                    .max(1),
                ..ConfigResult::default()
            })
            .collect(),
        created_at: now_secs(),
        ares_was_running: process.desired || process.pid.is_some(),
        ..Run::default()
    };
    if !state.maintenance.claim() {
        anyhow::bail!("a test run is already running");
    }
    let (tx, rx) = watch::channel(false);
    *state.tests.cancel.lock().unwrap() = Some((id.clone(), tx));
    state.tests.put(state, &run);
    let state = state.clone();
    tokio::spawn(async move {
        execute(&state, run, rx).await;
    });
    Ok(id)
}

/// The size of a model, all of its split files.
fn model_size(path: &str) -> Option<u64> {
    let path = crate::util::expand_path(path, None);
    let parts = crate::gguf::split_part_paths(&path);
    let files = if parts.is_empty() { vec![path] } else { parts };
    let total: u64 = files
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum();
    (total > 0).then_some(total)
}

async fn execute(state: &AppState, mut run: Run, mut cancel: watch::Receiver<bool>) {
    run.stage = "stopping Ares".into();
    state.tests.put(state, &run);
    let mut failure: Option<String> = None;
    if let Err(error) = crate::bench::stop_supervised(state).await {
        failure = Some(error);
    }
    let too_hot: Arc<Mutex<Option<String>>> = Arc::default();

    if failure.is_none() {
        for index in 0..run.results.len() {
            if *cancel.borrow() {
                break;
            }
            run.stage = format!(
                "{} of {}: {}",
                index + 1,
                run.results.len(),
                run.results[index].config_id
            );
            run.results[index].status = "starting".into();
            run.results[index].started_at = Some(now_secs());
            state.tests.put(state, &run);
            let result = test_config(state, &mut run, index, &mut cancel, &too_hot).await;
            let entry = &mut run.results[index];
            entry.ended_at = Some(now_secs());
            entry.stage.clear();
            match result {
                Ok(()) => entry.status = "done".into(),
                Err(error) if *cancel.borrow() => {
                    entry.status = "cancelled".into();
                    entry.error = Some(format!("{error:#}"));
                }
                Err(error) => {
                    entry.status = "failed".into();
                    entry.error = Some(format!("{error:#}"));
                }
            }
            state.tests.put(state, &run);
        }
    }
    let too_hot = too_hot.lock().unwrap().clone();
    let cancelled = *cancel.borrow();
    for result in &mut run.results {
        if result.status == "pending" {
            result.status = "skipped".into();
        }
        if too_hot.is_some() && result.status == "cancelled" {
            result.status = "stopped".into();
            result.error = too_hot.clone();
        }
    }

    // Put Ares back as it was: the applied preset was never touched.
    run.stage = "putting Ares back".into();
    state.tests.put(state, &run);
    state.maintenance.release();
    run.restore = Some(if *state.shutdown_receiver().borrow() {
        "Easy-Ares was closed during the run".into()
    } else if run.ares_was_running {
        match state.supervisor.start().await {
            Ok(()) => "Ares runs the applied configurations again".into(),
            Err(error) => {
                let message = format!("Ares did not start again: {error:#}");
                failure.get_or_insert(message.clone());
                message
            }
        }
    } else {
        "Ares was stopped before the run and stays stopped".into()
    });
    run.status = if failure.is_some() {
        "failed"
    } else if too_hot.is_some() {
        "stopped"
    } else if cancelled {
        "cancelled"
    } else {
        "done"
    }
    .into();
    run.error = failure.or(too_hot);
    run.stage = match run.status.as_str() {
        "done" => "finished",
        "cancelled" => "cancelled",
        "stopped" => "stopped: the GPU was too hot",
        _ => "failed",
    }
    .into();
    run.ended_at = Some(now_secs());
    *state.tests.cancel.lock().unwrap() = None;
    // The temporary presets go before the run reads as ended, so whoever
    // sees it ended finds them gone.
    let _ = std::fs::remove_dir_all(state.tests.dir.join(&run.id));
    state.tests.put(state, &run);
}

/// Loads one configuration on an Ares of its own, runs the tests and stops
/// it again.
async fn test_config(
    state: &AppState,
    run: &mut Run,
    index: usize,
    cancel: &mut watch::Receiver<bool>,
    too_hot: &Arc<Mutex<Option<String>>>,
) -> Result<()> {
    let config = run.results[index].config.clone();
    let dir = state.tests.dir.join(&run.id);
    let cache = dir.join(format!("cache-{}", index + 1));
    let mut ares = crate::bench::TestAres::start(state, &config, &dir, &cache).await?;
    {
        let entry = &mut run.results[index];
        entry.preset = ares.preset.clone();
        entry.args = ares.args.clone();
        entry.build = Some(ares.build.identity.clone());
        entry.architecture = crate::gguf::read_info(&crate::util::expand_path(&config.model, None))
            .ok()
            .and_then(|i| i.architecture);
        entry.status = "loading".into();
        entry.stage = "loading the model".into();
    }
    state.tests.put(state, run);

    // GPU and RAM peaks while this configuration is loaded and tested, and
    // the heat safeguard.
    let watching = Arc::new(AtomicBool::new(true));
    let peaks: Arc<Mutex<Peaks>> = Arc::default();
    spawn_watch(
        state,
        &run.id,
        ares.pid(),
        watching.clone(),
        peaks.clone(),
        too_hot.clone(),
    );

    let outcome = ares
        .wait_loaded(state, cancel, run.plan.load_timeout_seconds)
        .await;
    let outcome = match outcome {
        Ok(seconds) => {
            let entry = &mut run.results[index];
            entry.load_seconds = Some(seconds);
            entry.measured = ares.measured.clone();
            entry.context = crate::bench::config_number(&config, "context")
                .or_else(|| ares.measured.as_ref().and_then(|m| m.context));
            let (vram, ram) = usage_now(ares.pid()).await;
            entry.vram_after_load = vram;
            entry.ram_after_load = ram;
            entry.status = "testing".into();
            state.tests.put(state, run);
            run_tests(state, run, index, &ares.client, cancel).await
        }
        Err(error) => Err(error),
    };
    watching.store(false, Ordering::SeqCst);
    ares.stop(state).await;
    let entry = &mut run.results[index];
    entry.peaks = peaks.lock().unwrap().clone();
    if ares.measured.is_some() {
        entry.measured = ares.measured.clone();
    }
    entry.log_tail = ares.log_tail.clone();
    let excess = entry.log_tail.len().saturating_sub(LOG_TAIL_KEPT);
    entry.log_tail.drain(..excess);
    outcome
}

/// Every 2 s: the GPUs' highest temperature, power, VRAM and use, and the
/// RAM the test Ares holds; cancels the run when a GPU reaches the heat
/// limit of Settings → Test runs.
fn spawn_watch(
    state: &AppState,
    run_id: &str,
    pid: u32,
    watching: Arc<AtomicBool>,
    peaks: Arc<Mutex<Peaks>>,
    too_hot: Arc<Mutex<Option<String>>>,
) {
    let limits = state.store.snapshot().tests;
    let tests = state.tests.clone();
    let id = run_id.to_owned();
    tokio::spawn(async move {
        let mut sys = sysinfo::System::new().ok();
        let pid = sysinfo::Pid::from_u32(pid);
        while watching.load(Ordering::SeqCst) {
            let (gpus, ram, sys_back) = tokio::task::spawn_blocking(move || {
                let gpus = crate::stats::sample_gpus().0;
                let ram = sys.as_mut().and_then(|sys| {
                    sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
                    sys.process(pid).map(|p| p.memory())
                });
                (gpus, ram, sys)
            })
            .await
            .unwrap_or((Vec::new(), None, None));
            sys = sys_back;
            {
                let mut p = peaks.lock().unwrap();
                let max = |a: Option<f64>, b: Option<f64>| match (a, b) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (a, b) => a.or(b),
                };
                for gpu in &gpus {
                    p.temperature = max(p.temperature, gpu.temperature);
                    p.power_w = max(p.power_w, gpu.power_w);
                    p.utilization = max(p.utilization, gpu.utilization);
                }
                let vram: u64 = gpus.iter().filter_map(|g| g.memory_used).sum();
                if vram > 0 {
                    p.vram_used = Some(p.vram_used.unwrap_or(0).max(vram));
                }
                if let Some(ram) = ram {
                    p.ares_ram = Some(p.ares_ram.unwrap_or(0).max(ram));
                }
            }
            if limits.heat_guard {
                let limit = f64::from(limits.max_gpu_temp);
                if let Some(gpu) = gpus
                    .iter()
                    .find(|g| g.temperature.is_some_and(|t| t >= limit))
                {
                    *too_hot.lock().unwrap() = Some(format!(
                        "stopped by the heat safeguard: GPU {} ({}) reached {:.0} °C, the limit in Settings → Test runs is {limit:.0} °C",
                        gpu.index,
                        gpu.name,
                        gpu.temperature.unwrap_or(limit)
                    ));
                    tests.cancel(&id);
                    break;
                }
            }
            tokio::time::sleep(Duration::from_secs(2)).await;
        }
    });
}

/// VRAM in use on all GPUs and the RAM the process holds, now.
async fn usage_now(pid: u32) -> (Option<u64>, Option<u64>) {
    tokio::task::spawn_blocking(move || {
        let gpus = crate::stats::sample_gpus().0;
        let vram: u64 = gpus.iter().filter_map(|g| g.memory_used).sum();
        let pid = sysinfo::Pid::from_u32(pid);
        let ram = sysinfo::System::new().ok().and_then(|mut sys| {
            sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
            sys.process(pid).map(|p| p.memory())
        });
        ((vram > 0).then_some(vram), ram)
    })
    .await
    .unwrap_or((None, None))
}

/// The prompt tokens one request may hold: the context shared by the
/// parallel requests, less the replies the conversation holds and a margin
/// for the next question (prompts are counted with the chat template).
fn room(context: u64, parallel: u64, reply: u32) -> u64 {
    (context / parallel.max(1)).saturating_sub(u64::from(reply) + 512)
}

/// The size to use for `target` with `room` tokens: the target when it
/// fits, the room when it is only a little smaller, else none.
fn fit(target: u64, room: u64) -> Option<u64> {
    if target <= room {
        Some(target)
    } else if room as f64 >= target as f64 * (1.0 - TRIM_SHARE) {
        Some(room)
    } else {
        None
    }
}

async fn run_tests(
    state: &AppState,
    run: &mut Run,
    index: usize,
    client: &AresClient,
    cancel: &mut watch::Receiver<bool>,
) -> Result<()> {
    let plan = run.plan.clone();
    let sampling = plan.sampling.fields();
    let (id, context, parallel) = {
        let entry = &run.results[index];
        (
            entry.config_id.clone(),
            entry.context.unwrap_or(8192),
            entry.parallel,
        )
    };
    let tag = run.id.clone();
    // A short untimed reply, so one-time setup is not timed.
    client
        .benchmark(
            &id,
            &crate::bench::user_turn("Say hello."),
            16,
            false,
            &sampling,
        )
        .await
        .context("warm-up reply")?;
    // Set once Ares refuses a budget of thinking tokens: the model does not
    // think, so the later requests go without one.
    let mut no_budget = false;
    // The configuration's own budget holds where it is the smaller one.
    let own_budget = own_thinking_budget(&run.results[index].config);

    if plan.tests.speed {
        speed_test(state, run, index, client, cancel, &sampling).await?;
    }

    if plan.tests.concurrent && !*cancel.borrow() {
        if parallel < 2 {
            run.results[index].notes.push(
                "several at once left out: the configuration serves one request at a time (parallel 1)"
                    .into(),
            );
        } else {
            let space = room(context, parallel, plan.reply_tokens);
            let tokens = plan
                .prompt_sizes
                .first()
                .copied()
                .unwrap_or(4096)
                .min(space)
                .max(64);
            run.results[index].stage = format!("{parallel} requests at once");
            state.tests.put(state, run);
            let bench = Together {
                parallel,
                reply_tokens: plan.reply_tokens,
                sampling: sampling.clone(),
                tag: format!("{tag}-together"),
            };
            match crate::bench::concurrent(client, &id, &bench, tokens).await {
                Ok(result) => {
                    run.results[index].concurrent = Some(result);
                    run.results[index].concurrent_tokens = Some(tokens);
                }
                Err(error) => run.results[index]
                    .notes
                    .push(format!("several at once failed: {error:#}")),
            }
            state.tests.put(state, run);
        }
    }

    if plan.tests.recall {
        let space = room(context, 1, plan.recall_reply_tokens);
        let budget = recall_budget(plan.recall_reply_tokens);
        if let Some(note) = cut_budget_note("recall", budget, own_budget) {
            run.results[index].notes.push(note);
        }
        let budget = smaller_budget(budget, own_budget);
        for (target, tokens, longest) in recall_sizes(&plan.recall_sizes, space) {
            if tokens == 0 {
                run.results[index].notes.push(format!(
                    "recall at {target} tokens left out: the context of {context} holds prompts of up to {space} with a {}-token reply, and the longest of those is tested already",
                    plan.recall_reply_tokens
                ));
                continue;
            }
            if longest {
                run.results[index].notes.push(format!(
                    "recall at {target} tokens tested at {tokens}: the longest prompt the context of {context} holds with a {}-token reply",
                    plan.recall_reply_tokens
                ));
            }
            let text = match crate::bench::build_prompt(
                client,
                &id,
                &format!("{tag}-recall-{target}"),
                tokens,
            )
            .await
            {
                Ok((text, _)) => text,
                Err(error) => {
                    run.results[index]
                        .notes
                        .push(format!("recall at {tokens} tokens: {error:#}"));
                    continue;
                }
            };
            // Every depth's fact in the one prompt, each in a vault of its
            // own: the first question reads it, the others resume it from
            // the prompt cache.
            let facts: Vec<(u32, &str, String)> = plan
                .recall_depths
                .iter()
                .zip(VAULTS)
                .map(|(&depth, &vault)| (depth, vault, secret(&format!("{tag}-{target}-{depth}"))))
                .collect();
            let sentences: Vec<(u32, String)> = facts
                .iter()
                .map(|(depth, vault, code)| {
                    (
                        *depth,
                        format!("Remember this: the {vault} vault code is {code}."),
                    )
                })
                .collect();
            let notes = hide_all(&text, &sentences);
            for (depth, vault, code) in &facts {
                if *cancel.borrow() {
                    anyhow::bail!("cancelled");
                }
                run.results[index].stage = format!("recall, {tokens} tokens, {depth} % deep");
                state.tests.put(state, run);
                let result = recall(
                    client,
                    &id,
                    &notes,
                    vault,
                    code,
                    plan.recall_reply_tokens,
                    &sampling,
                    budget,
                    &mut no_budget,
                )
                .await;
                run.results[index].recall.push(RecallResult {
                    target,
                    longest,
                    depth: *depth,
                    ..result
                });
                state.tests.put(state, run);
            }
        }
    }

    if plan.tests.answers {
        for question in &plan.questions {
            if *cancel.borrow() {
                anyhow::bail!("cancelled");
            }
            run.results[index].stage = format!(
                "answer {} of {}",
                run.results[index].answers.len() + 1,
                plan.questions.len()
            );
            state.tests.put(state, run);
            let answer = ask(client, &id, question, plan.answer_tokens, &sampling).await;
            run.results[index].answers.push(answer);
            state.tests.put(state, run);
        }
    }

    if plan.tests.challenge {
        let (room, limited) = challenge_room(plan.challenge_tokens, context);
        if room < 4096 {
            run.results[index].notes.push(format!(
                "coding challenge left out: the context of {context} leaves no room for the file"
            ));
        } else {
            if limited {
                run.results[index].notes.push(format!(
                    "coding challenge limited to {room} tokens: what the context of {context} holds"
                ));
            }
            let fields = plan
                .challenge_sampling
                .as_ref()
                .map_or_else(|| sampling.clone(), Sampling::fields);
            let budget = challenge_budget(plan.challenge_thinking_tokens, room)
                .filter(|_| plan.challenge_thinking != Some(false));
            if let Some(note) = cut_budget_note("coding challenge", budget, own_budget) {
                run.results[index].notes.push(note);
            }
            let budget = smaller_budget(budget, own_budget);
            for attempt in 1..=plan.challenge_attempts.max(1) {
                if *cancel.borrow() {
                    anyhow::bail!("cancelled");
                }
                run.results[index].stage = format!(
                    "coding challenge, attempt {attempt} of {}",
                    plan.challenge_attempts.max(1)
                );
                state.tests.put(state, run);
                let result = challenge(
                    client,
                    &id,
                    attempt,
                    room,
                    &fields,
                    plan.challenge_thinking,
                    budget,
                    &mut no_budget,
                )
                .await;
                run.results[index].challenge.push(result);
                state.tests.put(state, run);
            }
        }
    }
    Ok(())
}

/// The speed test. Per size the prompt is read once (cold), then the warm
/// turn, then the other replies on top of the read prompt (`again`): reading
/// a prompt takes the same time every time, writing is what varies. With
/// `grow` the sizes are one text, each read on top of the one before from
/// the prompt cache, so the longest prompt is read once in all.
async fn speed_test(
    state: &AppState,
    run: &mut Run,
    index: usize,
    client: &AresClient,
    cancel: &mut watch::Receiver<bool>,
    sampling: &Value,
) -> Result<()> {
    let plan = run.plan.clone();
    let (id, context) = {
        let entry = &run.results[index];
        (entry.config_id.clone(), entry.context.unwrap_or(8192))
    };
    // Every request alone: the room is the whole context's. The warm turn
    // holds the prompt, the cold reply and its own reply.
    let replies = if plan.warm { 2 } else { 1 };
    let space = room(context, 1, plan.reply_tokens * replies);
    // The read before, as (tokens, seconds to read them whole), and the
    // text's number: a failed size starts a new text, read from nothing.
    let mut before: Option<(u64, f64)> = None;
    let mut text_number = 0;
    let grow = plan.grow != Some(false);
    for &target in &plan.prompt_sizes {
        if *cancel.borrow() {
            anyhow::bail!("cancelled");
        }
        let Some(tokens) = fit(target, space) else {
            run.results[index].notes.push(format!(
                "speed at {target} tokens left out: the context of {context} holds prompts of up to {space}"
            ));
            continue;
        };
        run.results[index].stage = format!("speed, {tokens} tokens");
        state.tests.put(state, run);
        let count = if target > 131_072 {
            plan.long_repeats
        } else {
            plan.repeats
        }
        .max(1);
        // The same texts for every configuration of the run.
        let text_tag = if grow {
            format!("{}-speed-{text_number}", run.id)
        } else {
            format!("{}-{target}", run.id)
        };
        let mut size = SizeResult {
            target,
            tokens,
            ..SizeResult::default()
        };
        let outcome = speed_size(
            client, &id, &plan, &text_tag, tokens, count, sampling, cancel, &mut size,
        )
        .await;
        let cold = size.runs.iter().find(|r| r.kind == "cold").cloned();
        let read = match (&cold, grow) {
            (Some(cold), true) => {
                let grown = before.filter(|_| cold.cached_tokens.unwrap_or(0) > 0);
                size.grown_from = grown.map(|(tokens, _)| tokens);
                grown_read_seconds(grown, cold)
            }
            (Some(cold), false) => cold.prompt_seconds,
            (None, _) => None,
        };
        summarize_size(&mut size, read);
        match outcome {
            Ok(()) => before = cold.and_then(|c| Some((c.prompt_tokens?, read?))),
            Err(error) => {
                if *cancel.borrow() {
                    run.results[index].speed.push(size);
                    anyhow::bail!("cancelled");
                }
                size.error = Some(format!("{error:#}"));
                before = None;
                text_number += 1;
            }
        }
        run.results[index].speed.push(size);
        state.tests.put(state, run);
    }
    Ok(())
}

/// One size of the speed test: the cold read, the warm turn and the other
/// replies, into `size.runs`. An error after the cold read ends the size
/// with what it has.
#[allow(clippy::too_many_arguments)]
async fn speed_size(
    client: &AresClient,
    id: &str,
    plan: &Plan,
    tag: &str,
    tokens: u64,
    count: u32,
    sampling: &Value,
    cancel: &watch::Receiver<bool>,
    size: &mut SizeResult,
) -> Result<()> {
    use crate::bench::{bench_run, next_turn, user_turn};
    let (text, _) = crate::bench::build_prompt(client, id, tag, tokens)
        .await
        .context("building the test prompt")?;
    let ask = |n: u32| SPEED_QUESTIONS[n as usize % SPEED_QUESTIONS.len()];
    let prompt = format!("{text}{}", ask(0));
    let reply = client
        .reply(id, &user_turn(&prompt), plan.reply_tokens, true, sampling)
        .await
        .context("cold reply")?;
    size.runs.push(bench_run("cold", &reply));
    // The warm turn right after the cold one, while the cache holds the end
    // of the cold prompt.
    if plan.warm {
        let warm = client
            .reply(
                id,
                &next_turn(&prompt, &reply, SPEED_WARM_QUESTION),
                plan.reply_tokens,
                true,
                sampling,
            )
            .await
            .context("warm reply")?;
        size.runs.push(bench_run("warm", &warm));
    }
    for n in 1..count {
        if *cancel.borrow() {
            anyhow::bail!("cancelled");
        }
        let again = client
            .reply(
                id,
                &user_turn(&format!("{text}{}", ask(n))),
                plan.reply_tokens,
                true,
                sampling,
            )
            .await
            .context("another reply")?;
        size.runs.push(bench_run("again", &again));
    }
    Ok(())
}

/// Seconds to read a prompt whole that was read on top of the one before
/// (`before`: its tokens and seconds): the part the cache gave, at the
/// earlier prompt's pace, plus the new tokens of this step. Rows Ares
/// computed again to resume from a checkpoint (replayed) are taken out of
/// the step. Without an earlier prompt, the step itself.
fn grown_read_seconds(before: Option<(u64, f64)>, cold: &BenchRun) -> Option<f64> {
    let step = cold.prompt_seconds?;
    let Some((earlier, earlier_seconds)) = before.filter(|(t, _)| *t > 0) else {
        return Some(step);
    };
    let total = cold.prompt_tokens?;
    let cached = cold.cached_tokens.unwrap_or(0).min(total);
    let new = total - cached;
    let computed = new + cold.replayed_tokens.unwrap_or(0);
    let step_new = if computed > 0 {
        step * new as f64 / computed as f64
    } else {
        step
    };
    let reused = cached.min(earlier) as f64 / earlier as f64;
    Some(earlier_seconds * reused + step_new)
}

/// The median and range of a size. `cold` reads the whole prompt in `read`
/// seconds; its writing is the median of the cold and `again` replies.
/// `warm` is the median of the warm turns.
fn summarize_size(size: &mut SizeResult, read: Option<f64>) {
    let writes: Vec<&BenchRun> = size
        .runs
        .iter()
        .filter(|r| r.kind == "cold" || r.kind == "again")
        .collect();
    let mut median = Vec::new();
    let mut low = Vec::new();
    let mut high = Vec::new();
    if let Some(cold) = size.runs.iter().find(|r| r.kind == "cold") {
        let values = |get: fn(&BenchRun) -> Option<f64>| -> Vec<f64> {
            writes.iter().filter_map(|r| get(r)).collect()
        };
        let pick = |values: Vec<f64>, high: bool| {
            values
                .into_iter()
                .reduce(|a, b| if (b > a) == high { b } else { a })
        };
        let base = BenchRun {
            kind: "cold".into(),
            prompt_tokens: cold.prompt_tokens,
            cached_tokens: cold.cached_tokens,
            replayed_tokens: cold.replayed_tokens,
            prompt_seconds: read,
            prompt_tps: match (cold.prompt_tokens, read) {
                (Some(tokens), Some(seconds)) if seconds > 0.0 => Some(tokens as f64 / seconds),
                _ => cold.prompt_tps,
            },
            generated: cold.generated,
            ..BenchRun::default()
        };
        median.push(BenchRun {
            decode_tps: crate::bench::median(values(|r| r.decode_tps)),
            drafts_accepted: crate::bench::median(values(|r| r.drafts_accepted)),
            ..base.clone()
        });
        for (list, high) in [(&mut low, false), (&mut high, true)] {
            list.push(BenchRun {
                decode_tps: pick(values(|r| r.decode_tps), high),
                drafts_accepted: pick(values(|r| r.drafts_accepted), high),
                ..base.clone()
            });
        }
    }
    let warm: Vec<BenchRun> = size
        .runs
        .iter()
        .filter(|r| r.kind == "warm")
        .cloned()
        .collect();
    median.extend(crate::bench::median_run("warm", &warm));
    low.extend(spread(&warm, false));
    high.extend(spread(&warm, true));
    size.median = median;
    size.low = low;
    size.high = high;
}

/// The recall sizes to test, as (asked, tokens, longest): a size the
/// context holds, or trims to; the first that does not fit is tested at the
/// longest prompt the context holds; later ones get 0 tokens (left out).
fn recall_sizes(sizes: &[u64], space: u64) -> Vec<(u64, u64, bool)> {
    let mut out = Vec::new();
    let mut used = BTreeSet::new();
    for &target in sizes {
        match fit(target, space) {
            Some(tokens) if used.insert(tokens) => out.push((target, tokens, false)),
            Some(_) => out.push((target, 0, false)),
            None if space >= 1024 && used.insert(space) => out.push((target, space, true)),
            None => out.push((target, 0, false)),
        }
    }
    out
}

/// A chat request with a budget of thinking tokens when `budget` is set: once
/// the thinking has spent it, Ares ends the thinking and the answer follows.
/// Ares refuses a budget for a model that does not think; the request then
/// goes again without one, and `refused` keeps the later requests from
/// trying. Returns the reply and the budget that was taken.
async fn chat_bounded(
    client: &AresClient,
    body: &Value,
    budget: Option<u32>,
    refused: &mut bool,
) -> Result<(Value, Option<u32>)> {
    if let Some(budget) = budget.filter(|_| !*refused) {
        let mut bounded = body.clone();
        bounded["reasoning_budget_tokens"] = json!(budget);
        match client.chat(&bounded).await {
            Err(error) if refuses_budget(&error) => *refused = true,
            reply => return reply.map(|r| (r, Some(budget))),
        }
    }
    client.chat(body).await.map(|r| (r, None))
}

/// Ares' refusal of a budget of thinking tokens: a 400 that names it.
fn refuses_budget(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    text.contains("400") && text.contains("reasoning_budget_tokens")
}

/// The challenge's budget of thinking tokens: as planned, but leaving room
/// for the file; none when too little is left to think in.
fn challenge_budget(planned: Option<u32>, room: u32) -> Option<u32> {
    planned
        .map(|b| b.min(room.saturating_sub(CHALLENGE_FILE_ROOM)))
        .filter(|b| *b >= 1024)
}

/// The recall test's budget of thinking tokens: the reply less the room for
/// the answer; none when too little is left to think in.
fn recall_budget(reply_tokens: u32) -> Option<u32> {
    reply_tokens
        .checked_sub(RECALL_ANSWER_ROOM)
        .filter(|b| *b >= RECALL_ANSWER_ROOM)
}

/// The budget of thinking tokens a configuration sets itself.
fn own_thinking_budget(config: &Config) -> Option<u32> {
    let own = config.options.get("reasoning-budget-tokens")?.as_u64()?;
    Some(u32::try_from(own).unwrap_or(u32::MAX))
}

/// The budget to send. A request's budget replaces the configuration's own,
/// so the smaller of the two is sent. Without one from the test none is, and
/// the configuration's own holds.
fn smaller_budget(test: Option<u32>, own: Option<u32>) -> Option<u32> {
    test.map(|test| own.map_or(test, |own| own.min(test)))
}

/// Says that a test gives less thinking than the configuration allows.
fn cut_budget_note(what: &str, test: Option<u32>, own: Option<u32>) -> Option<String> {
    let (test, own) = (test?, own?);
    (own > test).then(|| {
        format!(
            "{what}: thinking limited to {test} tokens, less than the configuration's own budget of {own}, to leave room for the answer"
        )
    })
}

/// The lowest (or highest) of each field over the runs of each kind.
fn spread(runs: &[BenchRun], high: bool) -> Vec<BenchRun> {
    let pick = |values: Vec<f64>| {
        values
            .into_iter()
            .reduce(|a, b| if (b > a) == high { b } else { a })
    };
    ["cold", "warm"]
        .into_iter()
        .filter_map(|kind| {
            let of: Vec<&BenchRun> = runs.iter().filter(|r| r.kind == kind).collect();
            if of.is_empty() {
                return None;
            }
            let field =
                |f: fn(&BenchRun) -> Option<f64>| pick(of.iter().filter_map(|r| f(r)).collect());
            Some(BenchRun {
                kind: kind.into(),
                prompt_tokens: of.first().and_then(|r| r.prompt_tokens),
                prompt_seconds: field(|r| r.prompt_seconds),
                prompt_tps: field(|r| r.prompt_tps),
                decode_tps: field(|r| r.decode_tps),
                drafts_accepted: field(|r| r.drafts_accepted),
                ..BenchRun::default()
            })
        })
        .collect()
}

/// The fact hidden for `tag`: a code no text or model knows.
fn secret(tag: &str) -> String {
    const WORDS: &[&str] = &[
        "amber", "basalt", "cobalt", "dahlia", "ember", "fjord", "garnet", "heron", "indigo",
        "juniper", "kestrel", "lichen", "magpie", "nectar", "obsidian", "pewter", "quartz",
        "russet", "saffron", "tundra", "umber", "verbena", "walnut", "yarrow", "zephyr",
    ];
    let hash = tag.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    });
    format!(
        "{}-{:04}",
        WORDS[(hash % WORDS.len() as u64) as usize],
        (hash >> 16) % 10_000
    )
}

/// Where a fact `depth` per cent into the notes of `text` goes, at a
/// sentence boundary: 0 is just after the heading line, 100 the end.
fn hiding_place(text: &str, depth: u32) -> usize {
    let start = text.find("\n\n").map_or(0, |n| n + 2);
    if depth >= 100 {
        return text.len();
    }
    let mut at = start + (text.len() - start) * depth as usize / 100;
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    text[start..at].rfind(". ").map_or(at, |n| start + n + 2)
}

/// The text with each `(depth, sentence)` put at its depth, measured on the
/// text without the others, in the order given where two share a place.
fn hide_all(text: &str, sentences: &[(u32, String)]) -> String {
    let mut places: Vec<(usize, usize)> = sentences
        .iter()
        .enumerate()
        .map(|(n, (depth, _))| (hiding_place(text, *depth), n))
        .collect();
    places.sort_unstable();
    let extra: usize = sentences.iter().map(|(_, s)| s.len() + 2).sum();
    let mut out = String::with_capacity(text.len() + extra);
    let mut from = 0;
    for (at, n) in places {
        out.push_str(&text[from..at]);
        from = at;
        if at == text.len() && !out.ends_with(' ') && !out.ends_with('\n') {
            out.push(' ');
        }
        out.push_str(&sentences[n].1);
        out.push(' ');
    }
    out.push_str(&text[from..]);
    out
}

fn message_text(reply: &Value, key: &str) -> String {
    reply
        .pointer(&format!("/choices/0/message/{key}"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned()
}

fn clip(text: &str) -> String {
    clip_to(text, REPLY_KEPT)
}

fn clip_to(text: &str, kept: usize) -> String {
    if text.len() <= kept {
        return text.to_owned();
    }
    let mut end = kept;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &text[..end])
}

/// Asks for the code of `vault` in `notes`, which hold every depth's fact.
/// The notes are the same for every question of a size, so only the first
/// reads them; the others resume from the prompt cache. Thinking gets a
/// budget that leaves room for the answer.
#[allow(clippy::too_many_arguments)]
async fn recall(
    client: &AresClient,
    id: &str,
    notes: &str,
    vault: &str,
    code: &str,
    reply_tokens: u32,
    sampling: &Value,
    budget: Option<u32>,
    no_budget: &mut bool,
) -> RecallResult {
    let prompt = format!(
        "{notes}\n\nWhat is the {vault} vault code given in the notes above? Reply with the code only."
    );
    let mut body = json!({
        "model": id,
        "messages": crate::bench::user_turn(&prompt),
        "max_tokens": reply_tokens,
        "cache_prompt": true,
    });
    if let (Some(body), Some(fields)) = (body.as_object_mut(), sampling.as_object()) {
        body.extend(fields.clone());
    }
    let mut result = RecallResult {
        expected: code.to_owned(),
        ..RecallResult::default()
    };
    match chat_bounded(client, &body, budget, no_budget).await {
        Ok((reply, _)) => {
            let content = message_text(&reply, "content");
            let reasoning = message_text(&reply, "reasoning_content");
            let wanted = code.to_lowercase();
            result.found = content.to_lowercase().contains(&wanted);
            result.found_in_reasoning = !result.found && reasoning.to_lowercase().contains(&wanted);
            result.reply = clip(content.trim());
            result.finish_reason = reply
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let run = crate::bench::bench_run("recall", &reply);
            result.prompt_tokens = run.prompt_tokens;
            result.cached_tokens = run.cached_tokens;
            result.generated = run.generated;
            result.prompt_seconds = run.prompt_seconds;
            result.prompt_tps = run.prompt_tps;
        }
        Err(error) => result.error = Some(format!("{error:#}")),
    }
    result
}

async fn ask(
    client: &AresClient,
    id: &str,
    question: &str,
    max_tokens: u32,
    sampling: &Value,
) -> Answer {
    let mut body = json!({
        "model": id,
        "messages": crate::bench::user_turn(question),
        "max_tokens": max_tokens,
        "cache_prompt": false,
    });
    if let (Some(body), Some(fields)) = (body.as_object_mut(), sampling.as_object()) {
        body.extend(fields.clone());
    }
    let started = std::time::Instant::now();
    let mut answer = Answer {
        question: question.to_owned(),
        ..Answer::default()
    };
    match client.chat(&body).await {
        Ok(reply) => {
            answer.reply = clip(message_text(&reply, "content").trim());
            answer.reasoning = clip(message_text(&reply, "reasoning_content").trim());
            answer.finish_reason = reply
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let run = crate::bench::bench_run("answer", &reply);
            answer.generated = run.generated;
            answer.decode_tps = run.decode_tps;
            answer.prompt_seconds = run.prompt_seconds;
        }
        Err(error) => answer.error = Some(format!("{error:#}")),
    }
    answer.seconds = started.elapsed().as_secs_f64();
    answer
}

/// One attempt at the coding challenge.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ChallengeResult {
    pub attempt: u32,
    pub version: String,
    /// Tokens the reply could take, thinking included.
    pub room: u32,
    /// The HTML file taken from the reply, whole; empty when none was found.
    pub html: String,
    /// A closing `</html>`: the file was not cut off.
    pub complete: bool,
    /// The file was found in the thinking, not the reply.
    #[serde(default)]
    pub from_thinking: bool,
    /// `enable_thinking` as sent; `None` was the model's own.
    #[serde(default)]
    pub thinking: Option<bool>,
    /// The budget of thinking tokens Ares took; none when none was sent or
    /// the model does not think.
    #[serde(default)]
    pub thinking_budget: Option<u32>,
    /// The reply around the file and the thinking, cut to 6,000 characters.
    pub reply: String,
    pub reasoning: String,
    pub finish_reason: Option<String>,
    pub generated: Option<u64>,
    pub decode_tps: Option<f64>,
    pub prompt_seconds: Option<f64>,
    pub seconds: f64,
    pub error: Option<String>,
    /// The user's judgement, once given.
    #[serde(default)]
    pub verdict: Option<Verdict>,
}

/// The user's judgement of one attempt.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Verdict {
    /// 0 to 5.
    pub score: Option<u8>,
    /// Per element of `CHALLENGE_ELEMENTS`: it really works.
    #[serde(default)]
    pub works: BTreeMap<String, bool>,
    #[serde(default)]
    pub note: String,
    #[serde(default)]
    pub at: u64,
}

/// The HTML file in a reply: a ```html block, else from `<!DOCTYPE` or
/// `<html` to `</html>` (or the end, when it was cut off).
pub fn extract_html(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if let Some(start) = lower.find("```html") {
        let body = start + "```html".len();
        let body = text[body..].find('\n').map_or(body, |n| body + n + 1);
        let end = text[body..].find("```").map_or(text.len(), |n| body + n);
        let html = text[body..end].trim();
        if !html.is_empty() {
            return Some(html.to_owned());
        }
    }
    let start = lower.find("<!doctype").or_else(|| lower.find("<html"))?;
    let end = lower[start..]
        .rfind("</html>")
        .map_or(text.len(), |n| start + n + "</html>".len());
    Some(text[start..end].trim().to_owned())
}

/// Script characters a file needs, beside spaces and dots, to be more than
/// an outline such as `<script>...</script>`.
const CHALLENGE_SCRIPT_MIN: usize = 200;

/// Whether a file has code to run, not only an outline of where it goes.
fn has_script(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    let mut code = 0;
    let mut at = 0;
    while let Some(open) = lower[at..].find("<script") {
        let body = lower[at + open..]
            .find('>')
            .map_or(lower.len(), |n| at + open + n + 1);
        let end = lower[body..]
            .find("</script>")
            .map_or(lower.len(), |n| body + n);
        code += html[body..end]
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '.' && *c != '…')
            .count();
        at = end;
    }
    code >= CHALLENGE_SCRIPT_MIN
}

/// The last file in a model's thinking that has code: a model drafts and
/// revises there, and may sketch an outline first.
fn last_file_in_thinking(reasoning: &str) -> Option<String> {
    let lower = reasoning.to_ascii_lowercase();
    let mut starts: Vec<usize> = lower.match_indices("<!doctype").map(|(i, _)| i).collect();
    if starts.is_empty() {
        starts = lower.match_indices("<html").map(|(i, _)| i).collect();
    }
    starts.iter().rev().find_map(|&start| {
        let end = lower[start..]
            .find("</html>")
            .map_or(reasoning.len(), |n| start + n + "</html>".len());
        let html = reasoning[start..end].trim();
        has_script(html).then(|| html.to_owned())
    })
}

/// The HTML file of a challenge reply, whether it came from the thinking,
/// and the reply with the file replaced by a marker.
fn split_challenge_reply(content: &str, reasoning: &str) -> (String, bool, String) {
    if let Some(html) = extract_html(content) {
        let reply = content.replace(&html, "[the HTML file]").trim().to_owned();
        return (html, false, reply);
    }
    // A model that drafts the file while thinking and never hands it over:
    // keep its last draft with code, marked, so it can still be watched.
    let html = last_file_in_thinking(reasoning);
    let from_thinking = html.is_some();
    (
        html.unwrap_or_default(),
        from_thinking,
        content.trim().to_owned(),
    )
}

/// The reply room for the challenge on a context: as asked, or the larger
/// of 32,768 tokens and a quarter of the context; never more than the
/// context holds beside the prompt.
fn challenge_room(asked: Option<u32>, context: u64) -> (u32, bool) {
    let wanted = asked.map_or_else(|| 32_768u64.max(context / 4), u64::from);
    let holds = context.saturating_sub(1024);
    (wanted.min(holds) as u32, wanted > holds)
}

/// One attempt at the coding challenge. With a budget, the thinking ends
/// once it has spent it and the file follows, instead of a reply cut off
/// while still thinking.
#[allow(clippy::too_many_arguments)]
async fn challenge(
    client: &AresClient,
    id: &str,
    attempt: u32,
    room: u32,
    sampling: &Value,
    thinking: Option<bool>,
    budget: Option<u32>,
    no_budget: &mut bool,
) -> ChallengeResult {
    let mut body = json!({
        "model": id,
        "messages": crate::bench::user_turn(CHALLENGE_PROMPT),
        "max_tokens": room,
        "cache_prompt": false,
    });
    if let (Some(body), Some(fields)) = (body.as_object_mut(), sampling.as_object()) {
        body.extend(fields.clone());
    }
    if let Some(on) = thinking {
        body["chat_template_kwargs"] = json!({ "enable_thinking": on });
    }
    let started = std::time::Instant::now();
    let mut result = ChallengeResult {
        attempt,
        version: CHALLENGE_VERSION.into(),
        room,
        thinking,
        ..ChallengeResult::default()
    };
    match chat_bounded(client, &body, budget, no_budget).await {
        Ok((reply, taken)) => {
            result.thinking_budget = taken;
            let content = message_text(&reply, "content");
            let reasoning = message_text(&reply, "reasoning_content");
            let (html, from_thinking, reply_text) = split_challenge_reply(&content, &reasoning);
            result.complete = html.to_ascii_lowercase().contains("</html>");
            result.reply = clip(&reply_text);
            result.from_thinking = from_thinking;
            result.html = html;
            // All of it: where a long attempt's tokens went is the point.
            result.reasoning = clip_to(reasoning.trim(), CHALLENGE_THINKING_KEPT);
            result.finish_reason = reply
                .pointer("/choices/0/finish_reason")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let run = crate::bench::bench_run("challenge", &reply);
            result.generated = run.generated;
            result.decode_tps = run.decode_tps;
            result.prompt_seconds = run.prompt_seconds;
        }
        Err(error) => result.error = Some(format!("{error:#}")),
    }
    result.seconds = started.elapsed().as_secs_f64();
    result
}

impl TestBench {
    /// Keeps the user's judgement of one challenge attempt.
    pub fn judge(
        &self,
        state: &AppState,
        id: &str,
        config_id: &str,
        attempt: u32,
        mut verdict: Verdict,
    ) -> Result<Run> {
        if verdict.score.is_some_and(|s| s > 5) {
            anyhow::bail!("score is from 0 to 5");
        }
        if let Some(key) = verdict
            .works
            .keys()
            .find(|k| !CHALLENGE_ELEMENTS.contains(&k.as_str()))
        {
            anyhow::bail!(
                "'{key}' is not an element; they are {}",
                CHALLENGE_ELEMENTS.join(", ")
            );
        }
        if verdict.note.len() > 20_000 {
            anyhow::bail!("a note is at most 20,000 characters");
        }
        verdict.at = now_secs();
        self.change(state, id, |run| {
            let entry = run
                .results
                .iter_mut()
                .find(|r| r.config_id == config_id)
                .and_then(|r| r.challenge.iter_mut().find(|c| c.attempt == attempt))
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "run '{id}' has no challenge attempt {attempt} of '{config_id}'"
                    )
                })?;
            entry.verdict = Some(verdict);
            Ok(())
        })
    }
}

/// The mean of the scores given to a result's challenge attempts.
fn challenge_score(result: &ConfigResult) -> Option<f64> {
    let scores: Vec<f64> = result
        .challenge
        .iter()
        .filter_map(|c| c.verdict.as_ref()?.score)
        .map(f64::from)
        .collect();
    (!scores.is_empty()).then(|| scores.iter().sum::<f64>() / scores.len() as f64)
}

// ---------------------------------------------------------------------------
// Comparing runs

/// One row of a comparison: a configuration of a run at one prompt size
/// (or its load alone, when the speed test was not run).
#[derive(Debug, Clone, Default, Serialize)]
pub struct Row {
    pub run_id: String,
    pub run_name: String,
    pub run_at: u64,
    pub config_id: String,
    pub config_name: String,
    pub model: String,
    pub quant: Option<String>,
    pub build: Option<String>,
    pub status: String,
    pub context: Option<u64>,
    pub load_seconds: Option<f64>,
    /// VRAM Ares took, as it logged.
    pub vram_taken: Option<u64>,
    pub vram_after_load: Option<u64>,
    pub ram_peak: Option<u64>,
    pub prompt_tokens: Option<u64>,
    pub reading_tps: Option<f64>,
    pub reading_low: Option<f64>,
    pub reading_high: Option<f64>,
    pub first_token: Option<f64>,
    pub warm_first_token: Option<f64>,
    pub writing_tps: Option<f64>,
    pub writing_low: Option<f64>,
    pub writing_high: Option<f64>,
    pub drafts_accepted: Option<f64>,
    pub together_tps: Option<f64>,
    pub recall_found: Option<usize>,
    pub recall_total: Option<usize>,
    /// The mean of the scores given to the coding challenge, and attempts.
    pub challenge_score: Option<f64>,
    pub challenge_attempts: Option<usize>,
    pub peak_temperature: Option<f64>,
    pub error: Option<String>,
}

/// The rows of the runs given, what differs between their configurations
/// and environments, and warnings about comparing unlike plans.
pub fn compare(runs: &[Run]) -> Value {
    let mut rows = Vec::new();
    for run in runs {
        for r in &run.results {
            let found = r.recall.iter().filter(|x| x.found).count();
            let base = Row {
                run_id: run.id.clone(),
                run_name: run.name.clone(),
                run_at: run.created_at,
                config_id: r.config_id.clone(),
                config_name: r.config_name.clone(),
                model: file_name(&r.model),
                quant: r.quant.clone(),
                build: r.build.as_ref().map(|b| b.label()),
                status: r.status.clone(),
                context: r.context,
                load_seconds: r.load_seconds,
                vram_taken: r.measured.as_ref().and_then(|m| m.taken),
                vram_after_load: r.vram_after_load,
                ram_peak: r.peaks.ares_ram,
                together_tps: r.concurrent.as_ref().and_then(|c| c.delivered_tps),
                recall_found: (!r.recall.is_empty()).then_some(found),
                recall_total: (!r.recall.is_empty()).then_some(r.recall.len()),
                challenge_score: challenge_score(r),
                challenge_attempts: (!r.challenge.is_empty()).then_some(r.challenge.len()),
                peak_temperature: r.peaks.temperature,
                error: r.error.clone(),
                ..Row::default()
            };
            if r.speed.is_empty() {
                rows.push(base);
                continue;
            }
            for size in &r.speed {
                let of =
                    |list: &[BenchRun], kind: &str| list.iter().find(|m| m.kind == kind).cloned();
                let cold = of(&size.median, "cold").unwrap_or_default();
                let warm = of(&size.median, "warm");
                let low = of(&size.low, "cold").unwrap_or_default();
                let high = of(&size.high, "cold").unwrap_or_default();
                rows.push(Row {
                    prompt_tokens: cold.prompt_tokens.or(Some(size.tokens)),
                    reading_tps: cold.prompt_tps,
                    reading_low: low.prompt_tps,
                    reading_high: high.prompt_tps,
                    first_token: cold.prompt_seconds,
                    warm_first_token: warm.and_then(|w| w.prompt_seconds),
                    writing_tps: cold.decode_tps,
                    writing_low: low.decode_tps,
                    writing_high: high.decode_tps,
                    drafts_accepted: cold.drafts_accepted,
                    error: size.error.clone().or_else(|| base.error.clone()),
                    ..base.clone()
                });
            }
        }
    }
    json!({
        "rows": rows,
        "differences": differences(runs),
        "warnings": warnings(runs),
    })
}

/// The settings that are not the same for every configuration compared,
/// and the environments (build, machine, VRAM limit) when they differ.
fn differences(runs: &[Run]) -> Value {
    let results: Vec<(&Run, &ConfigResult)> = runs
        .iter()
        .flat_map(|run| run.results.iter().map(move |r| (run, r)))
        .collect();
    let mut keys: BTreeSet<String> = BTreeSet::new();
    for (_, r) in &results {
        keys.extend(r.config.options.keys().cloned());
    }
    let mut columns: Vec<(String, Vec<Value>)> = vec![
        (
            "model".into(),
            results
                .iter()
                .map(|(_, r)| json!(file_name(&r.model)))
                .collect(),
        ),
        (
            "build".into(),
            results
                .iter()
                .map(|(_, r)| json!(r.build.as_ref().map(|b| b.label())))
                .collect(),
        ),
        (
            "machine".into(),
            results
                .iter()
                .map(|(run, _)| json!(run.hardware_fingerprint))
                .collect(),
        ),
        (
            "VRAM limit".into(),
            results
                .iter()
                .map(|(run, _)| json!(run.vram_limit))
                .collect(),
        ),
        (
            "sampling".into(),
            results
                .iter()
                .map(|(run, _)| json!(run.plan.sampling.label()))
                .collect(),
        ),
    ];
    for key in keys {
        if key == "cache" {
            continue;
        }
        columns.push((
            key.clone(),
            results
                .iter()
                .map(|(_, r)| r.config.options.get(&key).cloned().unwrap_or(Value::Null))
                .collect(),
        ));
    }
    let differing: Vec<Value> = columns
        .into_iter()
        .filter(|(_, values)| values.windows(2).any(|w| w[0] != w[1]))
        .map(|(key, values)| json!({ "key": key, "values": values }))
        .collect();
    json!({
        "columns": results
            .iter()
            .map(|(run, r)| json!({ "run_id": run.id, "run_name": run.name, "config_id": r.config_id }))
            .collect::<Vec<_>>(),
        "rows": differing,
    })
}

fn warnings(runs: &[Run]) -> Vec<String> {
    let mut out = Vec::new();
    let plans: BTreeSet<String> = runs
        .iter()
        .map(|r| match &r.plan.version {
            Some(v) => v.clone(),
            None => "a custom plan".into(),
        })
        .collect();
    if plans.len() > 1 {
        out.push(format!(
            "The runs followed different plans ({}); prompt sizes, repeats or questions may differ.",
            plans.into_iter().collect::<Vec<_>>().join(", ")
        ));
    }
    out.extend(custom_plan_warnings(runs));
    let sampling: BTreeSet<String> = runs.iter().map(|r| r.plan.sampling.label()).collect();
    if sampling.len() > 1 {
        out.push(
            "The runs sampled differently; writing speed with a drafter depends on sampling."
                .into(),
        );
    }
    let machines: BTreeSet<&str> = runs
        .iter()
        .map(|r| r.hardware_fingerprint.as_str())
        .collect();
    if machines.len() > 1 {
        out.push("The runs were on different machines or drivers.".into());
    }
    out
}

/// What differs between the custom plans compared. A standard plan's
/// version says it for the standard ones.
fn custom_plan_warnings(runs: &[Run]) -> Vec<String> {
    let plans: Vec<&Plan> = runs
        .iter()
        .map(|r| &r.plan)
        .filter(|p| p.version.is_none())
        .collect();
    // Whether the plans that ran a test disagree on something of it.
    let differs = |ran: fn(&Tests) -> bool, get: fn(&Plan) -> Value| {
        let mut values = plans.iter().filter(|p| ran(&p.tests)).map(|p| get(p));
        values
            .next()
            .is_some_and(|first| values.any(|value| value != first))
    };
    let mut out = Vec::new();
    // Older runs have no `grow`: they measured speed and recall differently.
    let method = |p: &Plan| json!(p.grow.is_some());
    if differs(|t| t.speed || t.recall, method) {
        out.push(
            "Some of these custom runs are from before each prompt was read once: they read it again for every reply and recall question, and forced replies past their end. Their speed and recall are not measured alike."
                .into(),
        );
    }
    let fields: [(&str, bool); 7] = [
        (
            "prompt sizes",
            differs(|t| t.speed || t.concurrent, |p| json!(p.prompt_sizes)),
        ),
        (
            "reply length",
            differs(|t| t.speed || t.concurrent, |p| json!(p.reply_tokens)),
        ),
        (
            "replies per size",
            differs(|t| t.speed, |p| json!([p.repeats, p.long_repeats, p.warm])),
        ),
        (
            "how the sizes are read (one growing text, or each from nothing)",
            differs(|t| t.speed, |p| json!(p.grow == Some(true))),
        ),
        (
            "recall sizes, depths or reply room",
            differs(
                |t| t.recall,
                |p| json!([p.recall_sizes, p.recall_depths, p.recall_reply_tokens]),
            ),
        ),
        (
            "questions or answer length",
            differs(|t| t.answers, |p| json!([p.questions, p.answer_tokens])),
        ),
        (
            "coding challenge room or thinking",
            differs(
                |t| t.challenge,
                |p| {
                    json!([
                        p.challenge_tokens,
                        p.challenge_thinking,
                        p.challenge_thinking_tokens
                    ])
                },
            ),
        ),
    ];
    let named: Vec<&str> = fields
        .iter()
        .filter(|(_, differ)| *differ)
        .map(|(name, _)| *name)
        .collect();
    if !named.is_empty() {
        out.push(format!("The custom plans differ in: {}.", named.join("; ")));
    }
    out
}

/// The comparison as CSV, one line per row.
pub fn compare_csv(runs: &[Run]) -> String {
    let value = compare(runs);
    let rows = value["rows"].as_array().cloned().unwrap_or_default();
    const COLUMNS: &[&str] = &[
        "run_id",
        "run_name",
        "run_at",
        "config_id",
        "config_name",
        "model",
        "quant",
        "build",
        "status",
        "context",
        "load_seconds",
        "vram_taken",
        "vram_after_load",
        "ram_peak",
        "prompt_tokens",
        "reading_tps",
        "reading_low",
        "reading_high",
        "first_token",
        "warm_first_token",
        "writing_tps",
        "writing_low",
        "writing_high",
        "drafts_accepted",
        "together_tps",
        "recall_found",
        "recall_total",
        "challenge_score",
        "challenge_attempts",
        "peak_temperature",
        "error",
    ];
    let mut out = COLUMNS.join(",");
    out.push('\n');
    for row in rows {
        let line: Vec<String> = COLUMNS
            .iter()
            .map(|c| match &row[*c] {
                Value::Null => String::new(),
                Value::String(s) => csv_field(s),
                other => other.to_string(),
            })
            .collect();
        out.push_str(&line.join(","));
        out.push('\n');
    }
    out
}

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_keeps_what_the_user_changed_meanwhile() {
        let run = |name: &str, verdict: Option<Verdict>| Run {
            name: name.into(),
            results: vec![ConfigResult {
                config_id: "a".into(),
                challenge: vec![ChallengeResult {
                    attempt: 1,
                    verdict,
                    ..ChallengeResult::default()
                }],
                ..ConfigResult::default()
            }],
            ..Run::default()
        };
        let verdict = Verdict {
            score: Some(4),
            ..Verdict::default()
        };
        let kept = run("Renamed", Some(verdict.clone()));
        let mut progress = run("As started", None);
        progress.stage = "2 of 2".into();
        take_edits(&mut progress, &kept);
        assert_eq!(progress.name, "Renamed");
        assert_eq!(progress.stage, "2 of 2");
        assert_eq!(progress.results[0].challenge[0].verdict, Some(verdict));
    }

    #[test]
    fn a_prompt_a_little_over_the_room_is_trimmed_and_a_larger_one_left_out() {
        assert_eq!(fit(4096, 8000), Some(4096));
        // "1M" on a 1,048,576-token context: the room less the reply.
        let space = room(MAX_PROMPT, 1, 256);
        assert_eq!(fit(MAX_PROMPT, space), Some(space));
        assert_eq!(fit(MAX_PROMPT, 524_288), None);
        // Parallel requests share the context.
        assert_eq!(room(65536, 4, 256), 16384 - 768);
        // A 128K prompt in a 128K context with the warm turn: the prompt,
        // the cold reply and the warm reply all fit.
        let space = room(131_072, 1, 2 * 256);
        assert_eq!(fit(131_072, space), Some(130_048));
    }

    #[test]
    fn the_facts_are_hidden_at_the_depths_asked_for() {
        let text = "Test t. Notes for later:\n\nOne two three. Four five six. Seven eight nine. Ten eleven twelve.";
        let one = |depth| hide_all(text, &[(depth, "SECRET.".to_owned())]);
        let at = |depth| one(depth).find("SECRET.").unwrap();
        assert_eq!(at(0), text.find("\n\n").unwrap() + 2);
        assert!(at(25) < at(50) && at(50) < at(75) && at(75) < at(100));
        assert!(one(100).ends_with("SECRET. "));
        // At a sentence boundary.
        let mid = one(50);
        assert!(mid[..mid.find("SECRET.").unwrap()].ends_with(". "));
        // All of them in one text, in depth order, the text kept whole.
        let facts: Vec<(u32, String)> = [0, 25, 50, 75, 100]
            .iter()
            .map(|&d| (d, format!("FACT{d}.")))
            .collect();
        let all = hide_all(text, &facts);
        let places: Vec<usize> = facts
            .iter()
            .map(|(_, s)| all.find(s.as_str()).unwrap())
            .collect();
        assert!(places.windows(2).all(|w| w[0] < w[1]), "{all}");
        let mut left = all.clone();
        for (_, s) in &facts {
            left = left.replacen(&format!("{s} "), "", 1);
        }
        assert_eq!(left.trim_end(), text);
        // The same tag hides the same code; another tag another.
        assert_eq!(secret("a"), secret("a"));
        assert_ne!(secret("a-0"), secret("a-25"));
    }

    #[test]
    fn a_recall_size_that_does_not_fit_is_tested_at_the_longest_prompt_once() {
        // 116K context with a 2K reply: 16K fits, 128K becomes the longest
        // that fits, and 1M is then left out.
        let space = room(116_736, 1, 2048);
        assert_eq!(
            recall_sizes(&[16384, 131_072, MAX_PROMPT], space),
            vec![
                (16384, 16384, false),
                (131_072, space, true),
                (MAX_PROMPT, 0, false)
            ]
        );
        // A size trimmed to the room is the same prompt as the longest.
        let space = room(MAX_PROMPT, 1, 2048);
        assert_eq!(
            recall_sizes(&[MAX_PROMPT], space),
            vec![(MAX_PROMPT, space, false)]
        );
        // A context too small for any recall prompt.
        assert_eq!(recall_sizes(&[16384], 512), vec![(16384, 0, false)]);
    }

    fn cold(tokens: u64, cached: u64, replayed: u64, seconds: f64) -> BenchRun {
        BenchRun {
            kind: "cold".into(),
            prompt_tokens: Some(tokens),
            cached_tokens: Some(cached),
            replayed_tokens: Some(replayed),
            prompt_seconds: Some(seconds),
            ..BenchRun::default()
        }
    }

    #[test]
    fn a_prompt_read_on_top_of_a_smaller_one_counts_both_steps() {
        // Read from nothing: the step itself.
        assert_eq!(grown_read_seconds(None, &cold(4096, 0, 0, 2.0)), Some(2.0));
        // 16K on top of 4K, all 4K from the cache: 2 s + 6 s.
        assert_eq!(
            grown_read_seconds(Some((4096, 2.0)), &cold(16384, 4096, 0, 6.0)),
            Some(8.0)
        );
        // Resumed from a checkpoint at 2K: 2K of the 4K replayed. The step
        // computed 14K rows, of which 12K are the new tokens.
        let read = grown_read_seconds(Some((4096, 2.0)), &cold(16384, 4096, 2048, 7.0)).unwrap();
        assert!(
            (read - (2.0 + 7.0 * 12288.0 / 14336.0)).abs() < 1e-9,
            "{read}"
        );
        // The cache gave only half of the earlier prompt.
        let read = grown_read_seconds(Some((4096, 2.0)), &cold(16384, 2048, 0, 7.0)).unwrap();
        assert!((read - 8.0).abs() < 1e-9, "{read}");
    }

    #[test]
    fn a_sizes_writing_is_the_median_of_its_replies_and_its_reading_the_whole_read() {
        let reply = |kind: &str, decode: f64| BenchRun {
            kind: kind.into(),
            prompt_tokens: Some(16384),
            prompt_seconds: Some(0.1),
            decode_tps: Some(decode),
            ..BenchRun::default()
        };
        let mut size = SizeResult {
            runs: vec![
                BenchRun {
                    decode_tps: Some(40.0),
                    ..cold(16384, 4096, 0, 6.0)
                },
                reply("warm", 39.0),
                reply("again", 44.0),
                reply("again", 42.0),
            ],
            ..SizeResult::default()
        };
        summarize_size(&mut size, Some(8.192));
        let median = &size.median[0];
        assert_eq!(median.kind, "cold");
        assert_eq!(median.prompt_seconds, Some(8.192));
        assert_eq!(median.prompt_tps, Some(2000.0));
        assert_eq!(median.decode_tps, Some(42.0));
        assert_eq!(size.low[0].decode_tps, Some(40.0));
        assert_eq!(size.high[0].decode_tps, Some(44.0));
        assert_eq!(size.median[1].kind, "warm");
        assert_eq!(size.median[1].decode_tps, Some(39.0));
    }

    #[test]
    fn a_thinking_budget_leaves_room_for_the_answer() {
        assert_eq!(challenge_budget(Some(16384), 32768), Some(16384));
        // A small room: what is left after the file.
        assert_eq!(challenge_budget(Some(16384), 15360), Some(7168));
        assert_eq!(challenge_budget(Some(16384), 8192), None);
        assert_eq!(challenge_budget(None, 65536), None);
        // Ares' refusal for a model that does not think is recognised.
        let refusal = anyhow::anyhow!(
            "Ares /v1/chat/completions returned 400 Bad Request: {{\"error\":{{\"param\":\"reasoning_budget_tokens\",\"message\":\"a budget of thinking tokens is for a model that thinks\"}}}}"
        );
        assert!(refuses_budget(&refusal));
        assert!(!refuses_budget(&anyhow::anyhow!(
            "returned 503 Service Unavailable"
        )));
    }

    #[test]
    fn a_configurations_own_thinking_budget_holds_where_it_is_smaller() {
        let config = |options: Value| -> Config {
            serde_json::from_value(json!({
                "id": "c", "name": "c", "model": "/m.gguf", "options": options
            }))
            .unwrap()
        };
        let own = own_thinking_budget(&config(json!({ "reasoning-budget-tokens": 1024 })));
        assert_eq!(own, Some(1024));
        assert_eq!(own_thinking_budget(&config(json!({}))), None);
        assert_eq!(recall_budget(2048), Some(1536));
        assert_eq!(recall_budget(600), None);
        assert_eq!(smaller_budget(Some(1536), own), Some(1024));
        assert_eq!(cut_budget_note("recall", Some(1536), own), None);
        // A larger one is cut, with a note.
        assert_eq!(smaller_budget(Some(1536), Some(8192)), Some(1536));
        let note = cut_budget_note("recall", Some(1536), Some(8192)).unwrap();
        assert!(note.contains("1536") && note.contains("8192"), "{note}");
        assert_eq!(smaller_budget(Some(1536), None), Some(1536));
        // No budget from the test: none is sent, and the own one holds.
        assert_eq!(smaller_budget(None, own), None);
    }

    #[test]
    fn custom_runs_measured_or_planned_differently_are_told_apart() {
        let run = |change: fn(&mut Plan)| -> Run {
            let request = RunRequest {
                kind: Kind::Custom,
                ..RunRequest::default()
            };
            let mut plan = Plan::from_request(&request).unwrap();
            change(&mut plan);
            Run {
                plan,
                ..Run::default()
            }
        };
        let now = run(|_| {});
        assert!(warnings(&[now.clone(), run(|_| {})]).is_empty());
        // A run kept from before has no `grow` in its file.
        let mut old = serde_json::to_value(&now.plan).unwrap();
        old.as_object_mut().unwrap().remove("grow");
        let old = Run {
            plan: serde_json::from_value(old).unwrap(),
            ..Run::default()
        };
        let text = warnings(&[old, now.clone()]).join("\n");
        assert!(text.contains("not measured alike"), "{text}");
        let text = warnings(&[now.clone(), run(|p| p.grow = Some(false))]).join("\n");
        assert!(text.contains("each from nothing"), "{text}");
        assert!(!text.contains("not measured alike"), "{text}");
        // A field of a test that was not run does not matter.
        let other = run(|p| {
            p.tests.answers = false;
            p.questions = vec!["Other?".into()];
        });
        assert!(warnings(&[now, other]).is_empty());
    }

    #[test]
    fn a_standard_run_keeps_its_plan_and_a_custom_one_is_checked() {
        let request = RunRequest {
            kind: Kind::Standard,
            prompt_sizes: Some(vec![100]),
            tests: Some(Tests {
                speed: true,
                concurrent: false,
                recall: false,
                answers: false,
                challenge: false,
            }),
            ..RunRequest::default()
        };
        let plan = Plan::from_request(&request).unwrap();
        assert_eq!(plan.version.as_deref(), Some(STANDARD_VERSION));
        assert_eq!(*plan.prompt_sizes.last().unwrap(), MAX_PROMPT);
        assert!(!plan.tests.recall);
        assert_eq!(plan.sampling, Sampling::default());

        let custom = RunRequest {
            kind: Kind::Custom,
            ..request
        };
        assert!(
            Plan::from_request(&custom).is_err(),
            "100 tokens is too few"
        );
        let custom = RunRequest {
            prompt_sizes: Some(vec![16384, 4096, 4096]),
            recall_depths: Some(vec![50, 0]),
            sampling: Some(Sampling::Config),
            ..custom
        };
        let plan = Plan::from_request(&custom).unwrap();
        assert_eq!(plan.prompt_sizes, vec![4096, 16384]);
        assert_eq!(plan.recall_depths, vec![0, 50]);
        assert_eq!(plan.version, None);
        assert_eq!(plan.sampling.fields(), json!({}));
        // The prompt grows and the challenge thinks within a budget unless
        // asked otherwise; replies over 128K follow the repeats.
        assert_eq!(plan.grow, Some(true));
        assert_eq!(plan.challenge_thinking_tokens, Some(CHALLENGE_THINKING));
        assert_eq!(plan.long_repeats, plan.repeats);
        let custom = RunRequest {
            grow: Some(false),
            challenge_thinking_tokens: Some(0),
            ..custom
        };
        let plan = Plan::from_request(&custom).unwrap();
        assert_eq!(plan.grow, Some(false));
        assert_eq!(plan.challenge_thinking_tokens, None);
        let custom = RunRequest {
            challenge_thinking_tokens: Some(100),
            ..custom
        };
        assert!(Plan::from_request(&custom).is_err());
    }

    #[test]
    fn the_html_file_is_taken_from_a_reply() {
        let fenced = "Sure.\n\n```html\n<!DOCTYPE html>\n<html></html>\n```\nEnjoy.";
        assert_eq!(
            extract_html(fenced).unwrap(),
            "<!DOCTYPE html>\n<html></html>"
        );
        let bare = "Here: <!doctype html><html><body></body></html> done";
        assert_eq!(
            extract_html(bare).unwrap(),
            "<!doctype html><html><body></body></html>"
        );
        // Cut off: from the start to the end, and not complete.
        let cut = "```html\n<html><body><script>let a = 1;";
        assert_eq!(extract_html(cut).unwrap(), "<html><body><script>let a = 1;");
        assert!(extract_html("no file here").is_none());
    }

    #[test]
    fn an_empty_reply_stays_empty_and_a_file_in_the_thinking_is_kept() {
        let (html, from_thinking, reply) = split_challenge_reply("", "planning only");
        assert_eq!(
            (html.as_str(), from_thinking, reply.as_str()),
            ("", false, "")
        );
        // An outline with no code is no file; the last draft with code is.
        let code = "ctx.fillRect(0, 0, 10, 10);\n".repeat(10);
        let outline = "<!DOCTYPE html><html><body><script>\n...\n</script></body></html>";
        let draft = |n: u32| {
            format!(
                "<!DOCTYPE html><html><body><script>// draft {n}\n{code}</script></body></html>"
            )
        };
        let (html, from_thinking, _) =
            split_challenge_reply("", &format!("plan:\n{outline}\nthen more planning"));
        assert_eq!((html.as_str(), from_thinking), ("", false));
        let thinking = format!(
            "plan:\n{outline}\nfirst:\n{}\nbetter:\n```html\n{}\n```\nchecking it",
            draft(1),
            draft(2)
        );
        let (html, from_thinking, reply) = split_challenge_reply("", &thinking);
        assert!(from_thinking && html.starts_with("<!DOCTYPE html>") && html.contains("draft 2"));
        assert!(html.ends_with("</html>"));
        assert_eq!(reply, "");
        let (html, from_thinking, reply) =
            split_challenge_reply("Here:\n```html\n<html></html>\n```", &thinking);
        assert_eq!((html.as_str(), from_thinking), ("<html></html>", false));
        assert!(reply.contains("[the HTML file]"));
    }

    #[test]
    fn the_challenge_gets_32k_or_a_quarter_of_the_context() {
        assert_eq!(challenge_room(None, 65_536), (32_768, false));
        assert_eq!(challenge_room(None, 262_144), (65_536, false));
        // A small context holds less, and says so.
        assert_eq!(challenge_room(None, 16_384), (15_360, true));
        assert_eq!(challenge_room(Some(8192), 65_536), (8192, false));
    }

    #[test]
    fn csv_quotes_what_needs_it() {
        assert_eq!(csv_field("plain"), "plain");
        assert_eq!(csv_field("a,b"), "\"a,b\"");
        assert_eq!(csv_field("say \"hi\""), "\"say \"\"hi\"\"\"");
    }
}
