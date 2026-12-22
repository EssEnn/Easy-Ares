//! Auto-tune search (`docs/auto-tune.md` Phase 4): which candidate a tuning
//! job loads next, how the results are summed up and ranked, and the
//! measured profile that later recommendations use.
//!
//! The search never varies the K/V format or sampling (section 2). For a
//! dense model it looks for the longest context that loads, starting at the
//! estimate and narrowing with what Ares itself reports on a failed load
//! ("the devices hold about N tokens"); then it tries the drafter on and off
//! at that context. For a mixture-of-experts model (Flash-Next), whose
//! context lives in RAM, it tries the RAM budget that holds every expert.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store::Config;
use crate::tuning::{BenchRun, Candidate};

/// What a search optimises.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Objective {
    /// Writing speed first, then reading speed and context.
    #[default]
    Balanced,
    /// The longest context that loads, then speed.
    Context,
    /// The fastest writing at the configuration's context.
    Speed,
    /// The most tokens per second for several requests at once, at the
    /// configuration's context: tries 2 and 4 parallel requests.
    Throughput,
}

impl Objective {
    pub fn label(self) -> &'static str {
        match self {
            Objective::Balanced => "balanced",
            Objective::Context => "longest context",
            Objective::Speed => "fastest",
            Objective::Throughput => "several users at once",
        }
    }
}

const GIB: u64 = 1 << 30;

/// Ares' own figure on a context that did not fit: "hold about N tokens".
pub fn held_tokens(error: &str) -> Option<u64> {
    let (_, rest) = error.split_once("hold about ")?;
    rest.chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

/// Whether a shorter context could make a failed load fit. Not when Ares
/// says the model alone takes more than the plan may (`the model takes X
/// GiB` against `a plan may take Y GiB`), nor when the dense weights alone
/// are more than the devices give, nor for errors that are not about room
/// (a file that cannot be opened, a drafter of another model).
pub fn context_can_help(error: &str) -> bool {
    let number_after = |key: &str| -> Option<f64> {
        let (_, rest) = error.split_once(key)?;
        rest.chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect::<String>()
            .parse()
            .ok()
    };
    if let (Some(model), Some(plan)) = (
        number_after("the model takes "),
        number_after("a plan may take "),
    ) {
        return model < plan;
    }
    if let (Some(weights), Some(give)) = (number_after("("), number_after("with "))
        && error.contains("MiB of weights")
        && error.contains("MiB to give")
    {
        return weights < give;
    }
    error.contains("context")
}

fn round_down(n: u64) -> u64 {
    n / 1024 * 1024
}

pub fn context_of(config: &Config, overrides: &BTreeMap<String, Value>) -> Option<u64> {
    let value = overrides
        .get("context")
        .or_else(|| config.options.get("context"))?;
    value
        .as_u64()
        .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Facts the search starts from, read once when the job begins.
#[derive(Debug, Clone, Default)]
pub struct Start {
    /// The estimate's longest context for the base settings.
    pub estimate_context: Option<u64>,
    pub trained: u64,
    pub moe: bool,
    /// The model file has its own MTP block.
    pub has_mtp: bool,
    /// Flash-Next: the RAM that holds every expert plus what the engine
    /// needs, and the most RAM Ares may take (total less a sixteenth).
    pub moe_ram_need: Option<u64>,
    pub moe_ram_cap: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Stage {
    Baseline,
    Context,
    Variants,
    Done,
}

pub struct Search {
    pub objective: Objective,
    base: Config,
    start: Start,
    stage: Stage,
    pub max_loads: usize,
    deadline: Instant,
    /// Largest context that loaded, smallest that did not.
    loaded: Option<u64>,
    failed: Option<u64>,
    /// Ares' exact room from a failed load.
    held: Option<u64>,
    probes: usize,
    tried: BTreeSet<u64>,
    variants: Vec<(BTreeMap<String, Value>, String)>,
    planned: bool,
    /// A load failed in a way no context helps: nothing else is tried.
    pub hopeless: Option<String>,
}

/// Less context than this is too little to use: the search does not halve
/// below it and the ranking leaves such a result out.
pub const MIN_USEFUL_CONTEXT: u64 = 8192;

/// At most this many context probes, the boundary is then close enough.
const CONTEXT_PROBES: usize = 5;

impl Search {
    pub fn new(
        objective: Objective,
        base: Config,
        start: Start,
        max_loads: usize,
        deadline: Instant,
    ) -> Self {
        Self {
            objective,
            base,
            start,
            stage: Stage::Baseline,
            max_loads,
            deadline,
            loaded: None,
            failed: None,
            held: None,
            probes: 0,
            tried: BTreeSet::new(),
            variants: Vec::new(),
            planned: false,
            hopeless: None,
        }
    }

    /// What Ares reported about the context probes so far.
    pub fn boundary(&self) -> (Option<u64>, Option<u64>, Option<u64>) {
        (self.loaded, self.failed, self.held)
    }

    /// Learns from a finished candidate.
    fn learn(&mut self, candidate: &Candidate) {
        let Some(context) = context_of(&self.base, &candidate.options) else {
            return;
        };
        // A wider step takes VRAM from the context: when it does not fit at
        // the longest context, measure it at the context Ares says it leaves.
        if candidate.status == "failed"
            && candidate.options.contains_key("ubatch-size")
            && let Some(held) = candidate.error.as_deref().and_then(held_tokens)
        {
            let at = round_down(held);
            if at < context && at >= MIN_USEFUL_CONTEXT {
                let mut options = candidate.options.clone();
                options.insert("context".into(), json!(at));
                self.variants.push((
                    options,
                    format!("the same step, at the {at} tokens Ares said it leaves room for"),
                ));
            }
            return;
        }
        // Only candidates that differ from the base in context and in
        // nothing that takes VRAM per token say where the boundary is.
        let context_only = candidate.options.keys().all(|k| k == "context");
        if !context_only {
            return;
        }
        match candidate.status.as_str() {
            "done" => self.loaded = Some(self.loaded.map_or(context, |l| l.max(context))),
            "failed"
                if self.loaded.is_none()
                    && candidate
                        .error
                        .as_deref()
                        .is_some_and(|e| !context_can_help(e)) =>
            {
                self.hopeless = candidate.error.clone();
            }
            "failed" => {
                self.failed = Some(self.failed.map_or(context, |f| f.min(context)));
                if let Some(held) = candidate.error.as_deref().and_then(held_tokens) {
                    self.held = Some(held);
                }
            }
            _ => {}
        }
    }

    /// The next candidate: its option overrides and why it is tried. None
    /// when the search is over or out of loads or time.
    pub fn next(&mut self, done: &[Candidate]) -> Option<(BTreeMap<String, Value>, String)> {
        if let Some(last) = done.last() {
            self.learn(last);
        }
        if done.len() >= self.max_loads
            || Instant::now() >= self.deadline
            || self.hopeless.is_some()
        {
            return None;
        }
        loop {
            match self.stage {
                Stage::Baseline => {
                    // Flash-Next too: its context is in RAM, but the indexer's
                    // keys are on the GPU, so a small card needs a shorter one.
                    self.stage =
                        if matches!(self.objective, Objective::Speed | Objective::Throughput) {
                            Stage::Variants
                        } else {
                            Stage::Context
                        };
                    if let Some(c) = context_of(&self.base, &BTreeMap::new()) {
                        self.tried.insert(c);
                    }
                    return Some((
                        BTreeMap::new(),
                        "your configuration as saved, to compare with".into(),
                    ));
                }
                Stage::Context => {
                    // The last load goes to the drafter on or off, which
                    // matters more than a closer context boundary.
                    let left = self.max_loads.saturating_sub(done.len());
                    if left <= 1 && self.loaded.is_some() && self.drafter_variant() {
                        self.stage = Stage::Variants;
                        continue;
                    }
                    if let Some(next) = self.next_context() {
                        self.probes += 1;
                        self.tried.insert(next.0);
                        return Some(([("context".to_string(), json!(next.0))].into(), next.1));
                    }
                    self.stage = Stage::Variants;
                }
                Stage::Variants => {
                    if self.variants.is_empty() && !self.planned_variants() {
                        self.stage = Stage::Done;
                        continue;
                    }
                    if let Some(variant) = self.variants.pop() {
                        return Some(variant);
                    }
                    self.stage = Stage::Done;
                }
                Stage::Done => return None,
            }
        }
    }

    fn next_context(&mut self) -> Option<(u64, String)> {
        if self.probes >= CONTEXT_PROBES {
            return None;
        }
        let trained = self.start.trained.max(4096);
        // Ares said exactly how much fits: try that.
        if let Some(held) = self.held {
            let at = round_down(held.min(trained));
            if self.loaded.is_none_or(|l| at > l) && !self.tried.contains(&at) && at >= 4096 {
                return Some((
                    at,
                    format!("Ares said about {held} tokens fit; trying that"),
                ));
            }
        }
        // First probe: the estimate's limit, or the trained length when the
        // estimate allows it.
        // Flash-Next only searches down: its context is a choice, not a limit
        // of the card, until the card cannot hold it.
        if self.probes == 0
            && !self.start.moe
            && let Some(estimate) = self.start.estimate_context
        {
            let at = round_down(estimate.min(trained));
            if !self.tried.contains(&at) && at >= 4096 && self.loaded.is_none_or(|l| at > l) {
                return Some((at, "the longest context the estimate says fits".into()));
            }
        }
        // Loaded with room above it and nothing failed yet: a step longer,
        // in case the estimate was cautious.
        if let (Some(loaded), None, false) = (self.loaded, self.failed, self.start.moe)
            && loaded < trained
        {
            let at = round_down((loaded + (loaded / 16).max(8192)).min(trained));
            if !self.tried.contains(&at) {
                return Some((at, "a step longer than the last that loaded".into()));
            }
        }
        // Between the last that loaded and the first that failed, when Ares
        // gave no figure, or one no better than what loaded already (its
        // figure is an estimate for the failed plan, not always the limit).
        // Nothing loaded yet and Ares gave no figure: half of what failed.
        if let (None, Some(failed), None) = (self.loaded, self.failed, self.held) {
            let at = round_down(failed / 2);
            if at >= MIN_USEFUL_CONTEXT && !self.tried.contains(&at) {
                return Some((at, "half of what did not load".into()));
            }
        }
        let figure_trusted = match (self.held, self.loaded) {
            (Some(h), Some(l)) => round_down(h) >= l,
            (Some(_), None) => true,
            (None, _) => false,
        };
        if let (Some(loaded), Some(failed), false) = (self.loaded, self.failed, figure_trusted)
            && failed > loaded + 2048
        {
            let at = round_down(loaded + (failed - loaded) / 2);
            if at > loaded && !self.tried.contains(&at) {
                return Some((at, "halfway between what loaded and what did not".into()));
            }
        }
        None
    }

    /// The context the variants run at.
    fn variant_context(&self) -> Option<u64> {
        match self.objective {
            Objective::Speed | Objective::Throughput => context_of(&self.base, &BTreeMap::new()),
            // Nothing loaded: the shortest context tried, where a variant
            // that takes less VRAM (no drafter) has the best chance.
            _ => self
                .loaded
                .or(self.failed)
                .or_else(|| context_of(&self.base, &BTreeMap::new())),
        }
    }

    /// Whether the variants start with the drafter on or off.
    fn drafter_variant(&self) -> bool {
        let drafting = match self.base.options.get("drafters") {
            None | Some(Value::Null) => self.start.has_mtp && !self.start.moe,
            Some(Value::Array(items)) => {
                !items.is_empty() && !items.iter().all(|i| i.as_str() == Some("none"))
            }
            Some(Value::String(s)) => !s.trim().is_empty() && s.trim() != "none",
            Some(_) => true,
        };
        drafting || (self.start.has_mtp && !self.start.moe)
    }

    /// Plans the variants once; false when there are none.
    fn planned_variants(&mut self) -> bool {
        if self.planned {
            return !self.variants.is_empty();
        }
        self.planned = true;
        let mut list: Vec<(BTreeMap<String, Value>, String)> = Vec::new();
        let context = self.variant_context();
        let at_context = |mut map: BTreeMap<String, Value>| {
            if let Some(c) = context
                && context_of(&self.base, &BTreeMap::new()) != Some(c)
            {
                map.insert("context".into(), json!(c));
            }
            map
        };
        // The drafter, on and off: it changes speed, never the text.
        // Ares drafts with everything a 27B has when `drafters` is not set
        // (Flash-Next: nothing); `none` turns speculation off.
        let drafting = match self.base.options.get("drafters") {
            None | Some(Value::Null) => self.start.has_mtp && !self.start.moe,
            Some(Value::Array(items)) => {
                !items.is_empty() && !items.iter().all(|i| i.as_str() == Some("none"))
            }
            Some(Value::String(s)) => !s.trim().is_empty() && s.trim() != "none",
            Some(_) => true,
        };
        if drafting {
            list.push((
                // A draft vocabulary only goes with the MTP drafter: Ares refuses
                // one without it.
                at_context(
                    [
                        ("drafters".to_string(), json!(["none"])),
                        ("draft-vocab".to_string(), Value::Null),
                    ]
                    .into(),
                ),
                "without the drafter, to see what it gives".into(),
            ));
        } else if self.start.has_mtp && !self.start.moe {
            list.push((
                at_context([("drafters".to_string(), json!(["mtp"]))].into()),
                "with the model's MTP drafter".into(),
            ));
        }
        // Flash-Next: a RAM budget that holds every expert.
        if self.start.moe
            && let (Some(need), Some(cap)) = (self.start.moe_ram_need, self.start.moe_ram_cap)
        {
            let base_ram = self
                .base
                .options
                .get("ram")
                .and_then(Value::as_str)
                .and_then(crate::memory::parse_size);
            let target = need.min(cap) / GIB * GIB;
            if base_ram.is_none_or(|b| b / GIB != target / GIB) && target >= 4 * GIB {
                list.push((
                    at_context([("ram".to_string(), json!(format!("{}G", target / GIB)))].into()),
                    if need <= cap {
                        "a RAM budget that holds every expert, so none is read from the SSD".into()
                    } else {
                        "the most RAM Ares may take, for more experts in RAM".into()
                    },
                ));
            }
        }
        // Several users: the same context shared by more requests at once,
        // timed with that many requests together.
        if self.objective == Objective::Throughput {
            let base_parallel = self
                .base
                .options
                .get("parallel")
                .and_then(Value::as_u64)
                .unwrap_or(1);
            for parallel in [2u64, 4] {
                if parallel != base_parallel {
                    list.push((
                        at_context([("parallel".to_string(), json!(parallel))].into()),
                        format!("{parallel} requests at once, sharing the context: their writing speeds added up"),
                    ));
                }
            }
        }
        // Step sizes: how many prompt rows a step takes. They change reading
        // speed (prefill) and, through the VRAM they take, context and, on
        // Flash-Next, the expert slots that writing reads from. Never the text.
        for (key, value, why) in step_variants(self.start.moe, self.objective) {
            let set = self.base.options.get(key).and_then(Value::as_u64);
            if set != Some(value) {
                list.push((
                    at_context([(key.to_string(), json!(value))].into()),
                    why.into(),
                ));
            }
        }
        list.reverse();
        self.variants = list;
        !self.variants.is_empty()
    }
}

/// The step sizes a search tries. Ares' defaults (`ares --help`): the 27B
/// reads a prompt in steps of its micro-batch, 512 rows (its prompt batch
/// cannot be wider); Flash-Next reads a prompt alone layer by layer in steps
/// of up to 32,768 rows and keeps a micro-batch sized from GPU memory (512
/// rows on a 16 GB card). Measured on the RTX 4080 (2026-11-30,
/// `docs/research/auto-tune-small-machines.md`): a micro-batch of 1,024
/// read 9 % (27B) and 15 % (Flash-Next) faster than 512, 2,048 about as
/// much, 256 was slower; on the 27B each step up costs context (1,024: 5K
/// tokens of 90K). Flash-Next's default prompt batch was the fastest, a
/// smaller one only slower, so it is not tried. Writing speed did not
/// change beyond its run-to-run spread.
fn step_variants(moe: bool, objective: Objective) -> Vec<(&'static str, u64, &'static str)> {
    if !moe && objective == Objective::Context {
        return vec![(
            "ubatch-size",
            256,
            "a smaller micro-batch (256 rows), whose scratch leaves room for more context",
        )];
    }
    vec![
        (
            "ubatch-size",
            1_024,
            if moe {
                "a larger micro-batch (1,024 rows) for faster reading, on VRAM the expert slots give up"
            } else {
                "a larger micro-batch (1,024 rows) for faster reading, at the cost of some context"
            },
        ),
        (
            "ubatch-size",
            2_048,
            "a larger micro-batch still (2,048 rows)",
        ),
    ]
}

// ---------------------------------------------------------------------------
// Medians and ranking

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

/// How steady the writing speed was over the cold runs: 1 when all were the
/// same, less as they spread.
fn steadiness(runs: &[BenchRun]) -> f64 {
    let speeds: Vec<f64> = runs
        .iter()
        .filter(|r| r.kind == "cold")
        .filter_map(|r| r.decode_tps)
        .collect();
    if speeds.len() < 2 {
        return 1.0;
    }
    let max = speeds.iter().cloned().fold(f64::MIN, f64::max);
    let min = speeds.iter().cloned().fold(f64::MAX, f64::min);
    let mid = median(speeds).unwrap_or(1.0).max(1e-9);
    (1.0 - (max - min) / mid).clamp(0.0, 1.0)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Rank {
    pub n: usize,
    pub score: f64,
    pub context: Option<u64>,
    pub decode_tps: Option<f64>,
    pub prompt_tps: Option<f64>,
    pub steadiness: f64,
    /// Requests at once and the tokens per second they got together: the
    /// concurrency round, or the single request's writing speed.
    #[serde(default)]
    pub parallel: u64,
    #[serde(default)]
    pub delivered_tps: Option<f64>,
}

/// Ranks the candidates that loaded, best first, and says why the first won.
pub fn rank(base: &Config, candidates: &[Candidate], objective: Objective) -> (Vec<Rank>, String) {
    let mut rows: Vec<Rank> = candidates
        .iter()
        .filter(|c| c.status == "done")
        .map(|c| {
            let cold = median_run("cold", &c.runs);
            Rank {
                n: c.n,
                score: 0.0,
                // Unset in the configuration: what Ares chose, from its plan.
                context: context_of(base, &c.options)
                    .or_else(|| c.measured.as_ref().and_then(|m| m.context)),
                decode_tps: cold.as_ref().and_then(|r| r.decode_tps),
                prompt_tps: cold.as_ref().and_then(|r| r.prompt_tps),
                steadiness: steadiness(&c.runs),
                parallel: c.concurrent.as_ref().map(|k| k.requests).unwrap_or(1),
                delivered_tps: match &c.concurrent {
                    Some(k) if k.failed == 0 => k.delivered_tps,
                    Some(_) => Some(0.0),
                    None => cold.as_ref().and_then(|r| r.decode_tps),
                },
            }
        })
        .collect();
    let shortest = rows.iter().filter_map(|r| r.context).min();
    rows.retain(|r| r.context.is_none_or(|c| c >= MIN_USEFUL_CONTEXT));
    if rows.is_empty()
        && let Some(short) = shortest
    {
        return (
            rows,
            format!(
                "Only {short} tokens of context fit, too few to use (at least {MIN_USEFUL_CONTEXT}): a smaller quantization or more VRAM is needed."
            ),
        );
    }
    if rows.is_empty() {
        return (rows, "Nothing loaded, so nothing is ranked.".into());
    }
    let top = |get: &dyn Fn(&Rank) -> f64| rows.iter().map(get).fold(0.0_f64, f64::max).max(1e-9);
    let max_decode = top(&|r| r.decode_tps.unwrap_or(0.0));
    let max_prompt = top(&|r| r.prompt_tps.unwrap_or(0.0));
    let max_context = top(&|r| r.context.unwrap_or(0) as f64);
    let max_delivered = top(&|r| r.delivered_tps.unwrap_or(0.0));
    for row in &mut rows {
        let decode = row.decode_tps.unwrap_or(0.0) / max_decode;
        let prompt = row.prompt_tps.unwrap_or(0.0) / max_prompt;
        let context = row.context.unwrap_or(0) as f64 / max_context;
        row.score = match objective {
            Objective::Balanced => {
                0.55 * decode + 0.20 * prompt + 0.15 * context + 0.10 * row.steadiness
            }
            Objective::Context => context + 0.01 * decode,
            Objective::Speed => decode + 0.01 * prompt,
            Objective::Throughput => {
                row.delivered_tps.unwrap_or(0.0) / max_delivered + 0.01 * decode
            }
        };
    }
    rows.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap().then(a.n.cmp(&b.n)));
    let best = &rows[0];
    let speed = |r: &Rank| {
        r.decode_tps
            .map(|d| format!("{d:.1} tok/s"))
            .unwrap_or_else(|| "no timing".into())
    };
    let context = |r: &Rank| {
        r.context
            .map(|c| format!("{c} tokens"))
            .unwrap_or_else(|| "the default context".into())
    };
    let mut why = match objective {
        Objective::Balanced => format!(
            "#{} scores best for balanced use: writing {} (counts most), reading {}, {} of context, steadiness {:.0} %.",
            best.n,
            speed(best),
            best.prompt_tps
                .map(|p| format!("{p:.0} tok/s"))
                .unwrap_or_else(|| "untimed".into()),
            context(best),
            best.steadiness * 100.0
        ),
        Objective::Context => format!(
            "#{} loads the longest context: {}, writing {}.",
            best.n,
            context(best),
            speed(best)
        ),
        Objective::Speed => format!(
            "#{} writes fastest: {}, at {}.",
            best.n,
            speed(best),
            context(best)
        ),
        Objective::Throughput => format!(
            "#{} delivers the most to several users: {} request{} at once got {} together (one alone writes {}), at {}.",
            best.n,
            best.parallel,
            if best.parallel == 1 { "" } else { "s" },
            best.delivered_tps
                .map(|d| format!("{d:.1} tok/s"))
                .unwrap_or_else(|| "no timing".into()),
            speed(best),
            context(best)
        ),
    };
    if let Some(second) = rows.get(1) {
        why.push_str(&format!(
            " Next: #{} ({}, {}).",
            second.n,
            speed(second),
            context(second)
        ));
    }
    (rows, why)
}

// ---------------------------------------------------------------------------
// Measured profiles

/// What test loads measured for one model on one machine, build, VRAM limit,
/// K/V format and number of parallel requests.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Profile {
    /// The longest context that loaded.
    pub loaded: Option<u64>,
    /// Ares' own figure of how much fits, from a load that did not.
    pub held: Option<u64>,
    pub decode_tps: Option<f64>,
    pub at: u64,
    pub job: String,
}

impl Profile {
    /// The context Ares has room for, as measured.
    pub fn room(&self) -> Option<u64> {
        match (self.held, self.loaded) {
            (Some(h), Some(l)) => Some(h.max(l)),
            (h, l) => h.or(l),
        }
    }
}

pub fn profile_key(hardware: &str, model: &str, kv: &str, parallel: u64, vram_cap: &str) -> String {
    format!("{hardware}|{model}|{kv}|{parallel}|{}", vram_cap.trim())
}

pub struct Profiles {
    path: PathBuf,
    inner: Mutex<BTreeMap<String, Profile>>,
}

impl Profiles {
    pub fn open(state_dir: &Path) -> Self {
        let path = state_dir.join("tuning-profiles.json");
        let inner = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default();
        Self {
            path,
            inner: Mutex::new(inner),
        }
    }

    pub fn get(&self, key: &str) -> Option<Profile> {
        self.inner.lock().unwrap().get(key).cloned()
    }

    pub fn put(&self, key: String, profile: Profile) {
        let mut inner = self.inner.lock().unwrap();
        inner.insert(key, profile);
        Self::save(&self.path, &inner);
    }

    /// Every profile with its key, newest first.
    pub fn list(&self) -> Vec<(String, Profile)> {
        let mut list: Vec<(String, Profile)> = self
            .inner
            .lock()
            .unwrap()
            .iter()
            .map(|(k, p)| (k.clone(), p.clone()))
            .collect();
        list.sort_by_key(|(_, p)| std::cmp::Reverse(p.at));
        list
    }

    /// Forgets a profile; false when there was none.
    pub fn remove(&self, key: &str) -> bool {
        let mut inner = self.inner.lock().unwrap();
        let removed = inner.remove(key).is_some();
        if removed {
            Self::save(&self.path, &inner);
        }
        removed
    }

    fn save(path: &Path, inner: &BTreeMap<String, Profile>) {
        if let Ok(text) = serde_json::to_string_pretty(inner)
            && let Err(error) = crate::util::atomic_write(path, text.as_bytes())
        {
            tracing::warn!("saving tuning profiles: {error:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn base(context: u64, drafters: bool) -> Config {
        let mut c = Config {
            id: "chat".into(),
            ..Config::default()
        };
        c.options.insert("context".into(), json!(context));
        if drafters {
            c.options.insert("drafters".into(), json!(["mtp"]));
        }
        c
    }

    pub(super) fn result(
        n: usize,
        options: BTreeMap<String, Value>,
        ok: bool,
        error: Option<&str>,
    ) -> Candidate {
        Candidate {
            n,
            options,
            status: if ok { "done" } else { "failed" }.into(),
            error: error.map(str::to_owned),
            ..Candidate::default()
        }
    }

    pub(super) fn far() -> Instant {
        Instant::now() + std::time::Duration::from_secs(3600)
    }

    #[test]
    fn the_context_search_narrows_with_ares_own_figure() {
        let start = Start {
            estimate_context: Some(94_208),
            trained: 262_144,
            has_mtp: true,
            ..Start::default()
        };
        let mut search = Search::new(Objective::Balanced, base(90_112, true), start, 8, far());
        let mut done: Vec<Candidate> = Vec::new();
        let (first, _) = search.next(&done).unwrap();
        assert!(first.is_empty(), "the baseline first");
        done.push(result(1, first, true, None));
        let (probe, why) = search.next(&done).unwrap();
        assert_eq!(probe["context"], 94_208, "{why}");
        done.push(result(2, probe, true, None));
        // Loaded: a step longer.
        let (probe, _) = search.next(&done).unwrap();
        assert_eq!(probe["context"], 102_400);
        done.push(result(
            3,
            probe,
            false,
            Some("--context 102400: the devices hold about 98944 tokens of context"),
        ));
        // Ares' figure, rounded down.
        let (probe, why) = search.next(&done).unwrap();
        assert_eq!(probe["context"], 98_304, "{why}");
        done.push(result(4, probe, true, None));
        // Close enough: the drafter off at the longest context.
        let (variant, why) = search.next(&done).unwrap();
        assert_eq!(variant["drafters"], json!(["none"]), "{why}");
        assert_eq!(
            variant["draft-vocab"],
            Value::Null,
            "no vocabulary without the drafter"
        );
        assert_eq!(variant["context"], 98_304);
        done.push(result(5, variant, true, None));
        // Then the step sizes, at the longest context; nothing else.
        let (step, why) = search.next(&done).unwrap();
        assert_eq!(step["ubatch-size"], 1_024, "{why}");
        assert_eq!(step["context"], 98_304);
        assert_eq!(
            search.boundary(),
            (Some(98_304), Some(102_400), Some(98_944))
        );
        // The K/V format is never tried.
        assert!(done.iter().all(|c| !c.options.contains_key("kv")));
    }

    #[test]
    fn the_search_stops_at_the_load_budget() {
        let start = Start {
            estimate_context: Some(65_536),
            trained: 262_144,
            ..Start::default()
        };
        let mut search = Search::new(Objective::Context, base(32_768, false), start, 2, far());
        let mut done = Vec::new();
        let (c, _) = search.next(&done).unwrap();
        done.push(result(1, c, true, None));
        let (c, _) = search.next(&done).unwrap();
        done.push(result(2, c, true, None));
        assert!(search.next(&done).is_none());
    }

    #[test]
    fn flash_next_tries_the_ram_that_holds_every_expert() {
        let start = Start {
            moe: true,
            trained: 262_144,
            moe_ram_need: Some(60 * GIB),
            moe_ram_cap: Some(58 * GIB),
            ..Start::default()
        };
        let mut b = base(131_072, true);
        b.options.insert("ram".into(), json!("50G"));
        let mut search = Search::new(Objective::Balanced, b, start, 8, far());
        let mut done = Vec::new();
        let (c, _) = search.next(&done).unwrap();
        done.push(result(1, c, true, None));
        let mut seen = Vec::new();
        while let Some((c, why)) = search.next(&done) {
            seen.push((c.clone(), why));
            done.push(result(done.len() + 1, c, true, None));
        }
        assert!(
            seen.iter()
                .any(|(c, _)| c.get("ram") == Some(&json!("58G"))),
            "{seen:?}"
        );
        assert!(
            seen.iter().all(|(c, _)| !c.contains_key("context")),
            "no context search on Flash-Next"
        );
    }

    #[test]
    fn ranking_follows_the_objective() {
        let run = |kind: &str, decode: f64, prompt: f64| BenchRun {
            kind: kind.into(),
            decode_tps: Some(decode),
            prompt_tps: Some(prompt),
            ..BenchRun::default()
        };
        let mut fast = result(1, BTreeMap::new(), true, None);
        fast.runs = vec![
            run("cold", 120.0, 1600.0),
            run("cold", 118.0, 1600.0),
            run("cold", 121.0, 1610.0),
        ];
        let mut long = result(
            2,
            [("context".to_string(), json!(98_304))].into(),
            true,
            None,
        );
        long.runs = vec![run("cold", 100.0, 1500.0)];
        let failed = result(
            3,
            [("context".to_string(), json!(200_000))].into(),
            false,
            None,
        );
        let list = vec![fast, long, failed];
        let b = base(65_536, false);
        let (rows, why) = rank(&b, &list, Objective::Balanced);
        assert_eq!(rows.len(), 2, "a failed load is never ranked");
        assert_eq!(rows[0].n, 1, "{why}");
        assert!(why.contains("#1"));
        let (rows, _) = rank(&b, &list, Objective::Context);
        assert_eq!(rows[0].n, 2);
        // The median of the three cold runs.
        assert_eq!(
            median_run("cold", &list[0].runs).unwrap().decode_tps,
            Some(120.0)
        );
    }

    #[test]
    fn a_profile_keeps_the_room_ares_measured() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = Profiles::open(dir.path());
        let key = profile_key("fp", "/m/27b.gguf", "q8", 1, "14.8G");
        profiles.put(
            key.clone(),
            Profile {
                loaded: Some(98_304),
                held: Some(98_944),
                ..Profile::default()
            },
        );
        let again = Profiles::open(dir.path());
        assert_eq!(again.get(&key).unwrap().room(), Some(98_944));
    }
}

#[cfg(test)]
mod figure_tests {
    use super::*;

    #[test]
    fn a_figure_below_what_loaded_falls_back_to_halving() {
        // Seen on the 27B: 95,232 loaded, 110,592 failed with Ares saying
        // about 92,288 fit (its estimate for that plan).
        let start = Start {
            estimate_context: Some(110_592),
            trained: 262_144,
            ..Start::default()
        };
        let mut c = Config::default();
        c.options.insert("context".into(), json!(95_232));
        let mut search = Search::new(
            Objective::Balanced,
            c,
            start,
            8,
            Instant::now() + std::time::Duration::from_secs(3600),
        );
        let done = |n: usize, o: BTreeMap<String, Value>, ok: bool, e: Option<&str>| Candidate {
            n,
            options: o,
            status: if ok { "done" } else { "failed" }.into(),
            error: e.map(str::to_owned),
            ..Candidate::default()
        };
        let mut list = Vec::new();
        let (b, _) = search.next(&list).unwrap();
        list.push(done(1, b, true, None));
        let (p, _) = search.next(&list).unwrap();
        assert_eq!(p["context"], 110_592);
        list.push(done(
            2,
            p,
            false,
            Some("--context 110592: the devices hold about 92288 tokens"),
        ));
        let (p, why) = search.next(&list).unwrap();
        assert_eq!(p["context"], 102_400, "{why}");
        assert!(why.contains("halfway"), "{why}");
    }
}

#[cfg(test)]
mod rank_context_tests {
    use super::tests::{base, far, result};
    use super::*;

    #[test]
    fn an_unset_context_ranks_by_what_ares_chose() {
        // Seen with the 27B IQ3_S: the base set no context and Ares chose
        // 67,584; the same context set explicitly must not outrank it.
        let run = |d: f64| BenchRun {
            kind: "cold".into(),
            decode_tps: Some(d),
            prompt_tps: Some(1600.0),
            ..BenchRun::default()
        };
        let measured = |c: u64| crate::memory::MeasuredLoad {
            context: Some(c),
            ..crate::memory::MeasuredLoad::default()
        };
        let base = Config::default();
        let unset = Candidate {
            n: 1,
            status: "done".into(),
            measured: Some(measured(67_584)),
            runs: vec![run(132.0)],
            ..Candidate::default()
        };
        let set = Candidate {
            n: 2,
            options: [("context".to_string(), json!(67_584))].into(),
            status: "done".into(),
            measured: Some(measured(67_584)),
            runs: vec![run(113.0)],
            ..Candidate::default()
        };
        let (rows, _) = rank(&base, &[unset, set], Objective::Balanced);
        assert_eq!(rows[0].n, 1);
        assert_eq!(rows[0].context, Some(67_584));
    }

    #[test]
    fn flash_next_halves_the_context_a_small_card_cannot_hold() {
        // Seen on an 8 GB card: 131,072 tokens failed with "no room for the
        // indexer's keys of so many tokens" and no figure.
        let start = Start {
            moe: true,
            trained: 262_144,
            estimate_context: Some(262_144),
            ..Start::default()
        };
        let mut search = Search::new(Objective::Balanced, base(131_072, false), start, 8, far());
        let full = "--context 131072: the devices have no room for the indexer's keys of so many tokens next to the experts' slots; name a smaller context";
        let mut done = Vec::new();
        let (c, _) = search.next(&done).unwrap();
        done.push(result(1, c, false, Some(full)));
        let (c, why) = search.next(&done).unwrap();
        assert_eq!(c["context"], 65_536, "{why}");
        done.push(result(2, c, true, None));
        let (c, why) = search.next(&done).unwrap();
        assert_eq!(c["context"], 98_304, "{why}");
        done.push(result(3, c, true, None));
        // Then no step above what the configuration asked for.
        while let Some((c, why)) = search.next(&done) {
            assert!(
                context_of(&base(131_072, false), &c).unwrap() < 131_072,
                "{why}"
            );
            done.push(result(done.len() + 1, c, true, None));
        }
    }

    #[test]
    fn flash_next_that_loads_is_not_searched_longer() {
        let start = Start {
            moe: true,
            trained: 262_144,
            estimate_context: Some(262_144),
            ..Start::default()
        };
        let mut search = Search::new(Objective::Balanced, base(131_072, false), start, 8, far());
        let mut done = Vec::new();
        let (c, _) = search.next(&done).unwrap();
        done.push(result(1, c, true, None));
        // Only step sizes follow, never a longer context.
        while let Some((c, why)) = search.next(&done) {
            assert!(
                c.contains_key("batch-size") || c.contains_key("ubatch-size"),
                "{why}"
            );
            assert!(!c.contains_key("context"), "{why}");
            done.push(result(done.len() + 1, c, true, None));
        }
    }

    #[test]
    fn a_context_too_small_to_use_is_not_ranked() {
        // Seen with the 27B Q2_K_XL on a 12 GB card: without the drafter it
        // loaded, with 1,664 tokens.
        let tiny = Candidate {
            n: 2,
            status: "done".into(),
            measured: Some(crate::memory::MeasuredLoad {
                context: Some(1_664),
                ..crate::memory::MeasuredLoad::default()
            }),
            runs: vec![BenchRun {
                kind: "cold".into(),
                decode_tps: Some(50.7),
                ..BenchRun::default()
            }],
            ..Candidate::default()
        };
        let (rows, why) = rank(&Config::default(), &[tiny], Objective::Balanced);
        assert!(rows.is_empty());
        assert!(why.contains("1664 tokens"), "{why}");
    }

    #[test]
    fn with_nothing_loaded_the_drafter_is_tried_off_at_the_shortest_context() {
        // Seen with Flash-Next on an 8 GB card: every context failed with the
        // drafter, which takes room from the experts' slots.
        let start = Start {
            moe: true,
            trained: 262_144,
            ..Start::default()
        };
        let mut search = Search::new(Objective::Balanced, base(131_072, true), start, 8, far());
        let no_room = "--context 131072: the devices have no room for the indexer's keys";
        let mut done = Vec::new();
        while let Some((c, why)) = search.next(&done) {
            if c.get("drafters") == Some(&json!(["none"])) {
                assert_eq!(c["context"], 8192, "{why}");
                return;
            }
            done.push(result(done.len() + 1, c, false, Some(no_room)));
        }
        panic!("the drafter was never tried off");
    }

    #[test]
    fn a_wider_step_that_does_not_fit_is_measured_where_ares_has_room() {
        let start = Start {
            trained: 262_144,
            has_mtp: true,
            ..Start::default()
        };
        // Speed: no context search, straight to the variants.
        let mut search = Search::new(Objective::Speed, base(90_112, true), start, 12, far());
        let mut done = Vec::new();
        let (c, _) = search.next(&done).unwrap();
        done.push(result(1, c, true, None));
        loop {
            let (c, why) = search.next(&done).expect("a step variant");
            if c.get("ubatch-size") == Some(&json!(1_024)) {
                let no_room = "--context 90112: the devices hold about 84500 tokens of context for 1 sequence with this plan";
                done.push(result(done.len() + 1, c, false, Some(no_room)));
                break;
            }
            done.push(result(done.len() + 1, c, true, None));
            assert!(done.len() < 6, "{why}");
        }
        let (c, why) = search.next(&done).unwrap();
        assert_eq!(c["ubatch-size"], 1_024, "{why}");
        assert_eq!(c["context"], 83_968, "{why}");
    }

    #[test]
    fn several_users_tries_parallel_requests_and_ranks_what_they_get_together() {
        let start = Start {
            trained: 262_144,
            has_mtp: true,
            ..Start::default()
        };
        let mut search = Search::new(Objective::Throughput, base(90_112, true), start, 12, far());
        let mut done = Vec::new();
        let mut parallel = Vec::new();
        while let Some((c, _)) = search.next(&done) {
            assert!(
                c.get("context").is_none_or(|v| v == &json!(90_112)),
                "the context stays"
            );
            if let Some(p) = c.get("parallel") {
                parallel.push(p.as_u64().unwrap());
            }
            done.push(result(done.len() + 1, c, true, None));
        }
        parallel.sort();
        assert_eq!(parallel, [2, 4]);
        assert!(crate::recommend::RUNTIME_KEYS.contains(&"parallel"));

        let run = |decode: f64| BenchRun {
            kind: "cold".into(),
            decode_tps: Some(decode),
            prompt_tps: Some(1500.0),
            ..BenchRun::default()
        };
        let mut one = result(1, BTreeMap::new(), true, None);
        one.runs = vec![run(100.0)];
        let mut two = result(2, [("parallel".to_string(), json!(2))].into(), true, None);
        two.runs = vec![run(90.0)];
        two.concurrent = Some(crate::tuning::Concurrent {
            requests: 2,
            completed: 2,
            delivered_tps: Some(160.0),
            ..Default::default()
        });
        let mut four = result(3, [("parallel".to_string(), json!(4))].into(), true, None);
        four.runs = vec![run(80.0)];
        four.concurrent = Some(crate::tuning::Concurrent {
            requests: 4,
            completed: 3,
            failed: 1,
            delivered_tps: Some(240.0),
            ..Default::default()
        });
        let list = vec![one, two, four];
        let (rows, why) = rank(&base(90_112, true), &list, Objective::Throughput);
        assert_eq!(
            rows[0].n, 2,
            "a round with a failed request counts for nothing: {why}"
        );
        assert!(why.contains("2 requests at once got 160.0 tok/s"), "{why}");
        let (rows, _) = rank(&base(90_112, true), &list, Objective::Speed);
        assert_eq!(rows[0].n, 1, "one user: the fastest single request");
    }

    #[test]
    fn only_errors_a_shorter_context_helps_shorten_it() {
        // Real Ares messages (2026-11-30).
        let weights = "the model failed to load: the model cannot be set up: the dense parts of the model (4195 MiB of weights, and state, K/V for 8192 cells and scratch) do not fit on 1 device(s) with 3408 MiB to give";
        let kv = "the model failed to load: the model cannot be set up: the dense parts of the model (4195 MiB of weights, and state, K/V for 65536 cells and scratch) do not fit on 1 device(s) with 5408 MiB to give";
        let model = "the model failed to load: the devices have no room for sequence state next to the model (by estimate: a plan may take 3.40 GiB of device 0 and the model takes 6.91 GiB); name fewer sequences";
        let state = "the model failed to load: the devices have no room for sequence state next to the model (by estimate: a plan may take 9.40 GiB of device 0 and the model takes 9.02 GiB); name fewer sequences";
        let held = "--context 131072: the devices hold about 84500 tokens of context for 1 sequence with this plan";
        let indexer = "--context 262144: the devices have no room for the indexer's keys of so many tokens next to the experts' slots; name a smaller context";
        let drafter =
            "--drafters /m/mtp.gguf: a file of architecture 'qwen35' is no drafter of this model";
        assert!(!context_can_help(weights));
        assert!(context_can_help(kv));
        assert!(!context_can_help(model));
        assert!(context_can_help(state));
        assert!(context_can_help(held));
        assert!(context_can_help(indexer));
        assert!(!context_can_help(drafter));

        // A 6 GB card: the baseline fails on the weights; nothing else is tried.
        let start = Start {
            estimate_context: Some(65_536),
            trained: 262_144,
            ..Start::default()
        };
        let mut search = Search::new(Objective::Balanced, base(65_536, false), start, 12, far());
        let mut done = Vec::new();
        let (c, _) = search.next(&done).unwrap();
        done.push(result(1, c, false, Some(weights)));
        assert!(search.next(&done).is_none());
        assert_eq!(search.hopeless.as_deref(), Some(weights));
    }

    #[test]
    fn the_last_load_goes_to_the_drafter_when_the_context_search_is_long() {
        let start = Start {
            estimate_context: Some(200_000),
            trained: 262_144,
            has_mtp: true,
            ..Start::default()
        };
        let mut search = Search::new(Objective::Balanced, base(65_536, true), start, 4, far());
        let mut done = Vec::new();
        let mut tried = Vec::new();
        while let Some((c, why)) = search.next(&done) {
            tried.push(c.clone());
            // Every context loads, so the search would keep going longer.
            done.push(result(done.len() + 1, c, true, None));
            assert!(done.len() <= 4, "{why}");
        }
        assert_eq!(tried.len(), 4);
        assert_eq!(
            tried[3].get("drafters"),
            Some(&json!(["none"])),
            "{tried:?}"
        );
    }

    #[test]
    fn every_setting_a_search_tries_is_one_tuning_may_change() {
        for moe in [false, true] {
            for objective in [
                Objective::Balanced,
                Objective::Context,
                Objective::Speed,
                Objective::Throughput,
            ] {
                for (key, _, _) in step_variants(moe, objective) {
                    assert!(
                        crate::recommend::RUNTIME_KEYS.contains(&key),
                        "{key} would be refused"
                    );
                }
            }
        }
        for key in ["context", "drafters", "draft-vocab", "ram"] {
            assert!(crate::recommend::RUNTIME_KEYS.contains(&key), "{key}");
        }
    }
}
