//! Auto-tune search (`docs/auto-tune.md` Phase 4): which candidate a tuning
//! job loads next, how the results are summed up and ranked, and the
//! measured profile that later recommendations use.
//!
//! The search never varies the K/V format or sampling (section 2). For a
//! dense model it looks for the longest context that loads, starting at the
//! estimate and narrowing with what Ares itself reports on a failed load
//! ("the devices hold about N tokens"); then it tries the drafter on and off
//! at that context. Ares loads a context that leaves its drafter no room
//! without the drafter and without an error, which can halve the writing
//! speed, so the search also finds the longest context that keeps it. For a
//! mixture-of-experts model (Flash-Next), whose context lives in RAM, it
//! tries the RAM budget that holds every expert.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::store::Config;
use crate::tuning::{BenchRun, Candidate, Job};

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
}

impl Objective {
    pub fn label(self) -> &'static str {
        match self {
            Objective::Balanced => "balanced",
            Objective::Context => "longest context",
            Objective::Speed => "fastest",
        }
    }
}

/// The goal of a stored job. Jobs from before 2026-12-24 may name a goal that
/// is gone ("throughput", several users at once): they stay readable, as
/// `balanced`. A new job with such a goal is refused.
pub fn stored_objective<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Objective, D::Error> {
    let value = Value::deserialize(d)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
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

/// Whether a configuration drafts with a model drafter (its MTP block, a
/// DFlash drafter, a file). With `drafters` unset Ares drafts with everything
/// a 27B has; a mixture drafts only with a drafter named here. `mtp` names the
/// block in the model file, so it is no drafter where the file has none.
pub fn asks_for_drafter(options: &BTreeMap<String, Value>, has_mtp: bool, moe: bool) -> bool {
    let names_one = |item: &str| match item.trim() {
        "" | "none" => false,
        "mtp" => has_mtp,
        _ => true,
    };
    match options.get("drafters") {
        None | Some(Value::Null) => has_mtp && !moe,
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).any(names_one),
        Some(Value::String(s)) => s.split(',').any(names_one),
        Some(_) => true,
    }
}

/// Whether a load that asked for a drafter ran without one: Ares' plan line
/// says "no speculation" and no draft was accepted. Nothing is said when the
/// log had no such line.
pub fn left_drafter_out(asked: bool, candidate: &Candidate) -> bool {
    asked
        && candidate.drafts_accepted.is_none()
        && candidate
            .measured
            .as_ref()
            .is_some_and(|m| m.mtp == Some(false) && !m.dflash)
}

/// The drafter a measured limit holds for: the drafters named (`mtp` when
/// unset) and whether they draft from a smaller vocabulary, since each takes
/// other VRAM.
pub fn drafter_key(options: &BTreeMap<String, Value>) -> String {
    let named = match options.get("drafters") {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(str::trim)
            .collect::<Vec<_>>()
            .join(","),
        Some(Value::String(s)) => s.trim().to_owned(),
        _ => "mtp".into(),
    };
    let vocabulary = options
        .get("draft-vocab")
        .and_then(Value::as_str)
        .is_some_and(|v| !v.trim().is_empty());
    format!("{named}{}", if vocabulary { "+draft-vocab" } else { "" })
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
    /// The longest context that ran with the drafter asked for, and the
    /// shortest Ares loaded without it.
    drafting: Option<u64>,
    dropped: Option<u64>,
    drafter_probes: usize,
    /// Writing speeds of the context probes with the drafter and without.
    drafted_tps: Vec<f64>,
    dropped_tps: Vec<f64>,
    /// A load without the drafter: its context, the VRAM its plan counted
    /// and the VRAM of 1000 tokens, to tell what a wider step takes.
    plain: Option<(u64, u64, u64)>,
    /// A load failed in a way no context helps: nothing else is tried.
    pub hopeless: Option<String>,
}

/// Less context than this is too little to use: the search does not halve
/// below it and the ranking leaves such a result out.
pub const MIN_USEFUL_CONTEXT: u64 = 8192;

/// At most this many context probes, the boundary is then close enough.
const CONTEXT_PROBES: usize = 5;

/// A limit narrowed down to this many tokens is close enough.
pub const NARROWED: u64 = 2048;

/// At most this many loads between a context that keeps the drafter and one
/// that does not.
const DRAFTER_PROBES: usize = 4;

/// A drafter sets the context when it writes this much faster than Ares
/// without it; for less, more context is worth more.
const DRAFTER_PAYS: f64 = 1.1;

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
            drafting: None,
            dropped: None,
            drafter_probes: 0,
            drafted_tps: Vec::new(),
            dropped_tps: Vec::new(),
            plain: None,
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
        if candidate.status == "done"
            && candidate.drafter_dropped
            && candidate.options.contains_key("ubatch-size")
        {
            self.wider_step_without_drafter(context, candidate);
            return;
        }
        // Only candidates that differ from the base in context and in
        // nothing that takes VRAM per token say where the boundary is.
        let context_only = candidate.options.keys().all(|k| k == "context");
        if !context_only {
            return;
        }
        match candidate.status.as_str() {
            "done" => {
                self.loaded = Some(self.loaded.map_or(context, |l| l.max(context)));
                if candidate.drafter_dropped {
                    self.dropped = Some(self.dropped.map_or(context, |d| d.min(context)));
                    self.dropped_tps.extend(candidate.decode_tps);
                    self.plain = candidate
                        .measured
                        .as_ref()
                        .and_then(|m| Some((context, m.planned?, m.kv_per_1000?)));
                } else if self.asks_for_drafter() {
                    self.drafting = Some(self.drafting.map_or(context, |d| d.max(context)));
                    self.drafted_tps.extend(candidate.decode_tps);
                }
            }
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

    /// A wider step took the drafter's room at a context that kept it: try it
    /// where the VRAM its plan counted beyond the usual step is free again,
    /// and nothing wider still, which would cost more context.
    fn wider_step_without_drafter(&mut self, context: u64, candidate: &Candidate) {
        if self.drafting.is_none_or(|d| d < context) {
            return;
        }
        let rows =
            |options: &BTreeMap<String, Value>| options.get("ubatch-size").and_then(Value::as_u64);
        let step = rows(&candidate.options);
        self.variants.retain(|(options, _)| rows(options) <= step);
        let planned = candidate.measured.as_ref().and_then(|m| m.planned);
        let (Some((at, plain, per_1000)), Some(planned)) = (self.plain, planned) else {
            return;
        };
        let per_token = per_1000 as f64 / 1000.0;
        let usual = plain as f64 + (context as f64 - at as f64) * per_token;
        let tokens = (planned as f64 - usual) / per_token;
        if !tokens.is_finite() || tokens <= 0.0 {
            return;
        }
        let shorter = round_down(context.saturating_sub(tokens.ceil() as u64 + 1024));
        if shorter >= MIN_USEFUL_CONTEXT {
            let mut options = candidate.options.clone();
            options.insert("context".into(), json!(shorter));
            self.variants.push((
                options,
                format!("the same step, at {shorter} tokens, where the drafter has room again"),
            ));
        }
    }

    /// Whether the model has an MTP block, and is a mixture.
    pub fn drafts_with(&self) -> (bool, bool) {
        (self.start.has_mtp, self.start.moe)
    }

    fn asks_for_drafter(&self) -> bool {
        asks_for_drafter(&self.base.options, self.start.has_mtp, self.start.moe)
    }

    /// Whether the drafter writes enough faster to keep it over a longer
    /// context. Assumed so until both were timed.
    fn drafter_pays(&self) -> bool {
        match (
            median(self.drafted_tps.clone()),
            median(self.dropped_tps.clone()),
        ) {
            (Some(with), Some(without)) => with > without * DRAFTER_PAYS,
            _ => true,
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
                    self.stage = if self.objective == Objective::Speed {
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

    /// The next context to load. Where Ares left the drafter out, a context
    /// that keeps it: first when the drafter pays, since a longer one only
    /// writes slower, and last for the goal of the longest context.
    fn next_context(&mut self) -> Option<(u64, String)> {
        if self.dropped.is_none() || self.start.moe {
            return self.next_longest();
        }
        if self.objective == Objective::Context {
            return self.next_longest().or_else(|| self.next_drafting());
        }
        if self.drafter_pays() {
            if let Some(next) = self.next_drafting() {
                return Some(next);
            }
            if self.drafting.is_some() {
                return None;
            }
        }
        self.next_longest()
    }

    /// Narrows down the longest context that keeps the drafter.
    fn next_drafting(&mut self) -> Option<(u64, String)> {
        let dropped = self.dropped?;
        if self.drafter_probes >= DRAFTER_PROBES {
            return None;
        }
        let (at, why) = match self.drafting {
            Some(kept) if dropped > kept + NARROWED => (
                round_down(kept + (dropped - kept) / 2),
                "halfway between what kept the drafter and what Ares loaded without it",
            ),
            Some(_) => return None,
            None => {
                if dropped <= MIN_USEFUL_CONTEXT {
                    return None;
                }
                let estimate = self.start.estimate_context.map(round_down).filter(|e| {
                    (MIN_USEFUL_CONTEXT..dropped).contains(e) && !self.tried.contains(e)
                });
                match estimate {
                    Some(at) => (
                        at,
                        "Ares left the drafter out; the longest context the estimate says keeps it",
                    ),
                    None => (
                        round_down(dropped.saturating_sub((dropped / 8).max(8192)))
                            .max(MIN_USEFUL_CONTEXT),
                        "Ares left the drafter out; a shorter context, to give it room",
                    ),
                }
            }
        };
        if at < MIN_USEFUL_CONTEXT || self.tried.contains(&at) {
            return None;
        }
        self.drafter_probes += 1;
        Some((at, why.into()))
    }

    fn next_longest(&mut self) -> Option<(u64, String)> {
        let next = self.longest_probe();
        self.probes += usize::from(next.is_some());
        next
    }

    fn longest_probe(&self) -> Option<(u64, String)> {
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
            && failed > loaded + NARROWED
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
            Objective::Speed => context_of(&self.base, &BTreeMap::new()),
            // The longest that keeps a drafter worth keeping.
            Objective::Balanced
                if self.dropped.is_some() && self.drafting.is_some() && self.drafter_pays() =>
            {
                self.drafting
            }
            // Nothing loaded: the shortest context tried, where a variant
            // that takes less VRAM (no drafter) has the best chance.
            _ => self
                .loaded
                .or(self.failed)
                .or_else(|| context_of(&self.base, &BTreeMap::new())),
        }
    }

    /// Whether the variants start with the drafter on or off. Not once a
    /// context probe already ran without it.
    fn drafter_variant(&self) -> bool {
        self.dropped.is_none()
            && (self.asks_for_drafter() || (self.start.has_mtp && !self.start.moe))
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
        // The drafter, on and off: it changes speed, never the text. `none`
        // turns speculation off. A probe Ares ran without the drafter showed
        // that speed already.
        if self.asks_for_drafter() {
            if self.dropped.is_none() {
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
            }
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
    /// Ares ran it without the drafter it asked for.
    #[serde(default)]
    pub drafter_dropped: bool,
}

/// How far a drafted reply's speed can lie from the next one's with the same
/// settings: a candidate timed once has no spread of its own to judge by.
const DRAFT_SPREAD: f64 = 0.15;

/// What a drafted candidate is scored with.
struct Shared {
    decode: f64,
    prompt: Option<f64>,
    steadiness: f64,
}

/// Drafted candidates whose cold runs all overlap each other, and the speeds
/// in all their ranges.
struct Pool {
    low: f64,
    high: f64,
    shared: Rc<Shared>,
}

/// What each drafted candidate is scored with: writing and reading speed and
/// steadiness.
///
/// With a drafter the writing speed depends on how much of the text it
/// guesses, and each context is timed on a text of its own length, so the
/// same settings vary far more (95 to 227 tok/s seen) than context changes
/// them (1 % without a drafter). Candidates that differ only in context and
/// whose runs come close are therefore scored with their runs together; else
/// luck with the text would pick the context. A candidate with another
/// setting changed is measured against those (`beside_context_probes`).
fn shared_speeds(base: &Config, candidates: &[Candidate]) -> BTreeMap<usize, Rc<Shared>> {
    let mut groups: BTreeMap<String, Vec<ColdRuns>> = BTreeMap::new();
    for c in candidates {
        if let Some(runs) = ColdRuns::of(c) {
            groups.entry(other_settings(c)).or_default().push(runs);
        }
    }
    let mut shared = BTreeMap::new();
    let mut probes: Vec<Pool> = Vec::new();
    for (settings, mut group) in groups {
        group.sort_by(|a, b| a.low.total_cmp(&b.low));
        // Candidates whose ranges all overlap each other: a chain of small
        // steps must not make the ends of it equal.
        let mut from = 0;
        while from < group.len() {
            let mut high = group[from].high;
            let mut to = from + 1;
            while to < group.len() && group[to].low <= high {
                high = high.min(group[to].high);
                to += 1;
            }
            let same = &group[from..to];
            let speed = median(same.iter().flat_map(|g| g.speeds.clone()).collect());
            let steady = same.iter().map(|g| g.steadiness).sum::<f64>() / same.len() as f64;
            if let Some(decode) = speed {
                let together = Rc::new(Shared {
                    decode,
                    prompt: median(same.iter().filter_map(|g| g.prompt).collect()),
                    steadiness: steady,
                });
                if same.len() > 1 {
                    shared.extend(same.iter().map(|g| (g.n, together.clone())));
                }
                if settings == CONTEXT_ONLY {
                    probes.push(Pool {
                        low: same[same.len() - 1].low,
                        high,
                        shared: together,
                    });
                }
            }
            from = to;
        }
    }
    let beside: Vec<(usize, Rc<Shared>)> = candidates
        .iter()
        .filter(|c| !shared.contains_key(&c.n))
        .filter_map(|c| {
            let scored = beside_context_probes(base, c, candidates, &shared, &probes)?;
            Some((c.n, Rc::new(scored)))
        })
        .collect();
    shared.extend(beside);
    shared
}

/// What a drafted candidate with more than its context changed is scored
/// with, so that it is not compared by its own luck with the text to context
/// probes scored together. The probe at the same context was timed on the
/// same text: the difference to it is real, and counts from what that probe
/// is scored with. A micro-batch alone at its context (measured again where
/// it had room) has no such probe; it does not change the writing speed
/// beyond that luck, so it takes the speed of the probes its runs come close
/// to. None: its own runs count.
fn beside_context_probes(
    base: &Config,
    candidate: &Candidate,
    candidates: &[Candidate],
    shared: &BTreeMap<usize, Rc<Shared>>,
    probes: &[Pool],
) -> Option<Shared> {
    let settings = other_settings(candidate);
    if settings == CONTEXT_ONLY {
        return None;
    }
    let own = ColdRuns::of(candidate)?;
    let speed = median(own.speeds.clone())?;
    let at = context_run(base, candidate);
    let twin = candidates
        .iter()
        .filter(|c| other_settings(c) == CONTEXT_ONLY && context_run(base, c) == at)
        .find_map(ColdRuns::of);
    if let Some(twin) = twin {
        let together = shared.get(&twin.n)?;
        let twin_speed = median(twin.speeds).filter(|s| *s > 0.0)?;
        let prompt = match (own.prompt, twin.prompt, together.prompt) {
            (Some(own), Some(twin), Some(together)) if twin > 0.0 => Some(together * own / twin),
            _ => own.prompt,
        };
        return Some(Shared {
            decode: together.decode * speed / twin_speed,
            prompt,
            steadiness: (together.steadiness + own.steadiness - twin.steadiness).clamp(0.0, 1.0),
        });
    }
    let step_only = candidate
        .options
        .keys()
        .all(|k| k == "context" || k == "ubatch-size");
    let off = |p: &Pool| (p.shared.decode - speed).abs();
    probes
        .iter()
        .filter(|p| step_only && own.low <= p.high && p.low <= own.high)
        .min_by(|a, b| off(a).total_cmp(&off(b)))
        .map(|p| Shared {
            decode: p.shared.decode,
            prompt: own.prompt,
            steadiness: p.shared.steadiness,
        })
}

/// `other_settings` of a candidate that changes nothing but the context.
const CONTEXT_ONLY: &str = "{}";

/// What a candidate changes besides the context.
fn other_settings(candidate: &Candidate) -> String {
    let mut rest = candidate.options.clone();
    rest.remove("context");
    serde_json::to_string(&rest).unwrap_or_default()
}

/// The context a candidate ran with: where the configuration leaves it
/// unset, what Ares chose, from its plan.
fn context_run(base: &Config, candidate: &Candidate) -> Option<u64> {
    context_of(base, &candidate.options)
        .or_else(|| candidate.measured.as_ref().and_then(|m| m.context))
}

/// The cold runs of one drafted candidate.
struct ColdRuns {
    n: usize,
    low: f64,
    high: f64,
    prompt: Option<f64>,
    steadiness: f64,
    speeds: Vec<f64>,
}

impl ColdRuns {
    /// None for a candidate that did not load, was not timed or did not draft.
    fn of(c: &Candidate) -> Option<Self> {
        let speeds: Vec<f64> = c
            .runs
            .iter()
            .filter(|r| r.kind == "cold")
            .filter_map(|r| r.decode_tps)
            .collect();
        if c.status != "done" || c.drafts_accepted.is_none() || speeds.is_empty() {
            return None;
        }
        Some(Self {
            n: c.n,
            low: speeds.iter().cloned().fold(f64::MAX, f64::min) * (1.0 - DRAFT_SPREAD),
            high: speeds.iter().cloned().fold(f64::MIN, f64::max) * (1.0 + DRAFT_SPREAD),
            prompt: median_run("cold", &c.runs).and_then(|r| r.prompt_tps),
            steadiness: steadiness(&c.runs),
            speeds,
        })
    }
}

/// What the ranking says of contexts Ares ran without the drafter.
fn drafter_note(rows: &[Rank], candidates: &[Candidate], objective: Objective) -> Option<String> {
    // A wider step takes the drafter's room too; only the context counts.
    let context_only = |r: &&Rank| {
        candidates
            .iter()
            .any(|c| c.n == r.n && c.options.keys().all(|k| k == "context"))
    };
    let speed = |r: &Rank| {
        r.decode_tps
            .map(|d| format!(" (writing {d:.1} tok/s)"))
            .unwrap_or_default()
    };
    let first = rows
        .iter()
        .filter(context_only)
        .filter(|r| r.drafter_dropped)
        .min_by_key(|r| r.context)?;
    let from = first.context?;
    let mut note = format!(
        " Ares left the drafter out at {from} tokens{}, without an error.",
        speed(first)
    );
    let kept = rows
        .iter()
        .filter(|r| !r.drafter_dropped && r.context.is_some_and(|c| c < from))
        .max_by_key(|r| r.context);
    if let Some(kept) = kept
        && (objective == Objective::Context || rows[0].drafter_dropped)
        && kept
            .decode_tps
            .zip(first.decode_tps)
            .is_none_or(|(with, without)| with > without)
    {
        note.push_str(&format!(
            " The longest that kept it: #{}, {} tokens{}.",
            kept.n,
            kept.context.unwrap_or_default(),
            speed(kept)
        ));
    }
    Some(note)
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
                context: context_run(base, c),
                decode_tps: cold.as_ref().and_then(|r| r.decode_tps),
                prompt_tps: cold.as_ref().and_then(|r| r.prompt_tps),
                steadiness: steadiness(&c.runs),
                drafter_dropped: c.drafter_dropped,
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
    let shared = shared_speeds(base, candidates);
    let decode_of = |r: &Rank| {
        shared
            .get(&r.n)
            .map(|s| s.decode)
            .or(r.decode_tps)
            .unwrap_or(0.0)
    };
    let steady_of = |r: &Rank| shared.get(&r.n).map_or(r.steadiness, |s| s.steadiness);
    let prompt_of = |r: &Rank| {
        shared
            .get(&r.n)
            .and_then(|s| s.prompt)
            .or(r.prompt_tps)
            .unwrap_or(0.0)
    };
    let max_decode = top(&decode_of);
    let max_prompt = top(&prompt_of);
    let max_context = top(&|r| r.context.unwrap_or(0) as f64);
    for row in &mut rows {
        let decode = decode_of(row) / max_decode;
        let prompt = prompt_of(row) / max_prompt;
        let context = row.context.unwrap_or(0) as f64 / max_context;
        row.score = match objective {
            Objective::Balanced => {
                0.55 * decode + 0.20 * prompt + 0.15 * context + 0.10 * steady_of(row)
            }
            Objective::Context => context + 0.01 * decode,
            Objective::Speed => decode + 0.01 * prompt,
        };
    }
    // Without timings nothing shows how much slower Ares writes without the
    // drafter, so a context that lost it comes after those that kept it, as
    // the search assumes too (`drafter_pays`). The goal of the longest
    // context takes it all the same.
    let untimed = rows.iter().all(|r| r.decode_tps.is_none());
    let after = |r: &Rank| untimed && objective != Objective::Context && r.drafter_dropped;
    rows.sort_by(|a, b| {
        after(a)
            .cmp(&after(b))
            .then(b.score.partial_cmp(&a.score).unwrap())
            .then(a.n.cmp(&b.n))
    });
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
    };
    if let Some(second) = rows.get(1) {
        why.push_str(&format!(
            " Next: #{} ({}, {}).",
            second.n,
            speed(second),
            context(second)
        ));
        if objective == Objective::Balanced
            && let (Some(a), Some(b)) = (shared.get(&best.n), shared.get(&second.n))
            && Rc::ptr_eq(a, b)
        {
            why.push_str(" Their writing speeds differ by the text the drafter guessed, not by the context, so they count as equal.");
        }
    }
    why.push_str(&drafter_note(&rows, candidates, objective).unwrap_or_default());
    (rows, why)
}

/// The per cent of its context a result leaves free when it is kept and
/// nobody said how much. The longest context that loads has no VRAM to spare;
/// nor has the longest that keeps the drafter, which Ares drops without an
/// error when another program takes a little more. `in_place`: written into
/// the tuned configuration, whose own context stays when the result did not
/// change it. The dashboard shows the same (`tunedMargin` in `web/app.js`).
pub fn default_margin(job: &Job, candidate: &Candidate, in_place: bool) -> Option<f64> {
    let changed = candidate.options.contains_key("context");
    let known = changed
        || job
            .base
            .as_ref()
            .is_some_and(|base| context_run(base, candidate).is_some());
    let lost = job
        .candidates
        .iter()
        .any(|c| c.status == "done" && c.drafter_dropped);
    let tight = match job.objective {
        Objective::Context => known && (changed || !in_place),
        Objective::Balanced => changed && lost && !candidate.drafter_dropped,
        Objective::Speed => false,
    };
    tight.then_some(TIGHT_MARGIN)
}

/// `default_margin` of a result with no VRAM to spare, in per cent.
const TIGHT_MARGIN: f64 = 5.0;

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
    /// With the drafter `drafter` names (`drafter_key`): the longest context
    /// that ran with it, and the shortest Ares loaded without it.
    #[serde(default)]
    pub drafter: Option<String>,
    #[serde(default)]
    pub drafting: Option<u64>,
    #[serde(default)]
    pub dropped: Option<u64>,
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

    /// Takes in what a job measured of one drafter. A job that saw Ares
    /// leave it out replaces longer contexts measured before: the card has
    /// less to give now.
    pub fn note_drafter(&mut self, drafter: String, kept: Option<u64>, dropped: Option<u64>) {
        if self.drafter.as_ref() != Some(&drafter) {
            (self.drafting, self.dropped) = (None, None);
            self.drafter = Some(drafter);
        }
        self.drafting = kept.max(self.drafting.filter(|k| dropped.is_none_or(|d| *k < d)));
        self.dropped = dropped.or(self
            .dropped
            .filter(|d| self.drafting.is_none_or(|k| *d > k)));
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
            has_mtp: true,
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
    fn a_stored_job_with_a_goal_that_is_gone_still_opens_and_a_new_one_is_refused() {
        let mut job = serde_json::to_value(crate::tuning::Job::default()).unwrap();
        job["objective"] = json!("throughput");
        job["candidates"] = json!([{
            "n": 1, "options": { "parallel": 2 }, "status": "done", "load_seconds": 20.0,
            "measured": null, "decode_tps": 90.0, "prompt_tps": null,
            "drafts_accepted": null, "error": null, "log_tail": [],
            "concurrent": { "requests": 2, "delivered_tps": 160.0 }
        }]);
        job["ranking"] = json!([{
            "n": 1, "score": 1.0, "context": 90_112, "decode_tps": 90.0,
            "prompt_tps": null, "steadiness": 1.0, "parallel": 2, "delivered_tps": 160.0
        }]);
        let job: crate::tuning::Job = serde_json::from_value(job).unwrap();
        assert_eq!(job.objective, Objective::Balanced);
        assert_eq!(job.candidates[0].decode_tps, Some(90.0));
        assert_eq!(job.ranking[0].n, 1);
        let speed: crate::tuning::Job = serde_json::from_value({
            let mut job = serde_json::to_value(crate::tuning::Job::default()).unwrap();
            job["objective"] = json!("speed");
            job
        })
        .unwrap();
        assert_eq!(speed.objective, Objective::Speed);
        assert!(serde_json::from_value::<Objective>(json!("throughput")).is_err());
    }

    #[test]
    fn a_search_never_changes_the_parallel_requests() {
        for moe in [false, true] {
            for objective in [Objective::Balanced, Objective::Context, Objective::Speed] {
                let start = Start {
                    trained: 262_144,
                    has_mtp: true,
                    moe,
                    ..Start::default()
                };
                let mut config = base(90_112, true);
                config.options.insert("parallel".into(), json!(2));
                let mut search = Search::new(objective, config, start, 12, far());
                let mut done = Vec::new();
                while let Some((c, why)) = search.next(&done) {
                    assert!(!c.contains_key("parallel"), "{why}");
                    done.push(result(done.len() + 1, c, true, None));
                }
                assert!(done.len() > 1);
            }
        }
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
            for objective in [Objective::Balanced, Objective::Context, Objective::Speed] {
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

#[cfg(test)]
mod drafter_tests {
    use super::tests::{base, far, result};
    use super::*;

    const MIB: u64 = 1 << 20;

    /// The 27B UD-IQ3_XXS on the RTX 4080 as measured on 2026-12-24: Ares'
    /// plan with and without the MTP block, the VRAM of a wider step, and
    /// what it does where the drafter or the context has no room.
    fn load(n: usize, base: &Config, options: BTreeMap<String, Value>) -> Candidate {
        let context = context_of(base, &options).unwrap();
        let rows = options
            .get("ubatch-size")
            .and_then(Value::as_u64)
            .unwrap_or(512);
        let room = 13_892.0;
        let step = (rows as f64 - 512.0) * 191.0 / 512.0;
        let plain = 13_404.0 + (context as f64 - 93_184.0) * 0.0332 + step;
        let drafted = 13_435.0 + (context as f64 - 77_824.0) * 0.0343 + step;
        let asked = candidate_drafts(base, &options);
        if plain > room {
            let held = context - ((plain - room) / 0.0332) as u64;
            let error = format!(
                "--context {context}: the devices hold about {held} tokens of context for 1 sequence with this plan"
            );
            return result(n, options, false, Some(&error));
        }
        let kept = asked && drafted <= room;
        let mut c = result(n, options, true, None);
        c.measured = Some(crate::memory::MeasuredLoad {
            context: Some(context),
            mtp: Some(kept),
            planned: Some(((if kept { drafted } else { plain }) * MIB as f64) as u64),
            kv_per_1000: Some((33.2 * MIB as f64) as u64),
            ..Default::default()
        });
        c.drafts_accepted = kept.then_some(0.6);
        c.decode_tps = Some(if kept { 120.0 } else { 44.5 });
        c.runs = vec![BenchRun {
            kind: "cold".into(),
            decode_tps: c.decode_tps,
            prompt_tps: Some(1650.0),
            ..BenchRun::default()
        }];
        c.drafter_dropped = left_drafter_out(asked, &c);
        c
    }

    fn candidate_drafts(base: &Config, overrides: &BTreeMap<String, Value>) -> bool {
        let mut options = base.options.clone();
        options.extend(overrides.clone());
        asks_for_drafter(&options, true, false)
    }

    fn run(objective: Objective, base: &Config, estimate: u64, loads: usize) -> Vec<Candidate> {
        let start = Start {
            estimate_context: Some(estimate),
            trained: 262_144,
            has_mtp: true,
            ..Start::default()
        };
        let mut search = Search::new(objective, base.clone(), start, loads, far());
        let mut done = Vec::new();
        while let Some((options, _)) = search.next(&done) {
            done.push(load(done.len() + 1, base, options));
        }
        done
    }

    fn contexts(base: &Config, done: &[Candidate]) -> Vec<u64> {
        done.iter()
            .filter(|c| c.options.keys().all(|k| k == "context"))
            .map(|c| context_of(base, &c.options).unwrap())
            .collect()
    }

    #[test]
    fn a_balanced_search_finds_the_longest_context_that_keeps_the_drafter() {
        let base = base(77_824, true);
        let done = run(Objective::Balanced, &base, 93_184, 8);
        assert_eq!(
            contexts(&base, &done),
            [77_824, 93_184, 84_992, 89_088, 91_136]
        );
        assert!(done[1].drafter_dropped && !done[4].drafter_dropped);
        // The probe without the drafter showed that speed already.
        assert!(done.iter().all(|c| !c.options.contains_key("drafters")));
        // The wider step takes the drafter's room at 91,136: once more where
        // it has room again, and no step wider still.
        assert_eq!(done.len(), 7, "{done:#?}");
        assert!(done[5].drafter_dropped);
        assert_eq!(done[6].options["ubatch-size"], 1_024);
        assert!(!done[6].drafter_dropped, "{:?}", done[6].options);
        assert!(context_of(&base, &done[6].options).unwrap() > 80_000);

        let (rows, why) = rank(&base, &done, Objective::Balanced);
        assert_eq!(rows[0].context, Some(91_136), "{why}");
        assert!(
            why.contains("Ares left the drafter out at 93184 tokens (writing 44.5 tok/s)"),
            "{why}"
        );
    }

    #[test]
    fn a_configuration_that_lost_its_drafter_is_searched_shorter() {
        let base = base(102_400, true);
        let done = run(Objective::Balanced, &base, 102_400, 12);
        assert!(done[0].drafter_dropped);
        let kept = done.iter().filter(|c| !c.drafter_dropped);
        let longest = kept
            .filter_map(|c| context_of(&base, &c.options))
            .max()
            .unwrap();
        assert!((88_000..=91_157).contains(&longest), "{longest}");
        let (rows, why) = rank(&base, &done, Objective::Balanced);
        assert_eq!(rows[0].context, Some(longest), "{why}");
    }

    #[test]
    fn the_longest_context_is_still_found_and_the_drafters_named() {
        let base = base(77_824, true);
        let done = run(Objective::Context, &base, 93_184, 12);
        let (rows, why) = rank(&base, &done, Objective::Context);
        assert!(rows[0].context.unwrap() >= 105_000, "{why}");
        assert!(rows[0].drafter_dropped);
        assert!(why.contains("The longest that kept it: #"), "{why}");
        assert!(why.contains("91136 tokens (writing 120.0 tok/s)"), "{why}");
    }

    #[test]
    fn a_drafter_that_gives_little_does_not_hold_the_context_back() {
        let start = Start {
            estimate_context: Some(93_184),
            trained: 262_144,
            has_mtp: true,
            ..Start::default()
        };
        let base = base(77_824, true);
        let mut search = Search::new(Objective::Balanced, base.clone(), start, 12, far());
        let mut done = Vec::new();
        while let Some((options, _)) = search.next(&done) {
            let mut c = load(done.len() + 1, &base, options);
            c.decode_tps = c
                .decode_tps
                .map(|_| if c.drafter_dropped { 44.5 } else { 46.0 });
            done.push(c);
        }
        assert!(
            contexts(&base, &done).into_iter().max().unwrap() > 100_000,
            "{:?}",
            contexts(&base, &done)
        );
    }

    #[test]
    fn a_drafter_is_missed_only_when_asked_for() {
        let mut c = result(1, BTreeMap::new(), true, None);
        // No line about it in the log: nothing is said.
        assert!(!left_drafter_out(true, &c));
        c.measured = Some(crate::memory::MeasuredLoad {
            mtp: Some(false),
            ..Default::default()
        });
        assert!(left_drafter_out(true, &c));
        assert!(!left_drafter_out(false, &c));
        c.measured.as_mut().unwrap().dflash = true;
        assert!(!left_drafter_out(true, &c));

        let options = |v: Value| BTreeMap::from([("drafters".to_string(), v)]);
        assert!(asks_for_drafter(&BTreeMap::new(), true, false));
        assert!(!asks_for_drafter(&BTreeMap::new(), true, true));
        assert!(!asks_for_drafter(&options(json!(["none"])), true, false));
        assert!(asks_for_drafter(&options(json!(["mtp"])), true, true));
        // The file has no MTP block: Ares cannot have left it out.
        assert!(!asks_for_drafter(&options(json!(["mtp"])), false, false));
        assert!(!asks_for_drafter(
            &options(json!("mtp, none")),
            false,
            false
        ));
        assert!(asks_for_drafter(
            &options(json!(["mtp", "/m/drafter.gguf"])),
            false,
            false
        ));
    }

    #[test]
    fn luck_with_the_text_does_not_pick_the_context() {
        // Seen on the 27B: cold runs of the same settings from 95 to 170.
        let drafted = |n: usize, context: u64, speeds: [f64; 3]| {
            let mut c = result(
                n,
                [("context".to_string(), json!(context))].into(),
                true,
                None,
            );
            c.drafts_accepted = Some(0.6);
            c.runs = speeds
                .iter()
                .map(|s| BenchRun {
                    kind: "cold".into(),
                    decode_tps: Some(*s),
                    prompt_tps: Some(1660.0),
                    ..BenchRun::default()
                })
                .collect();
            c
        };
        let short = drafted(1, 77_824, [140.0, 150.0, 145.0]);
        let long = drafted(2, 90_112, [95.0, 110.0, 142.0]);
        let list = [short.clone(), long];
        let (rows, why) = rank(&base(77_824, true), &list, Objective::Balanced);
        assert_eq!(rows[0].n, 2, "{why}");
        assert_eq!(rows[0].decode_tps, Some(110.0), "its own speed is shown");
        assert!(why.contains("count as equal"), "{why}");
        // Timed once each, as the wizard does (seen on 2026-12-24).
        let mut once = [
            drafted(1, 81_920, [109.6; 3]),
            drafted(2, 83_968, [105.0; 3]),
        ];
        for (c, prompt) in once.iter_mut().zip([1681.0, 1645.7]) {
            c.runs.truncate(1);
            c.runs[0].prompt_tps = Some(prompt);
        }
        let (rows, why) = rank(&base(77_824, true), &once, Objective::Balanced);
        assert_eq!(rows[0].n, 2, "{why}");
        // Runs that do not overlap are a real difference.
        let slow = drafted(2, 90_112, [60.0, 62.0, 61.0]);
        let (rows, why) = rank(&base(77_824, true), &[short, slow], Objective::Balanced);
        assert_eq!(rows[0].n, 1, "{why}");
        assert!(!why.contains("count as equal"), "{why}");
        // Each step is close to the next, but the ends are far apart: the
        // longest does not win with less than half the speed.
        let chain = [
            drafted(1, 65_536, [130.0; 3]),
            drafted(2, 73_728, [100.0; 3]),
            drafted(3, 81_920, [78.0; 3]),
            drafted(4, 90_112, [60.0; 3]),
        ];
        let (rows, why) = rank(&base(77_824, true), &chain, Objective::Balanced);
        assert_eq!(rows[0].n, 2, "130 and 100 count as equal: {why}");
        assert!(rows[0].score > rows[3].score + 0.1, "{rows:?}");
    }

    /// A candidate at `context` timed once, drafting.
    fn timed(n: usize, context: u64, rows: Option<u64>, decode: f64, prompt: f64) -> Candidate {
        let mut options = BTreeMap::from([("context".to_string(), json!(context))]);
        if let Some(rows) = rows {
            options.insert("ubatch-size".into(), json!(rows));
        }
        let mut c = result(n, options, true, None);
        c.drafts_accepted = Some(0.6);
        c.decode_tps = Some(decode);
        c.runs = vec![BenchRun {
            kind: "cold".into(),
            decode_tps: Some(decode),
            prompt_tps: Some(prompt),
            ..BenchRun::default()
        }];
        c
    }

    #[test]
    fn a_wider_step_is_compared_on_the_text_it_was_timed_with() {
        let winner = |probes: [f64; 2], step: Candidate| {
            let list = [
                timed(1, 77_824, None, probes[0], 1650.0),
                timed(2, 91_136, None, probes[1], 1650.0),
                step,
            ];
            let (rows, why) = rank(&base(77_824, true), &list, Objective::Balanced);
            (rows[0].n, why)
        };
        // 91,136 had the text with fewer accepted drafts; on that text the
        // wider step writes as fast and reads faster.
        let step = |decode| timed(3, 91_136, Some(1_024), decode, 1800.0);
        let (n, why) = winner([130.0, 100.0], step(101.0));
        assert_eq!(n, 3, "{why}");
        assert!(!why.contains("count as equal"), "{why}");
        // The luck reversed: a step that writes slower gains nothing by it.
        let (n, why) = winner([100.0, 130.0], step(116.0));
        assert_eq!(n, 2, "{why}");
        // Measured again at a context of its own, there is no such text: it
        // counts as fast as the probes it comes close to.
        let (n, why) = winner([130.0, 100.0], timed(3, 90_112, Some(1_024), 101.0, 1800.0));
        assert_eq!(n, 3, "{why}");
        // Far slower than all of them is a real difference.
        let (n, why) = winner([130.0, 100.0], timed(3, 90_112, Some(1_024), 50.0, 1800.0));
        assert_eq!(n, 2, "{why}");
    }

    #[test]
    fn without_timings_a_context_that_keeps_the_drafter_wins() {
        let base = base(77_824, true);
        let untimed = |objective| {
            let mut done = run(objective, &base, 93_184, 12);
            for c in &mut done {
                c.decode_tps = None;
                c.runs.clear();
            }
            done
        };
        let done = untimed(Objective::Balanced);
        let (rows, why) = rank(&base, &done, Objective::Balanced);
        assert!(!rows[0].drafter_dropped, "{why}");
        assert_eq!(rows[0].context, Some(91_136), "{why}");
        // The longest context is still that, and names the drafter's.
        let done = untimed(Objective::Context);
        let (rows, why) = rank(&base, &done, Objective::Context);
        assert!(rows[0].drafter_dropped, "{why}");
        assert!(why.contains("The longest that kept it: #"), "{why}");
    }

    #[test]
    fn a_short_context_that_lost_the_drafter_is_searched_down_to_a_useful_one() {
        // No estimate, or one too short to use.
        for estimate_context in [None, Some(6_144)] {
            let start = Start {
                estimate_context,
                trained: 262_144,
                has_mtp: true,
                ..Start::default()
            };
            let base = base(15_360, true);
            let mut search = Search::new(Objective::Balanced, base.clone(), start, 12, far());
            let mut done = Vec::new();
            while let Some((options, _)) = search.next(&done) {
                let context = context_of(&base, &options).unwrap();
                let mut c = result(done.len() + 1, options, true, None);
                c.drafter_dropped = context > 11_000;
                done.push(c);
            }
            let tried = contexts(&base, &done);
            assert_eq!(tried[..2], [15_360, 8_192], "{tried:?}");
            // Within 2,048 tokens of 11,264, which lost it.
            assert_eq!(search.drafting, Some(9_216), "{tried:?}");
        }
    }

    #[test]
    fn a_result_with_no_room_to_spare_leaves_a_margin() {
        let base = base(77_824, true);
        let job = |objective| Job {
            objective,
            base: Some(base.clone()),
            candidates: run(Objective::Balanced, &base, 93_184, 8),
            ..Job::default()
        };
        let balanced = job(Objective::Balanced);
        let [saved, dropped, .., kept] = &balanced.candidates[..5] else {
            panic!("{:?}", balanced.candidates);
        };
        assert!(dropped.drafter_dropped && !kept.drafter_dropped);
        // The longest that keeps the drafter; not the context as saved, nor
        // one without the drafter anyway.
        assert_eq!(default_margin(&balanced, kept, false), Some(5.0));
        assert_eq!(default_margin(&balanced, kept, true), Some(5.0));
        assert_eq!(default_margin(&balanced, saved, false), None);
        assert_eq!(default_margin(&balanced, dropped, false), None);
        // Nothing lost it: no limit was found.
        let mut roomy = job(Objective::Balanced);
        roomy.candidates.retain(|c| !c.drafter_dropped);
        assert_eq!(default_margin(&roomy, kept, false), None);
        // The longest context always, but a configuration's own stays.
        let longest = job(Objective::Context);
        assert_eq!(default_margin(&longest, dropped, true), Some(5.0));
        assert_eq!(default_margin(&longest, saved, false), Some(5.0));
        assert_eq!(default_margin(&longest, saved, true), None);
        assert_eq!(default_margin(&job(Objective::Speed), kept, false), None);
    }

    #[test]
    fn a_profile_keeps_where_the_drafter_had_room() {
        let mut p = Profile::default();
        p.note_drafter("mtp".into(), Some(77_824), Some(93_184));
        p.note_drafter("mtp".into(), Some(90_112), None);
        assert_eq!((p.drafting, p.dropped), (Some(90_112), Some(93_184)));
        // The card has less to give now.
        p.note_drafter("mtp".into(), Some(81_920), Some(88_064));
        assert_eq!((p.drafting, p.dropped), (Some(81_920), Some(88_064)));
        // It ran longer after all.
        p.note_drafter("mtp".into(), Some(92_160), None);
        assert_eq!((p.drafting, p.dropped), (Some(92_160), None));
        // Another drafter takes other VRAM.
        p.note_drafter("mtp+draft-vocab".into(), None, Some(95_232));
        assert_eq!((p.drafting, p.dropped), (None, Some(95_232)));
    }
}
