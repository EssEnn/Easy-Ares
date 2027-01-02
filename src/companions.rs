//! The files a model can use beside its own: drafters (`--drafters`) and image
//! projectors (`--mmproj`), each marked whether Ares would take it for this
//! model. The dashboard lists them in the Drafters and Image projector
//! menus, and new configurations take the matching ones.
//!
//! Every check here is one Ares makes when it loads the model (Ares
//! `192928b`), so a file marked as matching loads and one marked otherwise is
//! refused, with the same reason:
//!
//! - **MTP block in the model file.** A `qwen35` model whose
//!   `nextn_predict_layers` is 1 carries it as its last block; a `qwen4exp`
//!   model carries it as `mtp.*` tensors (`mtp.fc_embedding.weight`).
//! - **MTP block file of a `qwen35` model** (`crates/model/src/qwen35/weights.rs`,
//!   `is_mtp_file` and `mtp_of_file`): architecture `qwen35-mtp`, or `qwen35`
//!   holding the block alone (`nextn_predict_layers` 1, its block
//!   `blk.<n>.nextn.*`, no `blk.0.attn_norm`); `block_count` the model's
//!   layers and one, `embedding_length` the model's.
//! - **MTP block file of a `qwen4exp` model** (`crates/model/src/qwen4exp/weights.rs`,
//!   `MtpForm` and `MtpWeights::load`): architecture `qwen4exp-mtp` with the
//!   model's shapes (width, attention heads, experts), or architecture
//!   `qwen4exp` holding the block alone (`nextn_predict_layers` 1, its block
//!   `blk.<n>.nextn.*`, no `blk.0.ffn_gate_inp`), as the model's own MTP
//!   files are made, its block at the model's layer count.
//! - **MTP block file of a `nemochonk` model** (Ares 0.2,
//!   `crates/model/src/nemochonk/weights.rs`, `MtpWeights`): architecture
//!   `nemochonk` holding the block alone (no `blk.0.attn_norm`), with the
//!   model's width, experts and vocabulary.
//! - **DFlash drafter** (`crates/model/src/dflash/config.rs`, `fits`):
//!   architecture `dflash`, of the variant Ares runs, with the model's width
//!   and vocabulary, reading only layers the model has.
//! - **Image projector** (`crates/server/src/load/files.rs`, `open_projector`,
//!   `crates/model/src/qwen3vl/config.rs` and
//!   `crates/model/src/muse_glimmer/vision/config.rs`): architecture `clip`,
//!   projector type `qwen3vl_merger`, for Muse Glimmer `muse-glimmer-1.5` or
//!   for Mistral 5 Nano `pixtral`, rows as wide as the model's
//!   (`clip.vision.projection_dim` = the model's `embedding_length`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde::Serialize;

use crate::gguf::{GgufLayout, ScannedModel};

/// The architectures of models Ares runs.
const QWEN35: &str = "qwen35";
const QWEN4EXP: &str = "qwen4exp";
/// Muse Glimmer 1.5 30B.
pub(crate) const MUSE_GLIMMER: &str = "muse-glimmer";
/// Mistral 5 Nano (NemoChonk-Nano-95B-A7B), from Ares 0.2 on.
pub(crate) const NEMOCHONK: &str = "nemochonk";
/// The architectures of models Ares runs, in the order messages name them.
/// What one build runs of them is `Capabilities::runs`.
const ARCHITECTURES: &[&str] = &[QWEN35, QWEN4EXP, MUSE_GLIMMER, NEMOCHONK];
/// Those of a build that does not list its own (before `--help-json` did).
pub(crate) const UNLISTED_ARCHITECTURES: &[&str] = &[QWEN35, QWEN4EXP, MUSE_GLIMMER];
const QWEN35_MTP: &str = "qwen35-mtp";
const QWEN4EXP_MTP: &str = "qwen4exp-mtp";
const DFLASH: &str = "dflash";
const CLIP: &str = "clip";
const QWEN_PROJECTOR: &str = "qwen3vl_merger";
const MUSE_PROJECTOR: &str = "muse-glimmer-1.5";
const NEMOCHONK_PROJECTOR: &str = "pixtral";

/// Whether Ares runs models of `architecture` (a GGUF `general.architecture`).
pub fn ares_runs(architecture: &str) -> bool {
    ARCHITECTURES.contains(&architecture)
}

/// The architectures Ares runs, for messages: "qwen35, qwen4exp,
/// muse-glimmer and nemochonk".
pub fn architectures_text() -> String {
    list_text(ARCHITECTURES)
}

/// "a, b and c".
pub(crate) fn list_text<S: AsRef<str>>(items: &[S]) -> String {
    let items: Vec<&str> = items.iter().map(AsRef::as_ref).collect();
    match items.split_last() {
        Some((last, [])) => (*last).to_owned(),
        Some((last, rest)) => format!("{} and {last}", rest.join(", ")),
        None => String::new(),
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Companions {
    /// The model file's architecture, when it could be read.
    pub architecture: Option<String>,
    /// Why nothing can match, when the model file cannot be read or Ares
    /// does not run its architecture.
    pub problem: Option<String>,
    /// The MTP block inside the model file, when it has one.
    pub mtp_block: Option<MtpBlock>,
    /// Whether Ares can download a DFlash2 drafter of this model
    /// (`drafters = dflash`): it has one of Qwen3.8 27B, Flash-Next and Muse
    /// Glimmer 1.5 30B, not of Qwen4-35B-A3B (Ares `hub::table`).
    pub dflash_download: bool,
    /// Drafter files in the model folders, matching ones first.
    pub drafters: Vec<Candidate>,
    /// Image projectors in the model folders, matching ones first.
    pub projectors: Vec<Candidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MtpBlock {
    pub bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Candidate {
    pub path: String,
    /// The file name.
    pub name: String,
    pub architecture: Option<String>,
    /// `mtp`, `dflash` or `projector`.
    pub kind: &'static str,
    pub size_bytes: u64,
    /// Ares would take it for this model.
    pub matches: bool,
    /// Why Ares would refuse it, when it does not match.
    pub reason: Option<String>,
}

/// What Ares reads of a model to check the files beside it.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelShape {
    pub architecture: String,
    /// Width of a row (`embedding_length`).
    pub n_embd: u64,
    /// Layers without the MTP block (`block_count - nextn_predict_layers`).
    pub n_layer: u64,
    /// Rows of `token_embd.weight`.
    pub n_vocab: u64,
    pub head_count: u64,
    pub head_count_kv: u64,
    pub key_length: u64,
    pub expert_count: u64,
    pub mtp_block: Option<MtpBlock>,
}

impl ModelShape {
    pub fn from_layout(layout: &GgufLayout) -> Self {
        let get = |key: &str| layout.arch_u64(key).unwrap_or(0);
        let architecture = layout.architecture().unwrap_or_default().to_owned();
        let nextn = get("nextn_predict_layers");
        let n_layer = get("block_count").saturating_sub(nextn);
        // The block as the model's last layer: the 27B's, and a mixture's
        // such as Qwen4-35B-A3B's layer 40 (Ares `MtpForm::Named { in_model }`).
        let in_model =
            if matches!(architecture.as_str(), QWEN35 | QWEN4EXP | NEMOCHONK) && nextn == 1 {
                block_tensors(layout, n_layer).map(|t| t.bytes).sum::<u64>()
            } else {
                0
            };
        let mtp_block = if in_model > 0 {
            Some(MtpBlock { bytes: in_model })
        } else if architecture == QWEN4EXP && layout.tensor("mtp.fc_embedding.weight").is_some() {
            let bytes = layout
                .tensors
                .iter()
                .filter(|t| t.name.starts_with("mtp."))
                .map(|t| t.bytes)
                .sum();
            Some(MtpBlock { bytes })
        } else {
            None
        };
        let head_count = get("attention.head_count");
        let key_length = match get("attention.key_length") {
            0 => get("embedding_length") / head_count.max(1),
            n => n,
        };
        ModelShape {
            n_embd: get("embedding_length"),
            n_layer,
            n_vocab: layout
                .tensor("token_embd.weight")
                .and_then(|t| t.dims.get(1).copied())
                .unwrap_or(0),
            head_count,
            head_count_kv: layout.arch_u64_max("attention.head_count_kv").unwrap_or(0),
            key_length,
            expert_count: get("expert_count"),
            mtp_block,
            architecture,
        }
    }

    fn runs(&self) -> bool {
        ares_runs(&self.architecture)
    }
}

/// The tensors of block `layer` (`blk.<layer>.*`).
fn block_tensors(
    layout: &GgufLayout,
    layer: u64,
) -> impl Iterator<Item = &crate::gguf::TensorInfo> {
    let prefix = format!("blk.{layer}.");
    layout
        .tensors
        .iter()
        .filter(move |t| t.name.starts_with(&prefix))
}

/// Whether a file of a model's own architecture holds an MTP block alone, as
/// the models' own MTP files are made: the layer that holds it, `None` when it
/// is no such file (Ares `qwen35::is_mtp_file`, `MtpForm::of` and
/// `nemochonk::MtpWeights::is_block_file`).
fn named_block_layer(layout: &GgufLayout) -> Option<u64> {
    // A tensor of the first layer, which only a whole model has.
    let of_model = match layout.architecture()? {
        QWEN35 | NEMOCHONK => "blk.0.attn_norm.weight",
        QWEN4EXP => "blk.0.ffn_gate_inp.weight",
        _ => return None,
    };
    if layout.arch_u64("nextn_predict_layers") != Some(1) {
        return None;
    }
    let layer = layout.arch_u64("block_count")?.checked_sub(1)?;
    let named = layout
        .tensor(&format!("blk.{layer}.nextn.eh_proj.weight"))
        .is_some()
        && layout.tensor(of_model).is_none();
    named.then_some(layer)
}

/// Whether the scanner should list a file as a drafter rather than a model:
/// an MTP block file or a DFlash drafter of any model.
pub fn is_drafter_file(layout: &GgufLayout) -> bool {
    match layout.architecture() {
        Some(arch) => {
            arch.ends_with("-mtp") || arch == DFLASH || named_block_layer(layout).is_some()
        }
        None => false,
    }
}

/// What kind of drafter a file is, `None` when it is none.
fn drafter_kind(layout: &GgufLayout) -> Option<&'static str> {
    match layout.architecture()? {
        DFLASH => Some("dflash"),
        arch if arch.ends_with("-mtp") => Some("mtp"),
        _ => named_block_layer(layout).map(|_| "mtp"),
    }
}

/// Whether Ares would take the drafter file `file` for the model `model`;
/// the reason it would refuse it otherwise.
pub fn drafter_fit(model: &ModelShape, file: &GgufLayout) -> Result<(), String> {
    let arch = file.architecture().unwrap_or("none");
    if !model.runs() {
        return Err(format!("Ares does not run {} models", model.architecture));
    }
    if arch == DFLASH {
        return dflash_fit(model, file);
    }
    match (model.architecture.as_str(), arch) {
        (QWEN35, QWEN35) if named_block_layer(file).is_none() => {
            Err("a whole model, not an MTP block".into())
        }
        (QWEN35, QWEN35_MTP | QWEN35) => {
            let blocks = file.arch_u64("block_count").unwrap_or(0);
            let width = file.arch_u64("embedding_length").unwrap_or(0);
            if blocks != model.n_layer + 1 || width != model.n_embd {
                return Err(format!(
                    "an MTP block of a model of {} layers {width} wide; this one has {} layers {} wide",
                    blocks.saturating_sub(1),
                    model.n_layer,
                    model.n_embd
                ));
            }
            Ok(())
        }
        (QWEN4EXP, QWEN4EXP_MTP) => packed_qwen4exp_fit(model, file),
        (QWEN4EXP, QWEN4EXP) => match named_block_layer(file) {
            Some(layer) => named_block_fit(model, file, layer),
            None => Err("a whole model, not an MTP block".into()),
        },
        (NEMOCHONK, NEMOCHONK) => match named_block_layer(file) {
            Some(layer) => {
                named_block_fit(model, file, layer)?;
                // Copies of the model's embedding and head, which Ares leaves
                // but checks.
                for copy in ["token_embd.weight", "output.weight"] {
                    if file.tensor(copy).is_some() {
                        shape_is(file, copy, &[model.n_embd, model.n_vocab])?;
                    }
                }
                Ok(())
            }
            None => Err("a whole model, not an MTP block".into()),
        },
        (_, other) => Err(match other.strip_suffix("-mtp") {
            Some(of) => format!("an MTP block of a {of} model"),
            None if named_block_layer(file).is_some() => format!("an MTP block of a {other} model"),
            None => format!("not a drafter (architecture {other})"),
        }),
    }
}

/// The dimensions a tensor must have, as GGUF lists them (input width first).
fn shape_is(file: &GgufLayout, name: &str, dims: &[u64]) -> Result<(), String> {
    match file.tensor(name) {
        Some(t) if t.dims == dims => Ok(()),
        Some(t) => Err(format!(
            "{name} is {:?}; this model needs {dims:?}: the block of another model",
            t.dims
        )),
        None => Err(format!("{name} is missing")),
    }
}

/// A Flash-Next MTP block as Strata packs it: every shape the model's
/// (Ares `MtpWeights::load`, the shapes that depend on the model).
fn packed_qwen4exp_fit(model: &ModelShape, file: &GgufLayout) -> Result<(), String> {
    let n = model.n_embd;
    let q_dim = model.head_count * model.key_length;
    let kv_dim = model.head_count_kv * model.key_length;
    let layer = |what: &str| format!("mtp.layers.0.{what}");
    shape_is(file, "mtp.fc_embedding.weight", &[n, n])?;
    shape_is(file, &layer("self_attn.q_proj.weight"), &[n, 2 * q_dim])?;
    shape_is(file, &layer("self_attn.k_proj.weight"), &[n, kv_dim])?;
    shape_is(file, &layer("self_attn.o_proj.weight"), &[q_dim, n])?;
    shape_is(file, &layer("mlp.gate.weight"), &[n, model.expert_count])
}

/// A mixture's MTP block under the model's own names (Ares `load_named`).
fn named_block_fit(model: &ModelShape, file: &GgufLayout, layer: u64) -> Result<(), String> {
    if layer != model.n_layer {
        return Err(format!(
            "the MTP block of a model of {layer} layers; this one has {}",
            model.n_layer
        ));
    }
    let n = model.n_embd;
    shape_is(
        file,
        &format!("blk.{layer}.nextn.eh_proj.weight"),
        &[2 * n, n],
    )?;
    shape_is(
        file,
        &format!("blk.{layer}.ffn_gate_inp.weight"),
        &[n, model.expert_count],
    )
}

/// Keys of DFlash variants Ares refuses (`VARIANT_KEYS`), under `dflash.`.
const DFLASH_VARIANT_KEYS: &[&str] = &[
    "rope.scaling.type",
    "sample_from_anchor",
    "hyper_connection.count",
    "attention.kv_lora_rank",
    "lilicorr.hidden_size",
    "hidden_activation",
    "logit_scale",
    "final_logit_softcapping",
    "embedding_scale",
    "attention.scale",
    "attention.value_scale",
];

/// Those of them that change nothing at 1, as llama.cpp's converter writes
/// them; Ares takes them so since 0.1.1 (`NEUTRAL_AT_ONE`).
const DFLASH_NEUTRAL_AT_ONE: &[&str] = &["logit_scale", "embedding_scale"];

/// Tensors of DFlash variants Ares refuses (`VARIANT_TENSORS`).
const DFLASH_VARIANT_TENSORS: &[&str] = &[
    "markov_w1.weight",
    "d2t",
    "fc_norm.weight",
    "token_embd.weight",
    "output.weight",
    "blk.0.attn_gate.weight",
    "blk.0.attn_post_norm.weight",
    "blk.0.ffn_post_norm.weight",
];

/// A DFlash drafter: of the variant Ares runs, and made for this model
/// (Ares `Config::from_gguf`, `Config::fits` and `Config::tap_for`).
fn dflash_fit(model: &ModelShape, file: &GgufLayout) -> Result<(), String> {
    let variant_key = file.metadata.iter().find_map(|(key, value)| {
        let rest = key.strip_prefix("dflash.")?;
        if DFLASH_NEUTRAL_AT_ONE.contains(&rest) && value.as_f64() == Some(1.0) {
            return None;
        }
        DFLASH_VARIANT_KEYS
            .iter()
            .find(|v| rest.starts_with(*v))
            .map(|_| key.clone())
    });
    if let Some(key) = variant_key {
        return Err(format!("a drafter variant Ares does not run ({key})"));
    }
    if let Some(name) = DFLASH_VARIANT_TENSORS
        .iter()
        .find(|name| file.tensor(name).is_some())
    {
        return Err(format!("a drafter variant Ares does not run ({name})"));
    }
    for needed in ["selector_hidden.weight", "blk.0.attn_conv_proj.weight"] {
        if file.tensor(needed).is_none() {
            return Err(format!("a drafter variant Ares does not run (no {needed})"));
        }
    }
    // What the drafter reads of the model: a dense model has no attention
    // input apart from its residual.
    if let Some(tap) = file.metadata.get("dflash.target_feature_tap") {
        match tap.as_str() {
            Some("layer_input") => {}
            Some("attn_input") if model.expert_count > 0 => {}
            Some("attn_input") => {
                return Err(
                    "reads the attention input, which only a mixture of experts has".into(),
                );
            }
            _ => {
                return Err(format!(
                    "dflash.target_feature_tap is {tap}, unknown to Ares"
                ));
            }
        }
    }
    let width = file.u64_key("dflash.embedding_length").unwrap_or(0);
    if width != model.n_embd {
        return Err(format!("{width} wide; this model is {}", model.n_embd));
    }
    let layers = file
        .int_arrays
        .get("dflash.target_layers")
        .filter(|l| !l.is_empty())
        .ok_or("no list of the model's layers it reads (dflash.target_layers)")?;
    if let Some(layer) = layers.iter().find(|l| **l >= model.n_layer) {
        return Err(format!(
            "reads layer {layer}; this model has {} layers",
            model.n_layer
        ));
    }
    let tokens = file.u64_key("tokenizer.ggml.tokens.len").unwrap_or(0);
    if tokens != model.n_vocab {
        return Err(format!("{tokens} tokens; this model has {}", model.n_vocab));
    }
    Ok(())
}

/// The projector type Ares runs for models of `architecture`.
fn projector_type(architecture: &str) -> &'static str {
    match architecture {
        MUSE_GLIMMER => MUSE_PROJECTOR,
        NEMOCHONK => NEMOCHONK_PROJECTOR,
        _ => QWEN_PROJECTOR,
    }
}

/// Whether Ares would take the projector file `file` for the model `model`.
pub fn projector_fit(model: &ModelShape, file: &GgufLayout) -> Result<(), String> {
    if !model.runs() {
        return Err(format!("Ares does not run {} models", model.architecture));
    }
    let arch = file.architecture().unwrap_or("none");
    if arch != CLIP {
        return Err(format!("not a projector (architecture {arch})"));
    }
    // Muse Glimmer's files name the type under `vision.`.
    let ty = ["clip.projector_type", "clip.vision.projector_type"]
        .iter()
        .find_map(|key| file.metadata.get(*key)?.as_str());
    let needed = projector_type(&model.architecture);
    match ty {
        Some(ty) if ty == needed => {}
        Some(ty) => return Err(format!("a {ty} projector; this model needs {needed}")),
        None => return Err(format!("no projector type; this model needs {needed}")),
    }
    let width = file.u64_key("clip.vision.projection_dim").unwrap_or(0);
    if width != model.n_embd {
        return Err(format!(
            "rows {width} wide; this model's are {}: another model's projector",
            model.n_embd
        ));
    }
    Ok(())
}

/// Reading a header costs up to tens of megabytes, and the menus ask on every
/// editor visit: keep the layouts per file, keyed by size and modification
/// time.
type LayoutCache = HashMap<PathBuf, (u64, u64, Arc<GgufLayout>)>;
static LAYOUTS: Mutex<Option<LayoutCache>> = Mutex::new(None);

pub fn layout(path: &Path) -> anyhow::Result<Arc<GgufLayout>> {
    let meta = std::fs::metadata(path)?;
    let modified = meta
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let stamp = (meta.len(), modified);
    if let Some((s, m, layout)) = LAYOUTS.lock().unwrap().as_ref().and_then(|c| c.get(path))
        && (*s, *m) == stamp
    {
        return Ok(layout.clone());
    }
    let layout = Arc::new(crate::gguf::read_layout(path)?);
    LAYOUTS
        .lock()
        .unwrap()
        .get_or_insert_with(HashMap::new)
        .insert(path.to_path_buf(), (stamp.0, stamp.1, layout.clone()));
    Ok(layout)
}

/// The models Ares has a DFlash2 drafter of to download, by name (as
/// `sampling::names_model` matches them): Qwen3.8 27B, Flash-Next and Muse
/// Glimmer 1.5 30B.
const ARES_DFLASH_MODELS: &[&str] = &["qwen3827b", "qwen38flashnext", "museglimmer1530b"];

/// The drafters and projectors for the model at `model`, from the files
/// the model folders hold.
pub fn for_model(model: &Path, scanned: &[ScannedModel]) -> Companions {
    let shape = layout(model).map(|l| ModelShape::from_layout(&l));
    let (architecture, problem) = match &shape {
        Ok(s) if s.runs() => (Some(s.architecture.clone()), None),
        Ok(s) => (
            Some(s.architecture.clone()).filter(|a| !a.is_empty()),
            Some(format!(
                "Ares does not run {} models",
                if s.architecture.is_empty() {
                    "these"
                } else {
                    &s.architecture
                }
            )),
        ),
        Err(error) => (
            None,
            Some(format!("the model file cannot be read: {error}")),
        ),
    };
    let candidate = |m: &ScannedModel, kind: &'static str, fit: Result<(), String>| Candidate {
        path: m.path.clone(),
        name: Path::new(&m.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| m.name.clone()),
        architecture: m.architecture.clone(),
        kind,
        size_bytes: m.size_bytes,
        matches: fit.is_ok(),
        reason: fit.err(),
    };
    let mut drafters = Vec::new();
    let mut projectors = Vec::new();
    for m in scanned {
        if m.kind != "drafter" && m.kind != "projector" {
            continue;
        }
        let file = match layout(Path::new(&m.path)) {
            Ok(file) => file,
            Err(error) => {
                let kind = if m.kind == "projector" {
                    "projector"
                } else {
                    "mtp"
                };
                let fit = Err(format!("cannot be read: {error}"));
                let list = if m.kind == "projector" {
                    &mut projectors
                } else {
                    &mut drafters
                };
                list.push(candidate(m, kind, fit));
                continue;
            }
        };
        let fit = |check: fn(&ModelShape, &GgufLayout) -> Result<(), String>| match &shape {
            Ok(s) => check(s, &file),
            Err(_) => Err("the model file cannot be read".into()),
        };
        if m.kind == "projector" {
            projectors.push(candidate(m, "projector", fit(projector_fit)));
        } else if let Some(kind) = drafter_kind(&file) {
            drafters.push(candidate(m, kind, fit(drafter_fit)));
        }
    }
    for list in [&mut drafters, &mut projectors] {
        list.sort_by(|a, b| b.matches.cmp(&a.matches).then(a.path.cmp(&b.path)));
    }
    Companions {
        architecture,
        problem,
        mtp_block: shape.ok().and_then(|s| s.mtp_block),
        dflash_download: crate::sampling::path_names_model(model, ARES_DFLASH_MODELS),
        drafters,
        projectors,
    }
}

/// The one to take of several matching files: the one nearest the model in
/// the folder tree (its own folder first, then one under the same parent, as
/// `Qwen3.8-Flash-Next/MTP/` beside `Qwen3.8-Flash-Next/UD-IQ3_XXS/`), then
/// the first by path.
pub fn best<'a>(model: &Path, matching: &[&'a Candidate]) -> Option<&'a Candidate> {
    let folder = model.parent().unwrap_or(Path::new(""));
    matching.iter().copied().min_by_key(|c| {
        let theirs = Path::new(&c.path).parent().unwrap_or(Path::new(""));
        let shared = folder
            .components()
            .zip(theirs.components())
            .take_while(|(a, b)| a == b)
            .count();
        let distance = folder.components().count() + theirs.components().count() - 2 * shared;
        (distance, c.path.clone())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ares_downloads_a_dflash_drafter_of_the_models_it_has_one_for() {
        let has = |file: &str| crate::sampling::names_model(None, file, ARES_DFLASH_MODELS);
        assert!(has("Qwen3.8-27B-UD-Q4_K_XL.gguf"));
        assert!(has("Qwen3.8-Flash-Next-UD-IQ4_XS-00001-of-00004.gguf"));
        assert!(has("Muse-Glimmer-1.5-30B-UD-IQ3_M.gguf"));
        assert!(!has("Qwen4-35B-A3B-UD-Q6_K_XL-00001-of-00002.gguf"));
        assert!(!has("Qwen3.8-270B.gguf"));
        // The metadata name counts too, whatever the file is called.
        assert!(crate::sampling::names_model(
            Some("Qwen3.8 Flash Next"),
            "model.gguf",
            ARES_DFLASH_MODELS
        ));
    }
    use serde_json::{Value, json};

    /// A GGUF header with `meta` and tensors of the given dimensions.
    fn layout(
        meta: &[(&str, Value)],
        arrays: &[(&str, &[u64])],
        tensors: &[(&str, &[u64])],
    ) -> GgufLayout {
        let mut l = GgufLayout::default();
        for (k, v) in meta {
            l.metadata.insert((*k).into(), v.clone());
        }
        for (k, v) in arrays {
            l.metadata.insert(format!("{k}.len"), json!(v.len()));
            l.int_arrays.insert((*k).into(), v.to_vec());
        }
        for (name, dims) in tensors {
            l.tensors.push(crate::gguf::TensorInfo {
                name: (*name).into(),
                dims: dims.to_vec(),
                kind: 0,
                bytes: 1000,
            });
        }
        l
    }

    /// The Qwen3.8 27B file's shape: 64 layers and the MTP block, 5120 wide.
    fn qwen27b() -> GgufLayout {
        layout(
            &[
                ("general.architecture", json!("qwen35")),
                ("qwen35.block_count", json!(65)),
                ("qwen35.nextn_predict_layers", json!(1)),
                ("qwen35.embedding_length", json!(5120)),
                ("qwen35.attention.head_count", json!(24)),
                ("qwen35.attention.head_count_kv", json!(4)),
                ("qwen35.attention.key_length", json!(256)),
            ],
            &[],
            &[
                ("token_embd.weight", &[5120, 248320]),
                ("blk.0.attn_norm.weight", &[5120]),
                ("blk.63.attn_k.weight", &[5120, 1024]),
                ("blk.64.nextn.eh_proj.weight", &[10240, 5120]),
                ("blk.64.attn_k.weight", &[5120, 1024]),
            ],
        )
    }

    /// Flash-Next's shape: 48 layers, 2560 wide, 512 experts, no MTP block.
    fn flash_next() -> GgufLayout {
        layout(
            &[
                ("general.architecture", json!("qwen4exp")),
                ("qwen4exp.block_count", json!(48)),
                ("qwen4exp.embedding_length", json!(2560)),
                ("qwen4exp.attention.head_count", json!(24)),
                ("qwen4exp.attention.head_count_kv", json!(2)),
                ("qwen4exp.attention.key_length", json!(256)),
                ("qwen4exp.expert_count", json!(512)),
            ],
            &[],
            &[
                ("token_embd.weight", &[2560, 248320]),
                ("blk.0.ffn_gate_inp.weight", &[2560, 512]),
            ],
        )
    }

    /// Strata's packed Flash-Next MTP block (the shapes of mtp-q2_0.gguf).
    fn packed_mtp(n: u64) -> GgufLayout {
        layout(
            &[("general.architecture", json!("qwen4exp-mtp"))],
            &[],
            &[
                ("mtp.fc_embedding.weight", &[n, n]),
                ("mtp.layers.0.self_attn.q_proj.weight", &[n, 12288]),
                ("mtp.layers.0.self_attn.k_proj.weight", &[n, 512]),
                ("mtp.layers.0.self_attn.o_proj.weight", &[6144, n]),
                ("mtp.layers.0.mlp.gate.weight", &[n, 512]),
            ],
        )
    }

    /// The model's own Flash-Next MTP file (mtp-Qwen3.8-Flash-Next-Q4_K_M.gguf).
    fn named_mtp(blocks: u64) -> GgufLayout {
        let layer = blocks - 1;
        layout(
            &[
                ("general.architecture", json!("qwen4exp")),
                ("qwen4exp.block_count", json!(blocks)),
                ("qwen4exp.nextn_predict_layers", json!(1)),
                ("qwen4exp.embedding_length", json!(2560)),
            ],
            &[],
            &[
                ("token_embd.weight", &[2560, 248320]),
                (&format!("blk.{layer}.nextn.eh_proj.weight"), &[5120, 2560]),
                (&format!("blk.{layer}.ffn_gate_inp.weight"), &[2560, 512]),
            ],
        )
    }

    /// An MTP file of a qwen35 model under the model's own architecture, with a
    /// copy of its embedding.
    fn named_qwen35_mtp(blocks: u64, width: u64) -> GgufLayout {
        layout(
            &[
                ("general.architecture", json!("qwen35")),
                ("qwen35.block_count", json!(blocks)),
                ("qwen35.nextn_predict_layers", json!(1)),
                ("qwen35.embedding_length", json!(width)),
            ],
            &[],
            &[
                ("token_embd.weight", &[width, 248320]),
                (
                    &format!("blk.{}.nextn.eh_proj.weight", blocks - 1),
                    &[2 * width, width],
                ),
            ],
        )
    }

    fn qwen35_mtp(blocks: u64, width: u64) -> GgufLayout {
        layout(
            &[
                ("general.architecture", json!("qwen35-mtp")),
                ("qwen35-mtp.block_count", json!(blocks)),
                ("qwen35-mtp.embedding_length", json!(width)),
            ],
            &[],
            &[],
        )
    }

    fn dflash(width: u64, layers: &[u64], tokens: u64, extra: &[(&str, Value)]) -> GgufLayout {
        let mut meta = vec![
            ("general.architecture", json!("dflash")),
            ("dflash.embedding_length", json!(width)),
            ("tokenizer.ggml.tokens.len", json!(tokens)),
        ];
        meta.extend(extra.iter().cloned());
        layout(
            &meta,
            &[("dflash.target_layers", layers)],
            &[
                ("selector_hidden.weight", &[width, 64]),
                ("blk.0.attn_conv_proj.weight", &[width, width]),
            ],
        )
    }

    fn projector(ty: &str, width: u64) -> GgufLayout {
        layout(
            &[
                ("general.architecture", json!("clip")),
                ("clip.projector_type", json!(ty)),
                ("clip.vision.projection_dim", json!(width)),
            ],
            &[],
            &[],
        )
    }

    #[test]
    fn reads_the_models_shape_and_block() {
        let s = ModelShape::from_layout(&qwen27b());
        assert_eq!((s.n_embd, s.n_layer, s.n_vocab), (5120, 64, 248320));
        assert_eq!(s.mtp_block, Some(MtpBlock { bytes: 2000 }));
        let f = ModelShape::from_layout(&flash_next());
        assert_eq!((f.n_embd, f.n_layer, f.expert_count), (2560, 48, 512));
        assert_eq!(f.mtp_block, None);
        // A Flash-Next file that carries the block as mtp.* tensors.
        let mut with_block = flash_next();
        with_block.tensors.extend(packed_mtp(2560).tensors);
        assert_eq!(
            ModelShape::from_layout(&with_block).mtp_block,
            Some(MtpBlock { bytes: 5000 })
        );
        // Qwen4-35B-A3B: a qwen4exp file with the block as its last layer.
        let q35 = layout(
            &[
                ("general.architecture", json!("qwen4exp")),
                ("qwen4exp.block_count", json!(41)),
                ("qwen4exp.nextn_predict_layers", json!(1)),
                ("qwen4exp.embedding_length", json!(2048)),
                ("qwen4exp.expert_count", json!(256)),
            ],
            &[],
            &[
                ("token_embd.weight", &[2048, 248320]),
                ("blk.0.ffn_gate_inp.weight", &[2048, 256]),
                ("blk.40.nextn.eh_proj.weight", &[4096, 2048]),
            ],
        );
        let s = ModelShape::from_layout(&q35);
        assert_eq!(s.n_layer, 40);
        assert!(
            s.mtp_block.as_ref().is_some_and(|b| b.bytes > 0),
            "{:?}",
            s.mtp_block
        );
        // nextn_predict_layers without the block's tensors is no block.
        let mut empty = qwen27b();
        empty.tensors.retain(|t| !t.name.starts_with("blk.64."));
        assert_eq!(ModelShape::from_layout(&empty).mtp_block, None);
    }

    #[test]
    fn a_qwen35_mtp_file_must_have_the_models_layers_and_width() {
        let m = ModelShape::from_layout(&qwen27b());
        assert_eq!(drafter_fit(&m, &qwen35_mtp(65, 5120)), Ok(()));
        // The block of a smaller qwen35 model: same architecture, refused.
        let err = drafter_fit(&m, &qwen35_mtp(33, 4096)).unwrap_err();
        assert!(err.contains("32 layers 4096 wide"), "{err}");
        assert!(drafter_fit(&m, &qwen35_mtp(65, 4096)).is_err());
        // The same under the model's own architecture.
        assert_eq!(drafter_fit(&m, &named_qwen35_mtp(65, 5120)), Ok(()));
        let err = drafter_fit(&m, &named_qwen35_mtp(33, 4096)).unwrap_err();
        assert!(err.contains("32 layers 4096 wide"), "{err}");
        assert_eq!(
            drafter_fit(&m, &qwen27b()).unwrap_err(),
            "a whole model, not an MTP block"
        );
        // A Flash-Next block for the 27B.
        let err = drafter_fit(&m, &packed_mtp(2560)).unwrap_err();
        assert_eq!(err, "an MTP block of a qwen4exp model");
        // The Flash-Next named form is not taken by a qwen35 model.
        assert_eq!(
            drafter_fit(&m, &named_mtp(65)).unwrap_err(),
            "an MTP block of a qwen4exp model"
        );
    }

    #[test]
    fn flash_next_takes_its_packed_and_named_blocks() {
        let m = ModelShape::from_layout(&flash_next());
        assert_eq!(drafter_fit(&m, &packed_mtp(2560)), Ok(()));
        assert_eq!(drafter_fit(&m, &named_mtp(49)), Ok(()));
        // The named block of a model of another depth.
        let err = drafter_fit(&m, &named_mtp(41)).unwrap_err();
        assert!(err.contains("40 layers"), "{err}");
        // A packed block of another width.
        let err = drafter_fit(&m, &packed_mtp(2048)).unwrap_err();
        assert!(err.contains("mtp.fc_embedding.weight"), "{err}");
        // A whole Flash-Next model is no drafter.
        assert_eq!(
            drafter_fit(&m, &flash_next()).unwrap_err(),
            "a whole model, not an MTP block"
        );
        assert!(drafter_fit(&m, &qwen35_mtp(65, 5120)).is_err());
    }

    #[test]
    fn the_scanner_lists_the_models_own_mtp_files_as_drafters() {
        assert!(is_drafter_file(&named_mtp(49)));
        assert!(is_drafter_file(&packed_mtp(2560)));
        assert!(is_drafter_file(&qwen35_mtp(65, 5120)));
        assert!(is_drafter_file(&named_qwen35_mtp(65, 5120)));
        assert!(is_drafter_file(&dflash(5120, &[1], 10, &[])));
        assert!(!is_drafter_file(&flash_next()));
        assert!(!is_drafter_file(&qwen27b()));
        // A full Flash-Next model that also carries a block under the
        // model's names (blk.0.ffn_gate_inp present) stays a model.
        let mut full = named_mtp(49);
        full.tensors.push(crate::gguf::TensorInfo {
            name: "blk.0.ffn_gate_inp.weight".into(),
            dims: vec![2560, 512],
            kind: 0,
            bytes: 1,
        });
        assert!(!is_drafter_file(&full));
    }

    #[test]
    fn ares_runs_only_the_architectures_it_has_code_for() {
        assert!(ares_runs("qwen35"));
        assert!(ares_runs("qwen4exp"));
        assert!(!ares_runs("inkling2"));
        assert!(!ares_runs("qwen35-mtp"));
        assert!(!ares_runs(""));
    }

    #[test]
    fn a_dflash_drafter_must_fit_the_model_and_be_the_variant_ares_runs() {
        let m = ModelShape::from_layout(&qwen27b());
        assert_eq!(
            drafter_fit(&m, &dflash(5120, &[1, 30, 63], 248320, &[])),
            Ok(())
        );
        assert!(
            drafter_fit(&m, &dflash(2304, &[1], 248320, &[]))
                .unwrap_err()
                .contains("2304 wide")
        );
        assert!(
            drafter_fit(&m, &dflash(5120, &[1, 64], 248320, &[]))
                .unwrap_err()
                .contains("layer 64")
        );
        assert!(
            drafter_fit(&m, &dflash(5120, &[1], 201024, &[]))
                .unwrap_err()
                .contains("201024 tokens")
        );
        assert!(drafter_fit(&m, &dflash(5120, &[], 248320, &[])).is_err());
        // The Inkling DSpark drafter: a variant key, refused whatever its value.
        let dspark = dflash(
            5120,
            &[1],
            248320,
            &[("dflash.sample_from_anchor", json!(false))],
        );
        assert!(
            drafter_fit(&m, &dspark)
                .unwrap_err()
                .contains("sample_from_anchor")
        );
        // Scales of 1 change nothing: llama.cpp's converter writes them.
        let scaled = |key: &str, by: f64| dflash(5120, &[1], 248320, &[(key, json!(by))]);
        for key in ["dflash.logit_scale", "dflash.embedding_scale"] {
            assert_eq!(drafter_fit(&m, &scaled(key, 1.0)), Ok(()));
            assert!(
                drafter_fit(&m, &scaled(key, 0.5))
                    .unwrap_err()
                    .contains(key)
            );
        }
        assert!(drafter_fit(&m, &scaled("dflash.attention.scale", 1.0)).is_err());
        // The attention input is a mixture's alone.
        let tap = |width, tokens, name: &str| {
            let key = ("dflash.target_feature_tap", json!(name));
            dflash(width, &[1], tokens, &[key])
        };
        assert_eq!(drafter_fit(&m, &tap(5120, 248320, "layer_input")), Ok(()));
        assert!(drafter_fit(&m, &tap(5120, 248320, "attn_input")).is_err());
        assert!(drafter_fit(&m, &tap(5120, 248320, "other")).is_err());
        let mixture = ModelShape::from_layout(&flash_next());
        let fits = tap(mixture.n_embd, mixture.n_vocab, "attn_input");
        assert_eq!(drafter_fit(&mixture, &fits), Ok(()));
        let mut markov = dflash(5120, &[1], 248320, &[]);
        markov.tensors.push(crate::gguf::TensorInfo {
            name: "markov_w1.weight".into(),
            dims: vec![1],
            kind: 0,
            bytes: 1,
        });
        assert!(drafter_fit(&m, &markov).unwrap_err().contains("markov_w1"));
        let mut no_selector = dflash(5120, &[1], 248320, &[]);
        no_selector
            .tensors
            .retain(|t| t.name != "selector_hidden.weight");
        assert!(
            drafter_fit(&m, &no_selector)
                .unwrap_err()
                .contains("selector_hidden")
        );
    }

    #[test]
    fn a_projector_must_be_as_wide_as_the_model() {
        let qwen = ModelShape::from_layout(&qwen27b());
        let next = ModelShape::from_layout(&flash_next());
        assert_eq!(
            projector_fit(&qwen, &projector("qwen3vl_merger", 5120)),
            Ok(())
        );
        assert_eq!(
            projector_fit(&next, &projector("qwen3vl_merger", 2560)),
            Ok(())
        );
        let err = projector_fit(&qwen, &projector("qwen3vl_merger", 2560)).unwrap_err();
        assert!(err.contains("another model's projector"), "{err}");
        // Inkling's projector has no qwen3vl_merger type.
        let mut inkling = projector("x", 2304);
        inkling.metadata.remove("clip.projector_type");
        assert!(
            projector_fit(&qwen, &inkling)
                .unwrap_err()
                .contains("no projector type")
        );
        assert!(projector_fit(&qwen, &qwen35_mtp(65, 5120)).is_err());
    }

    /// Muse Glimmer 1.5 30B's shape: 52 layers, 6656 wide, no MTP block.
    fn muse_glimmer() -> GgufLayout {
        layout(
            &[
                ("general.architecture", json!("muse-glimmer")),
                ("muse-glimmer.block_count", json!(52)),
                ("muse-glimmer.embedding_length", json!(6656)),
                ("muse-glimmer.attention.head_count", json!(32)),
                ("muse-glimmer.attention.head_count_kv", json!(2)),
                ("muse-glimmer.attention.key_length", json!(128)),
            ],
            &[],
            &[
                ("token_embd.weight", &[6656, 202048]),
                ("blk.51.attn_k.weight", &[6656, 256]),
            ],
        )
    }

    #[test]
    fn muse_glimmer_takes_its_dflash_drafter_and_its_own_projector() {
        assert!(ares_runs("muse-glimmer"));
        assert_eq!(
            architectures_text(),
            "qwen35, qwen4exp, muse-glimmer and nemochonk"
        );
        let m = ModelShape::from_layout(&muse_glimmer());
        assert!(m.mtp_block.is_none());
        // Its DFlash file fits as any DFlash drafter does.
        assert_eq!(
            drafter_fit(&m, &dflash(6656, &[1, 25, 50], 202048, &[])),
            Ok(())
        );
        assert!(drafter_fit(&m, &qwen35_mtp(65, 5120)).is_err());
        let err = projector_fit(&m, &projector("qwen3vl_merger", 6656)).unwrap_err();
        assert!(err.contains("muse-glimmer-1.5"), "{err}");
        let own = |width: u64| {
            layout(
                &[
                    ("general.architecture", json!("clip")),
                    ("clip.vision.projector_type", json!("muse-glimmer-1.5")),
                    ("clip.vision.projection_dim", json!(width)),
                ],
                &[],
                &[],
            )
        };
        assert_eq!(projector_fit(&m, &own(6656)), Ok(()));
        assert!(projector_fit(&m, &own(5120)).is_err());
        let qwen = ModelShape::from_layout(&qwen27b());
        assert!(projector_fit(&qwen, &own(5120)).is_err());
    }

    /// Mistral 5 Nano: its MTP block is a file of the model's architecture
    /// with copies of the embedding and head, its projector a `pixtral` one.
    #[test]
    fn mistral_5_nano_takes_its_own_block_and_projector() {
        let nano = |blocks: u64, nextn: u64, first: &str, width: u64| {
            layout(
                &[
                    ("general.architecture", json!("nemochonk")),
                    ("nemochonk.block_count", json!(blocks)),
                    ("nemochonk.nextn_predict_layers", json!(nextn)),
                    ("nemochonk.embedding_length", json!(width)),
                    ("nemochonk.expert_count", json!(512)),
                ],
                &[("nemochonk.attention.head_count_kv", &[0, 0, 0, 1])],
                &[
                    ("token_embd.weight", &[width, 262_144]),
                    (first, &[width]),
                    ("blk.40.nextn.eh_proj.weight", &[2 * width, width]),
                    ("blk.40.ffn_gate_inp.weight", &[width, 512]),
                ],
            )
        };
        let model = nano(40, 0, "blk.0.attn_norm.weight", 3072);
        let block = nano(41, 1, "blk.40.attn_norm.weight", 3072);
        let m = ModelShape::from_layout(&model);
        assert_eq!((m.n_layer, m.head_count_kv, m.n_vocab), (40, 1, 262_144));
        assert!(m.mtp_block.is_none());
        assert!(!is_drafter_file(&model));
        assert!(is_drafter_file(&block));
        assert_eq!(drafter_fit(&m, &block), Ok(()));
        assert!(drafter_fit(&m, &model).unwrap_err().contains("whole model"));
        let other = nano(41, 1, "blk.40.attn_norm.weight", 2048);
        assert!(drafter_fit(&m, &other).is_err());
        let qwen = ModelShape::from_layout(&qwen27b());
        assert_eq!(
            drafter_fit(&qwen, &block).unwrap_err(),
            "an MTP block of a nemochonk model"
        );
        // A file that carries the block behind its layers drafts with it.
        let with_block = nano(41, 1, "blk.0.attn_norm.weight", 3072);
        assert!(!is_drafter_file(&with_block));
        assert!(ModelShape::from_layout(&with_block).mtp_block.is_some());

        assert_eq!(projector_fit(&m, &projector("pixtral", 3072)), Ok(()));
        assert!(projector_fit(&m, &projector("qwen3vl_merger", 3072)).is_err());
    }

    #[test]
    fn nothing_fits_a_model_ares_does_not_run() {
        let mut other = qwen27b();
        other
            .metadata
            .insert("general.architecture".into(), json!("inkling2"));
        let m = ModelShape::from_layout(&other);
        assert!(drafter_fit(&m, &qwen35_mtp(65, 5120)).is_err());
        assert!(projector_fit(&m, &projector("qwen3vl_merger", 5120)).is_err());
    }

    fn cand(path: &str) -> Candidate {
        Candidate {
            path: path.into(),
            name: Path::new(path)
                .file_name()
                .unwrap()
                .to_string_lossy()
                .into(),
            architecture: None,
            kind: "projector",
            size_bytes: 0,
            matches: true,
            reason: None,
        }
    }

    #[test]
    fn of_several_matches_the_one_beside_the_model_wins() {
        let model = Path::new("/m/q/Qwen3.8-27B-IQ3.gguf");
        let (a, b, c) = (
            cand("/a/mmproj-F16.gguf"),
            cand("/m/q/mmproj-F16.gguf"),
            cand("/b/mmproj-BF16.gguf"),
        );
        assert_eq!(
            best(model, &[&a, &b, &c]).unwrap().path,
            "/m/q/mmproj-F16.gguf"
        );
        assert_eq!(best(model, &[&c, &a]).unwrap().path, "/a/mmproj-F16.gguf");
        assert!(best(model, &[]).is_none());
        // Flash-Next: its own MTP folder beside the model's beats a file
        // elsewhere, whatever the paths' order.
        let model =
            Path::new("/home/mo/models/Qwen3.8-Flash-Next/UD-IQ3_XXS/next-00001-of-00004.gguf");
        let strata = cand("/home/mo/Strata-data/mtp/mtp-q2_0.gguf");
        let own = cand("/home/mo/models/Qwen3.8-Flash-Next/MTP/mtp-Qwen3.8-Flash-Next-Q4_K_M.gguf");
        assert_eq!(best(model, &[&strata, &own]).unwrap().path, own.path);
    }
}
