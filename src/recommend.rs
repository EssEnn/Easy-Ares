//! Safe runtime settings for a model on this machine (`docs/auto-tune.md`
//! section 9): which K/V format, how much context, drafters, images, prompt
//! cache and RAM, each with the reason it was chosen. The memory side comes
//! from `memory::estimate`, so a recommendation and the memory panel agree.
//!
//! Sampling and chat settings are never recommended: they stay at Ares'
//! defaults unless a configuration is copied. `expert-prune` is never
//! recommended: it changes what the model writes.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::capabilities::Build;
use crate::companions::{self, Candidate, Companions};
use crate::hardware::Hardware;
use crate::memory::{self, DraftForm, Environment, ModelFacts};
use crate::search::MIN_USEFUL_CONTEXT;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// The objective the owner chose as the default (`docs/auto-tune.md` §2).
pub const OBJECTIVE: &str = "balanced";

/// The runtime options a recommendation may set. Everything else (sampling,
/// chat, thinking, identity) is left as it is.
pub const RUNTIME_KEYS: &[&str] = &[
    "context",
    "kv",
    "parallel",
    "drafters",
    "draft-vocab",
    "mmproj",
    "mmproj-weights",
    "image-max-tokens",
    "cache",
    "cache-size",
    "ram",
    "queue",
    "max-tokens",
    "batch-size",
    "ubatch-size",
];

/// What a recommendation keeps on a configuration, so the editor can mark
/// fields as recommended or changed and reset them.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Recommended {
    pub at: u64,
    pub objective: String,
    pub confidence: String,
    pub hardware: String,
    pub options: BTreeMap<String, Value>,
    pub reasons: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Estimates {
    pub status: String,
    pub headline: String,
    pub vram_used: Option<u64>,
    pub vram_budget: Option<u64>,
    pub ram_used: Option<u64>,
    pub ram_budget: Option<u64>,
    pub context: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Recommendation {
    pub model: String,
    pub objective: String,
    pub options: BTreeMap<String, Value>,
    pub reasons: BTreeMap<String, String>,
    /// Options left out, and why (the build lacks them, nothing to point at).
    pub omitted: BTreeMap<String, String>,
    pub estimates: Estimates,
    /// `measured` when the estimate rests on a load Ares measured.
    pub confidence: String,
    pub warnings: Vec<String>,
    /// What the user could choose that Easy-Ares does not, such as fewer K/V
    /// bits for more context.
    #[serde(default)]
    pub suggestions: Vec<String>,
    pub hardware: String,
}

impl Recommendation {
    pub fn keep(&self) -> Recommended {
        Recommended {
            at: crate::util::now_secs(),
            objective: self.objective.clone(),
            confidence: self.confidence.clone(),
            hardware: self.hardware.clone(),
            options: self.options.clone(),
            reasons: self.reasons.clone(),
        }
    }
}

/// What test loads say of the context, in tokens before the usual VRAM to
/// spare: the longest that ran with these settings, and the shortest known to
/// be too long.
#[derive(Debug, Clone, Copy, PartialEq)]
struct MeasuredRoom {
    fits: Option<u64>,
    limit: Option<Limit>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Limit {
    /// The room Ares named, or the longest context that loaded.
    Room(u64),
    /// Ares loaded this context without the drafter.
    Dropped(u64),
}

impl Limit {
    fn tokens(self) -> u64 {
        match self {
            Limit::Room(n) | Limit::Dropped(n) => n,
        }
    }

    fn said(self) -> String {
        match self {
            Limit::Dropped(n) => format!("Ares left the drafter out at {} tokens", tokens(n)),
            Limit::Room(n) => format!("Ares has room for at most {} tokens", tokens(n)),
        }
    }
}

impl MeasuredRoom {
    /// The longest context that may run. A limit close above what fitted adds
    /// nothing: then the context that is known to run counts.
    fn longest(&self) -> Option<u64> {
        let limit = self.limit?.tokens();
        Some(match self.fits {
            Some(n) if limit <= n + crate::search::NARROWED => n,
            _ => limit,
        })
    }
}

/// `n` tokens less the usual 512 MiB to spare, in whole 1,024.
fn with_spare(n: u64, per_1000: u64, facts: &ModelFacts) -> u64 {
    let spare = (512 * MIB).checked_div(per_1000.max(1) / 1000).unwrap_or(0);
    (n.saturating_sub(spare).min(facts.trained_context) / 1024) * 1024
}

/// The measured limit that leaves less than a useful context beside the
/// drafter `options` ask for, when there is one.
fn drafter_without_room(
    profile: &crate::search::Profile,
    options: &BTreeMap<String, Value>,
    estimate: &memory::Estimate,
    facts: &ModelFacts,
) -> Option<Limit> {
    let room = measured_room(profile, true, options);
    let per_1000 = estimate.context.as_ref().map_or(0, |c| c.per_1000_tokens);
    let most = with_spare(room.longest()?, per_1000, facts);
    room.limit.filter(|_| most < MIN_USEFUL_CONTEXT)
}

/// The context for a model whose drafter is left out for want of room, and
/// what was measured of it; None where the estimate (`estimated`, with its
/// VRAM to spare) counts. Ares' own figure of the room is a limit. Without
/// one, the longest context that loaded is no limit, but the estimate was
/// wrong about the drafter already, so nothing longer is promised.
fn room_without_drafter(
    profile: &crate::search::Profile,
    estimated: u64,
    per_1000: u64,
    facts: &ModelFacts,
) -> (u64, Option<String>) {
    if let (Some(_), Some(room)) = (profile.held, profile.room()) {
        let at = with_spare(room, per_1000, facts);
        let said = format!(
            "Ares has room for {} tokens without the drafter; {} leaves 512 MiB to spare",
            tokens(room),
            tokens(at)
        );
        return (at, Some(said));
    }
    match profile.loaded.map(|n| n / 1024 * 1024) {
        Some(n) if (MIN_USEFUL_CONTEXT..estimated).contains(&n) => (
            n,
            Some(format!(
                "Ares loaded {} tokens without the drafter, the longest tried",
                tokens(n)
            )),
        ),
        _ => (estimated, None),
    }
}

/// With a drafter only loads that ran with the same one say what fits: Ares
/// loads a longer context without the drafter, much slower. Its own figure of
/// the room is for the model without a drafter, so with one it is only a
/// limit.
fn measured_room(
    profile: &crate::search::Profile,
    drafts: bool,
    options: &BTreeMap<String, Value>,
) -> MeasuredRoom {
    if !drafts {
        let room = profile.room();
        return MeasuredRoom {
            fits: room,
            limit: room.map(Limit::Room),
        };
    }
    let same = profile.drafter.as_deref() == Some(crate::search::drafter_key(options).as_str());
    let dropped = profile.dropped.filter(|_| same).map(Limit::Dropped);
    let held = profile.held.and(profile.room()).map(Limit::Room);
    MeasuredRoom {
        fits: profile.drafting.filter(|_| same),
        limit: [dropped, held]
            .into_iter()
            .flatten()
            .min_by_key(|l| l.tokens()),
    }
}

/// Everything a recommendation reads besides the model.
pub struct Inputs<'a> {
    pub hardware: &'a Hardware,
    pub build: Option<&'a Build>,
    /// The drafters and image projectors in the model folders, each marked
    /// whether Ares would take it for this model.
    pub companions: &'a Companions,
    pub env: &'a Environment<'a>,
    /// Ares' working folder, for relative paths.
    pub base: Option<&'a Path>,
    /// Where the prompt cache goes; shared by all models.
    pub cache_dir: String,
    /// Ares' draft-vocabulary files (`<ares>/docs/user/draft-vocab`).
    pub draft_vocab_dir: Option<PathBuf>,
    /// The K/V format set on the configuration: the user's choice, kept.
    /// None: q8.
    pub kv: Option<String>,
    /// What test loads measured of this model on this machine (same K/V
    /// format, parallel requests and VRAM limit).
    pub profile: Option<&'a crate::search::Profile>,
    /// Settings' `--backend`: `cuda`, `vulkan`, or empty for Ares to choose.
    pub backend: &'a str,
}

/// Bits of a K/V format, for comparing them.
fn kv_bits(format: &str) -> u32 {
    match format {
        "f16" => 16,
        other => other.trim_start_matches('q').parse().unwrap_or(8),
    }
}

fn gib(bytes: u64) -> String {
    memory::gib(bytes)
}

pub(crate) fn tokens(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// `ram`: all experts, the K and V of the longest context the recommendation
/// takes (a mixture keeps them in RAM, page 0 aside) and what the engine
/// needs, within what the machine can spare: what is available less the most
/// Ares itself keeps free for other programs, a sixteenth of RAM (Ares
/// `crates/runtime/src/ram/machine.rs`).
/// Its expert tier gives memory back when they need more, so a larger
/// reserve only sends experts to the SSD (owner, 2026-11-29: 41G with 15 %
/// held back ran 19 tok/s, 50G ran 21.5).
/// `ares_ram` is what the running Ares holds of its own: it gives that back
/// when it unloads a model to load this one, so it counts as free.
fn moe_ram(facts: &ModelFacts, hw: &Hardware, ares_ram: u64, kv: &str) -> (u64, String) {
    let context = facts.trained_context.min(MOE_LONGEST_CONTEXT);
    let kv_bytes = (context as f64 * moe_kv_per_token(facts, kv)) as u64;
    let need = (facts.expert_bytes + kv_bytes + 3 * GIB).div_ceil(GIB) * GIB;
    let reserve = hw.ram.total / 16;
    let spare = (hw.ram.available + ares_ram).saturating_sub(reserve) / GIB * GIB;
    if need <= spare {
        (
            need,
            format!(
                "Holds all {} of experts in RAM, the {} of K and V of {} tokens of context, and about 3 GiB the engine needs, so none is read from the SSD.",
                gib(facts.expert_bytes),
                gib(kv_bytes),
                tokens(context)
            ),
        )
    } else {
        (
            spare.max(4 * GIB),
            format!(
                "All experts, the K and V of {} tokens and the engine need {}; the machine can spare {} (what is free less the {} Ares keeps free for other programs), so the rest is read from the SSD.",
                tokens(context),
                gib(need),
                gib(spare),
                gib(reserve)
            ),
        )
    }
}

/// The longest context the recommendation gives a mixture.
const MOE_LONGEST_CONTEXT: u64 = 131_072;

/// The micro-batch sizes a mixture is given on CUDA, the first that keeps
/// its context. Against Ares' default (512 rows on a 16 GB card), measured
/// on the RTX 4080: Flash-Next read prompts 15 % faster at 1,024 and 11 %
/// at 2,048 (`docs/research/auto-tune-small-machines.md`), so it gets
/// 1,024; the 35B 21 % at 1,024 and 25 % at 2,048, writing no slower
/// (`docs/research/qwen4-35b.md`).
fn moe_ubatch(model: &Path) -> &'static [u64] {
    if crate::sampling::path_names_model(model, &["qwen38flashnext"]) {
        &[1024]
    } else {
        &[2048, 1024]
    }
}

/// A mixture's K and V of one token in `kv`, which lie in RAM.
pub(crate) fn moe_kv_per_token(facts: &ModelFacts, kv: &str) -> f64 {
    let (k, v) = kv.split_once(',').unwrap_or((kv, kv));
    (facts.attention_layers * facts.kv_heads) as f64
        * (facts.key_length as f64 * memory::kv_element_bytes(k.trim())
            + facts.value_length as f64 * memory::kv_element_bytes(v.trim()))
}

/// `cache-size`: at most 48 GiB and 40 % of the free space, leaving 20 GiB.
fn cache_size(free: Option<u64>) -> Option<u64> {
    let free = free?;
    let size = (48 * GIB)
        .min(free * 40 / 100)
        .min(free.saturating_sub(20 * GIB));
    (size >= 2 * GIB).then_some(size / GIB * GIB)
}

/// The largest context the estimate allows, less room for 512 MiB to spare.
fn safe_context(estimate: &memory::Estimate) -> Option<u64> {
    let c = estimate.context.as_ref()?;
    let fit = c.max_fit?;
    let per_token = (c.per_1000_tokens as f64 / 1000.0).max(1.0);
    let margin = (512.0 * MIB as f64 / per_token) as u64;
    Some((fit.saturating_sub(margin).min(c.trained) / 1024) * 1024)
}

/// A mixture's context: the longest up to 131,072 tokens whose K and V fit
/// in the RAM budget with 512 MiB to spare, then halved while the estimate
/// says it does not load (the indexer keys of every page are in VRAM), down
/// to the shortest useful one; then the same without the drafter, which is
/// taken out of `trial` when only that loads. Returns the context and
/// whether RAM set it, or why nothing loads.
fn moe_context(
    facts: &ModelFacts,
    trial: &mut BTreeMap<String, Value>,
    estimate: &dyn Fn(&BTreeMap<String, Value>) -> memory::Estimate,
) -> Result<(u64, bool), String> {
    let longest = facts.trained_context.min(MOE_LONGEST_CONTEXT) / 1024 * 1024;
    let mut why = String::new();
    let had_drafter = trial.contains_key("drafters");
    for drafter in [true, false] {
        if !drafter && trial.remove("drafters").is_none() {
            break;
        }
        trial.insert("context".into(), json!(longest));
        let ram_fit = safe_context(&estimate(trial)).unwrap_or(longest);
        let mut context = longest.min(ram_fit);
        let ram_bound = context < longest;
        while context >= MIN_USEFUL_CONTEXT {
            trial.insert("context".into(), json!(context));
            let e = estimate(trial);
            if e.status != "over" {
                trial.remove("context");
                return Ok((context, ram_bound && context == longest.min(ram_fit)));
            }
            if why.is_empty() {
                why = e.headline.clone();
            }
            context = (context / 2) / 1024 * 1024;
        }
        if why.is_empty() {
            trial.insert("context".into(), json!(MIN_USEFUL_CONTEXT));
            why = estimate(trial).headline;
        }
    }
    trial.remove("context");
    Err(format!(
        "This model does not load on this machine, even with {} tokens of context{}. {why} Use a smaller quantization, a larger RAM budget or a larger card.",
        tokens(MIN_USEFUL_CONTEXT),
        if had_drafter {
            " and without the drafter"
        } else {
            ""
        }
    ))
}

#[derive(Default)]
struct Plan {
    options: BTreeMap<String, Value>,
    reasons: BTreeMap<String, String>,
}

impl Plan {
    fn set(&mut self, key: &str, value: Value, reason: String) {
        self.options.insert(key.into(), value);
        self.reasons.insert(key.into(), reason);
    }
}

pub fn recommend(model: &Path, inputs: &Inputs) -> Recommendation {
    let hw = inputs.hardware;
    let mut rec = Recommendation {
        model: model.to_string_lossy().into_owned(),
        objective: OBJECTIVE.into(),
        confidence: "estimated".into(),
        hardware: hw.fingerprint.clone(),
        warnings: hw.warnings.clone(),
        ..Default::default()
    };
    let facts = match memory::model_facts(model) {
        Ok(facts) => facts,
        Err(error) => {
            rec.warnings
                .push(format!("Cannot read the model file: {error}"));
            return rec;
        }
    };
    recommend_facts(model, &facts, inputs, rec)
}

/// The file of `kind` to take among those Ares would take for this model:
/// the one beside the model when there are several.
/// Ares' ready general draft vocabulary for a model's tokenizer, with the
/// number of tokens it lists: `qwen35-general.txt` for the Qwen3.5 family,
/// `inkling2-general.txt` for Muse Glimmer (Ares b85c4346 on).
fn ready_draft_vocab(dir: Option<&Path>, architecture: &str) -> Option<(PathBuf, usize)> {
    let file = match architecture {
        "qwen35" => "qwen35-general.txt",
        "muse-glimmer" => "inkling2-general.txt",
        _ => return None,
    };
    let path = dir?.join(file);
    let text = std::fs::read_to_string(&path).ok()?;
    let tokens = text
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.starts_with('#'))
        .count();
    (tokens > 0).then_some((path, tokens))
}

/// 61643 → "61,643".
fn thousands(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

fn matching<'a>(model: &Path, list: &'a [Candidate], kind: &str) -> Option<&'a Candidate> {
    let found: Vec<&Candidate> = list
        .iter()
        .filter(|c| c.matches && c.kind == kind)
        .collect();
    companions::best(model, &found)
}

/// The recommendation for a model whose facts are known (or made up, in tests).
pub fn recommend_facts(
    model: &Path,
    facts: &ModelFacts,
    inputs: &Inputs,
    mut rec: Recommendation,
) -> Recommendation {
    let hw = inputs.hardware;
    if !facts.supported() {
        rec.warnings.push(format!(
            "Ares does not run the {} architecture (it runs {}): it would refuse this model.",
            facts.architecture,
            crate::companions::architectures_text()
        ));
    }
    let moe = facts.is_moe();
    let vram = hw.vram_total();
    let mut plan = Plan::default();
    let mut omitted: BTreeMap<String, String> = BTreeMap::new();

    plan.set(
        "parallel",
        json!(1),
        if moe {
            let state = facts.recurrent_layers * facts.recurrent_bytes_per_layer;
            let expert = facts.expert_bytes / (facts.expert_count * facts.moe_layers).max(1);
            format!(
                "One request at a time: each more takes {} of recurrent state from the expert slots (about {} experts).",
                gib(state),
                state / expert.max(1)
            )
        } else {
            format!(
                "One request at a time suits a single user: each more needs about {} of {} and step scratch, which comes out of the context.",
                gib(memory::state_per_request(facts, inputs.kv.as_deref().unwrap_or("q8")) + 20 * MIB),
                memory::state_name(facts)
            )
        },
    );

    // Drafters: the MTP block in the model file, or a file of the block made
    // for this model (companions.rs checks it as Ares does).
    let block_file = matching(model, &inputs.companions.drafters, "mtp");
    // Qwen4-35B-A3B (a mixture with its MTP block in the model file): on
    // Ares e67c0cd about 3 loads in 8 with the drafter failed while the step
    // price was measured, and on one card it gave little. Off until that is
    // fixed (the owner, 2026-12-06).
    let drafting = if moe && inputs.companions.mtp_block.is_some() {
        plan.set(
            "drafters",
            json!(["none"]),
            "Off: the MTP drafter of Qwen4 mixtures has a known issue in Ares (some loads fail), and on one card it made writing little faster and reading slower.".into(),
        );
        false
    } else if inputs.companions.mtp_block.is_some() {
        plan.set(
            "drafters",
            json!(["mtp"]),
            "The model file has an MTP block: Ares drafts tokens with it and checks them, so replies come faster with the same text.".into(),
        );
        true
    } else if let Some(file) = block_file {
        plan.set(
            "drafters",
            json!([file.path]),
            format!("{} is an MTP block made for this model: Ares drafts tokens with it and checks them, so replies come faster with the same text.", file.name),
        );
        true
    } else if let Some(file) =
        matching(model, &inputs.companions.drafters, "dflash").filter(|_| !moe)
    {
        // A dense model without an MTP block: a DFlash drafter made for it.
        // Whether it fits as it is, or only in a form Ares writes of it in
        // fewer bits, the context sizing below says.
        plan.set(
            "drafters",
            json!([file.path]),
            format!("{} is a DFlash drafter made for this model: Ares drafts tokens with it and checks them, so replies come faster with the same text.", file.name),
        );
        true
    } else {
        if moe {
            omitted.insert(
                "drafters".into(),
                "No MTP block made for this model was found in the model file or the model folders; a mixture of experts drafts only with one, so name one to draft.".into(),
            );
        }
        false
    };
    if drafting
        && let Some((path, tokens)) =
            ready_draft_vocab(inputs.draft_vocab_dir.as_deref(), &facts.architecture)
    {
        plan.set(
                "draft-vocab",
                json!(path.to_string_lossy()),
                format!("Ares' general draft vocabulary: the drafter scores only these {} tokens, which saves VRAM and time.", thousands(tokens)),
            );
    }

    // Images: a projector made for this model, sized for the card.
    if let Some(projector) = matching(model, &inputs.companions.projectors, "projector") {
        let small = vram < 20 * GIB;
        let image_tokens = if small {
            1024
        } else if vram < 28 * GIB {
            2048
        } else {
            4096
        };
        plan.set(
            "mmproj",
            json!(projector.path),
            format!(
                "{} is an image projector made for this model; without it, requests with images are refused.",
                projector.name
            ),
        );
        plan.set(
            "mmproj-weights",
            json!(if small { "ram" } else { "vram" }),
            if small {
                "On a card of 16 GiB or less the projector's weights stay in RAM and are uploaded per image, which keeps VRAM for context.".into()
            } else {
                "On a card of 24 GiB or more the projector's weights fit in VRAM, so images start faster.".into()
            },
        );
        plan.set(
            "image-max-tokens",
            json!(image_tokens),
            format!(
                "{} tokens per image suit a {} card: the image tower's scratch grows with it.",
                tokens(image_tokens),
                gib(vram)
            ),
        );
    }

    // Prompt cache on the SSD, shared by all models.
    match cache_size(hw.storage.free) {
        Some(size) => {
            plan.set(
                "cache",
                json!(inputs.cache_dir),
                "Conversations resume from the SSD after an unload or a restart instead of being read again.".into(),
            );
            plan.set(
                "cache-size",
                json!(format!("{}G", size / GIB)),
                format!(
                    "At most 48 GiB and 40 % of the {} free there, leaving at least 20 GiB.",
                    gib(hw.storage.free.unwrap_or(0))
                ),
            );
        }
        None => {
            omitted.insert(
                "cache".into(),
                "Too little free space for a prompt cache while keeping 20 GiB free.".into(),
            );
        }
    }

    if moe {
        let kv = inputs.kv.as_deref().unwrap_or("q8");
        let (ram, reason) = moe_ram(facts, hw, inputs.env.host.ares_ram, kv);
        plan.set("ram", json!(format!("{}G", ram / GIB)), reason);
    }
    plan.set(
        "queue",
        json!(32),
        "At most 32 requests wait; one more gets 503 with Retry-After instead of waiting without end.".into(),
    );

    // The K/V format and context: the most context that leaves 512 MiB to
    // spare, preferring exact-enough q8 when it gives at least 32K tokens.
    let estimate_with = |options: &BTreeMap<String, Value>| {
        memory::estimate_facts(model, facts, options, inputs.base, inputs.env)
    };
    // The K/V format changes how the model answers, so it is never tuned:
    // the one set on the configuration (the user's choice), else q8.
    let kv: &str = inputs.kv.as_deref().unwrap_or("q8");
    let mut measured_context = false;
    let mut chosen: Option<(&str, u64, String)> = None;
    // What the model takes before context, and what Ares may plan, from the
    // last format tried: for the warning when nothing fits.
    let mut fixed_and_budget: Option<(u64, u64)> = None;
    // Why nothing loads, when the estimate says so (a mixture).
    let mut too_large: Option<String> = None;
    if hw.gpus.is_empty() {
        omitted.insert(
            "context".into(),
            "No GPU reading: the context cannot be sized for this machine; Ares picks it at load."
                .into(),
        );
        plan.set(
            "kv",
            json!("q8"),
            "q8 keeps the context almost exact at half the memory of f16.".into(),
        );
    } else if moe {
        let mut trial = plan.options.clone();
        trial.insert("kv".into(), json!(kv));
        let mut sized = moe_context(facts, &mut trial, &estimate_with);
        // A larger micro-batch reads prompts faster; its step buffers come
        // from the expert slots in VRAM. Taken only where it costs neither
        // context nor the drafter. Ares on Vulkan takes 8 rows at most for
        // a mixture and refuses more, so there it is left to Ares.
        let cuda = inputs.backend.trim() != "vulkan";
        if cuda && let Ok((context, _)) = &sized {
            let context = *context;
            for &rows in moe_ubatch(model) {
                let mut wider = plan.options.clone();
                wider.insert("kv".into(), json!(kv));
                wider.insert("ubatch-size".into(), json!(rows));
                let Ok((at, ram_bound)) = moe_context(facts, &mut wider, &estimate_with) else {
                    continue;
                };
                if at >= context && wider.contains_key("drafters") == trial.contains_key("drafters")
                {
                    plan.set(
                        "ubatch-size",
                        json!(rows),
                        format!(
                            "Reads a prompt in steps of {} rows: on the RTX 4080 a mixture read prompts 15 to 25 % faster than with Ares' default of 512, writing no slower. The step takes VRAM from the expert slots, not from the context.",
                            tokens(rows)
                        ),
                    );
                    trial = wider;
                    sized = Ok((at, ram_bound));
                    break;
                }
            }
        } else if !cuda {
            omitted.insert(
                "ubatch-size".into(),
                "On Vulkan Ares takes a micro-batch of 8 rows at most for a mixture and refuses more, so it is left to Ares.".into(),
            );
        }
        match sized {
            Ok((context, ram_bound)) => {
                if plan.options.contains_key("drafters") && !trial.contains_key("drafters") {
                    plan.options.remove("drafters");
                    plan.reasons.remove("drafters");
                    omitted.insert(
                        "drafters".into(),
                        "With the MTP block this model does not load on this card at any useful context; without it, it does.".into(),
                    );
                }
                let reason = if ram_bound {
                    format!(
                        "The most context whose K and V fit in the RAM budget beside the experts the tier always keeps, with 512 MiB to spare: {} tokens.",
                        tokens(context)
                    )
                } else if context < facts.trained_context.min(131_072) {
                    format!(
                        "The longest context that loads on this card: the indexer keys of every page are in VRAM, beside the dense layers and the expert slots a step needs; {} tokens.",
                        tokens(context)
                    )
                } else {
                    format!(
                        "A mixture of experts keeps its K and V in RAM and only their indexer keys in VRAM, so RAM sets the length; {} tokens leaves the expert tier most of the RAM budget.",
                        tokens(context)
                    )
                };
                chosen = Some((kv, context, reason));
            }
            Err(why) => {
                chosen = Some((kv, 0, String::new()));
                too_large = Some(why);
            }
        }
    } else {
        let mut trial = plan.options.clone();
        trial.insert("kv".into(), json!(kv));
        let mut e = estimate_with(&trial);
        // A DFlash drafter: Ares loads it as it is where that fits, else the
        // larger of the forms it writes of it in fewer bits that does, and it
        // keeps the smallest form that drafts as well as the drafter as it
        // is. So the context is sized for the smallest form, with 512 MiB to
        // spare; named, it leaves the larger forms no room, and Ares loads
        // the smallest. A drafter that leaves less than a useful context is
        // left out.
        let mut drafter_context = None;
        if let Some(&(smallest, fit)) = e.dflash_max_fit.last() {
            let per_1000 = e.context.as_ref().map_or(1, |c| c.per_1000_tokens.max(1));
            let context = fit
                .saturating_sub(512 * MIB * 1000 / per_1000)
                .min(facts.trained_context)
                / 1024
                * 1024;
            let form_text = |form: DraftForm| match form {
                DraftForm::Q4 => "in Q4, which Ares quantizes it to so that it fits",
                DraftForm::Q2 => "in Q2, which Ares quantizes it to so that it fits",
                _ => "as it is",
            };
            if context >= MIN_USEFUL_CONTEXT {
                trial.insert("context".into(), json!(context));
                e = estimate_with(&trial);
                trial.remove("context");
                drafter_context = Some(context);
                let size = e
                    .vram
                    .as_ref()
                    .and_then(|v| v.segments.iter().find(|s| s.key == "drafter"))
                    .map_or(0, |s| s.bytes);
                if let (Some(reason), Some(form)) =
                    (plan.reasons.get_mut("drafters"), e.dflash_form)
                    && form != DraftForm::AsIs
                {
                    reason.push_str(&format!(
                        " Beside the model and its context it does not fit as it is: Ares loads it {}, a form it writes of the file, which takes {} of VRAM.",
                        form_text(form).split(',').next().unwrap_or_default(),
                        gib(size)
                    ));
                }
            } else {
                for key in ["drafters", "draft-vocab"] {
                    trial.remove(key);
                    plan.options.remove(key);
                    plan.reasons.remove(key);
                }
                omitted.insert(
                    "drafters".into(),
                    if fit == 0 {
                        "The DFlash drafter made for this model does not fit beside it on this card, even in the smaller forms Ares writes of it.".into()
                    } else {
                        format!(
                            "With the DFlash drafter made for this model ({}), less than {} tokens of context fit on this card with 512 MiB to spare.",
                            form_text(smallest),
                            tokens(MIN_USEFUL_CONTEXT)
                        )
                    },
                );
                e = estimate_with(&trial);
            }
        }
        // Test loads showed that the drafter leaves less than a useful
        // context, whatever the estimate says: without it then.
        let drafts = crate::search::asks_for_drafter(&trial, facts.mtp_bytes > 0, false);
        let no_room = inputs
            .profile
            .filter(|_| drafts)
            .and_then(|profile| drafter_without_room(profile, &trial, &e, facts));
        if let Some(limit) = no_room {
            for key in ["drafters", "draft-vocab"] {
                trial.remove(key);
                plan.options.remove(key);
                plan.reasons.remove(key);
            }
            let why = format!(
                "{}, which with 512 MiB to spare is less than {} tokens beside it, so it is left out (test load job {}).",
                limit.said(),
                tokens(MIN_USEFUL_CONTEXT),
                inputs.profile.map_or("", |p| p.job.as_str())
            );
            if facts.mtp_bytes > 0 {
                // Unset, Ares would draft with the block in the model file.
                trial.insert("drafters".into(), json!(["none"]));
                plan.set("drafters", json!(["none"]), format!("Off: {why}"));
            } else {
                omitted.insert("drafters".into(), why);
            }
            drafter_context = None;
            e = estimate_with(&trial);
        }
        let per_1000 = e.context.as_ref().map_or(0, |c| c.per_1000_tokens);
        let fixed = e
            .vram
            .as_ref()
            .map_or(0, |v| v.used)
            .saturating_sub(per_1000 * e.context.as_ref().map_or(0, |c| c.used) / 1000);
        fixed_and_budget = e.vram.as_ref().and_then(|v| v.budget).map(|b| (fixed, b));
        let mut context = drafter_context.or_else(|| safe_context(&e)).unwrap_or(0);
        let mut reason = format!(
            "The most context that fits with 512 MiB to spare: {} of model and buffers plus {} per 1000 tokens in {kv}{}.",
            gib(fixed),
            gib(per_1000),
            e.vram
                .as_ref()
                .and_then(|v| v.budget)
                .map(|b| format!(", under the {} Ares may plan", gib(b)))
                .unwrap_or_default()
        );
        // What test loads measured on this machine beats the estimate: the
        // room Ares reported, less the same 512 MiB to spare.
        if no_room.is_some()
            && let Some(profile) = inputs.profile
        {
            // The estimate was wrong about the drafter, so it does not go
            // past what loaded without it, unless that is too short to use.
            let (at, said) = room_without_drafter(profile, context, per_1000, facts);
            if let Some(said) = said {
                context = at;
                reason = format!(
                    "Measured on this machine: {said} (test load job {}).",
                    profile.job
                );
                measured_context = true;
            }
        } else if let Some(profile) = inputs.profile {
            let room = measured_room(profile, drafts, &trial);
            let safe = |n: u64| with_spare(n, per_1000, facts);
            // The estimate stands between what fitted and what did not.
            let fits = room.fits.map(safe);
            let most = room.longest().map(safe);
            let at = context.max(fits.unwrap_or(0)).min(most.unwrap_or(u64::MAX));
            let ran = room.fits.filter(|_| fits == Some(at));
            if at >= 4096 && (ran.is_some() || at != context) {
                let said = match (ran, room.limit) {
                    (Some(n), _) if drafts => {
                        format!("Ares has room for {} tokens beside the drafter", tokens(n))
                    }
                    (None, Some(limit)) => limit.said(),
                    _ => format!(
                        "Ares has room for {} tokens with these settings",
                        tokens(ran.unwrap_or(at))
                    ),
                };
                context = at;
                reason = format!(
                    "Measured on this machine: {said} (test load job {}); {} leaves 512 MiB to spare.",
                    profile.job,
                    tokens(at)
                );
                measured_context = true;
            }
        }
        chosen = Some((kv, context, reason));
        // Fewer bits would hold more context, but they change how the model
        // answers: that stays the user's choice. Say what it would give.
        let fewer: Vec<String> = ["q6", "q4"]
            .into_iter()
            .filter(|f| kv_bits(f) < kv_bits(kv))
            .filter_map(|f| {
                let mut trial = plan.options.clone();
                trial.insert("kv".into(), json!(f));
                let more = safe_context(&estimate_with(&trial))?.min(facts.trained_context);
                (more >= context + 4096).then(|| format!("{f} about {} tokens", tokens(more)))
            })
            .collect();
        if !fewer.is_empty() && context < facts.trained_context {
            rec.suggestions.push(format!(
                "More context fits with K and V in fewer bits: {} (against {} in {kv}).",
                fewer.join(", "),
                tokens(context)
            ));
        }
    }
    if let Some((kv, context, reason)) = chosen {
        // A K/V format the user set is theirs: left as it is, without a note;
        // the context reason already names it.
        if inputs.kv.is_none() {
            plan.set(
                "kv",
                json!(kv),
                "q8, the default: it keeps the context almost exact at half the memory of f16. Fewer bits fit more context but change how the model answers, so that is yours to choose.".into(),
            );
        }
        if context >= MIN_USEFUL_CONTEXT {
            plan.set("context", json!(context), reason);
            let max_tokens = (context / 4) / 1024 * 1024;
            plan.set(
                "max-tokens",
                json!(max_tokens),
                format!(
                    "A reply may take a quarter of the context, so the prompt keeps the rest: {}.",
                    tokens(max_tokens)
                ),
            );
        } else {
            rec.warnings.push(match (too_large.take(), fixed_and_budget) {
                (Some(why), _) => why,
                (None, Some((fixed, budget))) => format!(
                    "This model is too large for this card: before any context it takes about {} of the {} Ares may plan, so with the context in {kv} less than {} tokens fit with 512 MiB to spare. Use a smaller quantization, or raise the VRAM limit in Settings.",
                    gib(fixed),
                    gib(budget),
                    tokens(MIN_USEFUL_CONTEXT)
                ),
                (None, None) => format!(
                    "This model is too large for this card: less than {} tokens of context fit in {kv}.",
                    tokens(MIN_USEFUL_CONTEXT)
                ),
            });
        }
    }

    // Leave out what the installed build does not take.
    if let Some(build) = inputs.build {
        let keys: Vec<String> = plan.options.keys().cloned().collect();
        for key in keys {
            if crate::capabilities::ares_name(&key)
                .is_some_and(|name| !build.capabilities.accepts(&name))
            {
                plan.options.remove(&key);
                plan.reasons.remove(&key);
                omitted.insert(
                    key.clone(),
                    format!("{} does not take --{key}.", build.identity.label()),
                );
            }
        }
    }

    let e = estimate_with(&plan.options);
    // A recommendation must load: when the estimate of the whole plan says it
    // would not, say so rather than hand it out as safe.
    if e.status == "over" && rec.warnings.iter().all(|w| !w.starts_with("This model")) {
        rec.warnings.push(format!(
            "This model would not load with these settings: {}",
            e.headline
        ));
    }
    rec.estimates = Estimates {
        status: e.status.into(),
        headline: e.headline.clone(),
        vram_used: e.vram.as_ref().map(|v| v.used),
        vram_budget: e.vram.as_ref().and_then(|v| v.budget),
        ram_used: e.ram.as_ref().map(|r| r.used),
        ram_budget: e.ram.as_ref().and_then(|r| r.budget),
        context: e.context.as_ref().map_or(0, |c| c.used),
    };
    if e.source == "measured" || measured_context {
        rec.confidence = "measured".into();
    }
    rec.options = plan.options;
    rec.reasons = plan.reasons;
    rec.omitted = omitted;
    rec
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(kind: &'static str, path: &str, matches: bool) -> Candidate {
        Candidate {
            path: path.into(),
            name: Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into(),
            architecture: None,
            kind,
            size_bytes: 0,
            matches,
            reason: (!matches).then(|| "another model's".into()),
        }
    }

    /// The 27B's companions: its MTP block, its projector and Flash-Next's.
    fn qwen27b_companions() -> Companions {
        Companions {
            architecture: Some("qwen35".into()),
            problem: None,
            mtp_block: Some(companions::MtpBlock { bytes: 351_008_768 }),
            dflash_download: true,
            drafters: vec![],
            projectors: vec![
                candidate("projector", "/m/mmproj-Qwen3.8-27B-F16.gguf", true),
                candidate("projector", "/s/mmproj-flash.gguf", false),
            ],
        }
    }

    /// The Qwen3.8 27B IQ3_XXS file's facts.
    fn qwen27b() -> ModelFacts {
        ModelFacts {
            architecture: "qwen35".into(),
            name: Some("Qwen3.8-27B".into()),
            trained_context: 262_144,
            tensor_bytes: (10.17 * GIB as f64) as u64,
            token_embd_bytes: (397.9 * MIB as f64) as u64,
            vocab: 248_320,
            mtp_bytes: (334.7 * MIB as f64) as u64,
            attention_layers: 16,
            mtp_attention_layers: 1,
            kv_heads: 4,
            key_length: 256,
            value_length: 256,
            recurrent_layers: 48,
            recurrent_bytes_per_layer: 48 * 128 * 128 * 4 + 3 * 10240 * 4,
            ..Default::default()
        }
    }

    fn plan_for(vram_mib: u64, build: Option<&Build>) -> Recommendation {
        plan_with_kv(vram_mib, build, None)
    }

    fn plan_with_kv(vram_mib: u64, build: Option<&Build>, kv: Option<&str>) -> Recommendation {
        plan_with(vram_mib, build, kv, None)
    }

    fn plan_with(
        vram_mib: u64,
        build: Option<&Build>,
        kv: Option<&str>,
        profile: Option<&crate::search::Profile>,
    ) -> Recommendation {
        let reading = memory::GpuReading {
            index: 0,
            name: "test card".into(),
            total: vram_mib * MIB,
            reserved: 300 * MIB,
            used: 600 * MIB,
            display_active: true,
            ares_used: 0,
        };
        let env = Environment {
            gpus: Ok(vec![reading]),
            host: memory::Host {
                ram_total: 64 * GIB,
                ram_available: 48 * GIB,
                ares_ram: 0,
                kernel_reserve: 194 * MIB,
            },
            measured: None,
            devices: Vec::new(),
            vram_cap: None,
            cap_source: "Settings",
            server_ram_limit: None,
        };
        let hardware = Hardware {
            gpus: vec![crate::hardware::Gpu {
                vram_total: vram_mib * MIB,
                compute_capability: "8.9".into(),
                ares_supported: true,
                ..Default::default()
            }],
            ram: crate::hardware::Ram {
                total: 64 * GIB,
                available: 48 * GIB,
                swap_total: 0,
            },
            storage: crate::hardware::Storage {
                free: Some(500 * GIB),
                ..Default::default()
            },
            ..Default::default()
        };
        let companions = qwen27b_companions();
        let inputs = Inputs {
            hardware: &hardware,
            build,
            companions: &companions,
            env: &env,
            base: None,
            cache_dir: "~/.cache/ares-prompts".into(),
            draft_vocab_dir: None,
            kv: kv.map(str::to_owned),
            profile,
            backend: "",
        };
        let model = Path::new("/m/Qwen3.8-27B-UD-IQ3_XXS.gguf");
        recommend_facts(model, &qwen27b(), &inputs, Recommendation::default())
    }

    #[test]
    fn a_measured_context_counts_only_with_the_drafter_it_was_measured_with() {
        use crate::search::{Profile, drafter_key};
        let estimated = plan_for(16 * 1024, None);
        let context = |r: &Recommendation| r.options["context"].as_u64().unwrap();
        let plan = |p: &Profile| plan_with(16 * 1024, None, None, Some(p));
        assert!(crate::search::asks_for_drafter(
            &estimated.options,
            true,
            false
        ));
        // Seen on the 27B: 107,520 loaded, but without the drafter. The room
        // Ares names is for that, so it does not count for a drafter.
        let mut p = Profile {
            loaded: Some(107_520),
            held: Some(108_032),
            job: "tune-1".into(),
            ..Profile::default()
        };
        assert_eq!(context(&plan(&p)), context(&estimated));
        // The longest that kept it does, less the spare 512 MiB.
        let key = drafter_key(&estimated.options);
        p.note_drafter(key.clone(), Some(91_136), Some(93_184));
        let measured = plan(&p);
        assert!(
            (74_000..=78_000).contains(&context(&measured)),
            "{:?}",
            measured.options
        );
        assert!(measured.reasons["context"].contains("beside the drafter"));
        // Far apart, what kept it and what lost it only bound the estimate.
        let mut wide = Profile::default();
        wide.note_drafter(key.clone(), Some(32_768), Some(262_144));
        assert_eq!(context(&plan(&wide)), context(&estimated));
        let mut wide = Profile::default();
        wide.note_drafter(key.clone(), Some(24_576), Some(65_536));
        let capped = plan(&wide);
        assert!(
            (47_000..=51_200).contains(&context(&capped)),
            "{:?}",
            capped.options
        );
        assert!(capped.reasons["context"].contains("left the drafter out at"));
        // Nothing kept it: a context that lost it, or Ares' own figure of the
        // room, still is too long.
        let mut lost = Profile::default();
        lost.note_drafter(key.clone(), None, Some(65_536));
        assert_eq!(context(&plan(&lost)), context(&capped));
        let held = Profile {
            held: Some(65_536),
            ..Profile::default()
        };
        assert_eq!(context(&plan(&held)), context(&capped));
        assert!(plan(&held).reasons["context"].contains("at most"));
        // One short context that kept it says nothing of the limit.
        let mut short = Profile::default();
        short.note_drafter(key, Some(16_384), None);
        assert_eq!(context(&plan(&short)), context(&estimated));
        // Nor does another drafter.
        let mut other = Profile::default();
        other.note_drafter("/m/other.gguf".into(), Some(20_480), Some(24_576));
        assert_eq!(context(&plan(&other)), context(&estimated));
    }

    #[test]
    fn a_drafter_measured_to_leave_too_little_context_is_left_out() {
        use crate::search::{Profile, drafter_key};
        let estimated = plan_for(16 * 1024, None);
        let context = |r: &Recommendation| r.options["context"].as_u64().unwrap();
        let plan = |p: &Profile| plan_with(16 * 1024, None, None, Some(p));
        let key = drafter_key(&estimated.options);
        for dropped in [18_432, 21_504] {
            // Only that load: nothing longer is known to fit.
            let mut lost = Profile {
                loaded: Some(dropped),
                job: "tune-1".into(),
                ..Profile::default()
            };
            lost.note_drafter(key.clone(), None, Some(dropped));
            let r = plan(&lost);
            assert_eq!(r.options["drafters"], json!(["none"]), "{:?}", r.options);
            assert!(r.reasons["drafters"].contains("left the drafter out at"));
            assert_eq!(context(&r), dropped);
            assert!(r.warnings.is_empty(), "{:?}", r.warnings);
            assert_eq!(r.confidence, "measured");
            // Ares named the room without it: that, with VRAM to spare.
            lost.held = Some(60_416);
            let r = plan(&lost);
            assert_eq!(r.options["drafters"], json!(["none"]));
            assert!((40_000..=46_000).contains(&context(&r)), "{:?}", r.options);
        }
        // A limit that leaves a useful context keeps the drafter.
        let mut lost = Profile::default();
        lost.note_drafter(key, None, Some(32_768));
        let r = plan(&lost);
        assert_eq!(r.options["drafters"], json!(["mtp"]));
        assert!((MIN_USEFUL_CONTEXT..32_768).contains(&context(&r)));
    }

    #[test]
    fn plans_differ_by_card_and_stay_within_it() {
        let small = plan_for(12 * 1024, None);
        let mid = plan_for(16 * 1024, None);
        let large = plan_for(24 * 1024, None);
        let context = |r: &Recommendation| r.options["context"].as_u64().unwrap();
        // 12 GiB with a display: the 27B needs about 10.5 GiB before any
        // context, so even q4 leaves no room. No context is set, and the plan
        // says why. 16 and 24 GiB keep q8, with more context each.
        assert!(
            !small.options.contains_key("context"),
            "{:?}",
            small.options
        );
        assert!(
            small.warnings.iter().any(|w| w.contains("too large")),
            "{:?}",
            small.warnings
        );
        assert_eq!(mid.options["kv"], "q8");
        assert_eq!(large.options["kv"], "q8");
        assert!(context(&mid) >= 32_768 && context(&large) > context(&mid));
        // Images sized for the card.
        assert_eq!(mid.options["mmproj-weights"], "ram");
        assert_eq!(large.options["mmproj-weights"], "vram");
        assert_eq!(large.options["image-max-tokens"], 2048);
        // Every plan fits, and every option has a reason.
        for plan in [&mid, &large] {
            assert_ne!(plan.estimates.status, "over", "{plan:?}");
            assert!(plan.estimates.vram_used <= plan.estimates.vram_budget);
        }
        for plan in [&small, &mid, &large] {
            for key in plan.options.keys() {
                assert!(plan.reasons.contains_key(key), "{key} has no reason");
            }
            // Sampling is never touched; expert-prune never set.
            assert!(!plan.options.contains_key("temperature"));
            assert!(!plan.options.contains_key("expert-prune"));
            assert!(
                plan.options
                    .keys()
                    .all(|k| RUNTIME_KEYS.contains(&k.as_str()))
            );
        }
        assert_eq!(mid.options["drafters"], json!(["mtp"]));
    }

    #[test]
    fn the_kv_format_is_q8_or_the_users_and_fewer_bits_are_only_suggested() {
        // No choice: q8, with a suggestion of what fewer bits would give.
        let plan = plan_for(16 * 1024, None);
        assert_eq!(plan.options["kv"], "q8");
        let q8 = plan.options["context"].as_u64().unwrap();
        assert!(
            plan.suggestions
                .iter()
                .any(|s| s.contains("q6") && s.contains("q4")),
            "{:?}",
            plan.suggestions
        );
        // The user chose q6: kept, not marked as recommended, context sized
        // for it.
        let plan = plan_with_kv(16 * 1024, None, Some("q6"));
        assert!(!plan.options.contains_key("kv"));
        assert!(
            !plan.omitted.contains_key("kv"),
            "no note for the user's own choice"
        );
        assert!(plan.options["context"].as_u64().unwrap() > q8);
        assert!(plan.suggestions.iter().all(|s| !s.contains("q6 about")));
        // Even a card too small for q8 is not switched to fewer bits.
        let small = plan_for(12 * 1024, None);
        assert_eq!(small.options.get("kv"), Some(&json!("q8")));
    }

    #[test]
    fn options_the_build_lacks_are_left_out() {
        let mut capabilities = crate::capabilities::parse_help(include_str!(
            "../tests/fixtures/ares-help/0a8ffef.txt"
        ));
        capabilities.flags.remove("queue");
        let build = Build {
            identity: crate::capabilities::BuildIdentity {
                id: "b3f1c2d4e5f6".into(),
                commit: Some("29c277e".into()),
                ..Default::default()
            },
            capabilities,
        };
        let plan = plan_for(16 * 1024, Some(&build));
        assert!(!plan.options.contains_key("queue"));
        assert!(plan.omitted["queue"].contains("does not take --queue"));
        assert!(plan.options.contains_key("context"));
    }

    #[test]
    fn flash_next_ram_counts_what_the_running_ares_gives_back() {
        let facts = ModelFacts {
            expert_bytes: 60_384_870_400,
            ..Default::default()
        };
        let hw = Hardware {
            ram: crate::hardware::Ram {
                total: 64 * GIB,
                available: 41 * GIB,
                swap_total: 0,
            },
            ..Default::default()
        };
        // 41 GiB free, less the 4 GiB Ares keeps free on 64 GiB; and 10 GiB more
        // when another model gives back what it holds.
        assert_eq!(moe_ram(&facts, &hw, 0, "q8").0, 37 * GIB);
        assert_eq!(moe_ram(&facts, &hw, 10 * GIB, "q8").0, 47 * GIB);
        // Enough for every expert: exactly what they need.
        assert_eq!(moe_ram(&facts, &hw, 30 * GIB, "q8").0, 60 * GIB);
    }

    #[test]
    fn the_cache_never_fills_the_disk() {
        assert_eq!(cache_size(Some(500 * GIB)), Some(48 * GIB));
        assert_eq!(cache_size(Some(60 * GIB)), Some(24 * GIB));
        assert_eq!(cache_size(Some(30 * GIB)), Some(10 * GIB));
        assert_eq!(cache_size(Some(21 * GIB)), None);
        assert_eq!(cache_size(None), None);
    }

    /// Facts of the Qwen3.8 Flash-Next UD-IQ4_XS files (as in `memory`).
    fn flash_next() -> ModelFacts {
        let dense = (4.17 * GIB as f64) as u64;
        let experts = 60_384_870_400;
        let ngram = 28_800_138_240;
        ModelFacts {
            architecture: "qwen4exp".into(),
            trained_context: 262_144,
            tensor_bytes: dense + experts + ngram,
            token_embd_bytes: (322.1 * MIB as f64) as u64,
            vocab: 248_320,
            expert_bytes: experts,
            expert_count: 512,
            experts_used: 10,
            moe_layers: 48,
            ngram_table_bytes: ngram,
            attention_layers: 12,
            kv_heads: 2,
            key_length: 256,
            value_length: 256,
            indexer_layers: 12,
            indexer_key_length: 128,
            recurrent_layers: 36,
            recurrent_bytes_per_layer: 48 * 128 * 128 * 4 + 3 * 10240 * 4,
            ..Default::default()
        }
    }

    /// Flash-Next recommended for a card with `free_gib` of 16 free (the rest
    /// used by others) and a machine of `ram_gib` with 85 % available.
    fn flash_plan(free_gib: u64, ram_gib: u64) -> Recommendation {
        flash_plan_with(free_gib, ram_gib, &Companions::default())
    }

    fn flash_plan_with(free_gib: u64, ram_gib: u64, companions: &Companions) -> Recommendation {
        flash_plan_on(free_gib, ram_gib, companions, "")
    }

    fn flash_plan_on(
        free_gib: u64,
        ram_gib: u64,
        companions: &Companions,
        backend: &str,
    ) -> Recommendation {
        let total = 16 * 1024 * MIB;
        let reading = memory::GpuReading {
            index: 0,
            name: "test card".into(),
            total,
            reserved: 0,
            used: total - free_gib * GIB,
            display_active: true,
            ares_used: 0,
        };
        let host = memory::Host {
            ram_total: ram_gib * GIB,
            ram_available: ram_gib * GIB * 85 / 100,
            ares_ram: 0,
            kernel_reserve: 194 * MIB,
        };
        let env = Environment {
            gpus: Ok(vec![reading]),
            host: host.clone(),
            measured: None,
            devices: Vec::new(),
            vram_cap: None,
            cap_source: "Settings",
            server_ram_limit: None,
        };
        let hardware = Hardware {
            gpus: vec![crate::hardware::Gpu {
                vram_total: free_gib * GIB,
                compute_capability: "8.9".into(),
                ares_supported: true,
                ..Default::default()
            }],
            ram: crate::hardware::Ram {
                total: host.ram_total,
                available: host.ram_available,
                swap_total: 0,
            },
            storage: crate::hardware::Storage {
                free: Some(500 * GIB),
                ..Default::default()
            },
            ..Default::default()
        };
        let inputs = Inputs {
            hardware: &hardware,
            build: None,
            companions,
            env: &env,
            base: None,
            cache_dir: "~/.cache/ares-prompts".into(),
            draft_vocab_dir: None,
            kv: None,
            profile: None,
            backend,
        };
        let model = Path::new("/m/Qwen3.8-Flash-Next-UD-IQ4_XS-00001-of-00004.gguf");
        recommend_facts(model, &flash_next(), &inputs, Recommendation::default())
    }

    #[test]
    fn only_files_made_for_the_model_are_recommended() {
        // The 27B: its MTP block and its own projector, not Flash-Next's.
        let plan = plan_for(16 * 1024, None);
        assert_eq!(plan.options["drafters"], json!(["mtp"]));
        assert_eq!(plan.options["mmproj"], "/m/mmproj-Qwen3.8-27B-F16.gguf");
        // Flash-Next with only another model's MTP block: no drafter, and why.
        let other = Companions {
            drafters: vec![candidate("mtp", "/x/qwen35-mtp.gguf", false)],
            ..Default::default()
        };
        let plan = flash_plan_with(15, 64, &other);
        assert!(!plan.options.contains_key("drafters"));
        assert!(plan.omitted["drafters"].contains("No MTP block made for this model"));
        // With its own MTP file beside it and a packed one elsewhere: the one
        // beside the model.
        let own = Companions {
            drafters: vec![
                candidate("mtp", "/s/mtp-q2_0.gguf", true),
                candidate("mtp", "/m/mtp-Qwen3.8-Flash-Next-Q4_K_M.gguf", true),
                candidate("dflash", "/m/dflash.gguf", true),
            ],
            projectors: vec![candidate("projector", "/s/mmproj-flash.gguf", true)],
            ..Default::default()
        };
        let plan = flash_plan_with(15, 64, &own);
        assert_eq!(
            plan.options["drafters"],
            json!(["/m/mtp-Qwen3.8-Flash-Next-Q4_K_M.gguf"])
        );
        assert_eq!(plan.options["mmproj"], "/s/mmproj-flash.gguf");
    }

    /// Muse Glimmer 1.5 30B UD-IQ3_M (no MTP block) with the DFlash drafter
    /// made for it, on an RTX 4080 under a VRAM limit of `cap` with
    /// `others_mib` used by other programs; `trained` is its own context.
    fn muse_plan(cap: &str, others_mib: u64, trained: u64) -> Recommendation {
        let dir = tempfile::tempdir().unwrap();
        let drafter = dir.path().join("dflash-Muse-Glimmer-1.5-30B-Q4_K_M.gguf");
        std::fs::write(&drafter, b"GGUF").unwrap();
        memory::remember_facts(
            &drafter,
            ModelFacts::from_layout(&memory::dflash_tests::muse_dflash_layout()),
        );
        let facts = ModelFacts {
            architecture: "muse-glimmer".into(),
            trained_context: trained,
            tensor_bytes: 13_340_887_040,
            token_embd_bytes: 756_467_712,
            vocab: 202_048,
            attention_layers: 52,
            kv_heads: 2,
            key_length: 128,
            value_length: 128,
            sliding_layers: 39,
            sliding_window: 2048,
            ..Default::default()
        };
        let reading = memory::GpuReading {
            index: 0,
            name: "NVIDIA GeForce RTX 4080".into(),
            total: 16376 * MIB,
            reserved: 381 * MIB,
            used: others_mib * MIB,
            display_active: true,
            ares_used: 0,
        };
        let env = Environment {
            gpus: Ok(vec![reading]),
            host: memory::Host {
                ram_total: 64 * GIB,
                ram_available: 48 * GIB,
                ares_ram: 0,
                kernel_reserve: 194 * MIB,
            },
            measured: None,
            devices: Vec::new(),
            vram_cap: Some(cap),
            cap_source: "Settings",
            server_ram_limit: None,
        };
        let hardware = Hardware {
            gpus: vec![crate::hardware::Gpu {
                vram_total: 16376 * MIB,
                compute_capability: "8.9".into(),
                ares_supported: true,
                ..Default::default()
            }],
            ..Default::default()
        };
        let companions = Companions {
            architecture: Some("muse-glimmer".into()),
            drafters: vec![candidate("dflash", &drafter.to_string_lossy(), true)],
            ..Default::default()
        };
        let inputs = Inputs {
            hardware: &hardware,
            build: None,
            companions: &companions,
            env: &env,
            base: None,
            cache_dir: "~/.cache/ares-prompts".into(),
            draft_vocab_dir: None,
            kv: None,
            profile: None,
            backend: "",
        };
        let model = dir.path().join("Muse-Glimmer-1.5-30B-UD-IQ3_M.gguf");
        recommend_facts(&model, &facts, &inputs, Recommendation::default())
    }

    #[test]
    fn a_dense_model_drafts_with_its_dflash_drafter_in_the_form_that_fits() {
        let drafter = |plan: &Recommendation| {
            plan.options
                .get("drafters")
                .and_then(|d| d[0].as_str())
                .is_some_and(|d| d.ends_with("dflash-Muse-Glimmer-1.5-30B-Q4_K_M.gguf"))
        };
        let context = |plan: &Recommendation| plan.options["context"].as_u64().unwrap();
        // A model whose own context leaves room for the drafter as it is.
        let plan = muse_plan("16G", 600, 32_768);
        assert!(drafter(&plan));
        assert!(plan.reasons["drafters"].contains("DFlash drafter made for this model"));
        assert!(
            !plan.reasons["drafters"].contains("Q2"),
            "{}",
            plan.reasons["drafters"]
        );
        assert_eq!(context(&plan), 32_768);

        // Muse Glimmer's own million tokens do not fit: the context is sized
        // for the drafter in Q2 with 512 MiB to spare, which leaves the
        // larger forms no room, so Ares loads Q2.
        let plan = muse_plan("16G", 600, 1_048_576);
        assert!(drafter(&plan));
        let reason = &plan.reasons["drafters"];
        assert!(
            reason.contains("in Q2") && reason.contains("1.18 GiB"),
            "{reason}"
        );
        assert_eq!(context(&plan), 103_424);

        // A cap of 14.4G, and the owner's card (other programs hold 1.42
        // GiB): in Q2 the drafter leaves less than a useful context with 512
        // MiB to spare. It is left out, and the context is the model's alone.
        for (cap, others) in [("14.4G", 600), ("14.8G", 1453)] {
            let plan = muse_plan(cap, others, 1_048_576);
            assert!(!drafter(&plan), "{cap}");
            assert!(
                plan.omitted["drafters"].contains("in Q2"),
                "{:?}",
                plan.omitted
            );
            assert!(context(&plan) > 131_072, "{cap}");
        }
    }

    #[test]
    fn a_mixture_with_its_own_mtp_block_drafts_nothing() {
        // As Qwen4-35B-A3B: the block in the model file is left off.
        let packed = Companions {
            mtp_block: Some(companions::MtpBlock { bytes: 351_008_768 }),
            ..Default::default()
        };
        let plan = flash_plan_with(15, 64, &packed);
        assert_eq!(plan.options["drafters"], json!(["none"]));
        assert!(plan.reasons["drafters"].contains("known issue"));
        assert!(!plan.options.contains_key("draft-vocab"));
    }

    #[test]
    fn a_mixture_reads_in_larger_steps_on_cuda() {
        // Flash-Next reads fastest at 1,024 rows, the 35B at 2,048.
        assert_eq!(
            moe_ubatch(Path::new(
                "/m/Qwen3.8-Flash-Next-UD-IQ4_XS-00001-of-00004.gguf"
            )),
            &[1024]
        );
        assert_eq!(
            moe_ubatch(Path::new("/m/Qwen4-35B-A3B-UD-Q6_K_XL-00001-of-00002.gguf")),
            &[2048, 1024]
        );
        let none = Companions::default();
        let plan = flash_plan(15, 64);
        assert_eq!(plan.options["ubatch-size"], json!(1024));
        assert!(plan.reasons["ubatch-size"].contains("1,024 rows"));
        assert_eq!(plan.options["context"], json!(131_072));
        // On Vulkan Ares refuses more than 8 rows for a mixture: left out.
        let vulkan = flash_plan_on(15, 64, &none, "vulkan");
        assert!(!vulkan.options.contains_key("ubatch-size"));
        assert!(vulkan.omitted["ubatch-size"].contains("Vulkan"));
        // The step never costs context or the drafter, and what is
        // recommended still loads by the estimate.
        let own = Companions {
            drafters: vec![candidate(
                "mtp",
                "/m/mtp-Qwen3.8-Flash-Next-Q4_K_M.gguf",
                true,
            )],
            ..Default::default()
        };
        for companions in [&none, &own] {
            for free in [7, 9, 11, 13, 15] {
                for ram in [12, 16, 24, 32, 64] {
                    let cuda = flash_plan_on(free, ram, companions, "");
                    let plain = flash_plan_on(free, ram, companions, "vulkan");
                    let why = format!("{free}/{ram}: {:?}", cuda.options);
                    assert_eq!(
                        cuda.options.get("context"),
                        plain.options.get("context"),
                        "{why}"
                    );
                    assert_eq!(
                        cuda.options.get("drafters"),
                        plain.options.get("drafters"),
                        "{why}"
                    );
                    if cuda.options.contains_key("context") {
                        assert_ne!(cuda.estimates.status, "over", "{why}");
                    } else {
                        assert!(!cuda.options.contains_key("ubatch-size"), "{why}");
                    }
                }
            }
        }
        // A dense model keeps Ares' default.
        assert!(
            !plan_for(16 * 1024, None)
                .options
                .contains_key("ubatch-size")
        );
    }

    #[test]
    fn flash_next_is_never_recommended_where_it_does_not_load() {
        // A 6 GB card: the dense layers and a step's expert slots do not fit
        // at any context. No context is recommended, and the plan says why.
        for free in [5, 7] {
            let plan = flash_plan(free, 32);
            assert!(
                !plan.options.contains_key("context"),
                "{free}: {:?}",
                plan.options
            );
            assert!(
                plan.warnings
                    .iter()
                    .any(|w| w.starts_with("This model does not load")),
                "{free}: {:?}",
                plan.warnings
            );
        }
        // On every card and RAM size, what is recommended loads by the
        // estimate, or nothing is and the plan says why.
        for free in [5, 7, 9, 11, 13, 15] {
            for ram in [8, 12, 16, 24, 32, 64] {
                let plan = flash_plan(free, ram);
                match plan.options.get("context") {
                    Some(_) => assert_ne!(
                        plan.estimates.status, "over",
                        "{free}/{ram}: {}",
                        plan.estimates.headline
                    ),
                    None => assert!(!plan.warnings.is_empty(), "{free}/{ram}"),
                }
            }
        }
        // A 12 GB card on 10 GB of RAM: the tier.s floor leaves no room for
        // the context; nothing is offered as safe.
        let tight = flash_plan(11, 10);
        assert!(
            !tight.options.contains_key("context"),
            "{:?}",
            tight.options
        );
        // With 32 GB it loads, at a context the estimate says fits.
        for (free, ram) in [(11, 32), (15, 64)] {
            let plan = flash_plan(free, ram);
            let context = plan.options["context"].as_u64().unwrap();
            assert!(context >= MIN_USEFUL_CONTEXT, "{free}/{ram}: {context}");
            assert_ne!(
                plan.estimates.status, "over",
                "{free}/{ram}: {}",
                plan.estimates.headline
            );
            assert!(
                plan.warnings.is_empty(),
                "{free}/{ram}: {:?}",
                plan.warnings
            );
        }
        assert_eq!(flash_plan(15, 64).options["context"], json!(131_072));
    }

    #[test]
    fn a_ready_draft_vocabulary_follows_the_models_tokenizer() {
        let dir = tempfile::tempdir().unwrap();
        let list = "# tokenizer: gpt2/inkling2\n# ids: 3\n1\n2\n\n3\n";
        std::fs::write(dir.path().join("inkling2-general.txt"), list).unwrap();
        std::fs::write(dir.path().join("qwen35-general.txt"), "# x\n7\n").unwrap();
        let (path, tokens) = ready_draft_vocab(Some(dir.path()), "muse-glimmer").unwrap();
        assert_eq!(
            (path.file_name().unwrap().to_str(), tokens),
            (Some("inkling2-general.txt"), 3)
        );
        assert_eq!(ready_draft_vocab(Some(dir.path()), "qwen35").unwrap().1, 1);
        assert!(ready_draft_vocab(Some(dir.path()), "qwen4exp").is_none());
        assert!(ready_draft_vocab(None, "qwen35").is_none());
        assert_eq!(thousands(61_643), "61,643");
        assert_eq!(thousands(902), "902");
        assert_eq!(thousands(1_234_567), "1,234,567");
    }
}
